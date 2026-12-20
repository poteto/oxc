//! Per-thread allocation counters behind a test-only `#[global_allocator]`.
//!
//! Test arenas use `Allocator::new_in_parent(&SYSTEM)`, so arena chunks are not counted.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::Once,
};

use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, CompilerOutputMode, ExhaustiveEffectDepsMode, PluginOptions,
    compile, lint,
};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

pub static SYSTEM: System = System;

pub const LARGE_ALLOCATION_THRESHOLD: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct AllocationMetrics {
    pub heap_ops: usize,
    pub heap_bytes: usize,
    pub large_ops: usize,
    pub live_bytes: usize,
    pub peak_live_bytes: usize,
}

impl AllocationMetrics {
    const ZERO: Self =
        Self { heap_ops: 0, heap_bytes: 0, large_ops: 0, live_bytes: 0, peak_live_bytes: 0 };
}

thread_local! {
    static COUNTERS: Cell<Option<AllocationMetrics>> = const { Cell::new(None) };
}

struct CountingAllocator;

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[inline]
fn record(freed: usize, allocated: Option<usize>) {
    let _ = COUNTERS.try_with(|counters| {
        let Some(mut metrics) = counters.get() else { return };
        metrics.live_bytes = metrics.live_bytes.saturating_sub(freed);
        if let Some(bytes) = allocated {
            metrics.heap_ops = metrics.heap_ops.saturating_add(1);
            metrics.heap_bytes = metrics.heap_bytes.saturating_add(bytes);
            if bytes >= LARGE_ALLOCATION_THRESHOLD {
                metrics.large_ops = metrics.large_ops.saturating_add(1);
            }
            metrics.live_bytes = metrics.live_bytes.saturating_add(bytes);
            metrics.peak_live_bytes = metrics.peak_live_bytes.max(metrics.live_bytes);
        }
        counters.set(Some(metrics));
    });
}

// SAFETY: Every method delegates directly to `std::alloc::System` with identical
// arguments and preconditions; `const`-initialized TLS updates never allocate or unwind.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(0, Some(layout.size()));
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout invariants.
        unsafe { SYSTEM.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record(layout.size(), None);
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` layout invariants.
        unsafe { SYSTEM.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record(layout.size(), Some(new_size));
        // SAFETY: Caller upholds `GlobalAlloc::realloc` layout invariants.
        unsafe { SYSTEM.realloc(ptr, layout, new_size) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(0, Some(layout.size()));
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout invariants.
        unsafe { SYSTEM.alloc_zeroed(layout) }
    }
}

pub struct CountGuard;

impl CountGuard {
    pub fn start() -> Self {
        COUNTERS.set(Some(AllocationMetrics::ZERO));
        Self
    }

    pub fn metrics(&self) -> AllocationMetrics {
        COUNTERS.get().unwrap_or(AllocationMetrics::ZERO)
    }
}

impl Drop for CountGuard {
    fn drop(&mut self) {
        COUNTERS.set(None);
    }
}

pub fn oxlint_options() -> PluginOptions {
    let mut options = PluginOptions {
        compilation_mode: CompilationMode::Infer,
        output_mode: Some(CompilerOutputMode::Lint),
        lint_skip_reactive_scope_passes: true,
        ..PluginOptions::default()
    };
    options.environment.validate_hooks_usage = true;
    options.environment.validate_exhaustive_memoization_dependencies = true;
    options.environment.validate_exhaustive_effect_dependencies = ExhaustiveEffectDepsMode::All;
    options.environment.validate_ref_access_during_render = true;
    options.environment.validate_no_set_state_in_render = true;
    options.environment.validate_no_set_state_in_effects = true;
    options.environment.validate_no_jsx_in_try_statements = true;
    options.environment.validate_no_impure_functions_in_render = true;
    options.environment.validate_static_components = true;
    options.environment.validate_no_freezing_known_mutable_functions = true;
    options.environment.validate_no_void_use_memo = true;
    options.environment.validate_no_derived_computations_in_effects = true;
    options
}

/// Initialize lazy statics outside the measured section.
pub fn warm_up_statics() {
    static WARMUP: Once = Once::new();
    WARMUP.call_once(|| {
        let allocator = Allocator::new_in_parent(&SYSTEM);
        let source = "export function Warmup(props: any) { const x = { a: props.a }; return <div>{x.a}</div>; }";
        let parsed =
            Source::from_str(source, SourceType::tsx().with_module(true), &allocator).parse();
        let semantic =
            SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
        let _ = compile(&parsed.program, &semantic, &allocator, PluginOptions::default());
        let _ = lint(&parsed.program, &semantic, &allocator, oxlint_options());
    });
}

pub fn measure_compile(
    source: &str,
    source_type: SourceType,
    options: PluginOptions,
) -> AllocationMetrics {
    warm_up_statics();
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "fixture must parse: {:?}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let guard = CountGuard::start();
    let result = compile(&parsed.program, &semantic, &allocator, options);
    let metrics = guard.metrics();
    drop(guard);
    match result {
        CompileResult::Success { output: Some(_), diagnostics } if diagnostics.is_empty() => {}
        CompileResult::Success { diagnostics, .. } | CompileResult::Fatal { diagnostics } => {
            panic!("fixture did not compile cleanly: {diagnostics:?}")
        }
    }
    metrics
}

#[expect(clippy::cast_precision_loss)]
pub fn ratio(large: usize, small: usize) -> f64 {
    (large as f64) / (small.max(1) as f64)
}
