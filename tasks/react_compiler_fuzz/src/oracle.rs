//! Zero-FP compiler oracles for `oxc_react_compiler`.
//!
//! Checks every `(source, profile)` execution against:
//! 1. **Zero panics**: caught via `catch_unwind` with a thread-local panic hook
//!    capturing `file:line:col` + message, bucketed by `(profile, oracle_kind, message)`.
//! 2. **`Codegen(orig_ast)`-baselined re-parse**: only reports a re-parse error on
//!    compiled output when `Codegen(orig_ast)` re-parses cleanly under the same
//!    `SourceType`, eliminating pre-existing `oxc_codegen` printer false positives.
//! 3. **Semantic syntax errors & filtered newly-unresolved references**: runs
//!    `SemanticBuilder::with_check_syntax_error(true)` and computes
//!    `U_compiled \ U_orig`, filtering compiler-synthesized JS globals (`Symbol`,
//!    `undefined`, `Infinity`, `NaN`, `globalThis`), configured `global_gating`,
//!    script-mode `require`, and ambient TS `declare` bindings, while separating
//!    runtime value-position references from TS type-position references.
//! 4. **Optional per-pass IR verifier hook** ([`IrVerifierHook`]): runs
//!    `oxc_react_compiler`'s per-pass HIR, `ReactiveFunction`, and post-codegen
//!    IR verifier when enabled via `--features verify_ir`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Once};

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, BindingPattern, Class, Declaration, Function, Program,
    TSEnumDeclaration, TSInterfaceDeclaration, TSTypeAliasDeclaration, VariableDeclaration,
};
use oxc_ast_visit::{Visit, walk};
use oxc_codegen::Codegen;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, FunctionCompilationOutcome, PluginOptions,
    compile_with_outcomes, lint,
};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::SourceType;
use rustc_hash::FxHashSet;

use crate::ir_hook::IrVerifierHook;
use crate::known_issues::match_known_issue;
use crate::plan::{
    CompilationPlanFingerprint, CompilationPlanMetrics, error_category_bit, extract_plan_metrics,
};
use crate::profiles::FuzzProfile;

/// Compiler-synthesized JS globals that `oxc_react_compiler` may legitimately
/// introduce into compiled output (e.g. `Symbol.for(...)`, `x === undefined`).
const COMPILER_SYNTHESIZED_GLOBALS: [&str; 5] =
    ["Symbol", "undefined", "Infinity", "NaN", "globalThis"];

/// Which oracle detected a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OracleKind {
    Panic,
    ReparseError,
    SemanticError,
    NewlyUnresolvedReference,
    NewlyUnresolvedTypeReference,
    IrVerification,
}

impl OracleKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::ReparseError => "reparse_error",
            Self::SemanticError => "semantic_error",
            Self::NewlyUnresolvedReference => "newly_unresolved_ref",
            Self::NewlyUnresolvedTypeReference => "newly_unresolved_type_ref",
            Self::IrVerification => "ir_verification",
        }
    }
}

impl fmt::Display for OracleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deduplication key bucketing failures by `(profile, oracle_kind, message)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FailureSignature {
    pub profile: FuzzProfile,
    pub oracle_kind: OracleKind,
    pub message: String,
}

impl fmt::Display for FailureSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {}, {})", self.profile, self.oracle_kind, self.message)
    }
}

/// Detailed record of a single oracle failure.
#[derive(Debug, Clone)]
pub struct OracleFailure {
    pub signature: FailureSignature,
    pub label: String,
    pub seed: Option<u64>,
    pub detail: String,
    pub source: String,
    pub compiled: Option<String>,
    pub known_issue: Option<&'static str>,
}

/// Aggregated bucket of failures sharing the same [`FailureSignature`].
#[derive(Debug, Clone)]
pub struct FailureBucket {
    pub signature: FailureSignature,
    pub count: usize,
    pub known_issue: Option<&'static str>,
    pub sample: OracleFailure,
}

/// Deterministic collection of bucketed failures.
#[derive(Debug, Default, Clone)]
pub struct FailureBuckets {
    buckets: BTreeMap<FailureSignature, FailureBucket>,
}

impl FailureBuckets {
    pub fn record(&mut self, failure: OracleFailure) {
        let sig = failure.signature.clone();
        self.buckets
            .entry(sig)
            .and_modify(|bucket| {
                bucket.count = bucket.count.saturating_add(1);
            })
            .or_insert_with(|| FailureBucket {
                signature: failure.signature.clone(),
                count: 1,
                known_issue: failure.known_issue,
                sample: failure,
            });
    }

    pub fn merge(&mut self, other: Self) {
        for (sig, other_bucket) in other.buckets {
            self.buckets
                .entry(sig)
                .and_modify(|bucket| {
                    bucket.count = bucket.count.saturating_add(other_bucket.count);
                })
                .or_insert(other_bucket);
        }
    }

    pub fn total_hits(&self) -> usize {
        self.buckets.values().map(|b| b.count).sum()
    }

    pub fn unexpected_buckets(&self) -> Vec<&FailureBucket> {
        self.buckets.values().filter(|b| b.known_issue.is_none()).collect()
    }

    pub fn known_buckets(&self) -> Vec<&FailureBucket> {
        self.buckets.values().filter(|b| b.known_issue.is_some()).collect()
    }

    pub fn all_buckets(&self) -> impl Iterator<Item = &FailureBucket> {
        self.buckets.values()
    }

    pub fn unexpected_hit_count(&self) -> usize {
        self.buckets.values().filter(|b| b.known_issue.is_none()).map(|b| b.count).sum()
    }

    pub fn known_hit_count(&self) -> usize {
        self.buckets.values().filter(|b| b.known_issue.is_some()).map(|b| b.count).sum()
    }
}

/// Outcome of running all oracles on one `(source, source_type, profile)` tuple.
#[derive(Debug, Clone)]
pub struct OracleRunOutcome {
    pub syntax_valid: bool,
    pub orig_semantic_clean: bool,
    pub rewritten: bool,
    pub baselined_codegen_fps: usize,
    pub plan_metrics: Option<CompilationPlanMetrics>,
    pub plan_fingerprint: Option<CompilationPlanFingerprint>,
    pub failures: Vec<OracleFailure>,
}

/// Configuration for [`OracleRunner`].
#[derive(Clone)]
pub struct OracleConfig {
    pub compilation_mode_override: Option<CompilationMode>,
    pub ir_verifier: Option<Arc<dyn IrVerifierHook>>,
    /// When `false` (default), parse-invalid inputs are counted and skipped.
    /// Set to `true` in corpus mode to also check panic safety on parse-recovered ASTs.
    pub check_parse_invalid_panics: bool,
}

impl Default for OracleConfig {
    fn default() -> Self {
        let ir_verifier = crate::ir_hook::default_ir_verifier().map(Arc::from);
        Self { compilation_mode_override: None, ir_verifier, check_parse_invalid_panics: false }
    }
}

impl OracleConfig {
    #[must_use]
    pub fn with_compilation_mode(mut self, mode: Option<CompilationMode>) -> Self {
        self.compilation_mode_override = mode;
        self
    }

    #[must_use]
    pub fn with_ir_verifier(mut self, verifier: Arc<dyn IrVerifierHook>) -> Self {
        self.ir_verifier = Some(verifier);
        self
    }

    #[must_use]
    pub fn with_check_parse_invalid_panics(mut self, yes: bool) -> Self {
        self.check_parse_invalid_panics = yes;
        self
    }
}

/// Runs `oxc_react_compiler` under a profile and validates all zero-FP oracles.
#[derive(Clone, Default)]
pub struct OracleRunner {
    config: OracleConfig,
}

impl OracleRunner {
    pub fn new(config: OracleConfig) -> Self {
        ensure_panic_hook();
        Self { config }
    }

    /// Execute the compiler (or linter) under `profile` and check all oracles.
    pub fn check(
        &self,
        source: &str,
        source_type: SourceType,
        profile: FuzzProfile,
        label: &str,
        seed: Option<u64>,
    ) -> OracleRunOutcome {
        let options = profile.build_options(self.config.compilation_mode_override);
        self.check_with_options(source, source_type, profile, &options, label, seed)
    }

    /// Execute with explicit [`PluginOptions`] (useful for targeted unit tests).
    pub fn check_with_options(
        &self,
        source: &str,
        source_type: SourceType,
        profile: FuzzProfile,
        options: &PluginOptions,
        label: &str,
        seed: Option<u64>,
    ) -> OracleRunOutcome {
        ensure_panic_hook();

        let allocator = Allocator::default();
        let parsed = Source::from_str(source, source_type, &allocator).parse();
        let syntax_valid = parsed.diagnostics.is_empty();

        if !syntax_valid && !self.config.check_parse_invalid_panics {
            return OracleRunOutcome {
                syntax_valid: false,
                orig_semantic_clean: false,
                rewritten: false,
                baselined_codegen_fps: 0,
                plan_metrics: None,
                plan_fingerprint: None,
                failures: Vec::new(),
            };
        }

        let mut program = parsed.program;
        let orig_sem_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        let orig_semantic_clean = syntax_valid && orig_sem_ret.diagnostics.is_empty();
        let orig_unresolved = collect_unresolved_refs(&orig_sem_ret.semantic);
        let source_ts_ctx = collect_source_ts_context(&program);
        let ambient_declares = &source_ts_ctx.ambient_declares;
        let fn_type_params = &source_ts_ctx.fn_type_params;

        let mut failures = Vec::new();

        // Optional per-pass IR verifier hook.
        if syntax_valid && let Some(verifier) = &self.config.ir_verifier {
            match run_catching_panic(|| {
                verifier.verify_ir(&program, &orig_sem_ret.semantic, &allocator, options)
            }) {
                Ok(Ok(())) => {}
                Ok(Err(ir_failures)) => {
                    for ir_fail in ir_failures {
                        // Bucket by `(pass_name, invariant_id, scope)` rather than raw
                        // block/identifier IDs so identical IR bugs aggregate cleanly.
                        let msg = format!(
                            "{}:{} ({})",
                            ir_fail.pass_name, ir_fail.invariant_id, ir_fail.scope
                        );
                        failures.push(make_failure(
                            profile,
                            OracleKind::IrVerification,
                            msg,
                            format!("{verifier_name}: {ir_fail}", verifier_name = verifier.name()),
                            label,
                            seed,
                            source,
                            None,
                            fn_type_params,
                        ));
                    }
                }
                Err(panic) => {
                    failures.push(make_failure(
                        profile,
                        OracleKind::Panic,
                        format!("{}: {}", panic.location, panic.message),
                        format!("IR verifier `{}` panicked", verifier.name()),
                        label,
                        seed,
                        source,
                        None,
                        fn_type_params,
                    ));
                }
            }
        }

        // Lint profile: run read-only `lint()` both with `lint_skip_reactive_scope_passes = false`
        // and `true` to validate both Oxlint execution paths.
        if profile == FuzzProfile::Lint {
            let mut bailout_mask = 0_u32;
            for skip_scopes in [false, true] {
                let mut lint_opts = options.clone();
                lint_opts.lint_skip_reactive_scope_passes = skip_scopes;
                match run_catching_panic(|| {
                    lint(&program, &orig_sem_ret.semantic, &allocator, lint_opts)
                }) {
                    Ok(res) => {
                        if !skip_scopes {
                            for diag in &res.diagnostics {
                                if let Some(bit) = error_category_bit(diag.category.as_str()) {
                                    bailout_mask |= bit;
                                }
                            }
                        }
                    }
                    Err(panic) => {
                        failures.push(make_failure(
                            profile,
                            OracleKind::Panic,
                            format!("{}: {}", panic.location, panic.message),
                            format!("lint(lint_skip_reactive_scope_passes={skip_scopes}) panicked"),
                            label,
                            seed,
                            source,
                            None,
                            fn_type_params,
                        ));
                    }
                }
            }
            let metrics = CompilationPlanMetrics { bailout_mask, ..Default::default() };
            return OracleRunOutcome {
                syntax_valid,
                orig_semantic_clean,
                rewritten: false,
                baselined_codegen_fps: 0,
                plan_metrics: Some(metrics),
                plan_fingerprint: Some(metrics.fingerprint()),
                failures,
            };
        }

        // Compile profile: execute `compile_with_outcomes` inside `catch_unwind`.
        let mut outcomes: Vec<FunctionCompilationOutcome> = Vec::new();
        let compile_res = run_catching_panic(|| {
            compile_with_outcomes(
                &program,
                &orig_sem_ret.semantic,
                &allocator,
                options.clone(),
                &mut outcomes,
            )
        });
        drop(orig_sem_ret);

        let (output_opt, bailout_mask) = match compile_res {
            Ok(CompileResult::Success { output, diagnostics }) => {
                let mask = diagnostics_to_bailout_mask(diagnostics.as_slice());
                (output, mask)
            }
            Ok(CompileResult::Fatal { diagnostics }) => {
                let mask = diagnostics_to_bailout_mask(diagnostics.as_slice());
                (None, mask)
            }
            Err(panic) => {
                failures.push(make_failure(
                    profile,
                    OracleKind::Panic,
                    format!("{}: {}", panic.location, panic.message),
                    "compile_with_outcomes panicked".to_owned(),
                    label,
                    seed,
                    source,
                    None,
                    fn_type_params,
                ));
                return OracleRunOutcome {
                    syntax_valid,
                    orig_semantic_clean,
                    rewritten: false,
                    baselined_codegen_fps: 0,
                    plan_metrics: None,
                    plan_fingerprint: None,
                    failures,
                };
            }
        };

        let rewritten = output_opt.is_some();
        if let Some(output) = output_opt
            && let Err(panic) = run_catching_panic(|| output.transform(&mut program))
        {
            failures.push(make_failure(
                profile,
                OracleKind::Panic,
                format!("{}: {}", panic.location, panic.message),
                "CompileOutput::transform panicked".to_owned(),
                label,
                seed,
                source,
                None,
                fn_type_params,
            ));
            return OracleRunOutcome {
                syntax_valid,
                orig_semantic_clean,
                rewritten: false,
                baselined_codegen_fps: 0,
                plan_metrics: None,
                plan_fingerprint: None,
                failures,
            };
        }

        let plan_metrics = extract_plan_metrics(&program, rewritten, &outcomes, bailout_mask);
        let plan_fingerprint = plan_metrics.fingerprint();

        #[cfg(feature = "verify_ir")]
        if rewritten && syntax_valid && self.config.ir_verifier.is_some() {
            for violation in oxc_react_compiler::verify_program_ast(&program) {
                let ir_fail = crate::ir_hook::IrVerificationFailure::from(violation);
                let msg =
                    format!("{}:{} ({})", ir_fail.pass_name, ir_fail.invariant_id, ir_fail.scope);
                failures.push(make_failure(
                    profile,
                    OracleKind::IrVerification,
                    msg,
                    format!("oxc_react_compiler::verify_program_ast: {ir_fail}"),
                    label,
                    seed,
                    source,
                    None,
                    fn_type_params,
                ));
            }
        }

        let mut baselined_codegen_fps = 0;

        if rewritten && orig_semantic_clean {
            let compiled_code = Codegen::new().build(&program).code;
            let reparse_alloc = Allocator::default();
            let reparsed = Source::from_str(&compiled_code, source_type, &reparse_alloc).parse();

            if reparsed.diagnostics.is_empty() {
                let compiled_sem = SemanticBuilder::new()
                    .with_check_syntax_error(true)
                    .with_build_nodes(true)
                    .build(&reparsed.program);

                if !compiled_sem.diagnostics.is_empty() {
                    if orig_codegen_semantic_clean(source, source_type) {
                        let first_msg = compiled_sem
                            .diagnostics
                            .first()
                            .map_or_else(|| "semantic error".to_owned(), |d| d.message.to_string());
                        let all_msgs: Vec<String> = compiled_sem
                            .diagnostics
                            .iter()
                            .map(|d| d.message.to_string())
                            .collect();
                        failures.push(make_failure(
                            profile,
                            OracleKind::SemanticError,
                            first_msg,
                            all_msgs.join("; "),
                            label,
                            seed,
                            source,
                            Some(compiled_code.clone()),
                            fn_type_params,
                        ));
                    } else {
                        baselined_codegen_fps += 1;
                    }
                }

                // Filtered newly-unresolved-reference oracle (`U_compiled \ U_orig`).
                let compiled_unresolved = collect_unresolved_refs(&compiled_sem.semantic);
                let global_gating = options
                    .environment
                    .enable_emit_instrument_forget
                    .as_ref()
                    .and_then(|cfg| cfg.global_gating.as_deref());
                let allow_require = !source_type.is_module();

                let new_val_refs = diff_unresolved(
                    &compiled_unresolved.value_refs,
                    &orig_unresolved.value_refs,
                    ambient_declares,
                    global_gating,
                    allow_require,
                );
                if !new_val_refs.is_empty() {
                    let sig_msg = normalize_unresolved_signature(&new_val_refs);
                    failures.push(make_failure(
                        profile,
                        OracleKind::NewlyUnresolvedReference,
                        sig_msg,
                        format!("newly unresolved value refs: {}", new_val_refs.join(", ")),
                        label,
                        seed,
                        source,
                        Some(compiled_code.clone()),
                        fn_type_params,
                    ));
                }

                let new_type_refs = diff_unresolved(
                    &compiled_unresolved.type_refs,
                    &orig_unresolved.type_refs,
                    ambient_declares,
                    global_gating,
                    false,
                );
                if !new_type_refs.is_empty() {
                    let sig_msg = format!("unresolved type ref(s): {}", new_type_refs.join(", "));
                    failures.push(make_failure(
                        profile,
                        OracleKind::NewlyUnresolvedTypeReference,
                        sig_msg,
                        format!("newly unresolved type refs: {}", new_type_refs.join(", ")),
                        label,
                        seed,
                        source,
                        Some(compiled_code),
                        fn_type_params,
                    ));
                }
            } else {
                // Baseline against `Codegen(orig_ast)` so pre-existing `oxc_codegen`
                // printer bugs never produce false positives.
                if orig_codegen_reparses_cleanly(source, source_type) {
                    let first_msg = reparsed
                        .diagnostics
                        .first()
                        .map_or_else(|| "parse error".to_owned(), |d| d.message.to_string());
                    let all_msgs: Vec<String> =
                        reparsed.diagnostics.iter().map(|d| d.message.to_string()).collect();
                    failures.push(make_failure(
                        profile,
                        OracleKind::ReparseError,
                        first_msg,
                        all_msgs.join("; "),
                        label,
                        seed,
                        source,
                        Some(compiled_code),
                        fn_type_params,
                    ));
                } else {
                    baselined_codegen_fps += 1;
                }
            }
        }

        OracleRunOutcome {
            syntax_valid,
            orig_semantic_clean,
            rewritten,
            baselined_codegen_fps,
            plan_metrics: Some(plan_metrics),
            plan_fingerprint: Some(plan_fingerprint),
            failures,
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn make_failure(
    profile: FuzzProfile,
    oracle_kind: OracleKind,
    message: String,
    detail: String,
    label: &str,
    seed: Option<u64>,
    source: &str,
    compiled: Option<String>,
    declared_fn_type_params: &FxHashSet<String>,
) -> OracleFailure {
    let signature = FailureSignature { profile, oracle_kind, message };
    let known_issue = match_known_issue(&signature, declared_fn_type_params);
    OracleFailure {
        signature,
        label: label.to_owned(),
        seed,
        detail,
        source: source.to_owned(),
        compiled,
        known_issue,
    }
}

fn diagnostics_to_bailout_mask(diagnostics: &[oxc_diagnostics::OxcDiagnostic]) -> u32 {
    let mut mask = 0_u32;
    for diag in diagnostics {
        if diag.code.scope.as_deref() == Some("react-compiler")
            && let Some(name) = diag.code.number.as_deref()
            && let Some(bit) = error_category_bit(name)
        {
            mask |= bit;
        }
    }
    mask
}

/// Check whether `Codegen(orig_ast)` re-parses with zero errors.
fn orig_codegen_reparses_cleanly(source: &str, source_type: SourceType) -> bool {
    let alloc1 = Allocator::default();
    let orig = Source::from_str(source, source_type, &alloc1).parse();
    if !orig.diagnostics.is_empty() {
        return false;
    }
    let printed = Codegen::new().build(&orig.program).code;
    let alloc2 = Allocator::default();
    let reparsed = Source::from_str(&printed, source_type, &alloc2).parse();
    reparsed.diagnostics.is_empty()
}

/// Check whether `Codegen(orig_ast)` passes `SemanticBuilder::with_check_syntax_error(true)`.
fn orig_codegen_semantic_clean(source: &str, source_type: SourceType) -> bool {
    let alloc1 = Allocator::default();
    let orig = Source::from_str(source, source_type, &alloc1).parse();
    if !orig.diagnostics.is_empty() {
        return false;
    }
    let printed = Codegen::new().build(&orig.program).code;
    let alloc2 = Allocator::default();
    let reparsed = Source::from_str(&printed, source_type, &alloc2).parse();
    if !reparsed.diagnostics.is_empty() {
        return false;
    }
    let sem = SemanticBuilder::new().with_check_syntax_error(true).build(&reparsed.program);
    sem.diagnostics.is_empty()
}

#[derive(Default)]
struct UnresolvedRefSet {
    value_refs: FxHashSet<String>,
    type_refs: FxHashSet<String>,
}

fn collect_unresolved_refs(semantic: &Semantic<'_>) -> UnresolvedRefSet {
    let mut out = UnresolvedRefSet::default();
    let scoping = semantic.scoping();
    for (name, ref_ids) in scoping.root_unresolved_references() {
        let mut has_value = false;
        let mut has_type = false;
        for &ref_id in ref_ids {
            let flags = scoping.get_reference(ref_id).flags();
            if flags.is_type() || flags.is_value_as_type() {
                has_type = true;
            } else {
                has_value = true;
            }
        }
        if has_value {
            out.value_refs.insert(name.as_str().to_owned());
        }
        if has_type {
            out.type_refs.insert(name.as_str().to_owned());
        }
    }
    out
}

#[derive(Default)]
struct SourceTsContext {
    ambient_declares: FxHashSet<String>,
    fn_type_params: FxHashSet<String>,
}

/// Collect ambient TypeScript `declare` names (so TS ambient erasure never
/// causes false-positive newly-unresolved findings) and generic type parameter
/// names declared on functions/arrows (so known-issue matching for gating Bug 11
/// only matches genuine leaked function type parameters).
fn collect_source_ts_context(program: &Program<'_>) -> SourceTsContext {
    struct SourceTsContextCollector {
        ctx: SourceTsContext,
    }

    impl<'a> Visit<'a> for SourceTsContextCollector {
        fn visit_variable_declaration(&mut self, decl: &VariableDeclaration<'a>) {
            if decl.declare {
                for item in &decl.declarations {
                    collect_binding_names(&item.id, &mut self.ctx.ambient_declares);
                }
            }
            walk::walk_variable_declaration(self, decl);
        }

        fn visit_function(&mut self, func: &Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
            if func.declare
                && let Some(id) = &func.id
            {
                self.ctx.ambient_declares.insert(id.name.as_str().to_owned());
            }
            if let Some(params) = &func.type_parameters {
                for param in &params.params {
                    self.ctx.fn_type_params.insert(param.name.name.as_str().to_owned());
                }
            }
            walk::walk_function(self, func, flags);
        }

        fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
            if let Some(params) = &arrow.type_parameters {
                for param in &params.params {
                    self.ctx.fn_type_params.insert(param.name.name.as_str().to_owned());
                }
            }
            walk::walk_arrow_function_expression(self, arrow);
        }

        fn visit_class(&mut self, class: &Class<'a>) {
            if class.declare
                && let Some(id) = &class.id
            {
                self.ctx.ambient_declares.insert(id.name.as_str().to_owned());
            }
            walk::walk_class(self, class);
        }

        fn visit_ts_type_alias_declaration(&mut self, decl: &TSTypeAliasDeclaration<'a>) {
            if decl.declare {
                self.ctx.ambient_declares.insert(decl.id.name.as_str().to_owned());
            }
            walk::walk_ts_type_alias_declaration(self, decl);
        }

        fn visit_ts_interface_declaration(&mut self, decl: &TSInterfaceDeclaration<'a>) {
            if decl.declare {
                self.ctx.ambient_declares.insert(decl.id.name.as_str().to_owned());
            }
            walk::walk_ts_interface_declaration(self, decl);
        }

        fn visit_ts_enum_declaration(&mut self, decl: &TSEnumDeclaration<'a>) {
            if decl.declare {
                self.ctx.ambient_declares.insert(decl.id.name.as_str().to_owned());
            }
            walk::walk_ts_enum_declaration(self, decl);
        }

        fn visit_declaration(&mut self, decl: &Declaration<'a>) {
            walk::walk_declaration(self, decl);
        }
    }

    let mut collector = SourceTsContextCollector { ctx: SourceTsContext::default() };
    collector.visit_program(program);
    collector.ctx
}

fn collect_binding_names(pattern: &BindingPattern<'_>, out: &mut FxHashSet<String>) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => {
            out.insert(id.name.as_str().to_owned());
        }
        BindingPattern::ObjectPattern(obj) => {
            for prop in &obj.properties {
                collect_binding_names(&prop.value, out);
            }
            if let Some(rest) = &obj.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::ArrayPattern(arr) => {
            for elem in &arr.elements {
                if let Some(binding) = elem.as_binding_pattern() {
                    collect_binding_names(binding, out);
                }
            }
            if let Some(rest) = &arr.rest {
                collect_binding_names(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(assign) => {
            collect_binding_names(&assign.left, out);
        }
    }
}

fn diff_unresolved(
    compiled: &FxHashSet<String>,
    orig: &FxHashSet<String>,
    ambient_declares: &FxHashSet<String>,
    global_gating: Option<&str>,
    allow_require: bool,
) -> Vec<String> {
    let mut newly: Vec<String> = compiled
        .iter()
        .filter(|name| {
            let s = name.as_str();
            !(orig.contains(s)
                || COMPILER_SYNTHESIZED_GLOBALS.contains(&s)
                || ambient_declares.contains(s)
                || global_gating == Some(s)
                || (allow_require && s == "require"))
        })
        .cloned()
        .collect();
    newly.sort();
    newly
}

fn is_compiler_temp_name(name: &str) -> bool {
    name.strip_prefix('t')
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn normalize_unresolved_signature(names: &[String]) -> String {
    if names.iter().all(|n| is_compiler_temp_name(n)) {
        return "undeclared compiler temporary (t<N>)".to_owned();
    }
    let normalized: Vec<String> = names
        .iter()
        .map(|n| if is_compiler_temp_name(n) { "t<N>".to_owned() } else { n.clone() })
        .collect();
    format!("unresolved identifier(s): {}", normalized.join(", "))
}

#[derive(Debug, Clone)]
struct CapturedPanic {
    location: String,
    message: String,
}

thread_local! {
    static CAPTURING_PANIC: Cell<bool> = const { Cell::new(false) };
    static CAPTURED_PANIC: RefCell<Option<CapturedPanic>> = const { RefCell::new(None) };
}

static INSTALL_PANIC_HOOK: Once = Once::new();

fn ensure_panic_hook() {
    INSTALL_PANIC_HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if CAPTURING_PANIC.with(Cell::get) {
                let location = info.location().map_or_else(
                    || "<unknown>".to_owned(),
                    |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
                );
                let message = info.payload().downcast_ref::<&str>().map_or_else(
                    || {
                        info.payload()
                            .downcast_ref::<String>()
                            .cloned()
                            .unwrap_or_else(|| "<non-string panic>".to_owned())
                    },
                    |s| (*s).to_owned(),
                );
                CAPTURED_PANIC.with(|slot| {
                    *slot.borrow_mut() = Some(CapturedPanic { location, message });
                });
            } else {
                prev(info);
            }
        }));
    });
}

struct PanicCaptureGuard;

impl PanicCaptureGuard {
    fn enter() -> Self {
        CAPTURED_PANIC.with(|slot| *slot.borrow_mut() = None);
        CAPTURING_PANIC.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for PanicCaptureGuard {
    fn drop(&mut self) {
        CAPTURING_PANIC.with(|flag| flag.set(false));
    }
}

fn run_catching_panic<T, F: FnOnce() -> T>(f: F) -> Result<T, CapturedPanic> {
    let _guard = PanicCaptureGuard::enter();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(val) => Ok(val),
        Err(payload) => {
            let captured =
                CAPTURED_PANIC.with(|slot| slot.borrow_mut().take()).unwrap_or_else(|| {
                    let message = payload.downcast_ref::<&str>().map_or_else(
                        || {
                            payload
                                .downcast_ref::<String>()
                                .cloned()
                                .unwrap_or_else(|| "<non-string panic>".to_owned())
                        },
                        |s| (*s).to_owned(),
                    );
                    CapturedPanic { location: "<unknown>".to_owned(), message }
                });
            Err(captured)
        }
    }
}
