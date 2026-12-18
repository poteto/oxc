//! Oxc self-differential integration tests across the React Compiler fixture corpus.
//!
//! Instead of relying on an external compiler as a permanent CI oracle, this suite
//! cross-checks `oxc_react_compiler` against itself across orthogonal modes and
//! optimization flags over fixtures in `crates/oxc_react_compiler/fixtures/`:
//!
//! - **Lane A**: `lint_skip_reactive_scope_passes` (`true` vs `false`) — verifies
//!   identical non-`Todo`/non-`Invariant` lint diagnostic categories, counts, and
//!   label spans across both per-fixture pragma options and the full Oxlint
//!   validation profile, and ensures the fast path never invents extra diagnostics.
//! - **Lane B**: Outlining parity (`enable_function_outlining` and
//!   `enable_jsx_outlining` `false` vs `true`) — verifies zero panics, consistent
//!   compile/bailout outcomes, valid emitted AST shape, and clean re-parse +
//!   `SemanticBuilder::with_check_syntax_error(true)` baselined against
//!   `Codegen(orig_ast)`.
//! - **Lane C**: Memoization preservation toggle
//!   (`enable_preserve_existing_memoization_guarantees`, `true` vs `false`) —
//!   verifies zero panics, clean compile/bailout monotonicity and gated-category
//!   relaxation invariants, and valid emitted AST/semantic output.
//! - **Lane D**: Production vs test defaults (`PanicThreshold::None` vs
//!   `PanicThreshold::AllErrors`, and `CompilationMode::Infer` vs
//!   `CompilationMode::All`) — verifies `PanicThreshold::None` never panics or
//!   aborts on non-`Config` errors, matches `AllErrors` byte-for-byte on clean
//!   fixtures, bails out cleanly on error fixtures, and `Infer` vs `All` agree on
//!   shared top-level component/hook and `"use memo"`-annotated functions.
//!
//! Default `cargo test` runs a deterministic stratified fast slice covering all
//! allowlisted/regression fixtures plus representative corpus coverage in ~1-2s.
//! Run the full 2,192-fixture corpus sweep with:
//! `cargo test -p oxc_react_compiler --test self_differential -- --ignored`.
//!
//! Any pre-existing `HEAD` divergence is tracked in a tight, per-lane
//! `(fixture_path, divergence_kind)` allowlist. The test fails both if an unlisted
//! divergence appears and if a listed entry no longer diverges, keeping the list
//! accurate as bugs are fixed.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use cow_utils::CowUtils;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionBody, CallExpression, ChainExpression, ComputedMemberExpression, Declaration,
    ExportDefaultDeclarationKind, Expression, FunctionBody, Program, Statement,
    StaticMemberExpression,
};
use oxc_ast_visit::{Visit, walk};
use oxc_codegen::Codegen;
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, CompilerOutputMode, ErrorCategory, ExhaustiveEffectDepsMode,
    FunctionCompilationOutcome, FunctionCompilationOutcomeKind, LintDiagnostic, LintResult,
    PanicThreshold, PluginOptions, compile_with_outcomes, lint,
};
use oxc_semantic::SemanticBuilder;
use oxc_span::{GetSpan, SourceType, Span};

mod common;

use common::parse_pragma;

const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;
const FIXTURE_EXTENSIONS: &[&str] = &["js", "cjs", "mjs", "ts", "cts", "mts", "jsx", "tsx"];

struct Fixture {
    rel_path: String,
    source: String,
    source_type: SourceType,
    base_options: PluginOptions,
    orig_parse_clean: bool,
    /// Lazily computed `Codegen(orig_ast)` re-parse/semantic baseline, only evaluated
    /// if a compiled output actually produces a re-parse or semantic error.
    baseline: OnceLock<BaselineValidity>,
    /// Pre-computed compilation under `base_options`, shared across lanes whose
    /// tested toggle value already matches the fixture's pragma default.
    base_run: Result<VerifiedCompileRun, String>,
}

#[derive(Clone, Copy)]
struct BaselineValidity {
    reparse_clean: bool,
    semantic_clean: bool,
}

struct KnownDivergence {
    path: &'static str,
    kind: &'static str,
    reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiagSignature {
    category: &'static str,
    labels: Vec<(bool, u32, u32)>,
}

impl DiagSignature {
    fn from_lint(diag: &LintDiagnostic) -> Self {
        let labels = diag
            .diagnostic
            .labels
            .iter()
            .map(|label| (label.primary(), label.span().start, label.span().end))
            .collect();
        Self { category: diag.category.as_str(), labels }
    }
}

struct CompileRun {
    fatal: bool,
    changed: bool,
    emitted_code: Option<String>,
    ast_violations: Vec<String>,
    diagnostics: Vec<OxcDiagnostic>,
    outcomes: Vec<FunctionCompilationOutcome>,
}

struct VerifiedCompileRun {
    run: CompileRun,
    reparse_error: Option<String>,
    semantic_error: Option<String>,
}

impl VerifiedCompileRun {
    fn is_output_clean(&self) -> bool {
        self.reparse_error.is_none() && self.semantic_error.is_none()
    }
}

/// Large stress fixtures reserved for the `#[ignore]` full-corpus sweep so
/// default debug `cargo test` stays under ~2 seconds.
const FAST_SLICE_EXCLUDED_STRESS_FIXTURES: &[&str] = &[
    "cfg-many-sequential-blocks.js",
    "deeply-nested-jsx-recursion-limit.js",
    "error.todo-hir_silent_rust_fail.js",
    "error.todo-member-expression-chain-too-long.js",
    "many-scopes-no-stack-overflow.js",
    "member-expression-chain-at-limit.js",
];

static FAST_CORPUS: OnceLock<Vec<Fixture>> = OnceLock::new();
static FULL_CORPUS: OnceLock<Vec<Fixture>> = OnceLock::new();

fn fast_corpus() -> &'static [Fixture] {
    FAST_CORPUS.get_or_init(|| load_corpus(true))
}

fn full_corpus() -> &'static [Fixture] {
    FULL_CORPUS.get_or_init(|| load_corpus(false))
}

fn all_allowlisted_paths() -> BTreeSet<&'static str> {
    LANE_A_KNOWN_DIVERGENCES
        .iter()
        .chain(LANE_B_KNOWN_DIVERGENCES)
        .chain(LANE_C_KNOWN_DIVERGENCES)
        .chain(LANE_D_KNOWN_DIVERGENCES)
        .map(|entry| entry.path)
        .collect()
}

/// Load either the deterministic stratified fast slice or the full fixture corpus,
/// ordered largest-source-first (LPT scheduling) so heavier fixtures start first on
/// separate worker threads instead of straggling at the tail.
fn load_corpus(fast_slice: bool) -> Vec<Fixture> {
    let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures"));
    let mut raw_entries = Vec::new();
    collect_fixture_paths(&root, &mut raw_entries);

    assert!(
        raw_entries.len() >= 2_000,
        "expected full React Compiler fixture corpus (>= 2000 files), found {}",
        raw_entries.len()
    );

    let mut loaded: Vec<(String, String)> = raw_entries
        .into_iter()
        .map(|path| {
            let rel_path = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .cow_replace('\\', "/")
                .into_owned();
            let raw = fs::read_to_string(&path).unwrap();
            let source = normalize_newlines(&raw);
            (rel_path, source)
        })
        .collect();

    if fast_slice {
        loaded.sort_by(|a, b| a.0.cmp(&b.0));
        let allowlisted = all_allowlisted_paths();
        let mut selected = Vec::with_capacity(260);
        let mut remainder_idx = 0usize;
        let mut annotated_picked = 0usize;
        for (rel_path, source) in loaded {
            if FAST_SLICE_EXCLUDED_STRESS_FIXTURES.contains(&rel_path.as_str()) {
                continue;
            }
            let must_include = allowlisted.contains(rel_path.as_str())
                || rel_path.starts_with("error.bug-")
                || (annotated_picked < 16
                    && (source.contains("\"use memo\"")
                        || source.contains("'use memo'")
                        || source.contains("\"use forget\"")
                        || source.contains("'use forget'")));
            if must_include {
                if source.contains("use memo") || source.contains("use forget") {
                    annotated_picked += 1;
                }
                selected.push((rel_path, source));
            } else {
                // Deterministic 1-in-11 stratified stride across sorted subdirectories.
                if remainder_idx.is_multiple_of(11) {
                    selected.push((rel_path, source));
                }
                remainder_idx += 1;
            }
        }
        loaded = selected;
    }

    // Longest Processing Time (LPT) order, tie-broken by path for determinism.
    loaded.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    run_tasks_parallel(loaded.len(), |idx| {
        let (rel_path, source) = &loaded[idx];
        let (source_type, base_options) = parse_pragma(source);
        let baseline = OnceLock::new();
        let (orig_parse_clean, base_run) = compile_and_verify_with_parse_status(
            source,
            source_type,
            &baseline,
            base_options.clone(),
            None,
        );
        Fixture {
            rel_path: rel_path.clone(),
            source: source.clone(),
            source_type,
            base_options,
            orig_parse_clean,
            baseline,
            base_run,
        }
    })
}

fn collect_fixture_paths(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_fixture_paths(&path, out);
        } else if path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| FIXTURE_EXTENSIONS.contains(&ext))
        {
            out.push(path);
        }
    }
}

fn normalize_newlines(source: &str) -> String {
    source.cow_replace("\r\n", "\n").cow_replace('\r', "\n").into_owned()
}

fn worker_thread_count(task_count: usize) -> usize {
    let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    cpus.min(task_count.max(1))
}

/// Run `task_count` indexed tasks across a scoped pool of 16 MiB-stack worker threads,
/// returning results in index order.
fn run_tasks_parallel<T, F>(task_count: usize, run_task: F) -> Vec<T>
where
    T: Send,
    F: Fn(usize) -> T + Sync,
{
    let cursor = AtomicUsize::new(0);
    let worker_count = worker_thread_count(task_count);

    let chunks: Vec<Vec<(usize, T)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..worker_count)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(WORKER_STACK_SIZE)
                    .spawn_scoped(scope, || {
                        let mut local = Vec::new();
                        loop {
                            let idx = cursor.fetch_add(1, Ordering::Relaxed);
                            if idx >= task_count {
                                break;
                            }
                            local.push((idx, run_task(idx)));
                        }
                        local
                    })
                    .unwrap()
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut out: Vec<Option<T>> = (0..task_count).map(|_| None).collect();
    for chunk in chunks {
        for (idx, value) in chunk {
            out[idx] = Some(value);
        }
    }
    out.into_iter().map(Option::unwrap).collect()
}

fn compute_baseline(source: &str, source_type: SourceType) -> BaselineValidity {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    if !parsed.diagnostics.is_empty() {
        return BaselineValidity { reparse_clean: false, semantic_clean: false };
    }

    let orig_semantic_clean = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&parsed.program)
        .diagnostics
        .is_empty();
    let reprinted = Codegen::new().build(&parsed.program).code;

    let reparse_allocator = Allocator::default();
    let reparsed = Source::from_str(&reprinted, source_type, &reparse_allocator).parse();
    let reparse_clean = reparsed.diagnostics.is_empty();
    let semantic_clean = orig_semantic_clean
        && reparse_clean
        && SemanticBuilder::new()
            .with_check_syntax_error(true)
            .build(&reparsed.program)
            .diagnostics
            .is_empty();

    BaselineValidity { reparse_clean, semantic_clean }
}

fn push_divergence(
    observed: &mut BTreeMap<(String, String), String>,
    rel_path: &str,
    kind: &'static str,
    detail: String,
) {
    observed
        .entry((rel_path.to_string(), kind.to_string()))
        .and_modify(|existing| {
            existing.push_str("\n  | ");
            existing.push_str(&detail);
        })
        .or_insert(detail);
}

fn assert_divergences_match_allowlist(
    lane_name: &str,
    observed: &BTreeMap<(String, String), String>,
    allowlist: &[KnownDivergence],
) {
    let mut allowed_keys = BTreeSet::new();
    for entry in allowlist {
        let key = (entry.path.to_string(), entry.kind.to_string());
        assert!(
            allowed_keys.insert(key),
            "[{lane_name}] duplicate allowlist entry: ({}, {})",
            entry.path,
            entry.kind
        );
    }

    let mut unexpected = Vec::new();
    for (key, detail) in observed {
        if !allowed_keys.contains(key) {
            unexpected.push(format!("  ({}, {}): {}", key.0, key.1, detail));
        }
    }

    let mut stale = Vec::new();
    for entry in allowlist {
        let key = (entry.path.to_string(), entry.kind.to_string());
        if !observed.contains_key(&key) {
            stale.push(format!("  ({}, {}) — {}", entry.path, entry.kind, entry.reason));
        }
    }

    assert!(
        unexpected.is_empty() && stale.is_empty(),
        "[{lane_name}] self-differential mismatch:\n\
         Unexpected divergences ({}):\n{}\n\
         Stale allowlist entries ({}):\n{}",
        unexpected.len(),
        if unexpected.is_empty() { "  (none)".to_string() } else { unexpected.join("\n") },
        stale.len(),
        if stale.is_empty() { "  (none)".to_string() } else { stale.join("\n") },
    );
}

fn format_panic(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn compile_and_verify_with_parse_status(
    source: &str,
    source_type: SourceType,
    baseline_cell: &OnceLock<BaselineValidity>,
    options: PluginOptions,
    already_verified_clean_code: Option<&str>,
) -> (bool, Result<VerifiedCompileRun, String>) {
    let mut orig_parse_clean = false;
    let run = catch_unwind(AssertUnwindSafe(|| {
        let allocator = Allocator::default();
        let parsed = Source::from_str(source, source_type, &allocator).parse();
        let parse_clean = parsed.diagnostics.is_empty();
        let mut program = parsed.program;
        let mut outcomes = Vec::new();

        let (output, diagnostics, fatal) = {
            let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
            match compile_with_outcomes(&program, &semantic, &allocator, options, &mut outcomes) {
                CompileResult::Success { output, diagnostics } => (output, diagnostics, false),
                CompileResult::Fatal { diagnostics } => (None, diagnostics, true),
            }
        };

        let changed = output.is_some();
        let mut ast_violations = Vec::new();
        let emitted_code = if let Some(output) = output {
            output.transform(&mut program);
            ast_violations = check_ast_invariants(&program);
            Some(Codegen::new().build(&program).code)
        } else {
            None
        };

        (
            parse_clean,
            CompileRun {
                fatal,
                changed,
                emitted_code,
                ast_violations,
                diagnostics: diagnostics.into_vec(),
                outcomes,
            },
        )
    }))
    .map_err(format_panic);

    let run = match run {
        Ok((parse_clean, run)) => {
            orig_parse_clean = parse_clean;
            run
        }
        Err(msg) => return (orig_parse_clean, Err(msg)),
    };

    let (reparse_error, semantic_error) = verify_emitted_js(
        source,
        run.emitted_code.as_deref(),
        source_type,
        orig_parse_clean,
        baseline_cell,
        already_verified_clean_code,
    );

    (orig_parse_clean, Ok(VerifiedCompileRun { run, reparse_error, semantic_error }))
}

fn compile_and_verify(
    fixture: &Fixture,
    options: PluginOptions,
) -> Result<VerifiedCompileRun, String> {
    compile_and_verify_with_parse_status(
        &fixture.source,
        fixture.source_type,
        &fixture.baseline,
        options,
        clean_base_code(fixture),
    )
    .1
}

fn verify_emitted_js(
    orig_source: &str,
    code: Option<&str>,
    source_type: SourceType,
    orig_parse_clean: bool,
    baseline_cell: &OnceLock<BaselineValidity>,
    already_verified_clean_code: Option<&str>,
) -> (Option<String>, Option<String>) {
    let Some(code) = code else {
        return (None, None);
    };
    if !orig_parse_clean {
        return (None, None);
    }
    if already_verified_clean_code.is_some_and(|prev| prev == code) {
        return (None, None);
    }

    let allocator = Allocator::default();
    let reparsed = Source::from_str(code, source_type, &allocator).parse();
    if !reparsed.diagnostics.is_empty() {
        let baseline = *baseline_cell.get_or_init(|| compute_baseline(orig_source, source_type));
        if !baseline.reparse_clean {
            return (None, None);
        }
        let msgs: Vec<_> =
            reparsed.diagnostics.iter().take(3).map(|d| d.message.as_ref()).collect();
        return (
            Some(format!("{} parse error(s): {}", reparsed.diagnostics.len(), msgs.join("; "))),
            None,
        );
    }

    let semantic = SemanticBuilder::new().with_check_syntax_error(true).build(&reparsed.program);
    if !semantic.diagnostics.is_empty() {
        let baseline = *baseline_cell.get_or_init(|| compute_baseline(orig_source, source_type));
        if !baseline.semantic_clean {
            return (None, None);
        }
        let msgs: Vec<_> =
            semantic.diagnostics.iter().take(3).map(|d| d.message.as_ref()).collect();
        return (
            None,
            Some(format!("{} semantic error(s): {}", semantic.diagnostics.len(), msgs.join("; "))),
        );
    }

    (None, None)
}

fn clean_base_code(fixture: &Fixture) -> Option<&str> {
    fixture.base_run.as_ref().ok().filter(|v| v.is_output_clean())?.run.emitted_code.as_deref()
}

/// Lightweight structural check on the rewritten in-memory AST.
///
/// `oxc_codegen` prints optional `MemberExpression`/`CallExpression` with `?.` even if
/// the compiler forgot to wrap them in an enclosing `ChainExpression`, so checking the
/// AST directly catches missing `ChainExpression` wrappers that re-parsing alone hides.
fn check_ast_invariants(program: &Program<'_>) -> Vec<String> {
    struct OptionalChainChecker {
        chain_depth: usize,
        violations: Vec<String>,
    }

    impl<'a> Visit<'a> for OptionalChainChecker {
        fn visit_chain_expression(&mut self, it: &ChainExpression<'a>) {
            self.chain_depth += 1;
            walk::walk_chain_expression(self, it);
            self.chain_depth -= 1;
        }

        fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
            if it.optional && self.chain_depth == 0 {
                self.violations
                    .push("optional StaticMemberExpression outside ChainExpression".into());
            }
            walk::walk_static_member_expression(self, it);
        }

        fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
            if it.optional && self.chain_depth == 0 {
                self.violations
                    .push("optional ComputedMemberExpression outside ChainExpression".into());
            }
            walk::walk_computed_member_expression(self, it);
        }

        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if it.optional && self.chain_depth == 0 {
                self.violations.push("optional CallExpression outside ChainExpression".into());
            }
            walk::walk_call_expression(self, it);
        }
    }

    let mut checker = OptionalChainChecker { chain_depth: 0, violations: Vec::new() };
    checker.visit_program(program);
    checker.violations
}

fn record_output_issues(
    fixture: &Fixture,
    verified: &VerifiedCompileRun,
    variant: &str,
    observed: &mut BTreeMap<(String, String), String>,
    reparse_kind: &'static str,
    semantic_kind: &'static str,
    ast_kind: &'static str,
) {
    if !verified.run.ast_violations.is_empty() && fixture.orig_parse_clean {
        push_divergence(
            observed,
            &fixture.rel_path,
            ast_kind,
            format!("[{variant}] {}", verified.run.ast_violations.join("; ")),
        );
    }
    if let Some(err) = &verified.reparse_error {
        push_divergence(observed, &fixture.rel_path, reparse_kind, format!("[{variant}] {err}"));
    }
    if let Some(err) = &verified.semantic_error {
        push_divergence(observed, &fixture.rel_path, semantic_kind, format!("[{variant}] {err}"));
    }
}

fn outcome_summary(
    outcomes: &[FunctionCompilationOutcome],
) -> Vec<(Span, FunctionCompilationOutcomeKind)> {
    outcomes.iter().map(|o| (o.span, o.kind)).collect()
}

fn diagnostic_categories(diags: &[OxcDiagnostic]) -> Vec<&str> {
    diags.iter().filter_map(|d| d.code.number.as_deref()).collect()
}

// ============================================================================
// Lane A: lint_skip_reactive_scope_passes (true vs false)
// ============================================================================

const LANE_A_KNOWN_DIVERGENCES: &[KnownDivergence] = &[
    // `validate_hooks_usage` accumulates two `Hooks` diagnostics in `env.errors`,
    // then full lint continues into `build_reactive_function` and returns early on
    // `Err(Invariant: Unexpected empty block with goto terminal)`, discarding the
    // earlier `Hooks` diagnostics; the fast path returns before that pass and surfaces them.
    KnownDivergence {
        path: "rules-of-hooks/error.invalid-hook-for.js",
        kind: "pragma_lint_diag_diff",
        reason: "full lint aborts with Invariant in build_reactive_function and drops 2 Hooks errors",
    },
    KnownDivergence {
        path: "rules-of-hooks/error.invalid-hook-for.js",
        kind: "oxlint_lint_diag_diff",
        reason: "full lint aborts with Invariant in build_reactive_function and drops 2 Hooks errors",
    },
    // An earlier pass records a `Todo` diagnostic in `env.errors`, then full lint hits
    // `Err(Invariant: Expected a node for all identifiers)` in a reactive-scope pass and
    // discards the `Todo`, whereas the fast path returns early and reports it.
    KnownDivergence {
        path: "default-parameter-captures-non-plain-ref-param.js",
        kind: "pragma_lint_extra_todo",
        reason: "full lint aborts with Invariant in reactive-scope pass and drops earlier Todo",
    },
    KnownDivergence {
        path: "default-parameter-captures-non-plain-ref-param.js",
        kind: "oxlint_lint_extra_todo",
        reason: "full lint aborts with Invariant in reactive-scope pass and drops earlier Todo",
    },
];

fn oxlint_profile_options(base: &PluginOptions) -> PluginOptions {
    let mut opts = base.clone();
    opts.output_mode = Some(CompilerOutputMode::Lint);
    opts.panic_threshold = PanicThreshold::None;
    opts.environment.validate_ref_access_during_render = true;
    opts.environment.validate_no_set_state_in_render = true;
    opts.environment.validate_no_set_state_in_effects = true;
    opts.environment.validate_no_jsx_in_try_statements = true;
    opts.environment.validate_no_impure_functions_in_render = true;
    opts.environment.validate_static_components = true;
    opts.environment.validate_no_freezing_known_mutable_functions = true;
    opts.environment.validate_no_void_use_memo = true;
    opts.environment.validate_hooks_usage = true;
    opts.environment.validate_no_derived_computations_in_effects = true;
    opts.environment.validate_exhaustive_memoization_dependencies = true;
    opts.environment.validate_exhaustive_effect_dependencies = ExhaustiveEffectDepsMode::All;
    opts
}

fn run_lint_checked(fixture: &Fixture, options: PluginOptions) -> Result<LintResult, String> {
    catch_unwind(AssertUnwindSafe(|| {
        let allocator = Allocator::default();
        let parsed = Source::from_str(&fixture.source, fixture.source_type, &allocator).parse();
        let semantic =
            SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
        lint(&parsed.program, &semantic, &allocator, options)
    }))
    .map_err(format_panic)
}

fn compare_lint_pair(
    rel_path: &str,
    full: &LintResult,
    fast: &LintResult,
    profile: &str,
    diff_kind: &'static str,
    extra_todo_kind: &'static str,
    observed: &mut BTreeMap<(String, String), String>,
) {
    let is_skipped_only_category =
        |cat: ErrorCategory| matches!(cat, ErrorCategory::Todo | ErrorCategory::Invariant);

    let full_core: Vec<DiagSignature> = full
        .diagnostics
        .iter()
        .filter(|d| !is_skipped_only_category(d.category))
        .map(DiagSignature::from_lint)
        .collect();
    let fast_core: Vec<DiagSignature> = fast
        .diagnostics
        .iter()
        .filter(|d| !is_skipped_only_category(d.category))
        .map(DiagSignature::from_lint)
        .collect();

    if full_core != fast_core {
        push_divergence(
            observed,
            rel_path,
            diff_kind,
            format!(
                "[{profile}] non-Todo/Invariant lint diagnostics differ:\n    full({}): {full_core:?}\n    fast({}): {fast_core:?}",
                full_core.len(),
                fast_core.len()
            ),
        );
    }

    // Fast path may omit Todo/Invariant diagnostics from skipped reactive-scope passes,
    // but must never emit a Todo/Invariant diagnostic absent from full mode.
    let mut full_todo_counts: BTreeMap<DiagSignature, usize> = BTreeMap::new();
    for d in full.diagnostics.iter().filter(|d| is_skipped_only_category(d.category)) {
        *full_todo_counts.entry(DiagSignature::from_lint(d)).or_default() += 1;
    }
    let mut fast_todo_counts: BTreeMap<DiagSignature, usize> = BTreeMap::new();
    for d in fast.diagnostics.iter().filter(|d| is_skipped_only_category(d.category)) {
        *fast_todo_counts.entry(DiagSignature::from_lint(d)).or_default() += 1;
    }
    for (sig, fast_count) in fast_todo_counts {
        let full_count = full_todo_counts.get(&sig).copied().unwrap_or(0);
        if fast_count > full_count {
            push_divergence(
                observed,
                rel_path,
                extra_todo_kind,
                format!(
                    "[{profile}] fast path emitted extra Todo/Invariant {sig:?} (fast={fast_count}, full={full_count})"
                ),
            );
        }
    }
}

#[test]
fn lane_a_lint_skip_reactive_scope_passes() {
    run_lane_a_lint_skip_reactive_scope_passes(fast_corpus(), 80);
}

#[test]
#[ignore = "full 2,192-fixture corpus sweep; run with `-- --ignored`"]
fn lane_a_lint_skip_reactive_scope_passes_full_corpus() {
    run_lane_a_lint_skip_reactive_scope_passes(full_corpus(), 500);
}

fn run_lane_a_lint_skip_reactive_scope_passes(fixtures: &[Fixture], min_diagnostics: usize) {
    const LARGE_FIXTURE_BYTES: usize = 4_096;

    enum LintTask {
        /// Large fixtures split all 4 lint variants across separate worker threads
        /// so `cfg-many-sequential-blocks.js` never straggles on one core.
        Single { fixture_idx: usize, variant: usize },
        /// Small fixtures share one parse + SemanticBuilder across all 4 read-only lint calls.
        Quad { fixture_idx: usize },
    }

    enum LintTaskResult {
        Single { fixture_idx: usize, variant: usize, result: Result<LintResult, String> },
        Quad { fixture_idx: usize, results: [Result<LintResult, String>; 4] },
    }

    let mut tasks = Vec::with_capacity(fixtures.len() + 32);
    for (i, fixture) in fixtures.iter().enumerate() {
        if fixture.source.len() >= LARGE_FIXTURE_BYTES {
            for variant in 0..4 {
                tasks.push(LintTask::Single { fixture_idx: i, variant });
            }
        } else {
            tasks.push(LintTask::Quad { fixture_idx: i });
        }
    }

    let make_lint_opts = |fixture: &Fixture, variant: usize| {
        let mut opts = match variant {
            0 | 1 => {
                let mut o = fixture.base_options.clone();
                o.output_mode = Some(CompilerOutputMode::Lint);
                o.panic_threshold = PanicThreshold::None;
                o
            }
            _ => oxlint_profile_options(&fixture.base_options),
        };
        opts.lint_skip_reactive_scope_passes = variant % 2 == 1;
        opts
    };

    let task_results = run_tasks_parallel(tasks.len(), |task_idx| match tasks[task_idx] {
        LintTask::Single { fixture_idx, variant } => {
            let fixture = &fixtures[fixture_idx];
            let result = run_lint_checked(fixture, make_lint_opts(fixture, variant));
            LintTaskResult::Single { fixture_idx, variant, result }
        }
        LintTask::Quad { fixture_idx } => {
            let fixture = &fixtures[fixture_idx];
            let results = catch_unwind(AssertUnwindSafe(|| {
                let allocator = Allocator::default();
                let parsed =
                    Source::from_str(&fixture.source, fixture.source_type, &allocator).parse();
                let semantic =
                    SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
                [
                    Ok(lint(&parsed.program, &semantic, &allocator, make_lint_opts(fixture, 0))),
                    Ok(lint(&parsed.program, &semantic, &allocator, make_lint_opts(fixture, 1))),
                    Ok(lint(&parsed.program, &semantic, &allocator, make_lint_opts(fixture, 2))),
                    Ok(lint(&parsed.program, &semantic, &allocator, make_lint_opts(fixture, 3))),
                ]
            }))
            .unwrap_or_else(|payload| {
                let msg = format_panic(payload);
                [Err(msg.clone()), Err(msg.clone()), Err(msg.clone()), Err(msg)]
            });
            LintTaskResult::Quad { fixture_idx, results }
        }
    });

    let mut per_fixture: Vec<[Option<Result<LintResult, String>>; 4]> =
        (0..fixtures.len()).map(|_| [None, None, None, None]).collect();
    for res in task_results {
        match res {
            LintTaskResult::Single { fixture_idx, variant, result } => {
                per_fixture[fixture_idx][variant] = Some(result);
            }
            LintTaskResult::Quad { fixture_idx, results } => {
                let [r0, r1, r2, r3] = results;
                per_fixture[fixture_idx] = [Some(r0), Some(r1), Some(r2), Some(r3)];
            }
        }
    }

    let mut diagnostics_verified = 0usize;
    let mut observed = BTreeMap::new();
    for (i, fixture) in fixtures.iter().enumerate() {
        let [Some(r0), Some(r1), Some(r2), Some(r3)] = &per_fixture[i] else {
            unreachable!("every fixture has all 4 lint results");
        };
        match (r0, r1) {
            (Ok(full), Ok(fast)) => {
                diagnostics_verified += full.diagnostics.len();
                compare_lint_pair(
                    &fixture.rel_path,
                    full,
                    fast,
                    "pragma_lint",
                    "pragma_lint_diag_diff",
                    "pragma_lint_extra_todo",
                    &mut observed,
                );
            }
            (Err(msg), _) => {
                push_divergence(&mut observed, &fixture.rel_path, "pragma_full_panic", msg.clone());
            }
            (_, Err(msg)) => {
                push_divergence(&mut observed, &fixture.rel_path, "pragma_fast_panic", msg.clone());
            }
        }

        match (r2, r3) {
            (Ok(full), Ok(fast)) => {
                diagnostics_verified += full.diagnostics.len();
                compare_lint_pair(
                    &fixture.rel_path,
                    full,
                    fast,
                    "oxlint_profile",
                    "oxlint_lint_diag_diff",
                    "oxlint_lint_extra_todo",
                    &mut observed,
                );
            }
            (Err(msg), _) => {
                push_divergence(&mut observed, &fixture.rel_path, "oxlint_full_panic", msg.clone());
            }
            (_, Err(msg)) => {
                push_divergence(&mut observed, &fixture.rel_path, "oxlint_fast_panic", msg.clone());
            }
        }
    }

    assert!(
        diagnostics_verified >= min_diagnostics,
        "Lane A verified unexpectedly few diagnostics ({diagnostics_verified} < {min_diagnostics})"
    );
    assert_divergences_match_allowlist("Lane A", &observed, LANE_A_KNOWN_DIVERGENCES);
}

// ============================================================================
// Lane B: Outlining parity (enable_function_outlining & enable_jsx_outlining)
// ============================================================================

const LANE_B_KNOWN_DIVERGENCES: &[KnownDivergence] = &[
    // Upstream bug fixture: compiles when function outlining is disabled, but hits
    // `Invariant: Expected temporaries to be promoted to named identifiers in an earlier pass`
    // when outlining the rest-param JSX renderer callback.
    KnownDivergence {
        path: "error.bug-invariant-unnamed-temporary.js",
        kind: "fn_outcome_diff",
        reason: "known upstream outlining Invariant on rest-param callback",
    },
    KnownDivergence {
        path: "error.bug-invariant-unnamed-temporary.js",
        kind: "both_outcome_diff",
        reason: "known upstream outlining Invariant on rest-param callback",
    },
];

#[test]
fn lane_b_outlining_parity() {
    run_lane_b_outlining_parity(fast_corpus());
}

#[test]
#[ignore = "full 2,192-fixture corpus sweep; run with `-- --ignored`"]
fn lane_b_outlining_parity_full_corpus() {
    run_lane_b_outlining_parity(full_corpus());
}

fn run_lane_b_outlining_parity(fixtures: &[Fixture]) {
    // 4 outlining combinations: (fn, jsx) in [(false, false), (true, false), (false, true), (true, true)].
    // Reuse `fixture.base_run` for whichever combination already matches the fixture's pragma.
    let mut jobs: Vec<(usize, usize)> = Vec::with_capacity(fixtures.len() * 3);
    for (i, fixture) in fixtures.iter().enumerate() {
        let base_fn = fixture.base_options.environment.enable_function_outlining;
        let base_jsx = fixture.base_options.environment.enable_jsx_outlining;
        for (v, &(fn_on, jsx_on)) in
            [(false, false), (true, false), (false, true), (true, true)].iter().enumerate()
        {
            if (fn_on, jsx_on) != (base_fn, base_jsx) {
                jobs.push((i, v));
            }
        }
    }

    let job_results = run_tasks_parallel(jobs.len(), |job_idx| {
        let (fixture_idx, variant) = jobs[job_idx];
        let fixture = &fixtures[fixture_idx];
        let (fn_on, jsx_on) = [(false, false), (true, false), (false, true), (true, true)][variant];
        let mut opts = fixture.base_options.clone();
        opts.environment.enable_function_outlining = fn_on;
        opts.environment.enable_jsx_outlining = jsx_on;
        compile_and_verify(fixture, opts)
    });

    let mut per_fixture: Vec<[Option<usize>; 4]> = vec![[None, None, None, None]; fixtures.len()];
    for (job_idx, &(fixture_idx, variant)) in jobs.iter().enumerate() {
        per_fixture[fixture_idx][variant] = Some(job_idx);
    }

    let mut observed = BTreeMap::new();
    for (i, fixture) in fixtures.iter().enumerate() {
        let get = |v: usize| -> &Result<VerifiedCompileRun, String> {
            per_fixture[i][v].map_or(&fixture.base_run, |job_idx| &job_results[job_idx])
        };

        let off_res = get(0);
        let fn_res = get(1);
        let jsx_res = get(2);
        let both_res = get(3);

        for &(label, res, panic_k, reparse_k, semantic_k, ast_k) in &[
            ("outlining_off", off_res, "off_panic", "off_reparse", "off_semantic", "off_ast"),
            ("fn_outlining", fn_res, "fn_panic", "fn_reparse", "fn_semantic", "fn_ast"),
            ("jsx_outlining", jsx_res, "jsx_panic", "jsx_reparse", "jsx_semantic", "jsx_ast"),
            ("both_outlining", both_res, "both_panic", "both_reparse", "both_semantic", "both_ast"),
        ] {
            match res {
                Ok(verified) => {
                    record_output_issues(
                        fixture,
                        verified,
                        label,
                        &mut observed,
                        reparse_k,
                        semantic_k,
                        ast_k,
                    );
                }
                Err(msg) => {
                    push_divergence(
                        &mut observed,
                        &fixture.rel_path,
                        panic_k,
                        format!("[{label}] panic: {msg}"),
                    );
                }
            }
        }

        let Ok(base) = off_res else {
            continue;
        };
        let base_outcomes = outcome_summary(&base.run.outcomes);
        for &(label, res, diff_kind) in &[
            ("fn_outlining", fn_res, "fn_outcome_diff"),
            ("jsx_outlining", jsx_res, "jsx_outcome_diff"),
            ("both_outlining", both_res, "both_outcome_diff"),
        ] {
            let Ok(other) = res else {
                continue;
            };
            let other_outcomes = outcome_summary(&other.run.outcomes);
            if base.run.fatal != other.run.fatal || base_outcomes != other_outcomes {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    diff_kind,
                    format!(
                        "[{label}] outcome differs from outlining_off: off=(fatal={}, outcomes={base_outcomes:?}) vs {label}=(fatal={}, outcomes={other_outcomes:?})",
                        base.run.fatal, other.run.fatal
                    ),
                );
            }
        }
    }

    assert_divergences_match_allowlist("Lane B", &observed, LANE_B_KNOWN_DIVERGENCES);
}

// ============================================================================
// Lane C: Memoization preservation toggle
// ============================================================================

const LANE_C_KNOWN_DIVERGENCES: &[KnownDivergence] = &[];

#[test]
fn lane_c_preserve_memoization_toggle() {
    run_lane_c_preserve_memoization_toggle(fast_corpus());
}

#[test]
#[ignore = "full 2,192-fixture corpus sweep; run with `-- --ignored`"]
fn lane_c_preserve_memoization_toggle_full_corpus() {
    run_lane_c_preserve_memoization_toggle(full_corpus());
}

fn run_lane_c_preserve_memoization_toggle(fixtures: &[Fixture]) {
    // Variants:
    //   0 = preserve_on  (enable_preserve_existing_memoization_guarantees = true)
    //   1 = preserve_off (enable_preserve_existing_memoization_guarantees = false,
    //                     validate_preserve_existing_memoization_guarantees = false)
    let mut jobs: Vec<(usize, usize)> = Vec::with_capacity(fixtures.len());
    for (i, fixture) in fixtures.iter().enumerate() {
        let env = &fixture.base_options.environment;
        if !env.enable_preserve_existing_memoization_guarantees {
            jobs.push((i, 0));
        }
        if env.enable_preserve_existing_memoization_guarantees
            || env.validate_preserve_existing_memoization_guarantees
        {
            jobs.push((i, 1));
        }
    }

    let job_results = run_tasks_parallel(jobs.len(), |job_idx| {
        let (fixture_idx, variant) = jobs[job_idx];
        let fixture = &fixtures[fixture_idx];
        let mut opts = fixture.base_options.clone();
        match variant {
            0 => opts.environment.enable_preserve_existing_memoization_guarantees = true,
            1 => {
                // Also clear `validate_preserve_existing_memoization_guarantees` (matching
                // `tests/common/mod.rs`) so fixtures opting into validation don't fail on
                // a contradictory "don't preserve, yet error if not preserved" config.
                opts.environment.enable_preserve_existing_memoization_guarantees = false;
                opts.environment.validate_preserve_existing_memoization_guarantees = false;
            }
            _ => unreachable!(),
        }
        compile_and_verify(fixture, opts)
    });

    let mut per_fixture: Vec<[Option<usize>; 2]> = vec![[None, None]; fixtures.len()];
    for (job_idx, &(fixture_idx, variant)) in jobs.iter().enumerate() {
        per_fixture[fixture_idx][variant] = Some(job_idx);
    }

    let mut observed = BTreeMap::new();
    for (i, fixture) in fixtures.iter().enumerate() {
        let get = |v: usize| -> &Result<VerifiedCompileRun, String> {
            per_fixture[i][v].map_or(&fixture.base_run, |job_idx| &job_results[job_idx])
        };

        // enable_preserve_existing_memoization_guarantees (true vs false)
        match (get(0), get(1)) {
            (Ok(on), Ok(off)) => {
                record_output_issues(
                    fixture,
                    on,
                    "preserve_memo_on",
                    &mut observed,
                    "preserve_on_reparse",
                    "preserve_on_semantic",
                    "preserve_on_ast",
                );
                record_output_issues(
                    fixture,
                    off,
                    "preserve_memo_off",
                    &mut observed,
                    "preserve_off_reparse",
                    "preserve_off_semantic",
                    "preserve_off_ast",
                );

                let on_outcomes = outcome_summary(&on.run.outcomes);
                let off_outcomes = outcome_summary(&off.run.outcomes);
                if on.run.fatal != off.run.fatal || on_outcomes != off_outcomes {
                    // Turning preservation OFF is monotonic: it must never turn a compiling
                    // function/fixture into a bailout, and any relaxed bailout under `on` must
                    // come solely from the three passes gated on `enable_preserve_existing_memoization_guarantees`:
                    //   - `PreserveManualMemo` (`validate_preserved_manual_memoization`)
                    //   - `Immutability` (freezing `StartMemoize`/`FinishMemoize` operands)
                    //   - `UseMemo` (`drop_manual_memoization` inline-callback check)
                    let on_only_preserve_gated_diags = !on.run.diagnostics.is_empty()
                        && on.run.diagnostics.iter().all(|d| {
                            ErrorCategory::PreserveManualMemo.matches(d)
                                || ErrorCategory::Immutability.matches(d)
                                || ErrorCategory::UseMemo.matches(d)
                        });
                    let off_map: BTreeMap<Span, FunctionCompilationOutcomeKind> =
                        off.run.outcomes.iter().map(|o| (o.span, o.kind)).collect();
                    let no_compiled_regression = on.run.outcomes.iter().all(|o| {
                        o.kind != FunctionCompilationOutcomeKind::Compiled
                            || off_map.get(&o.span)
                                == Some(&FunctionCompilationOutcomeKind::Compiled)
                    });
                    let expected_relaxation =
                        on_only_preserve_gated_diags && !off.run.fatal && no_compiled_regression;
                    if !expected_relaxation {
                        let on_cats = diagnostic_categories(&on.run.diagnostics);
                        let off_cats = diagnostic_categories(&off.run.diagnostics);
                        push_divergence(
                            &mut observed,
                            &fixture.rel_path,
                            "preserve_memo_outcome_diff",
                            format!(
                                "preserve_on=(fatal={}, diags={on_cats:?}, outcomes={on_outcomes:?}) vs preserve_off=(fatal={}, diags={off_cats:?}, outcomes={off_outcomes:?})",
                                on.run.fatal, off.run.fatal
                            ),
                        );
                    }
                }
            }
            (Err(msg), _) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "preserve_on_panic",
                    format!("panic: {msg}"),
                );
            }
            (_, Err(msg)) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "preserve_off_panic",
                    format!("panic: {msg}"),
                );
            }
        }
    }

    assert_divergences_match_allowlist("Lane C", &observed, LANE_C_KNOWN_DIVERGENCES);
}

// ============================================================================
// Lane D: Production vs test defaults (PanicThreshold & CompilationMode)
// ============================================================================

const LANE_D_KNOWN_DIVERGENCES: &[KnownDivergence] = &[];

fn body_has_opt_in_directive(body: &FunctionBody<'_>) -> bool {
    body.directives.iter().any(|d| {
        d.expression.value.as_str().is_some_and(|v| {
            v == "use memo"
                || v == "use forget"
                || (v.starts_with("use memo if(") && v.ends_with(')'))
        })
    })
}

fn arrow_has_opt_in_directive(body: &ArrowFunctionBody<'_>) -> bool {
    matches!(body, ArrowFunctionBody::FunctionBody(fb) if body_has_opt_in_directive(fb))
}

fn collect_decl_opt_in_spans(decl: &Declaration<'_>, spans: &mut Vec<Span>) {
    match decl {
        Declaration::FunctionDeclaration(f) => {
            if f.body.as_deref().is_some_and(body_has_opt_in_directive) {
                spans.push(f.span());
            }
        }
        Declaration::VariableDeclaration(var_decl) => {
            for declarator in &var_decl.declarations {
                let Some(init) = &declarator.init else { continue };
                match init.without_parentheses() {
                    Expression::ArrowFunctionExpression(arrow)
                        if arrow_has_opt_in_directive(&arrow.body) =>
                    {
                        spans.push(arrow.span());
                    }
                    Expression::FunctionExpression(f)
                        if f.body.as_deref().is_some_and(body_has_opt_in_directive) =>
                    {
                        spans.push(f.span());
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Collect spans of top-level functions carrying an explicit `"use memo"`,
/// `"use forget"`, or `"use memo if(...)"` opt-in directive.
fn find_top_level_opt_in_function_spans(source: &str, source_type: SourceType) -> Vec<Span> {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    if !parsed.diagnostics.is_empty() {
        return Vec::new();
    }

    let mut spans = Vec::new();
    for stmt in &parsed.program.body {
        match stmt {
            Statement::FunctionDeclaration(f) => {
                if f.body.as_deref().is_some_and(body_has_opt_in_directive) {
                    spans.push(f.span());
                }
            }
            Statement::VariableDeclaration(var_decl) => {
                for declarator in &var_decl.declarations {
                    let Some(init) = &declarator.init else { continue };
                    match init.without_parentheses() {
                        Expression::ArrowFunctionExpression(arrow)
                            if arrow_has_opt_in_directive(&arrow.body) =>
                        {
                            spans.push(arrow.span());
                        }
                        Expression::FunctionExpression(f)
                            if f.body.as_deref().is_some_and(body_has_opt_in_directive) =>
                        {
                            spans.push(f.span());
                        }
                        _ => {}
                    }
                }
            }
            Statement::ExportDeclaration(export) => {
                collect_decl_opt_in_spans(&export.declaration, &mut spans);
            }
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f)
                    if f.body.as_deref().is_some_and(body_has_opt_in_directive) =>
                {
                    spans.push(f.span());
                }
                ExportDefaultDeclarationKind::ArrowFunctionExpression(arrow)
                    if arrow_has_opt_in_directive(&arrow.body) =>
                {
                    spans.push(arrow.span());
                }
                ExportDefaultDeclarationKind::FunctionExpression(f)
                    if f.body.as_deref().is_some_and(body_has_opt_in_directive) =>
                {
                    spans.push(f.span());
                }
                _ => {}
            },
            _ => {}
        }
    }
    spans
}

#[test]
fn lane_d_production_vs_test_defaults() {
    run_lane_d_production_vs_test_defaults(fast_corpus(), 35, 100, 5);
}

#[test]
#[ignore = "full 2,192-fixture corpus sweep; run with `-- --ignored`"]
fn lane_d_production_vs_test_defaults_full_corpus() {
    run_lane_d_production_vs_test_defaults(full_corpus(), 300, 1_000, 10);
}

fn run_lane_d_production_vs_test_defaults(
    fixtures: &[Fixture],
    min_error_fixtures: usize,
    min_shared_fns: usize,
    min_annotated_fns: usize,
) {
    // Variants:
    //   0 = panic_none (base_options with panic_threshold = None)
    //   1 = panic_all  (base_options with panic_threshold = AllErrors)
    //   2 = mode_infer (base_options with compilation_mode = Infer, panic_threshold = None)
    //   3 = mode_all   (base_options with compilation_mode = All,   panic_threshold = None)
    let mut jobs: Vec<(usize, usize)> = Vec::with_capacity(fixtures.len() * 2);
    for (i, fixture) in fixtures.iter().enumerate() {
        let base_pt = fixture.base_options.panic_threshold;
        let base_cm = fixture.base_options.compilation_mode;
        if base_pt != PanicThreshold::None {
            jobs.push((i, 0));
        }
        if base_pt != PanicThreshold::AllErrors {
            jobs.push((i, 1));
        }
        if base_cm != CompilationMode::Infer {
            jobs.push((i, 2));
        }
        if base_cm != CompilationMode::All {
            jobs.push((i, 3));
        }
    }

    let job_results = run_tasks_parallel(jobs.len(), |job_idx| {
        let (fixture_idx, variant) = jobs[job_idx];
        let fixture = &fixtures[fixture_idx];
        let mut opts = fixture.base_options.clone();
        match variant {
            0 => opts.panic_threshold = PanicThreshold::None,
            1 => opts.panic_threshold = PanicThreshold::AllErrors,
            2 => {
                opts.compilation_mode = CompilationMode::Infer;
                opts.panic_threshold = PanicThreshold::None;
            }
            3 => {
                opts.compilation_mode = CompilationMode::All;
                opts.panic_threshold = PanicThreshold::None;
            }
            _ => unreachable!(),
        }
        compile_and_verify(fixture, opts)
    });

    let mut per_fixture: Vec<[Option<usize>; 4]> = vec![[None, None, None, None]; fixtures.len()];
    for (job_idx, &(fixture_idx, variant)) in jobs.iter().enumerate() {
        per_fixture[fixture_idx][variant] = Some(job_idx);
    }

    let mut error_fixtures_checked = 0usize;
    let mut shared_fn_comparisons = 0usize;
    let mut annotated_fns_checked = 0usize;
    let mut observed = BTreeMap::new();

    for (i, fixture) in fixtures.iter().enumerate() {
        let none_res = per_fixture[i][0].map_or(&fixture.base_run, |j| &job_results[j]);
        let all_res = per_fixture[i][1].map_or(&fixture.base_run, |j| &job_results[j]);
        let infer_res = per_fixture[i][2].map_or(none_res, |j| &job_results[j]);
        let mode_all_res = per_fixture[i][3].map_or(none_res, |j| &job_results[j]);

        // D1: PanicThreshold::None vs PanicThreshold::AllErrors
        match (none_res, all_res) {
            (Ok(none), Ok(all)) => {
                let has_config_error =
                    none.run.diagnostics.iter().any(|d| ErrorCategory::Config.matches(d));
                if none.run.fatal && !has_config_error {
                    push_divergence(
                        &mut observed,
                        &fixture.rel_path,
                        "panic_none_fatal",
                        format!(
                            "PanicThreshold::None returned Fatal without Config error ({} diagnostics)",
                            none.run.diagnostics.len()
                        ),
                    );
                }

                record_output_issues(
                    fixture,
                    none,
                    "panic_none",
                    &mut observed,
                    "panic_none_reparse",
                    "panic_none_semantic",
                    "panic_none_ast",
                );

                if !all.run.fatal && all.run.diagnostics.is_empty() {
                    if none.run.fatal
                        || !none.run.diagnostics.is_empty()
                        || none.run.changed != all.run.changed
                        || none.run.emitted_code != all.run.emitted_code
                        || outcome_summary(&none.run.outcomes) != outcome_summary(&all.run.outcomes)
                    {
                        push_divergence(
                            &mut observed,
                            &fixture.rel_path,
                            "panic_none_clean_diff",
                            format!(
                                "clean fixture differed under PanicThreshold::None vs AllErrors (none.changed={}, all.changed={}, none.diags={})",
                                none.run.changed,
                                all.run.changed,
                                none.run.diagnostics.len()
                            ),
                        );
                    }
                } else if all.run.fatal && !has_config_error {
                    error_fixtures_checked += 1;
                    if none.run.diagnostics.is_empty() {
                        push_divergence(
                            &mut observed,
                            &fixture.rel_path,
                            "panic_none_lost_diagnostics",
                            "AllErrors was Fatal, but PanicThreshold::None reported 0 diagnostics"
                                .to_string(),
                        );
                    }
                    let none_map: BTreeMap<Span, FunctionCompilationOutcomeKind> =
                        none.run.outcomes.iter().map(|o| (o.span, o.kind)).collect();
                    for all_outcome in &all.run.outcomes {
                        if all_outcome.kind == FunctionCompilationOutcomeKind::Bailout
                            && none_map.get(&all_outcome.span)
                                == Some(&FunctionCompilationOutcomeKind::Compiled)
                        {
                            push_divergence(
                                &mut observed,
                                &fixture.rel_path,
                                "panic_none_compiled_error_fn",
                                format!(
                                    "function at {:?} bailed under AllErrors but Compiled under None",
                                    all_outcome.span
                                ),
                            );
                        }
                    }
                }
            }
            (Err(msg), _) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "panic_none_panic",
                    format!("panic: {msg}"),
                );
            }
            (_, Err(msg)) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "panic_all_panic",
                    format!("panic: {msg}"),
                );
            }
        }

        // D2: CompilationMode::Infer vs CompilationMode::All (under PanicThreshold::None)
        match (infer_res, mode_all_res) {
            (Ok(infer), Ok(mode_all)) => {
                record_output_issues(
                    fixture,
                    infer,
                    "mode_infer",
                    &mut observed,
                    "mode_infer_reparse",
                    "mode_infer_semantic",
                    "mode_infer_ast",
                );

                let all_map: BTreeMap<Span, (FunctionCompilationOutcomeKind, Option<u32>)> =
                    mode_all
                        .run
                        .outcomes
                        .iter()
                        .map(|o| (o.span, (o.kind, o.memo_slots)))
                        .collect();
                let infer_map: BTreeMap<Span, (FunctionCompilationOutcomeKind, Option<u32>)> =
                    infer.run.outcomes.iter().map(|o| (o.span, (o.kind, o.memo_slots))).collect();

                for (span, &(infer_kind, infer_slots)) in &infer_map {
                    if let Some(&(all_kind, all_slots)) = all_map.get(span) {
                        shared_fn_comparisons += 1;
                        if infer_kind != all_kind || infer_slots != all_slots {
                            push_divergence(
                                &mut observed,
                                &fixture.rel_path,
                                "infer_vs_all_outcome_diff",
                                format!(
                                    "span {span:?}: Infer=({infer_kind:?}, slots={infer_slots:?}) vs All=({all_kind:?}, slots={all_slots:?})"
                                ),
                            );
                        }
                    }
                }

                if fixture.orig_parse_clean {
                    let opt_in_spans =
                        find_top_level_opt_in_function_spans(&fixture.source, fixture.source_type);
                    for span in opt_in_spans {
                        if all_map.contains_key(&span) {
                            annotated_fns_checked += 1;
                            if !infer_map.contains_key(&span) {
                                push_divergence(
                                    &mut observed,
                                    &fixture.rel_path,
                                    "infer_missed_annotated_fn",
                                    format!(
                                        "top-level annotated function at {span:?} was considered by All ({:?}) but missed by Infer",
                                        all_map[&span]
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            (Err(msg), _) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "mode_infer_panic",
                    format!("panic: {msg}"),
                );
            }
            (_, Err(msg)) => {
                push_divergence(
                    &mut observed,
                    &fixture.rel_path,
                    "mode_all_panic",
                    format!("panic: {msg}"),
                );
            }
        }
    }

    assert!(
        error_fixtures_checked >= min_error_fixtures,
        "Lane D checked unexpectedly few error fixtures ({error_fixtures_checked} < {min_error_fixtures})"
    );
    assert!(
        shared_fn_comparisons >= min_shared_fns,
        "Lane D checked unexpectedly few shared Infer/All functions ({shared_fn_comparisons} < {min_shared_fns})"
    );
    assert!(
        annotated_fns_checked >= min_annotated_fns,
        "Lane D checked unexpectedly few top-level opt-in annotated functions ({annotated_fns_checked} < {min_annotated_fns})"
    );

    assert_divergences_match_allowlist("Lane D", &observed, LANE_D_KNOWN_DIVERGENCES);
}
