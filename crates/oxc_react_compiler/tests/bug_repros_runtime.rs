//! Fast (<1s) runtime-miscompilation regression tests for default-mode React Compiler bugs.

use cow_utils::CowUtils;
use oxc_allocator::Allocator;
use oxc_ast::ast::{BreakStatement, LabeledStatement, Statement, SwitchStatement};
use oxc_ast_visit::{Visit, walk};
use oxc_codegen::Codegen;
use oxc_parser::Source;
use oxc_react_compiler::{CompileResult, PluginOptions, compile};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::SourceType;
use rustc_hash::FxHashSet;

const SYNTHESIZED_GLOBALS: &[&str] = &["Symbol", "undefined", "Infinity", "NaN", "globalThis"];

struct CompiledProgram {
    code: String,
    new_unresolved_value_refs: Vec<String>,
}

fn compile_default_tsx(source: &str) -> CompiledProgram {
    let source_type = SourceType::tsx().with_module(true);
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "test input failed to parse: {:?}", parsed.diagnostics);
    let mut program = parsed.program;

    let (orig_unresolved, output, diagnostics) = {
        let sem_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        assert!(
            sem_ret.diagnostics.is_empty(),
            "test input had semantic errors: {:?}",
            sem_ret.diagnostics
        );
        let orig_unresolved = collect_unresolved_value_refs(&sem_ret.semantic);
        match compile(&program, &sem_ret.semantic, &allocator, PluginOptions::default()) {
            CompileResult::Success { output, diagnostics } => {
                (orig_unresolved, output, diagnostics)
            }
            CompileResult::Fatal { diagnostics } => {
                panic!("unexpected fatal compile diagnostics: {diagnostics:?}");
            }
        }
    };

    assert!(diagnostics.is_empty(), "unexpected compile diagnostics: {diagnostics:?}");
    let output = output.expect("expected compiler to rewrite component");
    output.transform(&mut program);
    let code = Codegen::new().build(&program).code;

    let reparse_alloc = Allocator::default();
    let reparsed = Source::from_str(&code, source_type, &reparse_alloc).parse();
    assert!(
        reparsed.diagnostics.is_empty(),
        "compiled output failed to re-parse: {:?}\n{code}",
        reparsed.diagnostics
    );
    let post_sem = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .with_build_nodes(true)
        .build(&reparsed.program);
    assert!(
        post_sem.diagnostics.is_empty(),
        "compiled output had semantic errors: {:?}\n{code}",
        post_sem.diagnostics
    );

    let post_unresolved = collect_unresolved_value_refs(&post_sem.semantic);
    let mut new_unresolved: Vec<String> = post_unresolved
        .into_iter()
        .filter(|name| {
            !orig_unresolved.contains(name) && !SYNTHESIZED_GLOBALS.contains(&name.as_str())
        })
        .collect();
    new_unresolved.sort();

    CompiledProgram { code, new_unresolved_value_refs: new_unresolved }
}

fn collect_unresolved_value_refs(semantic: &Semantic<'_>) -> FxHashSet<String> {
    let mut out = FxHashSet::default();
    let scoping = semantic.scoping();
    for (name, ref_ids) in scoping.root_unresolved_references() {
        let has_value = ref_ids.iter().any(|&ref_id| {
            let flags = scoping.get_reference(ref_id).flags();
            !flags.is_type() && !flags.is_value_as_type()
        });
        if has_value {
            out.insert(name.as_str().to_owned());
        }
    }
    out
}

/// Stateful `/g` and `/y` `RegExpLiteral`s must not be typed as immutable
/// primitives and cached once behind `react.memo_cache_sentinel` across renders.
#[test]
#[should_panic(expected = "stateful /g or /y RegExpLiteral must not be cached across renders")]
fn stateful_regexp_not_cached_across_renders() {
    let global_exec = r#"
export function Component({ str }: { str: string }) {
  const re = /(\d+)/g;
  const m = re.exec(str);
  return <div>{m ? m[1] : "none"}:{re.lastIndex}</div>;
}
"#;
    let sticky_exec = r#"
export function Component({ str }: { str: string }) {
  const re = /(\d+)/y;
  const m = re.exec(str);
  return <div>{m ? m[1] : "none"}:{re.lastIndex}</div>;
}
"#;
    for (label, src) in [("global /g", global_exec), ("sticky /y", sticky_exec)] {
        let compiled = compile_default_tsx(src);
        assert!(
            !compiled.code.contains("react.memo_cache_sentinel"),
            "stateful /g or /y RegExpLiteral must not be cached across renders ({label}):\n{}",
            compiled.code
        );
    }

    // Non-stateful regex literals remain immutable and mount-cached.
    let stateless = r#"
export function Component({ str }: { str: string }) {
  const re = /(\d+)/i;
  const m = re.exec(str);
  return <div>{m ? m[1] : "none"}</div>;
}
"#;
    let compiled_stateless = compile_default_tsx(stateless);
    assert!(
        compiled_stateless.code.contains("react.memo_cache_sentinel"),
        "non-stateful /i RegExpLiteral should remain mount-cached:\n{}",
        compiled_stateless.code
    );
}

/// Inline `InstructionKind::Reassign` with a promoted temporary
/// lvalue must declare its temporary and preserve assignment-before-read ordering.
#[test]
#[should_panic(expected = "inline reassign must have zero newly unresolved references")]
fn inline_reassign_promoted_temp() {
    let src = r"
export function Component({ pos }: { pos: number }) {
  let start;
  const obj = {
    start: (start = pos + 1),
    range: [start],
  };
  return <div data={obj} />;
}
";
    let compiled = compile_default_tsx(src);
    assert!(
        compiled.new_unresolved_value_refs.is_empty(),
        "inline reassign must have zero newly unresolved references, got {:?}:\n{}",
        compiled.new_unresolved_value_refs,
        compiled.code
    );
    let assign_idx = compiled
        .code
        .find("start = pos + 1")
        .expect("expected `start = pos + 1` in compiled output");
    let array_idx = compiled.code.find("[start]").expect("expected `[start]` in compiled output");
    assert!(
        assign_idx < array_idx,
        "side effect `start = pos + 1` must execute before `[start]`:\n{}",
        compiled.code
    );
}

/// A variable declared inside a reactive scope and reassigned
/// outside that scope must be hoisted in `scope.declarations`.
#[test]
#[should_panic(
    expected = "reassigned scope declaration must have zero newly unresolved references"
)]
fn scope_decl_reassigned_outside_scope() {
    let src = r"
export function Component({ a = 1, b, ...rest }: any) {
  function Inner() {
    return <span />;
  }
  if (Inner) throw () => a;
  return <span {...rest}>{(b = Inner ? 0 : Inner, null && rest)}</span>;
}
";
    let compiled = compile_default_tsx(src);
    assert!(
        compiled.new_unresolved_value_refs.is_empty(),
        "reassigned scope declaration must have zero newly unresolved references, got {:?}:\n{}",
        compiled.new_unresolved_value_refs,
        compiled.code
    );
}

/// An unconsumed `LoadLocal` / `LoadContext` deferred in
/// `temporaries` must still register its source binding in `scope.declarations`.
#[test]
#[should_panic(expected = "unconsumed load temporary must have zero newly unresolved references")]
fn scope_decl_unconsumed_temp_load() {
    let src = r#"
import { useEffect, useState } from "react";
export function Component({ a, d = 0, items = [] }: any = {}) {
  const [st] = useState((d = a, items));
  useEffect(() => {
    d;
  }, []);
  return <div>{st}</div>;
}
"#;
    let compiled = compile_default_tsx(src);
    assert!(
        compiled.new_unresolved_value_refs.is_empty(),
        "unconsumed load temporary must have zero newly unresolved references, got {:?}:\n{}",
        compiled.new_unresolved_value_refs,
        compiled.code
    );
}

/// Parenthesized and TS non-null method callees must lower to `MethodCall`
/// and track the receiver (`props.items`), not the prototype method (`props.items.join`).
#[test]
#[should_panic(expected = "method callee must track receiver `props.items` as dependency")]
fn paren_and_nonnull_method_callee_tracks_receiver_dep() {
    let cases = [
        (
            "parenthesized",
            r#"
export function Component(props: { items: string[] }) {
  const text = (props.items.join)(",");
  return <div>{text}</div>;
}
"#,
        ),
        (
            "non-null",
            r#"
export function Component(props: { items: string[] }) {
  const text = props.items.join!(",");
  return <div>{text}</div>;
}
"#,
        ),
        (
            "optional-parenthesized",
            r#"
export function Component(props: { items: string[] }) {
  const text = (props.items.join)?.(",");
  return <div>{text}</div>;
}
"#,
        ),
    ];

    for (label, src) in cases {
        let compiled = compile_default_tsx(src);
        assert!(
            !compiled.code.contains("!== props.items.join"),
            "method callee must track receiver `props.items` as dependency ({label}):\n{}",
            compiled.code
        );
        assert!(
            compiled.code.contains("!== props.items"),
            "method callee must track receiver `props.items` as dependency ({label}):\n{}",
            compiled.code
        );
    }
}

/// Upstream #37995: Constant propagation must preserve `+0` vs `-0`
/// across `Phi` nodes and emit `-0` explicitly in codegen.
#[test]
#[should_panic(expected = "signed zero phi must not collapse +0 and -0")]
fn signed_zero_phi_not_collapsed() {
    let ternary_src = r"
export function Component({ neg }: { neg: boolean }) {
  const z = neg ? -0 : 0;
  return <div>{String(1 / z)}:{String(Object.is(z, -0))}</div>;
}
";
    let compiled = compile_default_tsx(ternary_src);
    assert!(
        !compiled.code.contains("Infinity") && !compiled.code.contains("Object.is(-0, -0)"),
        "signed zero phi must not collapse +0 and -0:\n{}",
        compiled.code
    );

    let if_else_src = r"
export function Component({ condition }: { condition: boolean }) {
  let value;
  if (condition) {
    value = 0;
  } else {
    value = -0;
  }
  return <div>{1 / value}</div>;
}
";
    let compiled_if = compile_default_tsx(if_else_src);
    assert!(
        !compiled_if.code.contains("Infinity"),
        "signed zero phi must not collapse +0 and -0 in if/else:\n{}",
        compiled_if.code
    );
}

/// Upstream #38546: Labeled `break loop;` out of a loop from inside a
/// `switch` (with or without reachable switch fallthrough) must keep its loop label.
#[test]
#[should_panic(expected = "labeled break from switch must retain enclosing loop label")]
fn labeled_break_from_switch_preserves_loop_label() {
    let with_fallthrough = r#"
export function Component({ nums }: { nums: number[] }) {
  const out: number[] = [];
  let i = 0;
  loop: while (i < nums.length) {
    const n = nums[i++];
    switch (n) {
      case 0:
        break loop;
      case 1:
        out.push(10);
        break;
      default:
        out.push(n);
    }
    out.push(99);
  }
  return <div>{out.join(",")}</div>;
}
"#;
    let no_fallthrough = r#"
export function Component({ items }: { items: string[] }) {
  const log: string[] = [];
  loop: for (const item of items) {
    switch (item) {
      case "stop":
        break loop;
      default:
        log.push(item);
        break loop;
    }
  }
  return <div>{log.join(",")}</div>;
}
"#;

    for (label, src) in [("with-fallthrough", with_fallthrough), ("no-fallthrough", no_fallthrough)]
    {
        let compiled = compile_default_tsx(src);
        let alloc = Allocator::default();
        let parsed =
            Source::from_str(&compiled.code, SourceType::tsx().with_module(true), &alloc).parse();
        assert!(parsed.diagnostics.is_empty());

        struct LoopBreakInSwitchChecker {
            loop_labels: Vec<String>,
            in_switch: bool,
            found_labeled_loop_break_in_switch: bool,
        }

        impl<'a> Visit<'a> for LoopBreakInSwitchChecker {
            fn visit_labeled_statement(&mut self, it: &LabeledStatement<'a>) {
                let is_loop = matches!(
                    it.body,
                    Statement::WhileStatement(_)
                        | Statement::DoWhileStatement(_)
                        | Statement::ForStatement(_)
                        | Statement::ForInStatement(_)
                        | Statement::ForOfStatement(_)
                );
                if is_loop {
                    self.loop_labels.push(it.label.name.as_str().to_owned());
                }
                walk::walk_labeled_statement(self, it);
                if is_loop {
                    self.loop_labels.pop();
                }
            }

            fn visit_switch_statement(&mut self, it: &SwitchStatement<'a>) {
                let prev = self.in_switch;
                self.in_switch = true;
                walk::walk_switch_statement(self, it);
                self.in_switch = prev;
            }

            fn visit_break_statement(&mut self, it: &BreakStatement<'a>) {
                if self.in_switch
                    && let Some(label) = &it.label
                    && self.loop_labels.iter().any(|l| l == label.name.as_str())
                {
                    self.found_labeled_loop_break_in_switch = true;
                }
            }
        }

        let mut checker = LoopBreakInSwitchChecker {
            loop_labels: Vec::new(),
            in_switch: false,
            found_labeled_loop_break_in_switch: false,
        };
        checker.visit_program(&parsed.program);
        assert!(
            checker.found_labeled_loop_break_in_switch,
            "labeled break from switch must retain enclosing loop label ({label}):\n{}",
            compiled.code
        );
    }
}

/// Upstream #38549: When `Symbol` is shadowed in scope, sentinel lookups
/// must emit `globalThis.Symbol.for(...)` instead of unqualified `Symbol.for(...)`,
/// while unshadowed components keep unqualified `Symbol.for(...)`.
#[test]
#[should_panic(expected = "shadowed Symbol must emit globalThis.Symbol.for")]
fn shadowed_symbol_uses_globalthis() {
    let module_shadowed = r#"
const Symbol = { for: (_s: string) => "FAKE_SENTINEL" };
export function Component({ cond, a }: { cond: boolean; a: number }) {
  const items: number[] = [];
  if (cond) {
    items.push(a);
    return <b>{items}</b>;
  }
  const staticEl = <span>static</span>;
  return <div>{staticEl}|{Symbol.for("x")}|{a}</div>;
}
"#;
    let compiled = compile_default_tsx(module_shadowed);
    assert!(
        compiled.code.contains(r#"globalThis.Symbol.for("react.memo_cache_sentinel")"#),
        "shadowed Symbol must emit globalThis.Symbol.for for memo cache sentinel:\n{}",
        compiled.code
    );
    assert!(
        compiled.code.contains(r#"globalThis.Symbol.for("react.early_return_sentinel")"#),
        "shadowed Symbol must emit globalThis.Symbol.for for early return sentinel:\n{}",
        compiled.code
    );
    let stripped = compiled.code.cow_replace("globalThis.Symbol.for(", "");
    assert!(
        !stripped.contains("Symbol.for(\"react."),
        "shadowed Symbol must not emit unqualified Symbol.for for compiler sentinels:\n{}",
        compiled.code
    );

    let prop_shadowed = r"
export function Component({ Symbol, text }: { Symbol: string; text: string }) {
  return <div><span>static</span>{Symbol}:{text}</div>;
}
";
    let compiled_prop = compile_default_tsx(prop_shadowed);
    assert!(
        compiled_prop.code.contains(r#"globalThis.Symbol.for("react.memo_cache_sentinel")"#),
        "shadowed Symbol must emit globalThis.Symbol.for for shadowed prop:\n{}",
        compiled_prop.code
    );

    // Unshadowed control must keep unqualified `Symbol.for(...)`.
    let unshadowed = r"
export function Component({ text }: { text: string }) {
  return <div><span>static</span>{text}</div>;
}
";
    let compiled_unshadowed = compile_default_tsx(unshadowed);
    assert!(
        compiled_unshadowed.code.contains(r#"Symbol.for("react.memo_cache_sentinel")"#)
            && !compiled_unshadowed.code.contains("globalThis.Symbol.for("),
        "unshadowed Symbol should keep unqualified Symbol.for:\n{}",
        compiled_unshadowed.code
    );
}
