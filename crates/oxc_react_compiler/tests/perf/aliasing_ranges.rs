//! Deterministic performance regression tests for linearized aliasing effects,
//! async callable contexts, and aliasing range inference.
//!
//! Each test measures system-heap allocation counts and byte totals via a
//! test-only `#[global_allocator]` with Oxc's bump `Allocator` backed directly
//! by `std::alloc::System` so arena chunk growth never pollutes heap counts.
//! Because zero wall-clock timers are used in assertions, these checks are
//! deterministic across debug/release builds and loaded CI runners.

use std::fmt::Write as _;

use oxc_react_compiler::PluginOptions;
use oxc_span::SourceType;

use super::allocator::{measure_compile, ratio};

/// Component with `n` pre-loop objects and `n / 2` sequential `for` loops with
/// loop-carried reassignments and capturing callbacks, exercising abstract-state
/// scaling in `infer_mutation_aliasing_effects`.
fn gen_loop_mutations_callbacks(n: usize) -> String {
    let mut s = String::from("export function LoopComponent(props: any) {\n");
    for i in 0..n {
        let _ = writeln!(s, "  const cfg{i} = {{ k: {i}, v: props.base }};");
    }
    s.push_str("  let acc = 0;\n  const out: any[] = [];\n");
    let loops = (n / 2).max(2);
    for l in 0..loops {
        let idx = l % n;
        let _ = writeln!(
            s,
            "  for (let i{l} = 0; i{l} < props.limit; i{l}++) {{\n\
             \x20   if (i{l} % 2 === 0) {{\n\
             \x20     acc += cfg{idx}.k;\n\
             \x20     out.push({{ idx: i{l}, cfg: cfg{idx}, cb: () => cfg{idx}.v + acc }});\n\
             \x20   }} else {{\n\
             \x20     acc += 1;\n\
             \x20   }}\n\
             \x20 }}"
        );
    }
    s.push_str("  return <div>{out.length + acc}</div>;\n}\n");
    s
}

/// Component with `n` sibling `async` closures joined through SSA phi merges
/// alongside a synchronous nested context store (so `async_callable_contexts`
/// runs), exercising `O(N^3)` abstract-state cloning vs persistent `CowRadixTree`.
fn gen_sibling_async_closures(n: usize) -> String {
    let mut s = String::from("export function AsyncSiblings(props: any) {\n");
    s.push_str("  let seed = 0;\n  const init = () => { seed = props.init; };\n  init();\n");
    s.push_str("  let handler = async () => seed;\n");
    for i in 0..n {
        let _ = writeln!(
            s,
            "  const fn{i} = async () => {{\n\
             \x20   const r = await props.fetch({i});\n\
             \x20   return r + seed;\n\
             \x20 }};\n\
             \x20 if (props.c{i}) {{\n\
             \x20   handler = fn{i};\n\
             \x20 }}"
        );
    }
    s.push_str("  return <button onClick={handler}>{seed}</button>;\n}\n");
    s
}

/// Component with `n` chained aliasing objects and transitive mutations,
/// exercising BFS subsumption scaling in `infer_mutation_aliasing_ranges`.
fn gen_single_rich(n: usize) -> String {
    let mut s = String::from("import { useState } from \"react\";\n");
    s.push_str("export function RichComponent(props: any) {\n");
    s.push_str("  const [count, setCount] = useState(props.init ?? 0);\n");
    s.push_str("  const root = { prev: null as any, v: count };\n");
    for i in 0..n {
        let prev = if i == 0 { "root".to_owned() } else { format!("node{}", i - 1) };
        let _ = writeln!(s, "  const node{i} = {{ prev: {prev}, v: props.tag }};");
        let _ = writeln!(s, "  props.mutate(node{i});");
    }
    let _ = writeln!(s, "  const onClick = () => setCount(node{}.v);", n - 1);
    let _ = writeln!(s, "  return <button onClick={{onClick}}>{{node{}.v}}</button>;\n}}", n - 1);
    s
}

#[test]
fn perf_loop_mutations_aliasing_effects_linear_scaling() {
    let st = SourceType::tsx().with_module(true);
    let small = measure_compile(&gen_loop_mutations_callbacks(10), st, PluginOptions::default());
    let large = measure_compile(&gen_loop_mutations_callbacks(40), st, PluginOptions::default());
    let ops_r = ratio(large.heap_ops, small.heap_ops);
    let bytes_r = ratio(large.heap_bytes, small.heap_bytes);
    assert!(
        ops_r < 6.0 && bytes_r < 6.0,
        "loop_mutations scaling regression: ops={ops_r:.2}x ({} -> {} ops), bytes={bytes_r:.2}x ({} -> {} B) (expected < 6.0x)",
        small.heap_ops,
        large.heap_ops,
        small.heap_bytes,
        large.heap_bytes,
    );
}

#[test]
fn perf_sibling_async_closures_linear_scaling() {
    let st = SourceType::tsx().with_module(true);
    let small = measure_compile(&gen_sibling_async_closures(10), st, PluginOptions::default());
    let large = measure_compile(&gen_sibling_async_closures(40), st, PluginOptions::default());
    let ops_r = ratio(large.heap_ops, small.heap_ops);
    let bytes_r = ratio(large.heap_bytes, small.heap_bytes);
    assert!(
        ops_r < 6.0 && bytes_r < 6.0,
        "async_closures scaling regression: ops={ops_r:.2}x ({} -> {} ops), bytes={bytes_r:.2}x ({} -> {} B) (expected < 6.0x)",
        small.heap_ops,
        large.heap_ops,
        small.heap_bytes,
        large.heap_bytes,
    );
}

#[test]
fn perf_aliasing_ranges_chained_mutations_linear_scaling() {
    let st = SourceType::tsx().with_module(true);
    let small = measure_compile(&gen_single_rich(36), st, PluginOptions::default());
    let large = measure_compile(&gen_single_rich(144), st, PluginOptions::default());
    let ops_r = ratio(large.heap_ops, small.heap_ops);
    let bytes_r = ratio(large.heap_bytes, small.heap_bytes);
    assert!(
        ops_r < 6.0 && bytes_r < 6.0,
        "aliasing_ranges chained-mutations scaling regression: ops={ops_r:.2}x ({} -> {} ops), bytes={bytes_r:.2}x ({} -> {} B) (expected < 6.0x)",
        small.heap_ops,
        large.heap_ops,
        small.heap_bytes,
        large.heap_bytes,
    );
}
