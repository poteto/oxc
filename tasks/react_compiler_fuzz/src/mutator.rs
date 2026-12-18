//! Syntax-preserving AST-span-guided fixture mutator.
//!
//! Parses existing React Compiler fixtures (or any TSX/JS seed) with `oxc_parser`,
//! collects exact AST edit sites, and applies structure-preserving mutations:
//! - `.` <-> `?.` on member expressions (skipping LHS assignment targets and
//!   long member chains that trigger known Bug 2 unless `allow_known_hangs` is set)
//! - wrapping call callees and sub-expressions in parentheses
//! - swapping `if`/`else` and ternary `? :` control-flow branches
//! - toggling `const` <-> `let` variable declaration kinds
//! - unwrapping `useMemo`/`useCallback`, wrapping expressions in closures, and
//!   injecting EMI dead branches (`if (false) { ... }`)
//! - inserting compiler directives (`"use memo"`, `"use no memo"`, `"use memo if(flag)"`)
//! - splicing two fixtures into a single multi-function module

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};

use cow_utils::CowUtils as _;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    AssignmentExpression, AssignmentTarget, CallExpression, ConditionalExpression, Expression,
    ForInStatement, ForOfStatement, ForStatementLeft, FunctionBody, IfStatement, Statement,
    StaticMemberExpression, UpdateExpression, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Source;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_tasks_common::normalize_path;
use rand::RngExt as _;
use rand::rngs::StdRng;
use walkdir::{DirEntry, WalkDir};

use crate::known_issues::is_known_pathological_fixture;

/// Member-chain depth threshold above which `.` -> `?.` is skipped unless
/// `allow_known_hangs` is true (guards known `HEAD` Bug 2 stack overflow/hang).
const MAX_SAFE_OPTIONAL_CHAIN_DEPTH: usize = 48;

/// Loaded fixture entry ready for mutation.
#[derive(Debug, Clone)]
pub struct LoadedFixture {
    pub rel_path: String,
    pub source_type: SourceType,
    pub source: String,
}

/// Configuration for fixture mutation.
#[derive(Debug, Clone, Copy)]
pub struct MutatorConfig {
    /// Minimum and maximum non-overlapping mutations per mutant.
    pub min_ops: usize,
    pub max_ops: usize,
    /// Probability of splicing a second fixture into the mutated module.
    pub splice_probability: f64,
    /// When `false` (default), guards against known `HEAD` Bug 2 (long `?.` chains)
    /// and skips pathological stress fixtures.
    pub allow_known_hangs: bool,
}

impl Default for MutatorConfig {
    fn default() -> Self {
        Self { min_ops: 1, max_ops: 3, splice_probability: 0.12, allow_known_hangs: false }
    }
}

/// Category of syntax-preserving mutation applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MutationOpKind {
    DotToOptionalChain,
    OptionalChainToDot,
    WrapCalleeInParens,
    WrapExprInParens,
    SwapIfElseBranches,
    SwapConditionalBranches,
    ToggleBindingKind,
    ToggleHookOrClosure,
    InsertDirective,
    SpliceFixture,
}

impl MutationOpKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DotToOptionalChain => "dot_to_optional",
            Self::OptionalChainToDot => "optional_to_dot",
            Self::WrapCalleeInParens => "wrap_callee_parens",
            Self::WrapExprInParens => "wrap_expr_parens",
            Self::SwapIfElseBranches => "swap_if_else",
            Self::SwapConditionalBranches => "swap_ternary",
            Self::ToggleBindingKind => "toggle_binding_kind",
            Self::ToggleHookOrClosure => "toggle_hook_or_closure",
            Self::InsertDirective => "insert_directive",
            Self::SpliceFixture => "splice_fixture",
        }
    }
}

/// Result of one mutation step.
#[derive(Debug, Clone)]
pub struct MutatedProgram {
    pub label: String,
    pub source_type: SourceType,
    pub source: String,
    pub ops: Vec<MutationOpKind>,
}

/// Load parse-valid React Compiler fixtures from `fixtures_dir` in deterministic path order.
pub fn load_fixtures(
    fixtures_dir: &Path,
    allow_known_hangs: bool,
    limit: Option<usize>,
) -> Vec<LoadedFixture> {
    let mut paths: Vec<PathBuf> = WalkDir::new(fixtures_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(DirEntry::into_path)
        .filter(|p| is_fixture_extension(p))
        .collect();
    // Sort by slash-normalized paths so fixture order is identical across Linux, macOS, and Windows.
    paths.sort_by_cached_key(|p| normalize_path(p));

    let mut fixtures = Vec::new();
    for path in paths {
        let rel = normalize_path(path.strip_prefix(fixtures_dir).unwrap_or(&path));

        if !allow_known_hangs && is_known_pathological_fixture(&rel) {
            continue;
        }

        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let source = raw.cow_replace("\r\n", "\n").into_owned();
        let is_script = source.lines().next().unwrap_or("").contains("@script");
        let source_type = if is_script {
            SourceType::tsx().with_script(true)
        } else {
            SourceType::tsx().with_module(true)
        };

        // Keep only fixtures that parse cleanly as TSX (filters out Flow-only fixtures).
        let alloc = Allocator::default();
        let parsed = Source::from_str(&source, source_type, &alloc).parse();
        if !parsed.diagnostics.is_empty() {
            continue;
        }

        fixtures.push(LoadedFixture { rel_path: rel, source_type, source });
        if let Some(max) = limit
            && fixtures.len() >= max
        {
            break;
        }
    }
    fixtures
}

fn is_fixture_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "mts" | "cjs" | "cts")
    )
}

/// Mutate a randomly chosen fixture from `fixtures` (optionally splicing a second one).
pub fn mutate_fixture(
    fixtures: &[LoadedFixture],
    rng: &mut StdRng,
    config: MutatorConfig,
    case_idx: usize,
) -> Option<MutatedProgram> {
    if fixtures.is_empty() {
        return None;
    }
    let idx = rng.random_range(0..fixtures.len());
    let base = &fixtures[idx];

    let mut mutated = mutate_source(&base.source, base.source_type, rng, config);
    mutated.label = format!("mut_{case_idx}_from_{}", base.rel_path);

    if fixtures.len() >= 2 && rng.random_bool(config.splice_probability) {
        let mut other_idx = rng.random_range(0..fixtures.len());
        if other_idx == idx {
            other_idx = (idx + 1) % fixtures.len();
        }
        let other = &fixtures[other_idx];
        if let Some(spliced) = splice_modules(&mutated.source, &other.source) {
            mutated.source = spliced;
            mutated.ops.push(MutationOpKind::SpliceFixture);
            mutated.label =
                format!("mut_{case_idx}_splice_{}_and_{}", base.rel_path, other.rel_path);
        }
    }

    Some(mutated)
}

/// Apply 1..=`max_ops` non-overlapping syntax-preserving AST edits to `source`.
pub fn mutate_source(
    source: &str,
    source_type: SourceType,
    rng: &mut StdRng,
    config: MutatorConfig,
) -> MutatedProgram {
    let alloc = Allocator::default();
    let parsed = Source::from_str(source, source_type, &alloc).parse();
    if !parsed.diagnostics.is_empty() {
        return MutatedProgram {
            label: "unparseable_seed".to_owned(),
            source_type,
            source: source.to_owned(),
            ops: Vec::new(),
        };
    }

    let mut collector = MutationSiteCollector::new(source, config.allow_known_hangs);
    collector.visit_program(&parsed.program);

    if collector.edits.is_empty() {
        return MutatedProgram {
            label: "no_sites".to_owned(),
            source_type,
            source: source.to_owned(),
            ops: Vec::new(),
        };
    }

    let max_ops = config.max_ops.max(1);
    let min_ops = config.min_ops.clamp(1, max_ops);
    let target_ops = rng.random_range(min_ops..=max_ops);

    let mut chosen: Vec<SpanEdit> = Vec::with_capacity(target_ops);
    let attempts = target_ops * 6;
    for _ in 0..attempts {
        if chosen.len() >= target_ops {
            break;
        }
        let idx = rng.random_range(0..collector.edits.len());
        let candidate = &collector.edits[idx];
        if !chosen.iter().any(|existing| spans_overlap(existing.span, candidate.span)) {
            chosen.push(candidate.clone());
        }
    }

    if chosen.is_empty() {
        return MutatedProgram {
            label: "no_non_overlapping_edits".to_owned(),
            source_type,
            source: source.to_owned(),
            ops: Vec::new(),
        };
    }

    // Sort descending by byte start so earlier replacements never invalidate later offsets.
    chosen.sort_by_key(|edit| Reverse(edit.span.start));

    let mut out = source.to_owned();
    let mut ops = Vec::with_capacity(chosen.len());
    for edit in chosen {
        let start = edit.span.start as usize;
        let end = edit.span.end as usize;
        if start <= end
            && end <= out.len()
            && out.is_char_boundary(start)
            && out.is_char_boundary(end)
        {
            out.replace_range(start..end, &edit.replacement);
            ops.push(edit.kind);
        }
    }

    MutatedProgram { label: "mutated_source".to_owned(), source_type, source: out, ops }
}

#[derive(Debug, Clone)]
struct SpanEdit {
    span: Span,
    replacement: String,
    kind: MutationOpKind,
}

fn spans_overlap(a: Span, b: Span) -> bool {
    if a.start == a.end && b.start == b.end {
        return a.start == b.start;
    }
    a.start < b.end && b.start < a.end
}

struct MutationSiteCollector<'src> {
    source: &'src str,
    allow_known_hangs: bool,
    in_assignment_target: bool,
    edits: Vec<SpanEdit>,
}

impl<'src> MutationSiteCollector<'src> {
    fn new(source: &'src str, allow_known_hangs: bool) -> Self {
        Self { source, allow_known_hangs, in_assignment_target: false, edits: Vec::new() }
    }

    fn slice(&self, span: Span) -> Option<&'src str> {
        let start = span.start as usize;
        let end = span.end as usize;
        self.source.get(start..end)
    }

    fn push_wrap_expr(&mut self, expr: &Expression<'_>) {
        if self.in_assignment_target {
            return;
        }
        if matches!(
            expr,
            Expression::ParenthesizedExpression(_)
                | Expression::Super(_)
                | Expression::ImportExpression(_)
                | Expression::SequenceExpression(_)
        ) {
            return;
        }
        let span = expr.span();
        if let Some(text) = self.slice(span) {
            if text.is_empty() || text.len() > 240 {
                return;
            }
            self.edits.push(SpanEdit {
                span,
                replacement: format!("({text})"),
                kind: MutationOpKind::WrapExprInParens,
            });
        }
    }
}

impl<'a> Visit<'a> for MutationSiteCollector<'_> {
    fn visit_assignment_expression(&mut self, expr: &AssignmentExpression<'a>) {
        let prev = self.in_assignment_target;
        self.in_assignment_target = true;
        self.visit_assignment_target(&expr.left);
        self.in_assignment_target = prev;
        self.push_wrap_expr(&expr.right);
        self.visit_expression(&expr.right);
    }

    fn visit_update_expression(&mut self, expr: &UpdateExpression<'a>) {
        let prev = self.in_assignment_target;
        self.in_assignment_target = true;
        self.visit_simple_assignment_target(&expr.argument);
        self.in_assignment_target = prev;
    }

    fn visit_for_in_statement(&mut self, stmt: &ForInStatement<'a>) {
        if let ForStatementLeft::VariableDeclaration(_) = &stmt.left {
            // Skip toggling binding kind on `for-in` declarations.
        } else {
            let prev = self.in_assignment_target;
            self.in_assignment_target = true;
            self.visit_for_statement_left(&stmt.left);
            self.in_assignment_target = prev;
        }
        self.visit_expression(&stmt.right);
        self.visit_statement(&stmt.body);
    }

    fn visit_for_of_statement(&mut self, stmt: &ForOfStatement<'a>) {
        if let ForStatementLeft::VariableDeclaration(_) = &stmt.left {
            // Skip toggling binding kind on `for-of` declarations.
        } else {
            let prev = self.in_assignment_target;
            self.in_assignment_target = true;
            self.visit_for_statement_left(&stmt.left);
            self.in_assignment_target = prev;
        }
        self.visit_expression(&stmt.right);
        self.visit_statement(&stmt.body);
    }

    fn visit_static_member_expression(&mut self, expr: &StaticMemberExpression<'a>) {
        if !self.in_assignment_target && !matches!(expr.object, Expression::Super(_)) {
            let obj_end = expr.object.span().end as usize;
            let prop_start = expr.property.span.start as usize;
            if let Some(between) = self.source.get(obj_end..prop_start) {
                if expr.optional {
                    if let Some(rel) = between.find("?.") {
                        let start = u32::try_from(obj_end + rel).unwrap_or(0);
                        self.edits.push(SpanEdit {
                            span: Span::new(start, start + 2),
                            replacement: ".".to_owned(),
                            kind: MutationOpKind::OptionalChainToDot,
                        });
                    }
                } else {
                    let chain_depth = member_chain_depth(&expr.object);
                    if (self.allow_known_hangs || chain_depth <= MAX_SAFE_OPTIONAL_CHAIN_DEPTH)
                        && let Some(rel) = between.rfind('.')
                    {
                        let start = u32::try_from(obj_end + rel).unwrap_or(0);
                        self.edits.push(SpanEdit {
                            span: Span::new(start, start + 1),
                            replacement: "?.".to_owned(),
                            kind: MutationOpKind::DotToOptionalChain,
                        });
                    }
                }
            }
        }
        walk::walk_static_member_expression(self, expr);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        // 1. Wrap call callee in parens (catches parenthesized method/hook callee bugs like A7 & A11).
        if !call.optional
            && !matches!(
                call.callee,
                Expression::Super(_)
                    | Expression::ImportExpression(_)
                    | Expression::ParenthesizedExpression(_)
            )
            && let Some(callee_src) = self.slice(call.callee.span())
            && !callee_src.is_empty()
            && callee_src.len() <= 160
        {
            self.edits.push(SpanEdit {
                span: call.callee.span(),
                replacement: format!("({callee_src})"),
                kind: MutationOpKind::WrapCalleeInParens,
            });
        }

        // 2. Toggle hook patterns: unwrap `useMemo(() => expr, deps)` or `useCallback(fn, deps)`.
        if let Expression::Identifier(id) = call.callee.without_parentheses()
            && call.arguments.len() >= 2
            && let Some(first_arg) = call.arguments[0].as_expression()
        {
            if id.name.as_str() == "useMemo"
                && let Expression::ArrowFunctionExpression(arrow) = first_arg
                && arrow.params.items.is_empty()
                && let Some(body_expr) = arrow.body.as_expression()
                && let Some(body_src) = self.slice(body_expr.span())
            {
                self.edits.push(SpanEdit {
                    span: call.span,
                    replacement: format!("({body_src})"),
                    kind: MutationOpKind::ToggleHookOrClosure,
                });
            } else if id.name.as_str() == "useCallback"
                && let Some(fn_src) = self.slice(first_arg.span())
            {
                self.edits.push(SpanEdit {
                    span: call.span,
                    replacement: format!("({fn_src})"),
                    kind: MutationOpKind::ToggleHookOrClosure,
                });
            }
        }

        // 3. Expression paren wrapping on call arguments.
        for arg in &call.arguments {
            if let Some(expr) = arg.as_expression() {
                self.push_wrap_expr(expr);
            }
        }

        walk::walk_call_expression(self, call);
    }

    fn visit_if_statement(&mut self, stmt: &IfStatement<'a>) {
        if let (Statement::BlockStatement(cons), Some(Statement::BlockStatement(alt))) =
            (&stmt.consequent, &stmt.alternate)
            && let (Some(test_src), Some(cons_src), Some(alt_src)) =
                (self.slice(stmt.test.span()), self.slice(cons.span), self.slice(alt.span))
        {
            self.edits.push(SpanEdit {
                span: stmt.span,
                replacement: format!("if (!({test_src})) {alt_src} else {cons_src}"),
                kind: MutationOpKind::SwapIfElseBranches,
            });
        }
        walk::walk_if_statement(self, stmt);
    }

    fn visit_conditional_expression(&mut self, expr: &ConditionalExpression<'a>) {
        if let (Some(t), Some(c), Some(a)) = (
            self.slice(expr.test.span()),
            self.slice(expr.consequent.span()),
            self.slice(expr.alternate.span()),
        ) {
            self.edits.push(SpanEdit {
                span: expr.span,
                replacement: format!("(!({t}) ? ({a}) : ({c}))"),
                kind: MutationOpKind::SwapConditionalBranches,
            });
        }
        self.push_wrap_expr(&expr.consequent);
        self.push_wrap_expr(&expr.alternate);
        walk::walk_conditional_expression(self, expr);
    }

    fn visit_variable_declaration(&mut self, decl: &VariableDeclaration<'a>) {
        if !decl.declare
            && let Some(src) = self.slice(decl.span)
        {
            match decl.kind {
                VariableDeclarationKind::Const if src.starts_with("const") => {
                    self.edits.push(SpanEdit {
                        span: Span::new(decl.span.start, decl.span.start + 5),
                        replacement: "let".to_owned(),
                        kind: MutationOpKind::ToggleBindingKind,
                    });
                }
                VariableDeclarationKind::Let
                    if src.starts_with("let")
                        && decl.declarations.iter().all(|d| d.init.is_some()) =>
                {
                    // Skip flipping `let` -> `const` when the declaration looks like a loop counter
                    // or might be reassigned; `const` -> `let` is always syntax-valid, while
                    // `let` -> `var` is also valid in function scopes. Use `let` -> `var` when safe
                    // to keep syntax validity high without introducing `const` reassignment errors.
                    self.edits.push(SpanEdit {
                        span: Span::new(decl.span.start, decl.span.start + 3),
                        replacement: "var".to_owned(),
                        kind: MutationOpKind::ToggleBindingKind,
                    });
                }
                _ => {}
            }
        }
        for declarator in &decl.declarations {
            if let Some(init) = &declarator.init {
                self.push_wrap_expr(init);
            }
        }
        walk::walk_variable_declaration(self, decl);
    }

    fn visit_function_body(&mut self, body: &FunctionBody<'a>) {
        // Insert immediately after opening `{` (and after any existing directives).
        let Some(body_src) = self.slice(body.span) else {
            walk::walk_function_body(self, body);
            return;
        };
        if !body_src.starts_with('{') {
            walk::walk_function_body(self, body);
            return;
        }
        let directive_insert = body.span.start + 1;
        let stmt_insert = body.directives.last().map_or(directive_insert, |d| d.span.end);

        // Directive injection (only if function doesn't already declare a directive).
        if body.directives.is_empty() {
            self.edits.push(SpanEdit {
                span: Span::new(directive_insert, directive_insert),
                replacement: " \"use memo\"; ".to_owned(),
                kind: MutationOpKind::InsertDirective,
            });
            self.edits.push(SpanEdit {
                span: Span::new(directive_insert, directive_insert),
                replacement: " \"use memo if(flag)\"; ".to_owned(),
                kind: MutationOpKind::InsertDirective,
            });
        }

        // EMI dead branch / benign closure toggle inside function body.
        self.edits.push(SpanEdit {
            span: Span::new(stmt_insert, stmt_insert),
            replacement: " if (false) { const __fuzz_dead = 0; void __fuzz_dead; } ".to_owned(),
            kind: MutationOpKind::ToggleHookOrClosure,
        });
        self.edits.push(SpanEdit {
            span: Span::new(stmt_insert, stmt_insert),
            replacement: " const __fuzz_closure = () => 0; void __fuzz_closure; ".to_owned(),
            kind: MutationOpKind::ToggleHookOrClosure,
        });

        walk::walk_function_body(self, body);
    }

    fn visit_return_statement(&mut self, stmt: &oxc_ast::ast::ReturnStatement<'a>) {
        if let Some(arg) = &stmt.argument {
            self.push_wrap_expr(arg);
        }
        walk::walk_return_statement(self, stmt);
    }

    fn visit_assignment_target(&mut self, target: &AssignmentTarget<'a>) {
        let prev = self.in_assignment_target;
        self.in_assignment_target = true;
        walk::walk_assignment_target(self, target);
        self.in_assignment_target = prev;
    }
}

fn member_chain_depth(mut expr: &Expression<'_>) -> usize {
    let mut depth = 0_usize;
    loop {
        match expr.without_parentheses() {
            Expression::StaticMemberExpression(m) => {
                depth += 1;
                expr = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                depth += 1;
                expr = &m.object;
            }
            Expression::ChainExpression(c) => match &c.expression {
                oxc_ast::ast::ChainElement::StaticMemberExpression(m) => {
                    depth += 1;
                    expr = &m.object;
                }
                oxc_ast::ast::ChainElement::ComputedMemberExpression(m) => {
                    depth += 1;
                    expr = &m.object;
                }
                _ => break,
            },
            _ => break,
        }
        if depth > MAX_SAFE_OPTIONAL_CHAIN_DEPTH + 1 {
            break;
        }
    }
    depth
}

/// Splice two fixtures into a single multi-function module by extracting non-import,
/// non-`FIXTURE_ENTRYPOINT` statements from `second` inside an isolated block/namespace
/// helper function so top-level bindings don't collide.
fn splice_modules(first: &str, second: &str) -> Option<String> {
    let alloc = Allocator::default();
    let parsed = Source::from_str(second, SourceType::tsx().with_module(true), &alloc).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }

    let mut body_snippets = Vec::new();
    for stmt in &parsed.program.body {
        match stmt {
            Statement::ImportDeclaration(_)
            | Statement::ExportDefaultDeclaration(_)
            | Statement::ExportAllDeclaration(_)
            | Statement::ExportNamedDeclaration(_) => {}
            Statement::ExportDeclaration(exp) => {
                // Skip `export const FIXTURE_ENTRYPOINT = ...`.
                let decl = &exp.declaration;
                if let Some(text) = second.get(decl.span().start as usize..decl.span().end as usize)
                    && !text.contains("FIXTURE_ENTRYPOINT")
                {
                    body_snippets.push(text);
                }
            }
            _ => {
                if let Some(text) = second.get(stmt.span().start as usize..stmt.span().end as usize)
                    && !text.contains("FIXTURE_ENTRYPOINT")
                {
                    body_snippets.push(text);
                }
            }
        }
    }

    if body_snippets.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(first.len() + second.len() + 64);
    out.push_str(first);
    out.push_str("\n\nfunction __fuzz_spliced_container() {\n");
    for snippet in body_snippets {
        out.push_str(snippet);
        out.push('\n');
    }
    out.push_str("}\n");
    Some(out)
}
