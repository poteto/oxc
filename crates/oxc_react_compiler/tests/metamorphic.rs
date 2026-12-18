//! Zero-false-positive metamorphic test suite over the React Compiler fixture corpus.
//!
//! Runs five high-signal metamorphic relations across parseable fixtures in
//! `crates/oxc_react_compiler/fixtures/`:
//! - **MR1a / MR1b**: Alpha-renaming (`mrvar_N`) & synthetic-name collision hygiene (`$`, `_c`, `t0`)
//! - **MR2a**: EMI dead-branch insertion (`if (false) { ... }`)
//! - **MR3b**: Redundant parentheses on value/member expressions and call/method callees
//! - **MR7b**: TypeScript non-null assertions on method callees (`obj.m!(x)`) & refined `as any` casts
//! - **MR4**: Filtered double-compilation idempotence (`compile(compile(P))`)
//!
//! Default `cargo test` runs a deterministic stratified fast slice covering all
//! allowlisted fixtures plus a representative corpus sample in ~1-2s.
//! Run the full 2,192-fixture corpus sweep with:
//! `cargo test -p oxc_react_compiler --test metamorphic -- --ignored`.
//!
//! Every currently-known live `HEAD` bug is tracked in `allowlist::KNOWN_BUGS`.
//! Any unlisted divergence OR any allowlisted entry that stops reproducing fails the suite.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

use cow_utils::CowUtils;
use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_react_compiler::PluginOptions;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

#[path = "metamorphic/allowlist.rs"]
mod allowlist;
mod common;
#[path = "metamorphic/mutators.rs"]
mod mutators;
#[path = "metamorphic/oracle.rs"]
mod oracle;

use allowlist::KNOWN_BUGS;
use common::parse_pragma;
use mutators::{
    AlphaRenameContext, mutate_as_any, mutate_dead_branch, mutate_nonnull_callee,
    mutate_paren_callee, mutate_paren_expr,
};
use oracle::{
    CompileSnapshot, RelationId, compare_double_compile, compare_invariant, compile_parsed_program,
    has_lint_divergent_options, run_compile_and_lint,
};

const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;
const FIXTURE_EXTENSIONS: &[&str] = &["js", "cjs", "mjs", "ts", "cts", "mts", "jsx", "tsx"];

struct FixtureInput {
    rel_path: String,
    source: String,
    source_type: SourceType,
    options: PluginOptions,
}

enum RelationTaskKind {
    Invariant { run_lint: bool, validate_output: bool },
    DoubleCompile { flag_outlined_temp: bool },
}

struct RelationTask {
    fixture_idx: usize,
    rel: RelationId,
    source: String,
    kind: RelationTaskKind,
}

#[derive(Default)]
struct Phase1WorkerOut {
    baselines: Vec<(usize, CompileSnapshot)>,
    tasks: Vec<RelationTask>,
    baseline_parse_skipped: usize,
}

#[derive(Default)]
struct Phase2WorkerOut {
    applicable: BTreeMap<RelationId, usize>,
    mutator_parse_errors: Vec<(RelationId, String, usize)>,
    panics: Vec<(RelationId, String, String)>,
    divergences: Vec<(RelationId, String, String)>,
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

#[test]
fn metamorphic_fast_suite() {
    // Match `tests/snapshot.rs`'s 16 MiB thread stack for deeply nested fixtures.
    std::thread::Builder::new()
        .name("metamorphic-fast-driver".to_string())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(|| run_metamorphic_suite(true))
        .expect("failed to spawn metamorphic driver thread")
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

#[test]
#[ignore = "full 2,192-fixture corpus sweep; run with `-- --ignored`"]
fn metamorphic_full_corpus_suite() {
    // Match `tests/snapshot.rs`'s 16 MiB thread stack for deeply nested fixtures.
    std::thread::Builder::new()
        .name("metamorphic-full-driver".to_string())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(|| run_metamorphic_suite(false))
        .expect("failed to spawn metamorphic driver thread")
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

fn run_metamorphic_suite(fast_slice: bool) {
    let start = Instant::now();
    let fixtures_root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures"));
    let mut fixtures = load_fixtures(&fixtures_root);
    assert!(!fixtures.is_empty(), "expected fixtures under {}", fixtures_root.display());

    validate_allowlist_table(KNOWN_BUGS);

    if fast_slice {
        fixtures.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let allowlisted_paths: BTreeSet<&str> = KNOWN_BUGS.iter().map(|&(_, p)| p).collect();
        let mut selected = Vec::with_capacity(260);
        let mut remainder = Vec::with_capacity(fixtures.len());
        for fixture in fixtures {
            if allowlisted_paths.contains(fixture.rel_path.as_str()) {
                selected.push(fixture);
            } else if !FAST_SLICE_EXCLUDED_STRESS_FIXTURES.contains(&fixture.rel_path.as_str()) {
                remainder.push(fixture);
            }
        }
        // Keep a stable ~255-fixture stratified fast slice even as `KNOWN_BUGS` shrinks.
        let extra_target = 255usize.saturating_sub(selected.len()).max(70);
        let stride = (remainder.len() / extra_target).max(1);
        for (idx, fixture) in remainder.into_iter().enumerate() {
            if idx.is_multiple_of(stride) {
                selected.push(fixture);
            }
        }
        fixtures = selected;
    }

    fixtures.sort_by_key(|f| Reverse(f.source.len()));

    let num_workers = std::thread::available_parallelism().map_or(4, |n| n.get());

    // Phase 1: Parallel baseline compile/lint + AST mutation generation.
    let next_fixture = AtomicUsize::new(0);
    let phase1_outs: Vec<Phase1WorkerOut> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for worker_idx in 0..num_workers {
            let fixtures = &fixtures;
            let next_fixture = &next_fixture;
            let handle = std::thread::Builder::new()
                .name(format!("metamorphic-p1-{worker_idx}"))
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    let mut out = Phase1WorkerOut::default();
                    loop {
                        let idx = next_fixture.fetch_add(1, Ordering::Relaxed);
                        let Some(fixture) = fixtures.get(idx) else {
                            break;
                        };
                        prepare_fixture_tasks(idx, fixture, &mut out);
                    }
                    out
                })
                .expect("failed to spawn metamorphic phase-1 worker thread");
            handles.push(handle);
        }
        handles.into_iter().map(|h| h.join().expect("phase-1 worker panicked")).collect()
    });

    let mut baselines: Vec<Option<CompileSnapshot>> = vec![None; fixtures.len()];
    let mut tasks = Vec::new();
    let mut baseline_parse_skipped = 0usize;
    for out in phase1_outs {
        baseline_parse_skipped += out.baseline_parse_skipped;
        for (idx, snap) in out.baselines {
            baselines[idx] = Some(snap);
        }
        tasks.extend(out.tasks);
    }

    // Dispatch individual (fixture, relation) tasks longest-first so large fixtures
    // execute all of their relations in parallel across every available core.
    tasks.sort_by_key(|t| Reverse(t.source.len()));

    // Phase 2: Parallel execution of every (fixture, relation) task.
    let next_task = AtomicUsize::new(0);
    let phase2_outs: Vec<Phase2WorkerOut> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(num_workers);
        for worker_idx in 0..num_workers {
            let fixtures = &fixtures;
            let baselines = &baselines;
            let tasks = &tasks;
            let next_task = &next_task;
            let handle = std::thread::Builder::new()
                .name(format!("metamorphic-p2-{worker_idx}"))
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    let mut out = Phase2WorkerOut::default();
                    loop {
                        let idx = next_task.fetch_add(1, Ordering::Relaxed);
                        let Some(task) = tasks.get(idx) else {
                            break;
                        };
                        let fixture = &fixtures[task.fixture_idx];
                        let baseline = baselines[task.fixture_idx]
                            .as_ref()
                            .expect("baseline present for scheduled task");
                        execute_relation_task(task, fixture, baseline, &mut out);
                    }
                    out
                })
                .expect("failed to spawn metamorphic phase-2 worker thread");
            handles.push(handle);
        }
        handles.into_iter().map(|h| h.join().expect("phase-2 worker panicked")).collect()
    });

    // Merge worker reports deterministically.
    let mut applicable: BTreeMap<RelationId, usize> = BTreeMap::new();
    let mut mutator_parse_errors = Vec::new();
    let mut panics = Vec::new();
    let mut divergences: BTreeMap<(RelationId, String), String> = BTreeMap::new();

    for out in phase2_outs {
        for (rel, count) in out.applicable {
            *applicable.entry(rel).or_insert(0) += count;
        }
        mutator_parse_errors.extend(out.mutator_parse_errors);
        panics.extend(out.panics);
        for (rel, path, reason) in out.divergences {
            divergences.insert((rel, path), reason);
        }
    }

    mutator_parse_errors.sort();
    panics.sort();

    let elapsed = start.elapsed();
    let total_fixtures = fixtures.len();
    eprintln!(
        "Metamorphic suite processed {total_fixtures} fixtures ({baseline_parse_skipped} baseline parse-error skipped) in {:.2}s:",
        elapsed.as_secs_f64()
    );
    for &rel in RelationId::ALL {
        let app = applicable.get(&rel).copied().unwrap_or(0);
        let div = divergences.keys().filter(|(r, _)| *r == rel).count();
        let allow = KNOWN_BUGS.iter().filter(|(r, _)| *r == rel).count();
        eprintln!(
            "  {:<20} applicable={app:<4} divergences={div:<3} allowlisted={allow}",
            rel.as_str()
        );
    }

    let (unexpected, stale) = evaluate_allowlist(&divergences, KNOWN_BUGS);

    let mut failures = Vec::new();
    // Guard against any mutator silently becoming a no-op (especially `$`, `_c`, `t0`,
    // which currently have zero allowlisted divergences).
    let (min_synthetic, min_all) = if fast_slice { (120usize, 70usize) } else { (1_000, 500) };
    for (rel, min_applicable) in [
        (RelationId::Mr1bSyntheticDollar, min_synthetic),
        (RelationId::Mr1bSyntheticCacheFn, min_synthetic),
        (RelationId::Mr1bSyntheticTemp, min_synthetic),
    ] {
        let app = applicable.get(&rel).copied().unwrap_or(0);
        if app < min_applicable {
            failures.push(format!(
                "Relation {} applied to only {app} fixture(s), expected at least {min_applicable}",
                rel.as_str()
            ));
        }
    }
    for &rel in RelationId::ALL {
        let app = applicable.get(&rel).copied().unwrap_or(0);
        if app < min_all {
            failures.push(format!(
                "Relation {} applied to only {app} fixture(s), expected at least {min_all}",
                rel.as_str()
            ));
        }
    }
    if !mutator_parse_errors.is_empty() {
        let lines: Vec<String> = mutator_parse_errors
            .iter()
            .take(50)
            .map(|(rel, path, errs)| format!("  ({}, {path:?}): {errs} parse errors", rel.as_str()))
            .collect();
        failures.push(format!(
            "Mutator produced {} parse error(s) (must be 0):\n{}",
            mutator_parse_errors.len(),
            lines.join("\n")
        ));
    }
    if !panics.is_empty() {
        let lines: Vec<String> = panics
            .iter()
            .take(50)
            .map(|(rel, path, msg)| format!("  ({}, {path:?}): {msg}", rel.as_str()))
            .collect();
        failures.push(format!(
            "Compiler panicked on {} case(s):\n{}",
            panics.len(),
            lines.join("\n")
        ));
    }
    if !unexpected.is_empty() {
        failures.push(format!(
            "{} unlisted metamorphic divergence(s) detected:\n{}",
            unexpected.len(),
            unexpected.join("\n")
        ));
    }
    if !stale.is_empty() {
        failures.push(format!(
            "{} stale KNOWN_BUGS allowlist entry/entries no longer reproduce (remove them!):\n{}",
            stale.len(),
            stale.join("\n")
        ));
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

fn validate_allowlist_table(allowlist: &[(RelationId, &str)]) {
    let mut seen: BTreeSet<(RelationId, &str)> = BTreeSet::new();
    let mut prev: Option<(RelationId, &str)> = None;
    for &(rel, path) in allowlist {
        assert!(
            seen.insert((rel, path)),
            "duplicate entry in KNOWN_BUGS allowlist: ({}, {path})",
            rel.as_str()
        );
        if let Some(prev_entry) = prev {
            assert!(
                prev_entry < (rel, path),
                "KNOWN_BUGS allowlist must stay sorted by (RelationId, path): ({}, {}) >= ({}, {path})",
                prev_entry.0.as_str(),
                prev_entry.1,
                rel.as_str()
            );
        }
        prev = Some((rel, path));
    }
}

/// Evaluate observed divergences against the exact baseline allowlist.
/// Returns `(unlisted_divergences, stale_allowlist_entries)`.
fn evaluate_allowlist(
    divergences: &BTreeMap<(RelationId, String), String>,
    allowlist: &[(RelationId, &str)],
) -> (Vec<String>, Vec<String>) {
    let allowlist_set: BTreeSet<(RelationId, &str)> = allowlist.iter().copied().collect();

    let mut unexpected = Vec::new();
    for ((rel, path), reason) in divergences {
        if !allowlist_set.contains(&(*rel, path.as_str())) {
            unexpected.push(format!("  ({}, {:?}): {reason}", rel.as_str(), path));
        }
    }

    let mut stale = Vec::new();
    for &(rel, path) in allowlist {
        if !divergences.contains_key(&(rel, path.to_string())) {
            stale.push(format!("  ({}, {:?})", rel.as_str(), path));
        }
    }

    (unexpected, stale)
}

fn prepare_fixture_tasks(fixture_idx: usize, fixture: &FixtureInput, out: &mut Phase1WorkerOut) {
    let alloc = Allocator::default();
    let parsed = Source::from_str(&fixture.source, fixture.source_type, &alloc).parse();
    if !parsed.diagnostics.is_empty() {
        out.baseline_parse_skipped += 1;
        return;
    }
    let mut program = parsed.program;

    let (
        baseline_output,
        baseline_partial,
        mr1a_src,
        mr1b_sources,
        mr2a_src,
        mr3b_expr_src,
        mr3b_callee_src,
        mr7b_nonnull_src,
        mr7b_as_src,
    ) = {
        let sem_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        let input_sem_errs = sem_ret.diagnostics.len();
        let (output, partial) = compile_parsed_program(
            &program,
            &sem_ret.semantic,
            &alloc,
            input_sem_errs,
            &fixture.options,
            true,
        );

        let alpha_ctx = AlphaRenameContext::build(
            &fixture.source,
            &program,
            &sem_ret.semantic,
            &fixture.options,
        );
        let mr1a_src = alpha_ctx.mutate_alpha_rename(&fixture.source);
        // Test synthetic-name collision hygiene (`$`, `_c`, `t0`) on compiled fixtures
        // where codegen actually synthesizes cache and temporary bindings.
        let mr1b_sources = if partial.changed {
            [
                (
                    RelationId::Mr1bSyntheticDollar,
                    alpha_ctx.mutate_synthetic_name(
                        &fixture.source,
                        &sem_ret.semantic,
                        &partial.outcome_spans,
                        "$",
                    ),
                ),
                (
                    RelationId::Mr1bSyntheticCacheFn,
                    alpha_ctx.mutate_synthetic_name(
                        &fixture.source,
                        &sem_ret.semantic,
                        &partial.outcome_spans,
                        "_c",
                    ),
                ),
                (
                    RelationId::Mr1bSyntheticTemp,
                    alpha_ctx.mutate_synthetic_name(
                        &fixture.source,
                        &sem_ret.semantic,
                        &partial.outcome_spans,
                        "t0",
                    ),
                ),
            ]
        } else {
            [
                (RelationId::Mr1bSyntheticDollar, None),
                (RelationId::Mr1bSyntheticCacheFn, None),
                (RelationId::Mr1bSyntheticTemp, None),
            ]
        };
        let mr2a_src =
            mutate_dead_branch(&fixture.source, &program, &fixture.options, &partial.outcome_spans);
        let mr3b_expr_src = mutate_paren_expr(&fixture.source, &program);
        let mr3b_callee_src = mutate_paren_callee(&fixture.source, &program);
        let mr7b_nonnull_src =
            mutate_nonnull_callee(&fixture.source, fixture.source_type, &program);
        let mr7b_as_src =
            mutate_as_any(&fixture.source, fixture.source_type, &program, &partial.outcome_spans);

        (
            output,
            partial,
            mr1a_src,
            mr1b_sources,
            mr2a_src,
            mr3b_expr_src,
            mr3b_callee_src,
            mr7b_nonnull_src,
            mr7b_as_src,
        )
    };

    let mut baseline = baseline_partial.finish(
        &mut program,
        baseline_output,
        fixture.source_type,
        &fixture.options,
        true,
        false,
    );

    let extra_lint = has_lint_divergent_options(&fixture.options)
        || baseline.lint_fatal != baseline.fatal
        || baseline.lint_diag_categories != baseline.compile_diag_categories;

    if let Some(source) = mr1a_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr1aAlphaRename,
            source,
            kind: RelationTaskKind::Invariant { run_lint: extra_lint, validate_output: true },
        });
    }
    for (rel, mutated_src) in mr1b_sources {
        if let Some(source) = mutated_src {
            out.tasks.push(RelationTask {
                fixture_idx,
                rel,
                source,
                kind: RelationTaskKind::Invariant { run_lint: extra_lint, validate_output: true },
            });
        }
    }
    if let Some(source) = mr2a_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr2aDeadBranch,
            source,
            kind: RelationTaskKind::Invariant { run_lint: extra_lint, validate_output: false },
        });
    }
    if let Some(source) = mr3b_expr_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr3bParenExpr,
            source,
            kind: RelationTaskKind::Invariant { run_lint: true, validate_output: false },
        });
    }
    if let Some(source) = mr3b_callee_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr3bParenCallee,
            source,
            kind: RelationTaskKind::Invariant { run_lint: true, validate_output: false },
        });
    }
    if let Some(source) = mr7b_nonnull_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr7bNonNullCallee,
            source,
            kind: RelationTaskKind::Invariant { run_lint: extra_lint, validate_output: false },
        });
    }
    if let Some(source) = mr7b_as_src {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr7bAsAny,
            source,
            kind: RelationTaskKind::Invariant { run_lint: extra_lint, validate_output: false },
        });
    }
    if !baseline.fatal
        && baseline.changed
        && let Some(pass1_code) = baseline.output_code.take()
    {
        out.tasks.push(RelationTask {
            fixture_idx,
            rel: RelationId::Mr4DoubleCompile,
            source: pass1_code,
            kind: RelationTaskKind::DoubleCompile {
                flag_outlined_temp: !fixture.options.environment.enable_jsx_outlining,
            },
        });
    }

    out.baselines.push((fixture_idx, baseline));
}

fn execute_relation_task(
    task: &RelationTask,
    fixture: &FixtureInput,
    baseline: &CompileSnapshot,
    out: &mut Phase2WorkerOut,
) {
    *out.applicable.entry(task.rel).or_insert(0) += 1;
    match task.kind {
        RelationTaskKind::Invariant { run_lint, validate_output } => {
            match catch_unwind(AssertUnwindSafe(|| {
                run_compile_and_lint(
                    &task.source,
                    fixture.source_type,
                    &fixture.options,
                    run_lint,
                    validate_output,
                    false,
                )
            })) {
                Ok(mutated) => {
                    if mutated.parse_error_count > 0 {
                        out.mutator_parse_errors.push((
                            task.rel,
                            fixture.rel_path.clone(),
                            mutated.parse_error_count,
                        ));
                        return;
                    }
                    if let Some(reason) = compare_invariant(baseline, &mutated) {
                        out.divergences.push((task.rel, fixture.rel_path.clone(), reason));
                    }
                }
                Err(payload) => {
                    out.panics.push((
                        task.rel,
                        fixture.rel_path.clone(),
                        panic_payload_to_string(payload),
                    ));
                }
            }
        }
        RelationTaskKind::DoubleCompile { flag_outlined_temp } => {
            match catch_unwind(AssertUnwindSafe(|| {
                run_compile_and_lint(
                    &task.source,
                    fixture.source_type,
                    &fixture.options,
                    true,
                    true,
                    flag_outlined_temp,
                )
            })) {
                Ok(pass2) => {
                    if let Some(reason) = compare_double_compile(baseline, &pass2) {
                        out.divergences.push((task.rel, fixture.rel_path.clone(), reason));
                    }
                }
                Err(payload) => {
                    out.panics.push((
                        task.rel,
                        fixture.rel_path.clone(),
                        panic_payload_to_string(payload),
                    ));
                }
            }
        }
    }
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn load_fixtures(root: &Path) -> Vec<FixtureInput> {
    let mut paths = Vec::new();
    collect_fixture_paths(root, &mut paths);
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let rel_path = path
                .strip_prefix(root)
                .expect("fixture path under root")
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let raw = fs::read_to_string(&path).expect("failed to read fixture");
            let source = raw.cow_replace("\r\n", "\n").cow_replace('\r', "\n").into_owned();
            let (source_type, options) = parse_pragma(&source);
            FixtureInput { rel_path, source, source_type, options }
        })
        .collect()
}

fn collect_fixture_paths(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("failed to read fixtures directory");
    for entry in entries {
        let path = entry.expect("failed to read dir entry").path();
        if path.is_dir() {
            collect_fixture_paths(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| FIXTURE_EXTENSIONS.contains(&ext))
        {
            out.push(path);
        }
    }
}

#[test]
fn allowlist_detects_both_unlisted_and_stale_entries() {
    let allowlist = &[(RelationId::Mr2aDeadBranch, "a.js"), (RelationId::Mr4DoubleCompile, "b.js")];
    let mut divergences = BTreeMap::new();
    divergences.insert((RelationId::Mr2aDeadBranch, "a.js".to_string()), "slot diff".to_string());
    divergences.insert((RelationId::Mr3bParenCallee, "c.js".to_string()), "new bug".to_string());

    let (unexpected, stale) = evaluate_allowlist(&divergences, allowlist);
    assert_eq!(unexpected.len(), 1);
    assert!(unexpected[0].contains("c.js"));
    assert_eq!(stale.len(), 1);
    assert!(stale[0].contains("b.js"));
}
