//! Deterministic expected-fail performance regression guards for `oxc_react_compiler`.
//!
//! Each test below guards a specific algorithmic or memory bottleneck using
//! deterministic system-heap allocation counts and byte totals (via a test-only
//! `#[global_allocator]`, with Oxc's bump `Allocator` backed directly by
//! `std::alloc::System` so arena chunk growth never pollutes heap counts) plus
//! `Allocator::used_bytes()` deltas. Because zero wall-clock timers are used in
//! assertions, these checks are 100% deterministic across debug/release builds
//! and loaded CI runners.
//!
//! All 6 tests start as `#[should_panic(expected = "...")]` on the base stack and
//! flip to normal passing tests as the corresponding optimization PRs land.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once, PoisonError};

use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, CompilerOutputMode, ExhaustiveEffectDepsMode, PluginOptions,
    compile, lint,
};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

static SYSTEM: System = System;
static SERIAL_LOCK: Mutex<()> = Mutex::new(());
static WARMUP_ONCE: Once = Once::new();

/// Global fast-path gate: `0` when no thread is actively measuring, avoiding TLS
/// lookups during normal startup/teardown.
static ACTIVE_COUNTERS: AtomicUsize = AtomicUsize::new(0);

// Zero-allocation `const` TLS counters so sibling test threads (spawning, capturing
// output, or unwinding `#[should_panic]` panics under `--test-threads=16`) can never
// pollute the active measurement thread's allocation count.
thread_local! {
    static THREAD_COUNTING: Cell<bool> = const { Cell::new(false) };
    static THREAD_ALLOC_OPS: Cell<usize> = const { Cell::new(0) };
    static THREAD_ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
}

struct CountingAlloc;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[inline]
fn record_thread_alloc(bytes: usize) {
    if ACTIVE_COUNTERS.load(Ordering::Relaxed) != 0 {
        let _ = THREAD_COUNTING.try_with(|active| {
            if active.get() {
                let _ = THREAD_ALLOC_OPS.try_with(|ops| ops.set(ops.get().saturating_add(1)));
                let _ = THREAD_ALLOC_BYTES
                    .try_with(|total| total.set(total.get().saturating_add(bytes)));
            }
        });
    }
}

// SAFETY: Every method delegates directly to `std::alloc::System` with identical
// arguments and preconditions; `const`-initialized TLS updates never allocate or unwind.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_thread_alloc(layout.size());
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout invariants.
        unsafe { SYSTEM.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants.
        unsafe { SYSTEM.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_thread_alloc(new_size);
        // SAFETY: Caller upholds `GlobalAlloc::realloc` invariants.
        unsafe { SYSTEM.realloc(ptr, layout, new_size) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_thread_alloc(layout.size());
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout invariants.
        unsafe { SYSTEM.alloc_zeroed(layout) }
    }
}

struct CountGuard;

impl CountGuard {
    fn start() -> Self {
        THREAD_ALLOC_OPS.with(|ops| ops.set(0));
        THREAD_ALLOC_BYTES.with(|bytes| bytes.set(0));
        ACTIVE_COUNTERS.fetch_add(1, Ordering::SeqCst);
        THREAD_COUNTING.with(|active| active.set(true));
        Self
    }

    fn snapshot(&self) -> (usize, usize) {
        (THREAD_ALLOC_OPS.with(Cell::get), THREAD_ALLOC_BYTES.with(Cell::get))
    }
}

impl Drop for CountGuard {
    fn drop(&mut self) {
        THREAD_COUNTING.with(|active| active.set(false));
        ACTIVE_COUNTERS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy)]
struct AllocMetrics {
    heap_ops: usize,
    heap_bytes: usize,
    arena_delta_bytes: usize,
}

/// Initialize any one-time `LazyLock`/`OnceLock` tables before measuring so
/// allocation counts are independent of test execution order.
fn warm_up_statics() {
    WARMUP_ONCE.call_once(|| {
        let allocator = Allocator::new_in_parent(&SYSTEM);
        let src = "export function Warmup(props: any) { const x = { a: props.a }; return <div>{x.a}</div>; }";
        let parsed = Source::from_str(src, SourceType::tsx().with_module(true), &allocator).parse();
        let semantic =
            SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
        let _ = compile(&parsed.program, &semantic, &allocator, PluginOptions::default());
        let _ = lint(&parsed.program, &semantic, &allocator, oxlint_options());
    });
}

fn oxlint_options() -> PluginOptions {
    let mut opts = PluginOptions {
        compilation_mode: CompilationMode::Infer,
        output_mode: Some(CompilerOutputMode::Lint),
        lint_skip_reactive_scope_passes: true,
        ..PluginOptions::default()
    };
    opts.environment.validate_hooks_usage = true;
    opts.environment.validate_exhaustive_memoization_dependencies = true;
    opts.environment.validate_exhaustive_effect_dependencies = ExhaustiveEffectDepsMode::All;
    opts.environment.validate_ref_access_during_render = true;
    opts.environment.validate_no_set_state_in_render = true;
    opts.environment.validate_no_set_state_in_effects = true;
    opts.environment.validate_no_jsx_in_try_statements = true;
    opts.environment.validate_no_impure_functions_in_render = true;
    opts.environment.validate_static_components = true;
    opts.environment.validate_no_freezing_known_mutable_functions = true;
    opts.environment.validate_no_void_use_memo = true;
    opts.environment.validate_no_derived_computations_in_effects = true;
    opts
}

fn measure_compile(source: &str, source_type: SourceType, options: PluginOptions) -> AllocMetrics {
    warm_up_statics();
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(
        parsed.diagnostics.is_empty(),
        "perf fixture must parse cleanly: {:?}",
        parsed.diagnostics
    );
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;

    let arena_before = allocator.used_bytes();
    let (result, heap_ops, heap_bytes) = {
        let guard = CountGuard::start();
        let result = compile(&parsed.program, &semantic, &allocator, options);
        let (ops, bytes) = guard.snapshot();
        (result, ops, bytes)
    };
    let arena_delta_bytes = allocator.used_bytes().saturating_sub(arena_before);

    match result {
        CompileResult::Success { output: Some(_), diagnostics } => {
            assert!(
                diagnostics.is_empty(),
                "perf fixture compiled with unexpected diagnostics: {diagnostics:?}"
            );
        }
        CompileResult::Success { output: None, diagnostics } => {
            panic!("perf fixture did not rewrite (diagnostics: {diagnostics:?})");
        }
        CompileResult::Fatal { diagnostics } => {
            panic!("perf fixture failed compilation: {diagnostics:?}");
        }
    }

    AllocMetrics { heap_ops, heap_bytes, arena_delta_bytes }
}

fn measure_lint(source: &str, source_type: SourceType, options: PluginOptions) -> AllocMetrics {
    warm_up_statics();
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(
        parsed.diagnostics.is_empty(),
        "perf fixture must parse cleanly: {:?}",
        parsed.diagnostics
    );
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;

    let arena_before = allocator.used_bytes();
    let (result, heap_ops, heap_bytes) = {
        let guard = CountGuard::start();
        let result = lint(&parsed.program, &semantic, &allocator, options);
        let (ops, bytes) = guard.snapshot();
        (result, ops, bytes)
    };
    let arena_delta_bytes = allocator.used_bytes().saturating_sub(arena_before);
    assert!(!result.fatal, "lint unexpectedly fatal: {:?}", result.diagnostics);

    AllocMetrics { heap_ops, heap_bytes, arena_delta_bytes }
}

#[expect(clippy::cast_precision_loss)]
fn ratio(large: usize, small: usize) -> f64 {
    (large as f64) / (small.max(1) as f64)
}

/// Nested arrow closures of depth `depth` that isolate `O(2^depth)` double recursion
/// in `ReactiveFunctionVisitor::visit_hir_function` + `rename_variables`.
fn gen_deep_closures(depth: usize) -> String {
    let mut s = String::from("export function Component(props: any) {\n");
    for i in 0..depth {
        let _ = writeln!(s, "  const f{i} = () => {{");
    }
    s.push_str("    return props.a;\n");
    for i in (0..depth).rev() {
        if i + 1 < depth {
            let _ = writeln!(s, "    return f{};", i + 1);
        }
        s.push_str("  };\n");
    }
    s.push_str("  return <button onClick={f0}>{props.label}</button>;\n}\n");
    s
}

/// Exact structure of `fixtures/cfg-many-sequential-blocks.js` parameterized by `count`:
/// each JSX element's sequence expression `(label, i)` lowers to a sequential basic block,
/// triggering `enter_ssa`'s `O(B^2)` predecessor walk and `block_preds` cloning.
fn gen_sequential_blocks(count: usize) -> String {
    let mut s = String::from("export function App({ label }: any) {\n  return (\n    <>\n");
    for i in 0..count {
        let _ = writeln!(s, "      <div data-id={{(label, {i})}} />");
    }
    s.push_str("    </>\n  );\n}\n");
    s
}

/// File with `count` independent React components plus file-scoped symbol declarations
/// exercising `O(M^2)` whole-file UID `IdentHashSet` cloning (`seed_uid_known_names` /
/// `merge_uid_known_names`), `ScopeResolver` scans, and `gather_captured_context`.
fn gen_multi_component(count: usize) -> String {
    let mut s = String::new();
    for i in 0..count {
        for k in 0..120 {
            let _ = writeln!(s, "const k_{i}_{k} = {k};");
        }
        let _ = writeln!(
            s,
            "export function Comp{i}(props: any) {{
  return <div data-k={{k_{i}_0}}>{{props.v}}</div>;
}}"
        );
    }
    s
}

/// Non-React TypeScript utility module with `count` PascalCase and `use*`-prefixed
/// pure utility functions plus `"use strict"` directives (no JSX, no React imports,
/// no hook calls).
fn gen_non_react_utility_file(count: usize) -> String {
    let mut s = String::from("\"use strict\";\n");
    for i in 0..count {
        let _ = writeln!(
            s,
            "export function FormatRecord{i}(input: number, scale: number): number {{
  \"use strict\";
  const base = input * scale + {i};
  return base > 0 ? base : -base;
}}
export function useMetric{i}(a: number, b: number): number {{
  \"use strict\";
  return a + b + {i};
}}"
        );
    }
    s
}

/// Component with `n` pre-loop objects, `n / 2` sequential `for` loops (CFG back-edges)
/// with loop-carried reassignments and capturing callbacks — exercises `O(L^2 * N)`
/// abstract-state map cloning in `infer_mutation_aliasing_effects` and `O(S * I)`
/// scope/temp scans.
fn gen_loop_mutations_callbacks(n: usize) -> String {
    let mut s = String::from("export function LoopComponent(props: any) {\n");
    for i in 0..n {
        let _ = writeln!(s, "  const cfg{i} = {{ k: {i}, v: props.base }};");
    }
    let _ = writeln!(s, "  let acc = 0;");
    let _ = writeln!(s, "  const out: any[] = [];");
    let loops = (n / 2).max(2);
    for l in 0..loops {
        let idx = l % n;
        let _ = writeln!(
            s,
            "  for (let i{l} = 0; i{l} < props.limit; i{l}++) {{
    if (i{l} % 2 === 0) {{
      acc += cfg{idx}.k;
      out.push({{ idx: i{l}, cfg: cfg{idx}, cb: () => cfg{idx}.v + acc }});
    }} else {{
      acc += 1;
    }}
  }}"
        );
    }
    s.push_str("  return <div>{out.length + acc}</div>;\n}\n");
    s
}

/// Rich single component with `useState`, `n` chained aliasing objects, transitive
/// mutations, and a capturing callback exercising `infer_mutation_aliasing_ranges`'s
/// `O(M * (N + E))` BFS `Vec`-cloning and `infer_reactive_scope_variables`.
fn gen_single_rich(n: usize) -> String {
    let mut s = String::from("import { useState } from \"react\";\n");
    s.push_str("export function RichComponent(props: any) {\n");
    let _ = writeln!(s, "  const [count, setCount] = useState(props.init ?? 0);");
    let _ = writeln!(s, "  const root = {{ prev: null as any, v: count }};");
    for i in 0..n {
        let prev = if i == 0 { "root".to_owned() } else { format!("node{}", i - 1) };
        let _ = writeln!(s, "  const node{i} = {{ prev: {prev}, v: props.tag }};");
        let _ = writeln!(s, "  props.mutate(node{i});");
    }
    let _ = writeln!(s, "  const onClick = () => setCount(node{}.v);", n - 1);
    let _ = writeln!(s, "  return <button onClick={{onClick}}>{{node{}.v}}</button>;\n}}", n - 1);
    s
}

/// Component with `depth` chained ternary expressions exercising `infer_types`
/// phi/type-variable DAG scaling.
fn gen_deep_ternary(depth: usize) -> String {
    let mut s = String::from("export function TernaryComponent(props: any) {\n");
    let _ = writeln!(s, "  const acc0 = props.seed;");
    for i in 0..depth {
        let _ = writeln!(
            s,
            "  const acc{} = props.c{i} ? (acc{i} + {i}) : (props.d{i} ? acc{i} : props.f{i});",
            i + 1
        );
    }
    let _ = writeln!(s, "  return <div>{{acc{depth}}}</div>;\n}}");
    s
}

#[test]
fn perf_rename_variables_linear_in_nested_closures() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::tsx().with_module(true);
    let m_small = measure_compile(&gen_deep_closures(8), st, PluginOptions::default());
    let m_large = measure_compile(&gen_deep_closures(16), st, PluginOptions::default());
    let r = ratio(m_large.heap_ops, m_small.heap_ops);
    assert!(
        r < 12.0,
        "rename_variables nested-closure heap-alloc ratio {r:.2}x >= 12.0x (depth 8: {} ops, depth 16: {} ops)",
        m_small.heap_ops,
        m_large.heap_ops,
    );
}

#[test]
fn perf_enter_ssa_bounded_allocs_on_sequential_blocks() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::tsx().with_module(true);
    let m_small = measure_compile(&gen_sequential_blocks(80), st, PluginOptions::default());
    let m_large = measure_compile(&gen_sequential_blocks(320), st, PluginOptions::default());
    let ops_r = ratio(m_large.heap_ops, m_small.heap_ops);
    assert!(
        ops_r < 6.0 && m_large.heap_ops < 80_000,
        "enter_ssa sequential-blocks heap allocs: B=80 -> {} ops, B=320 -> {} ops (ratio {ops_r:.2}x, expected < 6.0x and < 80_000 ops)",
        m_small.heap_ops,
        m_large.heap_ops,
    );
}

#[test]
#[ignore = "full 1,500-block cfg-many-sequential-blocks.js fixture; run with `-- --ignored`"]
fn perf_enter_ssa_cfg_many_sequential_blocks_fixture() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let source = include_str!("../fixtures/cfg-many-sequential-blocks.js");
    let opts = PluginOptions { compilation_mode: CompilationMode::All, ..PluginOptions::default() };
    let metrics = measure_compile(source, SourceType::jsx(), opts);
    assert!(
        metrics.heap_ops < 250_000,
        "cfg-many-sequential-blocks.js heap allocs {} >= 250_000 ({} bytes)",
        metrics.heap_ops,
        metrics.heap_bytes,
    );
}

#[test]
fn perf_multi_component_linear_lowering_scaling() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::tsx().with_module(true);
    let m_small = measure_compile(&gen_multi_component(10), st, PluginOptions::default());
    let m_large = measure_compile(&gen_multi_component(40), st, PluginOptions::default());
    let ops_r = ratio(m_large.heap_ops, m_small.heap_ops);
    let bytes_r = ratio(m_large.heap_bytes, m_small.heap_bytes);
    assert!(
        ops_r < 6.0 && bytes_r < 6.0,
        "multi-component lowering heap-bytes ratio ops={ops_r:.2}x bytes={bytes_r:.2}x >= 6.0x (M=10: {} ops/{} B, M=40: {} ops/{} B)",
        m_small.heap_ops,
        m_small.heap_bytes,
        m_large.heap_ops,
        m_large.heap_bytes,
    );
}

#[test]
fn perf_lint_zero_caller_ast_arena_waste() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::tsx().with_module(true);
    let metrics = measure_lint(&gen_multi_component(4), st, oxlint_options());
    assert_eq!(
        metrics.arena_delta_bytes, 0,
        "lint() wasted {} bytes in caller AST arena (expected 0)",
        metrics.arena_delta_bytes,
    );
}

#[test]
fn perf_non_react_lint_bailout_zero_allocs() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::ts().with_module(true);
    let metrics = measure_lint(&gen_non_react_utility_file(200), st, oxlint_options());
    assert!(
        metrics.heap_ops == 0 && metrics.arena_delta_bytes == 0,
        "non-React lint() bailout allocated {} heap ops and {} caller-arena bytes (expected 0)",
        metrics.heap_ops,
        metrics.arena_delta_bytes,
    );
}

#[test]
#[should_panic(expected = "superlinear HIR analysis scaling")]
fn perf_superlinear_hir_analyses_linear_scaling() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let st = SourceType::tsx().with_module(true);

    let loop_s = measure_compile(&gen_loop_mutations_callbacks(10), st, PluginOptions::default());
    let loop_l = measure_compile(&gen_loop_mutations_callbacks(40), st, PluginOptions::default());
    let loop_bytes_r = ratio(loop_l.heap_bytes, loop_s.heap_bytes);

    let rich_s = measure_compile(&gen_single_rich(36), st, PluginOptions::default());
    let rich_l = measure_compile(&gen_single_rich(144), st, PluginOptions::default());
    let rich_ops_r = ratio(rich_l.heap_ops, rich_s.heap_ops);

    let tern_s = measure_compile(&gen_deep_ternary(10), st, PluginOptions::default());
    let tern_l = measure_compile(&gen_deep_ternary(40), st, PluginOptions::default());
    let tern_ops_r = ratio(tern_l.heap_ops, tern_s.heap_ops);

    assert!(
        loop_bytes_r < 6.0 && rich_ops_r < 6.0 && tern_ops_r < 6.0,
        "superlinear HIR analysis scaling: loop_bytes={loop_bytes_r:.2}x ({} -> {} B), single_rich_ops={rich_ops_r:.2}x ({} -> {} ops), deep_ternary_ops={tern_ops_r:.2}x ({} -> {} ops) (all must be < 6.0x)",
        loop_s.heap_bytes,
        loop_l.heap_bytes,
        rich_s.heap_ops,
        rich_l.heap_ops,
        tern_s.heap_ops,
        tern_l.heap_ops,
    );
}

/// A 160-link member chain with a mid-chain `?.` at link 80 must converge in a
/// single fixpoint pass in `propagate_scope_dependencies_hir` rather than looping
/// all 100 iterations when `reduce_maybe_optional_chains` undoes `union_with`.
#[test]
fn perf_optional_member_chain_fixpoint_converges_fast() {
    let _lock = SERIAL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut chain = String::from("props");
    for i in 0..160 {
        chain.push_str(if i == 80 { "?.a" } else { ".a" });
    }
    let src = format!("function Component(props: any) {{\n  return <div>{{{chain}}}</div>;\n}}\n");
    let st = SourceType::tsx().with_module(true);
    let metrics = measure_compile(&src, st, PluginOptions::default());
    // Without the net-state fixpoint check this exceeds 1,500,000 heap ops; with the fix it is < 80,000.
    assert!(
        metrics.heap_ops < 200_000,
        "160-link mid-chain optional member fixpoint allocated {} heap ops (expected < 200,000)",
        metrics.heap_ops,
    );
}
