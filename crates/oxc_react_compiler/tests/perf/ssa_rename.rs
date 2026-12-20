//! Deterministic allocation-count regression tests for `enter_ssa` and `rename_variables`.
//!
//! Guards against `O(2^N)` double recursion in `rename_variables` / `ReactiveFunctionVisitor`
//! on nested closures and `O(B^2)` dominator/predecessor walks in `enter_ssa` on long
//! sequential basic-block chains without relying on wall-clock timers.

use std::fmt::Write as _;

use oxc_react_compiler::{CompilationMode, PluginOptions};
use oxc_span::SourceType;

use super::allocator::{measure_compile, ratio};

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

fn gen_sequential_blocks(count: usize) -> String {
    let mut s = String::from("export function App({ label }: any) {\n  return (\n    <>\n");
    for i in 0..count {
        let _ = writeln!(s, "      <div data-id={{(label, {i})}} />");
    }
    s.push_str("    </>\n  );\n}\n");
    s
}

#[test]
fn perf_rename_variables_linear_in_nested_closures() {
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
    let source = include_str!("../../fixtures/cfg-many-sequential-blocks.js");
    let opts = PluginOptions { compilation_mode: CompilationMode::All, ..PluginOptions::default() };
    let metrics = measure_compile(source, SourceType::jsx(), opts);
    assert!(
        metrics.heap_ops < 250_000,
        "cfg-many-sequential-blocks.js heap allocs {} >= 250_000 ({} bytes)",
        metrics.heap_ops,
        metrics.heap_bytes,
    );
}
