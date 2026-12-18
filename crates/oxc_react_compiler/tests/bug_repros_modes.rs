//! Fast (<1s) regression tests for non-default option and multi-pass mode bugs.

use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_parser::Source;
use oxc_react_compiler::{
    CompilationMode, CompileResult, CompilerOutputMode, DynamicGatingConfig, EnvironmentConfig,
    ExternalFunctionConfig, FunctionCompilationOutcome, GatingConfig, PanicThreshold,
    PluginOptions, compile_with_outcomes,
};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::SourceType;
use rustc_hash::FxHashSet;

const SYNTHESIZED_GLOBALS: [&str; 5] = ["Symbol", "undefined", "Infinity", "NaN", "globalThis"];

#[derive(Default)]
struct UnresolvedRefs {
    values: FxHashSet<String>,
    types: FxHashSet<String>,
}

fn collect_unresolved(semantic: &Semantic<'_>) -> UnresolvedRefs {
    let mut out = UnresolvedRefs::default();
    let scoping = semantic.scoping();
    for (name, ref_ids) in scoping.root_unresolved_references() {
        let mut has_value = false;
        let mut has_type = false;
        for &ref_id in ref_ids {
            let flags = scoping.get_reference(ref_id).flags();
            if flags.is_type() || flags.is_value_as_type() {
                has_type = true;
            } else {
                has_value = true;
            }
        }
        if has_value {
            out.values.insert(name.as_str().to_owned());
        }
        if has_type {
            out.types.insert(name.as_str().to_owned());
        }
    }
    out
}

struct CompiledCheck {
    changed: bool,
    fatal: bool,
    code: String,
    outcomes: Vec<FunctionCompilationOutcome>,
    parse_errors: Vec<String>,
    semantic_errors: Vec<String>,
    new_unresolved_values: Vec<String>,
    new_unresolved_types: Vec<String>,
}

fn compile_and_check(
    source: &str,
    source_type: SourceType,
    options: PluginOptions,
) -> CompiledCheck {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "test input failed to parse: {:?}", parsed.diagnostics);
    let mut program = parsed.program;

    let mut outcomes = Vec::new();
    let (orig_unresolved, output, fatal) = {
        let sem_ret = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&program);
        assert!(
            sem_ret.diagnostics.is_empty(),
            "test input has semantic errors: {:?}",
            sem_ret.diagnostics
        );
        let orig_unresolved = collect_unresolved(&sem_ret.semantic);
        let (output, fatal) = match compile_with_outcomes(
            &program,
            &sem_ret.semantic,
            &allocator,
            options,
            &mut outcomes,
        ) {
            CompileResult::Success { output, .. } => (output, false),
            CompileResult::Fatal { .. } => (None, true),
        };
        (orig_unresolved, output, fatal)
    };

    let changed = output.is_some();
    if let Some(output) = output {
        output.transform(&mut program);
    }
    let code = Codegen::new().build(&program).code;

    let reparse_alloc = Allocator::default();
    let reparsed = Source::from_str(&code, source_type, &reparse_alloc).parse();
    let parse_errors: Vec<String> =
        reparsed.diagnostics.iter().map(|d| d.message.to_string()).collect();

    let (semantic_errors, new_unresolved_values, new_unresolved_types) = if parse_errors.is_empty()
    {
        let post_sem = SemanticBuilder::new()
            .with_check_syntax_error(true)
            .with_build_nodes(true)
            .build(&reparsed.program);
        let sem_errs: Vec<String> =
            post_sem.diagnostics.iter().map(|d| d.message.to_string()).collect();
        let post_unresolved = collect_unresolved(&post_sem.semantic);

        let allow_require = !source_type.is_module();
        let mut new_vals: Vec<String> = post_unresolved
            .values
            .into_iter()
            .filter(|name| {
                !orig_unresolved.values.contains(name)
                    && !SYNTHESIZED_GLOBALS.contains(&name.as_str())
                    && !(allow_require && name == "require")
            })
            .collect();
        new_vals.sort();

        let mut new_types: Vec<String> = post_unresolved
            .types
            .into_iter()
            .filter(|name| !orig_unresolved.types.contains(name))
            .collect();
        new_types.sort();

        (sem_errs, new_vals, new_types)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };

    CompiledCheck {
        changed,
        fatal,
        code,
        outcomes,
        parse_errors,
        semantic_errors,
        new_unresolved_values,
        new_unresolved_types,
    }
}

fn assert_clean_compile(res: &CompiledCheck, label: &str) {
    assert!(!res.fatal, "{label}: compilation aborted fatally");
    assert!(
        res.parse_errors.is_empty(),
        "{label}: re-parse errors {:?}\nemitted:\n{}",
        res.parse_errors,
        res.code
    );
    assert!(
        res.semantic_errors.is_empty(),
        "{label}: semantic errors {:?}\nemitted:\n{}",
        res.semantic_errors,
        res.code
    );
    assert!(
        res.new_unresolved_values.is_empty(),
        "{label}: newly unresolved value refs {:?}\nemitted:\n{}",
        res.new_unresolved_values,
        res.code
    );
    assert!(
        res.new_unresolved_types.is_empty(),
        "{label}: newly unresolved type refs {:?}\nemitted:\n{}",
        res.new_unresolved_types,
        res.code
    );
}

fn ssr_options() -> PluginOptions {
    PluginOptions {
        compilation_mode: CompilationMode::All,
        output_mode: Some(CompilerOutputMode::Ssr),
        ..PluginOptions::default()
    }
}

fn gating_options() -> PluginOptions {
    PluginOptions {
        compilation_mode: CompilationMode::All,
        gating: Some(GatingConfig {
            source: "ReactForgetFeatureFlag".to_owned(),
            import_specifier_name: "isForgetEnabled".to_owned(),
        }),
        dynamic_gating: Some(DynamicGatingConfig { source: "ReactForgetDynamicFlag".to_owned() }),
        ..PluginOptions::default()
    }
}

// =============================================================================
// SSR compiling component with object method `{ m() { return 1; } }`
// =============================================================================
#[test]
fn ssr_object_method_does_not_panic() {
    let source = r"
function Component() {
  const o = { m() { return 1; } };
  return <div>{o.m()}</div>;
}
";
    let res = compile_and_check(source, SourceType::tsx().with_module(true), ssr_options());
    assert!(res.changed, "expected SSR compile rewrite");
    assert_clean_compile(&res, "mode regression");
}

// =============================================================================
// SSR compiling live `useState` setter / `useReducer` dispatch
// =============================================================================
#[test]
fn ssr_preserves_live_state_setters_and_dispatch() {
    let st = SourceType::tsx().with_module(true);

    // 1. Live `setVal` used during render.
    let use_state_live = r#"
import { useState } from "react";
function Component({ x }: { x: number }) {
  const [val, setVal] = useState(0);
  if (x !== val) {
    setVal(x);
  }
  return <div>{val}</div>;
}
"#;
    let r1 = compile_and_check(use_state_live, st, ssr_options());
    assert_clean_compile(&r1, "useState live setter");

    // 2. Live `dispatch` passed to `console.log` during render.
    let use_reducer_live = r#"
import { useReducer } from "react";
function Component() {
  const [state, dispatch] = useReducer((_: number, next: number) => next, 0);
  console.log(dispatch);
  return <div>{state}</div>;
}
"#;
    let r2 = compile_and_check(use_reducer_live, st, ssr_options());
    assert_clean_compile(&r2, "useReducer live dispatch");

    // 3. `useReducer` event handler calling `dispatch` passed to a custom component.
    let use_reducer_handler = r#"
import { useReducer } from "react";
function CustomInput({ value, onChange }: any) {
  return <input value={value} onChange={onChange} />;
}
function Component() {
  const [state, dispatch] = useReducer((_: number, next: number) => next, 0);
  const onChange = (e: any) => dispatch(e.target.value);
  return <CustomInput value={state} onChange={onChange} />;
}
"#;
    let r3 = compile_and_check(use_reducer_handler, st, ssr_options());
    assert_clean_compile(&r3, "useReducer handler");

    #[cfg(feature = "verify_ir")]
    {
        use oxc_react_compiler::{VerifyOptions, compile_and_verify};
        for (label, src) in [
            ("useState live", use_state_live),
            ("useReducer live", use_reducer_live),
            ("useReducer handler", use_reducer_handler),
        ] {
            let alloc = Allocator::default();
            let parsed = Source::from_str(src, st, &alloc).parse();
            let semantic =
                SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
            let (_res, violations) = compile_and_verify(
                &parsed.program,
                &semantic,
                &alloc,
                ssr_options(),
                VerifyOptions::selective(),
            );
            let ssr_violations: Vec<_> =
                violations.iter().filter(|v| v.pass == "13_optimize_for_ssr").collect();
            assert!(
                ssr_violations.is_empty(),
                "ssr ({label}): unexpected optimize_for_ssr IR violations: {ssr_violations:?}"
            );
        }
    }
}

// =============================================================================
// Sloppy-mode script/CJS `const f = ({ let }) => let;`
// =============================================================================
#[test]
fn sloppy_cjs_let_param_produces_valid_js() {
    let source = r"
const third = ({ let }) => let;
const fourth = (...let) => let;
function fifth(let = 1) {
  return let;
}
";
    let opts = PluginOptions {
        compilation_mode: CompilationMode::All,
        panic_threshold: PanicThreshold::AllErrors,
        ..PluginOptions::default()
    };
    let res = compile_and_check(source, SourceType::cjs(), opts);
    assert!(res.changed, "expected compile rewrite");
    assert_clean_compile(&res, "mode regression");
}

// =============================================================================
// `enable_emit_hook_guards` with `await` inside hook call arguments
// =============================================================================
#[test]
fn hook_guards_await_in_hook_args_produces_parseable_js() {
    let source = r#"
import { useRef } from "react";
async function Component(props: { x: Promise<number>; cond: boolean }) {
  const ref = useRef(await props.x);
  const ref2 = useRef(props.cond ? await props.x : 0);
  return <div onClick={() => [ref.current, ref2.current]} />;
}
"#;
    let opts = PluginOptions {
        compilation_mode: CompilationMode::All,
        environment: EnvironmentConfig {
            enable_emit_hook_guards: Some(ExternalFunctionConfig {
                source: "react-compiler-runtime".to_owned(),
                import_specifier_name: "$dispatcherGuard".to_owned(),
            }),
            ..EnvironmentConfig::default()
        },
        ..PluginOptions::default()
    };
    let res = compile_and_check(source, SourceType::tsx().with_module(true), opts);
    assert!(res.changed, "expected compile rewrite");
    assert!(res.code.contains("$dispatcherGuard"), "expected hook guard emission");
    assert_clean_compile(&res, "mode regression");
}

// =============================================================================
// `gating` on `FunctionDeclaration` with TS overloads / namespace / sloppy dupes
// =============================================================================
#[test]
fn gating_ts_overloads_namespaces_and_duplicate_fns() {
    let tsx = SourceType::tsx().with_module(true);

    let overloads = r"
export function Component(props: { a: string }): any;
export function Component(props: { a: number }): any;
export function Component(props: { a: string | number }) {
  return <div>{props.a}</div>;
}
";
    let r1 = compile_and_check(overloads, tsx, gating_options());
    assert!(r1.changed, "overloads: expected compile rewrite");
    assert_clean_compile(&r1, "overloads");

    let merged_ns = r#"
export function Component(props: { a: string }) {
  return <div>{props.a}</div>;
}
export namespace Component {
  export const displayName = "Component";
}
"#;
    let r2 = compile_and_check(merged_ns, tsx, gating_options());
    assert!(r2.changed, "namespace: expected compile rewrite");
    assert_clean_compile(&r2, "namespace");

    let sloppy_dupes = r"
function Component(props) {
  return <div>{props.a}</div>;
}
function Component(props) {
  return <span>{props.a}</span>;
}
";
    let r3 = compile_and_check(sloppy_dupes, SourceType::jsx().with_script(true), gating_options());
    assert!(r3.changed, "sloppy dupes: expected compile rewrite");
    assert_clean_compile(&r3, "sloppy dupes");
}

// =============================================================================
// `gating` and compiled functions preserve `<T>` generic type parameters
// =============================================================================
#[test]
fn gating_and_compiled_fn_preserve_generic_type_params() {
    let tsx = SourceType::tsx().with_module(true);

    // 1. Generic function under gating (fallback branch & compiled branch).
    let generic_gated = r"
export function Component<T>(props: T) {
  return <div>{String(props)}</div>;
}
";
    let r1 = compile_and_check(generic_gated, tsx, gating_options());
    assert!(r1.changed, "gating generic: expected compile rewrite");
    assert_clean_compile(&r1, "gating generic");

    // 2. `ts-instantiation-default-param.tsx` under default compile and gating.
    let instantiation_src = r#"
function id<T>(x: T): T {
  return x;
}
export function Component<T = string>({ fn = id<T> }: { fn?: (x: T) => T }) {
  const value = fn("hi" as T);
  return <div>{String(value)}</div>;
}
"#;
    let r2 = compile_and_check(instantiation_src, tsx, PluginOptions::default());
    assert!(r2.changed, "default generic: expected compile rewrite");
    assert_clean_compile(&r2, "default generic");

    let r3 = compile_and_check(instantiation_src, tsx, gating_options());
    assert!(r3.changed, "gating instantiation: expected compile rewrite");
    assert_clean_compile(&r3, "gating instantiation");
}

// =============================================================================
// Double-compiling a CommonJS (`@script`) component with `require` is idempotent
// =============================================================================
#[test]
fn cjs_require_double_compile_is_idempotent() {
    let source = r#"
const React = require("react");
function Component(props) {
  return <div>{props.name}</div>;
}
module.exports = Component;
"#;
    let st = SourceType::tsx().with_script(true);

    let pass1 = compile_and_check(source, st, PluginOptions::default());
    assert!(pass1.changed, "expected pass 1 rewrite");
    assert_clean_compile(&pass1, "pass1");
    assert!(
        pass1.code.contains(r#"require("react/compiler-runtime")"#),
        "expected CommonJS require for compiler-runtime:\n{}",
        pass1.code
    );

    let pass2 = compile_and_check(&pass1.code, st, PluginOptions::default());
    assert!(
        !pass2.changed,
        "pass 2 must skip already-compiled CJS file (no conditional _c(2) inside if):\n{}",
        pass2.code
    );
}

// =============================================================================
// Double-compiling a 0-memo-slot component with outlined `_temp`
// =============================================================================
#[test]
fn zero_slot_outlined_temp_double_compile() {
    let st = SourceType::tsx().with_module(true);
    let opts = PluginOptions {
        compilation_mode: CompilationMode::All,
        panic_threshold: PanicThreshold::AllErrors,
        ..PluginOptions::default()
    };

    // 1. Outlined `_temp` called inside `.map(_temp)` must NOT get `_c(...)` injected on pass 2.
    let map_src = r#"
import { useState } from "react";
function Component(props: any) {
  const items = props.items ? props.items.slice() : [];
  const [state] = useState("");
  return props.cond ? (
    <div>{state}</div>
  ) : (
    <div>
      {items.map((item: any) => (
        <div key={item.id}>{item.name}</div>
      ))}
    </div>
  );
}
"#;
    let pass1 = compile_and_check(map_src, st, opts.clone());
    assert!(pass1.changed, "map: expected pass 1 rewrite");
    assert_clean_compile(&pass1, "map pass1");
    assert!(
        pass1.code.contains("function _temp("),
        "map: expected outlined `_temp` in pass 1:\n{}",
        pass1.code
    );

    let pass2 = compile_and_check(&pass1.code, st, opts.clone());
    assert_clean_compile(&pass2, "map pass2");
    let pass2_slots: u32 = pass2.outcomes.iter().filter_map(|o| o.memo_slots).sum();
    assert_eq!(
        pass2_slots, 0,
        "map: pass 2 must not inject `_c(...)` memo slots into outlined `_temp`:\n{}",
        pass2.code
    );

    // 2. Outlined `useEffect` callback mutating outer object must NOT fail fatally on pass 2.
    let effect_src = r#"
import { useEffect } from "react";
let x = { a: 42 };
function Component() {
  useEffect(() => {
    x.a = 10;
  });
}
"#;
    let eff1 = compile_and_check(effect_src, st, opts.clone());
    assert!(eff1.changed, "effect: expected pass 1 rewrite");
    assert_clean_compile(&eff1, "effect pass1");

    let eff2 = compile_and_check(&eff1.code, st, opts);
    assert_clean_compile(&eff2, "effect pass2");

    // 3. Outlined `_temp` containing a nested component (`Infer` mode) must remain idempotent.
    let nested_src = r"
export function useA() {
  useThing((z) => {
    const Row = (q) => <div>{q.x}{z}</div>;
    return Row;
  });
}
";
    let infer_opts =
        PluginOptions { compilation_mode: CompilationMode::Infer, ..PluginOptions::default() };
    let n1 = compile_and_check(nested_src, st, infer_opts.clone());
    assert!(n1.changed, "nested _temp: expected pass 1 rewrite");
    assert_clean_compile(&n1, "nested _temp pass1");
    let n2 = compile_and_check(&n1.code, st, infer_opts);
    assert_clean_compile(&n2, "nested _temp pass2");
    let n2_slots: u32 = n2.outcomes.iter().filter_map(|o| o.memo_slots).sum();
    assert_eq!(
        n2_slots, 0,
        "nested _temp: pass 2 must not inject `_c(...)` memo slots inside outlined `_temp`:\n{}",
        n2.code
    );
    assert_eq!(
        n2.code, n1.code,
        "nested _temp: pass 2 must be byte-for-byte idempotent:\npass1:\n{}\npass2:\n{}",
        n1.code, n2.code
    );
}
