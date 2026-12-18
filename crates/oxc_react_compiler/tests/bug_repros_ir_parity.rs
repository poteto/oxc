//! Fast (<1s) regression repros for React Compiler silent bypass, upstream
//! parity, silent IR corruption, lattice soundness, and determinism bugs.

use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, ErrorCategory, FunctionCompilationOutcome,
    FunctionCompilationOutcomeKind, LintResult, PanicThreshold, PluginOptions,
    compile_with_outcomes, lint,
};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

struct RunOutcome {
    changed: bool,
    fatal: bool,
    code: String,
    compile_diags: Vec<OxcDiagnostic>,
    outcomes: Vec<FunctionCompilationOutcome>,
    lint: LintResult,
}

impl RunOutcome {
    fn has_compile_category(&self, cat: ErrorCategory) -> bool {
        self.compile_diags.iter().any(|d| cat.matches(d))
    }

    fn compile_codes(&self) -> Vec<&str> {
        self.compile_diags.iter().filter_map(|d| d.code.number.as_deref()).collect()
    }
}

fn run_source(source: &str, source_type: SourceType, options: PluginOptions) -> RunOutcome {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "test source failed to parse: {:?}", parsed.diagnostics);
    let mut program = parsed.program;

    let mut outcomes = Vec::new();
    let (output, compile_diags, fatal, lint_res) = {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        let (output, compile_diags, fatal) = match compile_with_outcomes(
            &program,
            &semantic,
            &allocator,
            options.clone(),
            &mut outcomes,
        ) {
            CompileResult::Success { output, diagnostics } => (output, diagnostics, false),
            CompileResult::Fatal { diagnostics } => (None, diagnostics, true),
        };
        let lint_res = lint(&program, &semantic, &allocator, options);
        (output, compile_diags, fatal, lint_res)
    };

    let changed = output.is_some();
    if let Some(output) = output {
        output.transform(&mut program);
    }
    let code = Codegen::new().build(&program).code;

    RunOutcome {
        changed,
        fatal,
        code,
        compile_diags: compile_diags.into_vec(),
        outcomes,
        lint: lint_res,
    }
}

// =============================================================================
// Parenthesized hook callees hide components/hooks from infer discovery
// =============================================================================

#[test]
#[should_panic(expected = "expected compile Hooks diagnostic")]
fn parenthesized_hook_discovery() {
    let cases = [
        r#"
import { useState } from "react";
function Component(props) {
  if (props.cond) {
    (useState)(0);
  }
  return props.x;
}
"#,
        r#"
import React from "react";
function Component(props) {
  if (props.cond) {
    (React.useState)(0);
  }
  return props.x;
}
"#,
        r#"
import React from "react";
function Component(props) {
  if (props.cond) {
    ((React).useState)(0);
  }
  return props.x;
}
"#,
    ];

    for source in cases {
        let res = run_source(source, SourceType::tsx(), PluginOptions::default());
        assert!(
            res.has_compile_category(ErrorCategory::Hooks),
            "expected compile Hooks diagnostic for parenthesized hook call, got outcomes={:?} codes={:?}",
            res.outcomes,
            res.compile_codes()
        );
        assert!(
            res.lint.diagnostics.iter().any(|d| d.category == ErrorCategory::Hooks),
            "expected lint Hooks diagnostic for parenthesized hook call, got {:?}",
            res.lint.diagnostics
        );
    }
}

// =============================================================================
// Parenthesized member object in switch case triggers Todo bailout
// =============================================================================

#[test]
#[should_panic(expected = "expected clean compile for `case (Global).Prop:`")]
fn parenthesized_switch_case_reorderable() {
    let source = r#"
function Component(props) {
  switch (props.v) {
    case (Global).Prop:
      return <div>yes</div>;
    default:
      return <div>no</div>;
  }
}
"#;
    let res = run_source(source, SourceType::tsx(), PluginOptions::default());
    assert!(
        !res.fatal && res.changed && res.compile_diags.is_empty(),
        "expected clean compile for `case (Global).Prop:`, got fatal={} changed={} codes={:?}",
        res.fatal,
        res.changed,
        res.compile_codes()
    );
    assert!(
        res.outcomes.iter().any(|o| o.kind == FunctionCompilationOutcomeKind::Compiled),
        "expected Compiled outcome, got {:?}",
        res.outcomes
    );
}

// =============================================================================
// TypeScript `as` cast defeats prune_always_invalidating_scopes
// =============================================================================

#[test]
#[should_panic(expected = "expected always-invalidating scope behind `as any`")]
fn typecast_always_invalidating_scope() {
    let source = r#"
import { useState } from "react";
function Component(props: any) {
  const x = [] as any;
  useState(0);
  x.push(props.v);
  return <div>{[x]}</div>;
}
"#;
    let res = run_source(source, SourceType::tsx(), PluginOptions::default());
    assert!(
        !res.fatal && res.compile_diags.is_empty(),
        "expected clean compile, got fatal={} codes={:?}",
        res.fatal,
        res.compile_codes()
    );
    let slots = res.outcomes.first().and_then(|o| o.memo_slots);
    assert_eq!(
        slots,
        Some(0),
        "expected always-invalidating scope behind `as any` to be pruned to 0 slots, got {slots:?}\n{}",
        res.code
    );
}

// =============================================================================
// Incomplete constant_propagation loop-header phi fixpoint
// =============================================================================

#[test]
#[should_panic(expected = "expected loop-header phi to fold `someGlobal`")]
fn const_prop_loop_phi_fixpoint() {
    let source = r#"
import { useEffect, useState } from "react";
let someGlobal = { value: null };
function Component() {
  const [state, setState] = useState(someGlobal);
  let x = someGlobal;
  while (x == null) {
    x = someGlobal;
  }
  const y = x;
  useEffect(() => {
    y.value = "hello";
  });
  useEffect(() => {
    setState(someGlobal.value);
  }, [someGlobal]);
  return <div>{String(state)}</div>;
}
"#;
    let res = run_source(source, SourceType::tsx(), PluginOptions::default());
    assert!(
        !res.fatal && res.compile_diags.is_empty(),
        "expected clean compile, got codes={:?}",
        res.compile_codes()
    );
    let slots = res.outcomes.first().and_then(|o| o.memo_slots);
    assert_eq!(
        slots,
        Some(4),
        "expected loop-header phi to fold `someGlobal` in fixpoint (4 slots, outlined callback), got {slots:?}\n{}",
        res.code
    );
}

// =============================================================================
// Missing Web Observer globals & NewExpression ref validation parity
// =============================================================================

#[test]
#[should_panic(expected = "should allow deferred ref access in callback")]
fn web_observer_globals() {
    let mut opts = PluginOptions {
        compilation_mode: CompilationMode::All,
        panic_threshold: PanicThreshold::AllErrors,
        ..PluginOptions::default()
    };
    opts.environment.validate_ref_access_during_render = true;

    let valid_cases = [
        ("IntersectionObserver", "new IntersectionObserver(() => ref.current)"),
        ("IntersectionObserverWithOptions", "new IntersectionObserver(() => ref.current, opts)"),
        ("MutationObserver", "new MutationObserver(() => ref.current)"),
        ("PerformanceObserver", "new PerformanceObserver(() => ref.current)"),
        ("ReportingObserver", "new ReportingObserver(() => ref.current)"),
        ("ReportingObserverWithOptions", "new ReportingObserver(() => ref.current, opts)"),
        ("ResizeObserver", "new ResizeObserver(() => ref.current)"),
    ];

    for (name, expr) in valid_cases {
        let source = format!(
            "import {{ useRef }} from \"react\";\nfunction useObserver(opts) {{\n  const ref = useRef(null);\n  return {expr};\n}}\n"
        );
        let res = run_source(&source, SourceType::tsx(), opts.clone());
        assert!(
            !res.fatal && res.compile_diags.is_empty(),
            "{name} should allow deferred ref access in callback, got fatal={} codes={:?}",
            res.fatal,
            res.compile_codes()
        );
    }

    // Shadowed observer parameter and unknown constructors must still reject ref access.
    let shadowed = r#"
import { useRef } from "react";
function useObserver(IntersectionObserver) {
  const ref = useRef(null);
  return new IntersectionObserver(() => ref.current);
}
"#;
    let shadowed_res = run_source(shadowed, SourceType::tsx(), opts.clone());
    assert!(
        shadowed_res.has_compile_category(ErrorCategory::Refs),
        "shadowed IntersectionObserver should still reject ref access, got {:?}",
        shadowed_res.compile_codes()
    );

    let unknown_ctor = r#"
import { useRef } from "react";
function Component({ Observer }) {
  const ref = useRef(null);
  return new Observer(ref);
}
"#;
    let unknown_res = run_source(unknown_ctor, SourceType::tsx(), opts);
    assert!(
        unknown_res.has_compile_category(ErrorCategory::Refs),
        "unknown constructor receiving ref should reject ref access, got {:?}",
        unknown_res.compile_codes()
    );
}

// =============================================================================
// prune_unused_labels_hir leaves deleted BlockId keys in phi.operands
// =============================================================================

#[cfg(feature = "verify_ir")]
#[test]
#[should_panic(expected = "expected zero IR violations on labeled block before phi join")]
fn prune_unused_labels_hir_stale_phi() {
    use oxc_react_compiler::{VerifyOptions, compile_and_verify};

    let source = r#"
function Component({ cond, a, b }) {
  let x = 0;
  if (cond) {
    lbl: {
      x = a;
    }
  } else {
    x = b;
  }
  return <div>{x}</div>;
}
"#;
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, SourceType::tsx(), &allocator).parse();
    assert!(parsed.diagnostics.is_empty());
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let (_result, violations) = compile_and_verify(
        &parsed.program,
        &semantic,
        &allocator,
        PluginOptions::default(),
        VerifyOptions::selective(),
    );
    assert!(
        violations.is_empty(),
        "expected zero IR violations on labeled block before phi join, got:\n{}",
        violations.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
    );
}

// =============================================================================
// join_ref_access_types non-associativity & operand-order dependence
// =============================================================================

#[test]
#[should_panic(expected = "join_ref_access_types must be associative")]
fn ref_access_lattice_associativity() {
    let mut opts = PluginOptions::default();
    opts.environment.validate_ref_access_during_render = true;

    // Identical 3 branches `{Nullable, Guard(2), Guard(1)}` in two groupings:
    // - Order A: join(join(Nullable, Guard(2)), Guard(1)) = join(None, Guard(1)) = Guard(1),
    //   which falsely marks `ref1.current = 1` as guarded (2 Refs diagnostics instead of 3).
    // - Order B: join(join(Guard(1), Guard(2)), Nullable) = join(None, Nullable) = Nullable,
    //   which rejects `ref1.current = 1` (3 Refs diagnostics).
    let order_a = r#"
import { useRef } from "react";
function Component({ a, b }) {
  const ref1 = useRef(null);
  const ref2 = useRef(null);
  if (a ? (b ? null : ref2.current == null) : ref1.current == null) {
    ref1.current = 1;
  }
  return <div />;
}
"#;

    let order_b = r#"
import { useRef } from "react";
function Component({ a, b }) {
  const ref1 = useRef(null);
  const ref2 = useRef(null);
  if (a ? (b ? ref1.current == null : ref2.current == null) : null) {
    ref1.current = 1;
  }
  return <div />;
}
"#;

    let res_a = run_source(order_a, SourceType::tsx(), opts.clone());
    let res_b = run_source(order_b, SourceType::tsx(), opts);

    let refs_a = res_a.compile_diags.iter().filter(|d| ErrorCategory::Refs.matches(d)).count();
    let refs_b = res_b.compile_diags.iter().filter(|d| ErrorCategory::Refs.matches(d)).count();

    assert_eq!(
        refs_a, refs_b,
        "join_ref_access_types must be associative/order-independent (order_a={refs_a}, order_b={refs_b})"
    );
    assert_eq!(
        refs_a, 3,
        "both branch groupings must reject unguarded `ref1.current = 1` (expected 3 Refs diagnostics, got {refs_a})"
    );
}

// =============================================================================
// Non-deterministic VoidUseMemo diagnostic ordering from FxHashMap
// =============================================================================

#[test]
#[should_panic(expected = "expected VoidUseMemo diagnostics in ascending source order")]
fn deterministic_void_use_memo_order() {
    let source = r#"
import { useMemo } from "react";
function Component(props) {
  useMemo(() => props.a + 1, [props.a]);
  useMemo(() => props.b + 2, [props.b]);
  useMemo(() => props.c + 3, [props.c]);
  useMemo(() => props.d + 4, [props.d]);
  useMemo(() => props.e + 5, [props.e]);
  return <div />;
}
"#;
    let mut opts = PluginOptions::default();
    opts.environment.validate_no_void_use_memo = true;
    let res = run_source(source, SourceType::tsx(), opts);
    let spans: Vec<u32> = res
        .lint
        .diagnostics
        .iter()
        .filter(|d| d.category == ErrorCategory::VoidUseMemo)
        .map(|d| d.diagnostic.labels.first().expect("label").span().start)
        .collect();
    assert_eq!(spans.len(), 5, "expected 5 VoidUseMemo diagnostics, got {spans:?}");
    assert!(
        spans.windows(2).all(|w| w[0] < w[1]),
        "expected VoidUseMemo diagnostics in ascending source order, got {spans:?}"
    );
}

// =============================================================================
// Non-deterministic blame ordering in validate_locals_not_reassigned_after_render
// =============================================================================

#[test]
#[should_panic(expected = "expected deterministic blame on source-first variable")]
fn deterministic_reassign_after_render_blame() {
    let mut blamed_messages = Vec::new();
    for pad in 0..8 {
        let mut padding = String::new();
        for i in 0..pad {
            padding.push_str(&format!("  const pad{i} = {i};\n"));
        }
        let source = format!(
            "function Component({{ c1, c2 }}) {{\n{padding}  let a = 0;\n  let b = 0;\n  let c = 0;\n  const f1 = () => {{ a = 1; }};\n  const f2 = () => {{ b = 2; }};\n  const f3 = () => {{ c = 3; }};\n  let fnRef;\n  if (c1) {{\n    fnRef = f1;\n  }} else if (c2) {{\n    fnRef = f2;\n  }} else {{\n    fnRef = f3;\n  }}\n  const wrapper = () => fnRef();\n  return <button onClick={{wrapper}}>{{a + b + c}}</button>;\n}}\n"
        );
        let res = run_source(&source, SourceType::tsx(), PluginOptions::default());
        let msg = res
            .lint
            .diagnostics
            .iter()
            .find(|d| d.category == ErrorCategory::Immutability)
            .and_then(|d| d.diagnostic.labels.first())
            .and_then(|l| l.label())
            .expect("expected Immutability reassignment label")
            .to_string();
        blamed_messages.push(msg);
    }

    assert!(
        blamed_messages.iter().all(|m| m.contains("`a`")),
        "expected deterministic blame on source-first variable `a` across IdentifierId shifts, got {blamed_messages:?}"
    );
}
