//! Allocation-bound and large-file threshold tests for `oxc_react_compiler`
//! discovery bailout and SIMD non-JSX hook prefiltering.
//!
//! Uses a test-only `#[global_allocator]` with Oxc's bump `Allocator` backed
//! directly by `std::alloc::System` so arena chunk growth never pollutes heap
//! counts. Assertions use deterministic allocation counts rather than wall-clock
//! timers.

use std::fmt::Write as _;

use oxc_allocator::Allocator;
use oxc_parser::Source;
use oxc_react_compiler::{CompilationMode, CompileResult, PluginOptions, compile, lint};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

use super::allocator::{CountGuard, SYSTEM, oxlint_options, warm_up_statics};

#[derive(Debug, Clone, Copy)]
struct BailoutMetrics {
    heap_ops: usize,
    heap_bytes: usize,
    arena_delta_bytes: usize,
}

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

fn measure_lint(source: &str, source_type: SourceType, options: PluginOptions) -> BailoutMetrics {
    warm_up_statics();
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "fixture must parse cleanly: {:?}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;

    let arena_before = allocator.used_bytes();
    let (result, metrics) = {
        let guard = CountGuard::start();
        let result = lint(&parsed.program, &semantic, &allocator, options);
        (result, guard.metrics())
    };
    let arena_delta_bytes = allocator.used_bytes().saturating_sub(arena_before);
    assert!(!result.fatal, "lint unexpectedly fatal: {:?}", result.diagnostics);

    BailoutMetrics { heap_ops: metrics.heap_ops, heap_bytes: metrics.heap_bytes, arena_delta_bytes }
}

fn measure_compile_bailout(
    source: &str,
    source_type: SourceType,
    options: PluginOptions,
) -> BailoutMetrics {
    warm_up_statics();
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "fixture must parse cleanly: {:?}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;

    let arena_before = allocator.used_bytes();
    let (result, metrics) = {
        let guard = CountGuard::start();
        let result = compile(&parsed.program, &semantic, &allocator, options);
        (result, guard.metrics())
    };
    let arena_delta_bytes = allocator.used_bytes().saturating_sub(arena_before);
    match result {
        CompileResult::Success { output: None, diagnostics } => {
            assert!(diagnostics.is_empty(), "unexpected diagnostics on bailout: {diagnostics:?}");
        }
        CompileResult::Success { output: Some(_), .. } => {
            panic!("non-React utility file unexpectedly rewrote");
        }
        CompileResult::Fatal { diagnostics } => {
            panic!("non-React utility file unexpectedly fatal: {diagnostics:?}");
        }
    }

    BailoutMetrics { heap_ops: metrics.heap_ops, heap_bytes: metrics.heap_bytes, arena_delta_bytes }
}

#[test]
fn perf_non_react_lint_bailout_zero_allocs() {
    let st = SourceType::ts().with_module(true);
    let metrics = measure_lint(&gen_non_react_utility_file(200), st, oxlint_options());
    assert!(
        metrics.heap_ops == 0 && metrics.heap_bytes == 0 && metrics.arena_delta_bytes == 0,
        "non-React lint() bailout allocated {} heap ops ({} bytes) and {} caller-arena bytes (expected 0)",
        metrics.heap_ops,
        metrics.heap_bytes,
        metrics.arena_delta_bytes,
    );
}

#[test]
fn perf_non_react_compile_bailout_zero_allocs() {
    let st = SourceType::ts().with_module(true);
    let opts =
        PluginOptions { compilation_mode: CompilationMode::Infer, ..PluginOptions::default() };
    let metrics = measure_compile_bailout(&gen_non_react_utility_file(200), st, opts);
    assert!(
        metrics.heap_ops == 0 && metrics.heap_bytes == 0 && metrics.arena_delta_bytes == 0,
        "non-React compile() bailout allocated {} heap ops ({} bytes) and {} caller-arena bytes (expected 0)",
        metrics.heap_ops,
        metrics.heap_bytes,
        metrics.arena_delta_bytes,
    );
}

#[test]
fn perf_large_non_jsx_hook_prefilter_above_threshold() {
    // Exceed the 16 KiB adaptive SIMD hook prefilter threshold with non-JSX TypeScript helpers.
    let mut padding = String::with_capacity(20 * 1024);
    for i in 0..400 {
        let _ =
            writeln!(padding, "export function Helper{i}(x: number): number {{ return x + {i}; }}");
    }
    assert!(padding.len() > 16 * 1024);

    let variants: &[(&str, &str, &str)] = &[
        (
            "comment_period",
            "// Initialize state.\n  React.useState(0);",
            "// Initialize state.\n  if (cond) { React.useState(0); }",
        ),
        (
            "comment_function",
            "// Call the hook function\n  useState(0);",
            "// Call the hook function\n  if (cond) { useState(0); }",
        ),
        (
            "comment_ns_member",
            "React // ns\n    .useState(0);",
            "if (cond) { React // ns\n    .useState(0); }",
        ),
        (
            "asi_trailing_decimal",
            "const x = 1.\n  React.useState(0);",
            "if (cond) { const x = 1.\n    React.useState(0); }",
        ),
        ("nbsp_before_hook", "\u{00A0}useState(0);", "if (cond) { \u{00A0}useState(0); }"),
    ];

    let st = SourceType::ts().with_module(true);
    for &(name, valid_call, cond_call) in variants {
        let compile_src = format!(
            "{padding}\nexport function useValid(x: number) {{\n  {valid_call}\n  const a = {{ x }};\n  return a;\n}}\n"
        );
        let allocator = Allocator::new_in_parent(&SYSTEM);
        let parsed = Source::from_str(&compile_src, st, &allocator).parse();
        assert!(parsed.diagnostics.is_empty(), "{name}: parse error: {:?}", parsed.diagnostics);
        let semantic =
            SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
        let compile_opts =
            PluginOptions { compilation_mode: CompilationMode::Infer, ..PluginOptions::default() };
        let res = compile(&parsed.program, &semantic, &allocator, compile_opts);
        assert!(
            matches!(res, CompileResult::Success { output: Some(_), .. }),
            "{name}: >16 KiB non-JSX hook must compile"
        );

        let lint_src =
            format!("{padding}\nexport function useBad(cond: boolean) {{\n  {cond_call}\n}}\n");
        let allocator2 = Allocator::new_in_parent(&SYSTEM);
        let parsed2 = Source::from_str(&lint_src, st, &allocator2).parse();
        assert!(parsed2.diagnostics.is_empty(), "{name}: parse error: {:?}", parsed2.diagnostics);
        let semantic2 =
            SemanticBuilder::new().with_build_nodes(true).build(&parsed2.program).semantic;
        let lint_res = lint(&parsed2.program, &semantic2, &allocator2, oxlint_options());
        assert!(
            !lint_res.diagnostics.is_empty(),
            "{name}: >16 KiB non-JSX conditional hook must report lint diagnostics"
        );
    }
}
