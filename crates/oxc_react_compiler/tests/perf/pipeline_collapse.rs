//! Deterministic correctness and allocation regression tests for feature-gated
//! pipeline collapse, move-based RPO, and inline `SmallVec` HIR ID visitors.

use std::fmt::Write as _;

use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_parser::Source;
use oxc_react_compiler::{CompileResult, PluginOptions, compile, lint};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

use super::allocator::{CountGuard, SYSTEM, warm_up_statics};

fn oxlint_options() -> PluginOptions {
    let mut options = super::allocator::oxlint_options();
    options.environment.validate_no_capitalized_calls = Some(vec!["AllowedHelper".to_owned()]);
    options
}

fn run_compile_code(source: &str, options: PluginOptions) -> (Option<String>, Vec<String>, bool) {
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, SourceType::tsx().with_module(true), &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "parse failed: {:?}", parsed.diagnostics);
    let mut program = parsed.program;
    let res = {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        compile(&program, &semantic, &allocator, options)
    };
    match res {
        CompileResult::Success { output, diagnostics } => {
            let code = output.map(|out| {
                out.transform(&mut program);
                Codegen::new().build(&program).code
            });
            let msgs = diagnostics.iter().map(|d| d.message.to_string()).collect();
            (code, msgs, false)
        }
        CompileResult::Fatal { diagnostics } => {
            let msgs = diagnostics.iter().map(|d| d.message.to_string()).collect();
            (None, msgs, true)
        }
    }
}

fn run_lint_messages(source: &str, options: PluginOptions) -> Vec<String> {
    let allocator = Allocator::new_in_parent(&SYSTEM);
    let parsed = Source::from_str(source, SourceType::tsx().with_module(true), &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "parse failed: {:?}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let res = lint(&parsed.program, &semantic, &allocator, options);
    res.diagnostics.iter().map(|d| d.diagnostic.message.to_string()).collect()
}

#[test]
fn labeled_breaks_and_early_returns_preserve_rf_features() {
    let src = r"
export function LabeledComponent(props: any) {
  let out = 0;
  outer: {
    if (props.skip) {
      break outer;
    }
    if (props.early) {
      return <span>early</span>;
    }
    out = props.value + 1;
  }
  return <div>{out}</div>;
}
";
    let (code, diags, fatal) = run_compile_code(src, PluginOptions::default());
    assert!(!fatal, "unexpected fatal error: {diags:?}");
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    let code = code.expect("expected component to compile");
    assert!(code.contains("_c("), "expected memoized output, got:\n{code}");
    assert!(!code.contains("outer:"), "unused label should still be pruned:\n{code}");
}

#[test]
fn feature_gates_preserve_manual_memo_and_lint_validations() {
    let void_memo_src = r"
import { useMemo } from 'react';
export function VoidMemo(props: any) {
  useMemo(() => {
    console.log(props.x);
  }, [props.x]);
  return <div>{props.x}</div>;
}
";
    let msgs = run_lint_messages(void_memo_src, oxlint_options());
    assert!(!msgs.is_empty(), "useMemo returning void must still report a diagnostic");

    let aliased_memo_src = r"
import { useMemo as myMemo } from 'react';
export function AliasedMemo(props: any) {
  const val = myMemo(() => ({ a: props.x + 1 }), []);
  return <div>{val.a}</div>;
}
";
    let msgs = run_lint_messages(aliased_memo_src, oxlint_options());
    assert!(
        !msgs.is_empty(),
        "aliased useMemo with missing dependency must still trigger drop_manual_memoization + exhaustive deps"
    );

    let try_jsx_src = r"
export function TryJsx(props: any) {
  try {
    return <div>{props.a}</div>;
  } catch {
    return <span>fallback</span>;
  }
}
";
    let msgs = run_lint_messages(try_jsx_src, oxlint_options());
    assert!(!msgs.is_empty(), "JSX inside try must still be reported under lint");

    let cap_call_src = r"
export function CapCalls(props: any) {
  const okBuiltin = Array(props.n);
  const okAllowed = AllowedHelper(props.n);
  const bad = CustomWidget(props.n);
  return <div>{okBuiltin.length + okAllowed + bad}</div>;
}
";
    let msgs = run_lint_messages(cap_call_src, oxlint_options());
    assert_eq!(msgs.len(), 1, "expected exactly 1 capitalized-call diagnostic, got: {msgs:?}");
    assert!(
        msgs[0].contains("Capitalized") || msgs[0].contains("CustomWidget"),
        "unexpected diagnostic message: {msgs:?}"
    );
}

#[test]
fn feature_gates_preserve_reassigned_locals_and_params_in_closures() {
    let local_reassign = r"
export function LocalReassign(props: any) {
  let x = props.a;
  const onClick = () => {
    x = 2;
  };
  return <button onClick={onClick}>{x}</button>;
}
";
    let msgs = run_lint_messages(local_reassign, oxlint_options());
    assert!(!msgs.is_empty(), "reassigned local in closure must still be flagged");

    let param_reassign = r"
export function ParamReassign(props: any) {
  const onClick = () => {
    props = { a: 1 };
  };
  return <button onClick={onClick}>{props.a}</button>;
}
";
    let msgs = run_lint_messages(param_reassign, oxlint_options());
    assert!(!msgs.is_empty(), "reassigned parameter in closure must still be flagged");
}

#[test]
fn iife_inlining_and_unreachable_hoisted_fn_rpo_stay_sound() {
    let iife_src = r"
export function WithIife(props: any) {
  const items = (() => {
    const arr = [];
    for (let i = 0; i < props.n; i++) {
      arr.push(i + props.base);
    }
    return arr;
  })();
  return <div>{items.length}</div>;
}
";
    let (code, diags, fatal) = run_compile_code(iife_src, PluginOptions::default());
    assert!(!fatal, "unexpected fatal error: {diags:?}");
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    assert!(code.is_some(), "IIFE component should compile cleanly");

    let unreachable_fn_src = r"
export function UnreachableHoisted(props: any) {
  return <div>{helper(props.a)}</div>;
  function helper(v: any) {
    return v + 1;
  }
}
";
    let (_code, diags, _fatal) = run_compile_code(unreachable_fn_src, PluginOptions::default());
    assert!(
        !diags.is_empty(),
        "unreachable block containing hoisted function must still report Todo diagnostic"
    );
}

#[test]
fn feature_gated_pipeline_and_smallvec_visitors_bound_heap_allocations() {
    warm_up_statics();

    // 25 simple pure components without hooks, loops, try, labels, or manual memo.
    // Measured on upstream/main (debug): lint = 7,777 ops, compile = 20,414 ops
    // (including 25 GlobalRegistry allow-list HashSet<String> copies and heap-allocated
    // HIR identifier visitor Vecs). With feature gating + SmallVec visitors + zero-alloc
    // validate_no_capitalized_calls: lint = 4,577 ops (-41%), compile = 14,264 ops (-30%).
    let mut src = String::new();
    for i in 0..25 {
        let _ = writeln!(
            src,
            "export function SimpleCard{i}(props: any) {{\n  const item = {{ id: {i}, label: props.label }};\n  return <div data-id={{item.id}}>{{item.label}}</div>;\n}}"
        );
    }

    let lint_allocator = Allocator::new_in_parent(&SYSTEM);
    let lint_parsed =
        Source::from_str(&src, SourceType::tsx().with_module(true), &lint_allocator).parse();
    assert!(lint_parsed.diagnostics.is_empty());
    let lint_semantic =
        SemanticBuilder::new().with_build_nodes(true).build(&lint_parsed.program).semantic;
    let opts = oxlint_options();

    let lint_ops = {
        let guard = CountGuard::start();
        let res = lint(&lint_parsed.program, &lint_semantic, &lint_allocator, opts);
        assert!(!res.fatal && res.diagnostics.is_empty());
        guard.metrics().heap_ops
    };

    assert!(
        lint_ops < 6_000,
        "expected feature-gated lint + SmallVec visitors to use < 6,000 heap ops on 25 simple components, got {lint_ops}"
    );

    let compile_allocator = Allocator::new_in_parent(&SYSTEM);
    let compile_parsed =
        Source::from_str(&src, SourceType::tsx().with_module(true), &compile_allocator).parse();
    assert!(compile_parsed.diagnostics.is_empty());
    let compile_semantic =
        SemanticBuilder::new().with_build_nodes(true).build(&compile_parsed.program).semantic;

    let compile_ops = {
        let guard = CountGuard::start();
        let res = compile(
            &compile_parsed.program,
            &compile_semantic,
            &compile_allocator,
            PluginOptions::default(),
        );
        assert!(matches!(res, CompileResult::Success { output: Some(_), .. }));
        guard.metrics().heap_ops
    };

    assert!(
        compile_ops < 16_500,
        "expected feature-gated compile + SmallVec visitors to use < 16,500 heap ops on 25 simple components, got {compile_ops}"
    );
}
