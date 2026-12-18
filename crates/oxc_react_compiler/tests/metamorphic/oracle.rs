//! Multi-layer metamorphic test oracle for `oxc_react_compiler`.
//!
//! Compiles and lints a fixture, validates emitted JS/TS via re-parse,
//! `oxc_semantic` syntax checking, and cache-symbol hygiene verification,
//! and compares transformed runs against their baseline.

use std::collections::BTreeMap;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BinaryExpression, BinaryOperator, BindingPattern, CallExpression, ConditionalExpression,
    DoWhileStatement, Expression, ForInStatement, ForOfStatement, ForStatement, Function,
    IfStatement, ImportDeclarationSpecifier, LogicalExpression, Program, PropertyKey, Statement,
    SwitchStatement, VariableDeclarator, WhileStatement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_codegen::Codegen;
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompileResult, CompilerOutputMode, CompilerTarget, FunctionCompilationOutcomeKind,
    PluginOptions, compile_with_outcomes, lint,
};
use oxc_semantic::{Semantic, SemanticBuilder, SymbolId};
use oxc_span::{SourceType, Span};
use rustc_hash::{FxHashMap, FxHashSet};

/// Identifiers for every metamorphic relation in the suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelationId {
    Mr1aAlphaRename,
    Mr1bSyntheticDollar,
    Mr1bSyntheticCacheFn,
    Mr1bSyntheticTemp,
    Mr2aDeadBranch,
    Mr3bParenExpr,
    Mr3bParenCallee,
    Mr7bNonNullCallee,
    Mr7bAsAny,
    Mr4DoubleCompile,
}

impl RelationId {
    pub const ALL: &'static [Self] = &[
        Self::Mr1aAlphaRename,
        Self::Mr1bSyntheticDollar,
        Self::Mr1bSyntheticCacheFn,
        Self::Mr1bSyntheticTemp,
        Self::Mr2aDeadBranch,
        Self::Mr3bParenExpr,
        Self::Mr3bParenCallee,
        Self::Mr7bNonNullCallee,
        Self::Mr7bAsAny,
        Self::Mr4DoubleCompile,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mr1aAlphaRename => "MR1a",
            Self::Mr1bSyntheticDollar => "MR1b-$",
            Self::Mr1bSyntheticCacheFn => "MR1b-_c",
            Self::Mr1bSyntheticTemp => "MR1b-t0",
            Self::Mr2aDeadBranch => "MR2a",
            Self::Mr3bParenExpr => "MR3b-expr",
            Self::Mr3bParenCallee => "MR3b-callee",
            Self::Mr7bNonNullCallee => "MR7b-nonnull-callee",
            Self::Mr7bAsAny => "MR7b-as-any",
            Self::Mr4DoubleCompile => "MR4",
        }
    }
}

/// Compact per-function outcome summary compared across metamorphic pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FnOutcomeSummary {
    pub kind: FunctionCompilationOutcomeKind,
    pub memo_slots: Option<u32>,
}

/// Full compile + lint + post-codegen validation result for one input.
#[derive(Debug, Clone)]
pub struct CompileSnapshot {
    pub parse_error_count: usize,
    pub input_semantic_error_count: usize,
    pub fatal: bool,
    pub changed: bool,
    pub outcomes: Vec<FnOutcomeSummary>,
    pub total_memo_slots: u32,
    pub compile_diag_categories: BTreeMap<String, usize>,
    pub lint_checked: bool,
    pub lint_fatal: bool,
    pub lint_diag_categories: BTreeMap<String, usize>,
    pub output_code: Option<String>,
    pub output_parse_errors: Vec<String>,
    pub output_semantic_errors: Vec<String>,
    pub cache_hygiene_errors: Vec<String>,
    pub conditional_cache_errors: Vec<String>,
}

/// Whether `lint()` may emit diagnostics that differ from `compile()` for `options`.
pub fn has_lint_divergent_options(options: &PluginOptions) -> bool {
    let env = &options.environment;
    CompilerOutputMode::from_opts(options) == CompilerOutputMode::Lint
        || env.validate_no_set_state_in_effects
        || env.validate_no_jsx_in_try_statements
        || env.validate_static_components
        || env.validate_no_derived_computations_in_effects_exp
        || env.enable_emit_hook_guards.is_some()
}

/// Parse, analyze, compile, optionally lint, and optionally validate emitted output.
pub fn run_compile_and_lint(
    source: &str,
    source_type: SourceType,
    options: &PluginOptions,
    run_lint: bool,
    validate_output: bool,
    flag_outlined_temp_cache: bool,
) -> CompileSnapshot {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    if !parsed.diagnostics.is_empty() {
        return CompileSnapshot {
            parse_error_count: parsed.diagnostics.len(),
            input_semantic_error_count: 0,
            fatal: false,
            changed: false,
            outcomes: Vec::new(),
            total_memo_slots: 0,
            compile_diag_categories: BTreeMap::new(),
            lint_checked: false,
            lint_fatal: false,
            lint_diag_categories: BTreeMap::new(),
            output_code: None,
            output_parse_errors: Vec::new(),
            output_semantic_errors: Vec::new(),
            cache_hygiene_errors: Vec::new(),
            conditional_cache_errors: Vec::new(),
        };
    }

    let mut program = parsed.program;
    let mut raw_outcomes = Vec::new();
    let (input_semantic_error_count, output, diagnostics, fatal, lint_result) = {
        let sem_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        let input_sem_errs = sem_ret.diagnostics.len();
        let (output, diagnostics, fatal) = match compile_with_outcomes(
            &program,
            &sem_ret.semantic,
            &allocator,
            options.clone(),
            &mut raw_outcomes,
        ) {
            CompileResult::Success { output, diagnostics } => (output, diagnostics, false),
            CompileResult::Fatal { diagnostics } => (None, diagnostics, true),
        };
        let lint_result =
            run_lint.then(|| lint(&program, &sem_ret.semantic, &allocator, options.clone()));
        (input_sem_errs, output, diagnostics, fatal, lint_result)
    };

    finalize_snapshot(
        &mut program,
        source_type,
        options,
        input_semantic_error_count,
        output,
        diagnostics.as_slice(),
        fatal,
        &raw_outcomes,
        lint_result,
        validate_output,
        flag_outlined_temp_cache,
    )
}

/// Compile and lint an already-parsed program, returning the `CompileSnapshot`
/// (consuming `program` via `output.transform` only if it compiled).
///
/// The caller may inspect `program` and `semantic` for AST mutators before
/// calling this function so the pristine parse + semantic build is shared.
pub fn compile_parsed_program<'a>(
    program: &Program<'a>,
    semantic: &Semantic<'_>,
    allocator: &'a Allocator,
    input_semantic_error_count: usize,
    options: &PluginOptions,
    run_lint: bool,
) -> (Option<Box<oxc_react_compiler::CompileOutput<'a>>>, CompileSnapshotWithoutCode) {
    let mut raw_outcomes = Vec::new();
    let (output, diagnostics, fatal) = match compile_with_outcomes(
        program,
        semantic,
        allocator,
        options.clone(),
        &mut raw_outcomes,
    ) {
        CompileResult::Success { output, diagnostics } => (output, diagnostics, false),
        CompileResult::Fatal { diagnostics } => (None, diagnostics, true),
    };
    let lint_result = run_lint.then(|| lint(program, semantic, allocator, options.clone()));

    let changed = output.is_some();
    let outcomes: Vec<FnOutcomeSummary> = raw_outcomes
        .iter()
        .map(|o| FnOutcomeSummary { kind: o.kind, memo_slots: o.memo_slots })
        .collect();
    let outcome_spans: Vec<Span> = raw_outcomes.iter().map(|o| o.span).collect();
    let total_memo_slots: u32 = raw_outcomes.iter().filter_map(|o| o.memo_slots).sum();
    let compile_diag_categories = collect_compile_diag_categories(diagnostics.as_slice());

    let (lint_checked, lint_fatal, lint_diag_categories) = match lint_result {
        Some(res) => {
            let mut map = BTreeMap::new();
            for diag in &res.diagnostics {
                *map.entry(diag.category.as_str().to_string()).or_insert(0) += 1;
            }
            (true, res.fatal, map)
        }
        None => (false, false, BTreeMap::new()),
    };

    (
        output,
        CompileSnapshotWithoutCode {
            input_semantic_error_count,
            fatal,
            changed,
            outcomes,
            outcome_spans,
            total_memo_slots,
            compile_diag_categories,
            lint_checked,
            lint_fatal,
            lint_diag_categories,
        },
    )
}

pub struct CompileSnapshotWithoutCode {
    pub input_semantic_error_count: usize,
    pub fatal: bool,
    pub changed: bool,
    pub outcomes: Vec<FnOutcomeSummary>,
    pub outcome_spans: Vec<Span>,
    pub total_memo_slots: u32,
    pub compile_diag_categories: BTreeMap<String, usize>,
    pub lint_checked: bool,
    pub lint_fatal: bool,
    pub lint_diag_categories: BTreeMap<String, usize>,
}

impl CompileSnapshotWithoutCode {
    pub fn finish<'a>(
        self,
        program: &mut Program<'a>,
        output: Option<Box<oxc_react_compiler::CompileOutput<'a>>>,
        source_type: SourceType,
        options: &PluginOptions,
        validate_output: bool,
        flag_outlined_temp_cache: bool,
    ) -> CompileSnapshot {
        let mut output_code = None;
        let mut output_parse_errors = Vec::new();
        let mut output_semantic_errors = Vec::new();
        let mut cache_hygiene_errors = Vec::new();
        let mut conditional_cache_errors = Vec::new();

        if validate_output && let Some(output) = output {
            output.transform(program);
            let code = Codegen::new().build(program).code;
            validate_emitted_code(
                &code,
                source_type,
                options,
                &self.outcomes,
                flag_outlined_temp_cache,
                &mut output_parse_errors,
                &mut output_semantic_errors,
                &mut cache_hygiene_errors,
                &mut conditional_cache_errors,
            );
            output_code = Some(code);
        }

        CompileSnapshot {
            parse_error_count: 0,
            input_semantic_error_count: self.input_semantic_error_count,
            fatal: self.fatal,
            changed: self.changed,
            outcomes: self.outcomes,
            total_memo_slots: self.total_memo_slots,
            compile_diag_categories: self.compile_diag_categories,
            lint_checked: self.lint_checked,
            lint_fatal: self.lint_fatal,
            lint_diag_categories: self.lint_diag_categories,
            output_code,
            output_parse_errors,
            output_semantic_errors,
            cache_hygiene_errors,
            conditional_cache_errors,
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn finalize_snapshot<'a>(
    program: &mut Program<'a>,
    source_type: SourceType,
    options: &PluginOptions,
    input_semantic_error_count: usize,
    output: Option<Box<oxc_react_compiler::CompileOutput<'a>>>,
    diagnostics: &[OxcDiagnostic],
    fatal: bool,
    raw_outcomes: &[oxc_react_compiler::FunctionCompilationOutcome],
    lint_result: Option<oxc_react_compiler::LintResult>,
    validate_output: bool,
    flag_outlined_temp_cache: bool,
) -> CompileSnapshot {
    let changed = output.is_some();
    let outcomes: Vec<FnOutcomeSummary> = raw_outcomes
        .iter()
        .map(|o| FnOutcomeSummary { kind: o.kind, memo_slots: o.memo_slots })
        .collect();
    let outcome_spans: Vec<Span> = raw_outcomes.iter().map(|o| o.span).collect();
    let total_memo_slots: u32 = raw_outcomes.iter().filter_map(|o| o.memo_slots).sum();
    let compile_diag_categories = collect_compile_diag_categories(diagnostics);

    let (lint_checked, lint_fatal, lint_diag_categories) = match lint_result {
        Some(res) => {
            let mut map = BTreeMap::new();
            for diag in &res.diagnostics {
                *map.entry(diag.category.as_str().to_string()).or_insert(0) += 1;
            }
            (true, res.fatal, map)
        }
        None => (false, false, BTreeMap::new()),
    };

    let partial = CompileSnapshotWithoutCode {
        input_semantic_error_count,
        fatal,
        changed,
        outcomes,
        outcome_spans,
        total_memo_slots,
        compile_diag_categories,
        lint_checked,
        lint_fatal,
        lint_diag_categories,
    };
    partial.finish(program, output, source_type, options, validate_output, flag_outlined_temp_cache)
}

#[expect(clippy::too_many_arguments)]
fn validate_emitted_code(
    code: &str,
    source_type: SourceType,
    options: &PluginOptions,
    outcomes: &[FnOutcomeSummary],
    flag_outlined_temp_cache: bool,
    output_parse_errors: &mut Vec<String>,
    output_semantic_errors: &mut Vec<String>,
    cache_hygiene_errors: &mut Vec<String>,
    conditional_cache_errors: &mut Vec<String>,
) {
    let post_alloc = Allocator::default();
    let reparsed = Source::from_str(code, source_type, &post_alloc).parse();
    if !reparsed.diagnostics.is_empty() {
        *output_parse_errors = reparsed.diagnostics.iter().map(|d| d.message.to_string()).collect();
        return;
    }

    let post_sem = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .with_build_nodes(true)
        .build(&reparsed.program);
    *output_semantic_errors = post_sem.diagnostics.iter().map(|d| d.message.to_string()).collect();
    let compiled_memo_fns = outcomes
        .iter()
        .filter(|o| {
            o.kind == FunctionCompilationOutcomeKind::Compiled
                && o.memo_slots.is_some_and(|s| s > 0)
        })
        .count();
    let (hygiene, conditional) = verify_cache_hygiene(
        &reparsed.program,
        &post_sem.semantic,
        &options.target,
        compiled_memo_fns,
        flag_outlined_temp_cache,
    );
    *cache_hygiene_errors = hygiene;
    *conditional_cache_errors = conditional;
}

fn collect_compile_diag_categories(diagnostics: &[OxcDiagnostic]) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for diag in diagnostics {
        let cat = diag.code.number.as_deref().unwrap_or("Unknown").to_string();
        *map.entry(cat).or_insert(0) += 1;
    }
    map
}

/// Compare a semantics-preserving metamorphic variant against its baseline.
/// Returns `Some(reason)` on divergence, `None` when all invariants hold.
pub fn compare_invariant(baseline: &CompileSnapshot, mutated: &CompileSnapshot) -> Option<String> {
    let mut reasons = Vec::new();

    if mutated.changed {
        if !mutated.output_parse_errors.is_empty() {
            reasons.push(format!("output parse errors: {:?}", mutated.output_parse_errors));
        }
        if mutated.output_semantic_errors.len() > baseline.input_semantic_error_count {
            reasons
                .push(format!("new output semantic errors: {:?}", mutated.output_semantic_errors));
        }
        if !mutated.cache_hygiene_errors.is_empty() {
            reasons.push(format!("cache hygiene errors: {:?}", mutated.cache_hygiene_errors));
        }
        if !mutated.conditional_cache_errors.is_empty() {
            reasons
                .push(format!("conditional cache errors: {:?}", mutated.conditional_cache_errors));
        }
    }

    if mutated.fatal != baseline.fatal {
        reasons.push(format!("fatal: {} -> {}", baseline.fatal, mutated.fatal));
    }
    if mutated.changed != baseline.changed {
        reasons.push(format!("changed: {} -> {}", baseline.changed, mutated.changed));
    }
    if mutated.outcomes != baseline.outcomes {
        reasons.push(format!(
            "outcomes: {:?} -> {:?}",
            compact_outcomes(&baseline.outcomes),
            compact_outcomes(&mutated.outcomes)
        ));
    }
    if mutated.compile_diag_categories != baseline.compile_diag_categories {
        reasons.push(format!(
            "compile_diags: {:?} -> {:?}",
            baseline.compile_diag_categories, mutated.compile_diag_categories
        ));
    }
    if mutated.lint_checked && baseline.lint_checked {
        if mutated.lint_fatal != baseline.lint_fatal {
            reasons.push(format!("lint_fatal: {} -> {}", baseline.lint_fatal, mutated.lint_fatal));
        }
        if mutated.lint_diag_categories != baseline.lint_diag_categories {
            reasons.push(format!(
                "lint_diags: {:?} -> {:?}",
                baseline.lint_diag_categories, mutated.lint_diag_categories
            ));
        }
    }

    if reasons.is_empty() { None } else { Some(reasons.join("; ")) }
}

/// Filtered MR4 double-compilation oracle (`compile(compile(P))`).
///
/// Benign 0-slot pass-2 rewrites (such as extra constant folding or copy
/// propagation that introduce no new errors, no memo slots, and no conditional
/// hooks) are filtered out. Real bugs (CJS conditional hook injection,
/// pass-2 `Invariant` crashes, pass-2 memoization or fatal errors on outlined
/// `_temp` callbacks) are flagged.
pub fn compare_double_compile(pass1: &CompileSnapshot, pass2: &CompileSnapshot) -> Option<String> {
    let mut reasons = Vec::new();

    if pass2.parse_error_count > 0 {
        reasons.push(format!("pass1 output had {} parse errors", pass2.parse_error_count));
    }
    if pass2.changed {
        if !pass2.output_parse_errors.is_empty() {
            reasons.push(format!("pass2 output parse errors: {:?}", pass2.output_parse_errors));
        }
        if pass2.output_semantic_errors.len() > pass1.input_semantic_error_count {
            reasons.push(format!("pass2 new semantic errors: {:?}", pass2.output_semantic_errors));
        }
        if !pass2.cache_hygiene_errors.is_empty() {
            reasons.push(format!("pass2 cache hygiene errors: {:?}", pass2.cache_hygiene_errors));
        }
        if !pass2.conditional_cache_errors.is_empty() {
            reasons.push(format!(
                "pass2 conditional/outlined cache injection: {:?}",
                pass2.conditional_cache_errors
            ));
        }
    }

    if pass2.fatal {
        reasons.push(format!("pass2 fatal (diags={:?})", pass2.compile_diag_categories));
    }
    if pass2.lint_checked && pass2.lint_fatal && !pass1.lint_fatal {
        reasons.push(format!("pass2 lint fatal (diags={:?})", pass2.lint_diag_categories));
    }

    for (cat, &count) in &pass2.compile_diag_categories {
        let prev = pass1.compile_diag_categories.get(cat).copied().unwrap_or(0);
        if count > prev {
            reasons.push(format!("pass2 new compile diag {cat}: {prev} -> {count}"));
        }
    }
    if pass2.lint_checked {
        for (cat, &count) in &pass2.lint_diag_categories {
            let prev = pass1.lint_diag_categories.get(cat).copied().unwrap_or(0);
            if count > prev {
                reasons.push(format!("pass2 new lint diag {cat}: {prev} -> {count}"));
            }
        }
    }

    if pass1.total_memo_slots > 0 && pass2.changed {
        reasons.push(format!(
            "pass2 recompiled already-memoized output (pass1_slots={}, pass2_slots={})",
            pass1.total_memo_slots, pass2.total_memo_slots
        ));
    }
    if pass1.total_memo_slots == 0 && pass2.total_memo_slots > 0 {
        reasons.push(format!(
            "pass2 injected {} memo slots into 0-slot pass1 output",
            pass2.total_memo_slots
        ));
    }

    if reasons.is_empty() { None } else { Some(reasons.join("; ")) }
}

fn compact_outcomes(outcomes: &[FnOutcomeSummary]) -> Vec<String> {
    outcomes
        .iter()
        .map(|o| match o.memo_slots {
            Some(s) => format!("{:?}({s})", o.kind),
            None => format!("{:?}", o.kind),
        })
        .collect()
}

/// Verify compiled output cache-symbol hygiene and check for conditional (and,
/// on MR4 pass-2 without JSX outlining, outlined-`_temp`) cache hook injection.
fn verify_cache_hygiene<'a>(
    program: &Program<'a>,
    semantic: &Semantic<'a>,
    target: &CompilerTarget,
    compiled_memo_fns: usize,
    flag_outlined_temp_cache: bool,
) -> (Vec<String>, Vec<String>) {
    let runtime_c_symbols = collect_runtime_c_symbols(program, target);
    let mut visitor = CacheHygieneVisitor {
        semantic,
        runtime_c_symbols: &runtime_c_symbols,
        cache_var_symbols: FxHashMap::default(),
        valid_cache_decls: 0,
        branch_or_loop_depth: 0,
        flag_outlined_temp_cache,
        fn_name_stack: Vec::new(),
        hygiene_errors: Vec::new(),
        conditional_errors: Vec::new(),
    };
    visitor.visit_program(program);

    // Every function compiled with memo_slots > 0 must have a valid `const $ = _c(N)`
    // resolving `_c` to the root runtime `c` import/require.
    if compiled_memo_fns > 0 && visitor.valid_cache_decls < compiled_memo_fns {
        visitor.hygiene_errors.push(format!(
            "expected at least {compiled_memo_fns} cache init calls resolving to runtime `c`, found {}",
            visitor.valid_cache_decls
        ));
    }

    (visitor.hygiene_errors, visitor.conditional_errors)
}

fn is_runtime_module_name(source: &str, target: &CompilerTarget) -> bool {
    match target {
        CompilerTarget::MetaInternal { runtime_module, .. } if source == runtime_module => true,
        _ => matches!(source, "react/compiler-runtime" | "react-compiler-runtime"),
    }
}

fn collect_runtime_c_symbols(
    program: &Program<'_>,
    target: &CompilerTarget,
) -> FxHashSet<SymbolId> {
    let mut syms = FxHashSet::default();
    for stmt in &program.body {
        match stmt {
            Statement::ImportDeclaration(import)
                if import.import_kind.is_value()
                    && import
                        .source
                        .value
                        .as_str()
                        .is_some_and(|s| is_runtime_module_name(s, target)) =>
            {
                if let Some(specifiers) = &import.specifiers {
                    for spec in specifiers {
                        if let ImportDeclarationSpecifier::ImportSpecifier(data) = spec
                            && data.import_kind.is_value()
                            && data.imported.name() == "c"
                            && let Some(sym_id) = data.local.symbol_id.get()
                        {
                            syms.insert(sym_id);
                        }
                    }
                }
            }
            Statement::VariableDeclaration(decl) => {
                for declarator in &decl.declarations {
                    let Some(Expression::CallExpression(call)) = &declarator.init else {
                        continue;
                    };
                    let is_require = matches!(
                        &call.callee,
                        Expression::Identifier(id) if id.name == "require"
                    );
                    let is_runtime_arg = call.arguments.first().is_some_and(|arg| {
                        matches!(
                            arg.as_expression(),
                            Some(Expression::StringLiteral(lit))
                                if lit
                                    .value
                                    .as_str()
                                    .is_some_and(|s| is_runtime_module_name(s, target))
                        )
                    });
                    if !is_require || !is_runtime_arg {
                        continue;
                    }
                    if let BindingPattern::ObjectPattern(obj) = &declarator.id {
                        for prop in &obj.properties {
                            let is_c = match &prop.key {
                                PropertyKey::StaticIdentifier(id) => id.name == "c",
                                PropertyKey::StringLiteral(lit) => lit.value == "c",
                                _ => false,
                            };
                            if is_c
                                && let BindingPattern::BindingIdentifier(local) = &prop.value
                                && let Some(sym_id) = local.symbol_id.get()
                            {
                                syms.insert(sym_id);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    syms
}

struct CacheHygieneVisitor<'a, 's> {
    semantic: &'s Semantic<'a>,
    runtime_c_symbols: &'s FxHashSet<SymbolId>,
    cache_var_symbols: FxHashMap<SymbolId, u32>,
    valid_cache_decls: usize,
    branch_or_loop_depth: usize,
    flag_outlined_temp_cache: bool,
    fn_name_stack: Vec<Option<String>>,
    hygiene_errors: Vec<String>,
    conditional_errors: Vec<String>,
}

impl<'a> CacheHygieneVisitor<'a, '_> {
    fn resolve_ident(&self, id: &oxc_ast::ast::IdentifierReference<'a>) -> Option<SymbolId> {
        id.reference_id.get().and_then(|rid| self.semantic.scoping().get_reference(rid).symbol_id())
    }

    fn is_sentinel_expr(expr: &Expression<'a>) -> bool {
        let Expression::CallExpression(call) = expr else {
            return false;
        };
        let is_symbol_for = match &call.callee {
            Expression::StaticMemberExpression(m) if m.property.name == "for" => match &m.object {
                Expression::Identifier(id) => id.name == "Symbol",
                Expression::StaticMemberExpression(outer) => {
                    outer.property.name == "Symbol"
                        && matches!(&outer.object, Expression::Identifier(id) if id.name == "globalThis")
                }
                _ => false,
            },
            _ => false,
        };
        if !is_symbol_for {
            return false;
        }
        call.arguments.first().is_some_and(|arg| {
            matches!(
                arg.as_expression(),
                Some(Expression::StringLiteral(lit)) if lit.value == "react.memo_cache_sentinel"
            )
        })
    }

    fn check_sentinel_cache_member(&mut self, expr: &Expression<'a>) {
        if let Expression::ComputedMemberExpression(member) = expr
            && let Expression::Identifier(cache_id) = &member.object
            && matches!(member.expression, Expression::NumericLiteral(_))
        {
            match self.resolve_ident(cache_id) {
                Some(sym) if self.cache_var_symbols.contains_key(&sym) => {}
                Some(_) => {
                    self.hygiene_errors.push(format!(
                        "sentinel cache read `{}[...]` resolved to non-cache binding (shadowed)",
                        cache_id.name
                    ));
                }
                None => {
                    self.hygiene_errors.push(format!(
                        "sentinel cache read `{}[...]` is unresolved",
                        cache_id.name
                    ));
                }
            }
        }
    }
}

impl<'a> Visit<'a> for CacheHygieneVisitor<'a, '_> {
    fn visit_function(&mut self, func: &Function<'a>, flags: oxc_semantic::ScopeFlags) {
        let saved_depth = self.branch_or_loop_depth;
        self.branch_or_loop_depth = 0;
        self.fn_name_stack.push(func.id.as_ref().map(|id| id.name.to_string()));
        walk::walk_function(self, func, flags);
        self.fn_name_stack.pop();
        self.branch_or_loop_depth = saved_depth;
    }

    fn visit_arrow_function_expression(
        &mut self,
        arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
    ) {
        let saved_depth = self.branch_or_loop_depth;
        self.branch_or_loop_depth = 0;
        self.fn_name_stack.push(None);
        walk::walk_arrow_function_expression(self, arrow);
        self.fn_name_stack.pop();
        self.branch_or_loop_depth = saved_depth;
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        if let BindingPattern::BindingIdentifier(cache_id) = &decl.id
            && let Some(Expression::CallExpression(call)) = &decl.init
            && let Expression::Identifier(callee_id) = &call.callee
            && let Some(callee_sym) = self.resolve_ident(callee_id)
            && self.runtime_c_symbols.contains(&callee_sym)
            && let Some(arg0) = call.arguments.first().and_then(|a| a.as_expression())
            && let Expression::NumericLiteral(num) = arg0
            && let Some(cache_sym) = cache_id.symbol_id.get()
        {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let slots = num.value as u32;
            self.cache_var_symbols.insert(cache_sym, slots);
            self.valid_cache_decls += 1;
        }
        walk::walk_variable_declarator(self, decl);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Expression::Identifier(callee_id) = &call.callee
            && let Some(callee_sym) = self.resolve_ident(callee_id)
            && self.runtime_c_symbols.contains(&callee_sym)
        {
            if self.branch_or_loop_depth > 0 {
                self.conditional_errors.push(format!(
                    "runtime cache call `{}(...)` inside conditional/loop",
                    callee_id.name
                ));
            }
            if self.flag_outlined_temp_cache
                && let Some(Some(fn_name)) = self.fn_name_stack.last()
                && fn_name.starts_with("_temp")
            {
                self.conditional_errors.push(format!(
                    "runtime cache call `{}(...)` injected into outlined `{fn_name}`",
                    callee_id.name
                ));
            }
        }
        walk::walk_call_expression(self, call);
    }

    fn visit_binary_expression(&mut self, expr: &BinaryExpression<'a>) {
        if matches!(
            expr.operator,
            BinaryOperator::StrictEquality | BinaryOperator::StrictInequality
        ) {
            if Self::is_sentinel_expr(&expr.right) {
                self.check_sentinel_cache_member(&expr.left);
            } else if Self::is_sentinel_expr(&expr.left) {
                self.check_sentinel_cache_member(&expr.right);
            }
        }
        walk::walk_binary_expression(self, expr);
    }

    fn visit_if_statement(&mut self, stmt: &IfStatement<'a>) {
        self.visit_expression(&stmt.test);
        self.branch_or_loop_depth += 1;
        self.visit_statement(&stmt.consequent);
        if let Some(alt) = &stmt.alternate {
            self.visit_statement(alt);
        }
        self.branch_or_loop_depth -= 1;
    }

    fn visit_conditional_expression(&mut self, expr: &ConditionalExpression<'a>) {
        self.visit_expression(&expr.test);
        self.branch_or_loop_depth += 1;
        self.visit_expression(&expr.consequent);
        self.visit_expression(&expr.alternate);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_logical_expression(&mut self, expr: &LogicalExpression<'a>) {
        self.visit_expression(&expr.left);
        self.branch_or_loop_depth += 1;
        self.visit_expression(&expr.right);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_switch_statement(&mut self, stmt: &SwitchStatement<'a>) {
        self.visit_expression(&stmt.discriminant);
        self.branch_or_loop_depth += 1;
        for case in &stmt.cases {
            self.visit_switch_case(case);
        }
        self.branch_or_loop_depth -= 1;
    }

    fn visit_for_statement(&mut self, stmt: &ForStatement<'a>) {
        if let Some(init) = &stmt.init {
            self.visit_for_statement_init(init);
        }
        self.branch_or_loop_depth += 1;
        if let Some(test) = &stmt.test {
            self.visit_expression(test);
        }
        if let Some(update) = &stmt.update {
            self.visit_expression(update);
        }
        self.visit_statement(&stmt.body);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_for_in_statement(&mut self, stmt: &ForInStatement<'a>) {
        self.visit_expression(&stmt.right);
        self.branch_or_loop_depth += 1;
        self.visit_for_statement_left(&stmt.left);
        self.visit_statement(&stmt.body);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_for_of_statement(&mut self, stmt: &ForOfStatement<'a>) {
        self.visit_expression(&stmt.right);
        self.branch_or_loop_depth += 1;
        self.visit_for_statement_left(&stmt.left);
        self.visit_statement(&stmt.body);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_while_statement(&mut self, stmt: &WhileStatement<'a>) {
        self.branch_or_loop_depth += 1;
        walk::walk_while_statement(self, stmt);
        self.branch_or_loop_depth -= 1;
    }

    fn visit_do_while_statement(&mut self, stmt: &DoWhileStatement<'a>) {
        self.branch_or_loop_depth += 1;
        walk::walk_do_while_statement(self, stmt);
        self.branch_or_loop_depth -= 1;
    }
}
