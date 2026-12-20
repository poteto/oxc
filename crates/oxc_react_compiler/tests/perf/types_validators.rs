//! Deterministic allocation-count regression tests for type inference,
//! IIFE inlining, and memo/ref/setState validators.
//!
//! Guards against superlinear allocation growth in `infer_types` on deep chained
//! ternary expressions without relying on wall-clock timers.

use std::fmt::Write as _;

use oxc_react_compiler::PluginOptions;
use oxc_span::SourceType;

use super::allocator::{measure_compile, ratio};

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
fn perf_deep_ternary_linear_type_inference_scaling() {
    let st = SourceType::tsx().with_module(true);

    let tern_10 = measure_compile(&gen_deep_ternary(10), st, PluginOptions::default());
    let tern_40 = measure_compile(&gen_deep_ternary(40), st, PluginOptions::default());
    let ops_r_40 = ratio(tern_40.heap_ops, tern_10.heap_ops);

    let tern_120 = measure_compile(&gen_deep_ternary(120), st, PluginOptions::default());
    let ops_r_120 = ratio(tern_120.heap_ops, tern_40.heap_ops);

    assert!(
        ops_r_40 < 6.0,
        "deep_ternary 10 -> 40 (4x depth) heap-ops scaling exceeded linear bound: {ops_r_40:.2}x ({} -> {} ops, {} -> {} B; expected < 6.0x)",
        tern_10.heap_ops,
        tern_40.heap_ops,
        tern_10.heap_bytes,
        tern_40.heap_bytes,
    );
    assert!(
        ops_r_120 < 4.5 && tern_120.heap_ops < 120_000,
        "deep_ternary 40 -> 120 (3x depth) heap-ops scaling exceeded linear bound: {ops_r_120:.2}x ({} -> {} ops, {} -> {} B; expected < 4.5x and < 120,000 ops)",
        tern_40.heap_ops,
        tern_120.heap_ops,
        tern_40.heap_bytes,
        tern_120.heap_bytes,
    );
}
