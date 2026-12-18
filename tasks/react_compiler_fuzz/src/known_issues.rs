//! Bounded, explicitly documented known `HEAD` bugs in `oxc_react_compiler`.
//!
//! Each rule below corresponds to a confirmed root-cause bug documented in the
//! fuzz/PBT suite so CI smoke tests remain 100% green on `HEAD` while still
//! surfacing any new/unexpected panic, re-parse error, semantic error, or
//! unresolved reference. Remove entries as the underlying compiler bugs are fixed.

use rustc_hash::FxHashSet;

use crate::oracle::{FailureSignature, OracleKind};
use crate::profiles::FuzzProfile;

/// Match a [`FailureSignature`] against the bounded list of known `HEAD` bugs.
///
/// `declared_fn_type_params` contains the TypeScript generic type parameter names
/// declared on functions/arrows in the input source so Bug 11 only matches genuine
/// leaked generic type parameters.
///
/// Returns `Some(bug_id)` if the signature matches a documented known issue, or
/// `None` if it is a new/unexpected failure.
#[expect(clippy::implicit_hasher)]
pub fn match_known_issue(
    sig: &FailureSignature,
    declared_fn_type_params: &FxHashSet<String>,
) -> Option<&'static str> {
    match (sig.profile, sig.oracle_kind) {
        // Bug 6: `align_object_method_scopes` unconditionally `.expect()`s a
        // non-null scope in SSR mode where `infer_reactive_scope_variables` is skipped.
        // (`align_object_method_scopes.rs:53-58`, `pipeline.rs:282-309`)
        (FuzzProfile::Ssr, OracleKind::Panic)
            if sig.message.contains("align_object_method_scopes")
                || sig.message.contains(
                    "Expected all ObjectExpressions and ObjectMethods to have non-null scope",
                ) =>
        {
            Some("KNOWN-BUG-6-ssr-align-object-method-scopes-panic")
        }

        // Bug 7: `optimize_for_ssr` rewrites `const [val, setVal] = useState(init)`
        // into `const val = init` without checking live uses of `setVal`/`dispatch`.
        // (`optimize_for_ssr.rs:48-64, 180-198`)
        (FuzzProfile::Ssr, OracleKind::NewlyUnresolvedReference)
            if sig.message.strip_prefix("unresolved identifier(s): ").is_some_and(|names| {
                !names.is_empty() && names.split(", ").all(is_state_setter_name)
            }) =>
        {
            Some("KNOWN-BUG-7-ssr-dropped-state-setter")
        }

        // Bug 9: `enable_emit_hook_guards` wraps hook calls in a synchronous IIFE
        // even when a hook argument contains `await` inside an `async` component.
        // (`codegen_reactive_function.rs:3715-3748`)
        (FuzzProfile::HookGuards, OracleKind::ReparseError)
            if sig.message.contains("`await` is only allowed within async functions") =>
        {
            Some("KNOWN-BUG-9-hook-guards-await-in-sync-iife")
        }

        // Bug 10: `gating` rewrites `FunctionDeclaration` into `const Name = ...`,
        // colliding with TS overload signatures, merged namespaces, or sloppy-mode
        // duplicate function declarations.
        // (`program.rs:2484-2506, 2567-2630`)
        (FuzzProfile::Gating, OracleKind::SemanticError)
            if sig.message.contains("has already been declared") =>
        {
            Some("KNOWN-BUG-10-gating-duplicate-const-decl")
        }

        // Bug 11: `gating` fallback clone (`OxcVisitMode::FindOriginalFn`) hardcodes
        // `type_parameters: None` while cloning `params` referencing `<T>`.
        // (`program.rs:2673-2686`)
        (FuzzProfile::Gating, OracleKind::NewlyUnresolvedTypeReference)
            if sig.message.strip_prefix("unresolved type ref(s): ").is_some_and(|names| {
                !names.is_empty()
                    && names.split(", ").all(|name| declared_fn_type_params.contains(name))
            }) =>
        {
            Some("KNOWN-BUG-11-gating-dropped-generic-type-params")
        }

        // The compiled function also drops its own `<T>` declaration while a type argument
        // or assertion in its body still names `T` (`ts-instantiation-default-param.tsx`).
        (_, OracleKind::NewlyUnresolvedTypeReference)
            if sig.message.strip_prefix("unresolved type ref(s): ").is_some_and(|names| {
                !names.is_empty()
                    && names.split(", ").all(|name| declared_fn_type_params.contains(name))
            }) =>
        {
            Some("KNOWN-compiled-fn-dropped-generic-type-params")
        }

        // Bug 3: `ox_emit_store` fails to declare promoted temporary `t<N>` for
        // inline `InstructionKind::Reassign` inside compound literals.
        // (`codegen_reactive_function.rs:1787-1797`)
        (_, OracleKind::NewlyUnresolvedReference)
            if sig.message == "undeclared compiler temporary (t<N>)" =>
        {
            Some("KNOWN-BUG-3-inline-assign-undeclared-temp")
        }

        // Bug 8: sloppy-mode destructured/rest parameter named `let` lowered into
        // illegal `const { let } = t0` / `const let = t0`.
        // (`build_hir.rs:773-797`)
        (_, OracleKind::SemanticError)
            if sig.message.contains("`let` cannot be declared as a variable name") =>
        {
            Some("KNOWN-BUG-8-sloppy-mode-let-param")
        }

        // === Known HEAD IR invariant violations (cataloged in `tests/snapshot.rs`    ===
        // === plus two additional HEAD bugs surfaced by PBT / experimental sweeps)    ===
        //
        // Every entry is matched strictly on `(profile, pass:invariant (scope))` so any
        // unexpected pass, scope, or invariant fails immediately, and `--strict` fails on all.

        // `merge_consecutive_blocks` leaves non-monotonic evaluation orders (`A8c`), and
        // `build_reactive_function` then emits a labeled break to a non-enclosing label
        // (`E1a`), which `assert_well_formed_break_targets` rejects with an `Invariant`.
        (_, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "05_merge_consecutive_blocks:A8c (outer)"
                    | "34_build_reactive_function:E1a (outer)"
            ) =>
        {
            Some("KNOWN-IR-undefined-break-label")
        }

        // Pre-existing SSA lowering/elim-phi Invariant fixtures leaving an undefined
        // local (`B4a`) or captured context (`B4d`) reference.
        (_, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "07_eliminate_redundant_phi:B4a (outer)" | "07_eliminate_redundant_phi:B4d (outer)"
            ) =>
        {
            Some("KNOWN-IR-SSA-undef-local-or-context-ref")
        }

        // D2 / Bug 7: `optimize_for_ssr` deletes `useState`/`useReducer` setter/dispatch
        // definitions while leaving live direct uses (`B4a`) or closure captures (`B4d`).
        (FuzzProfile::Ssr, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "13_optimize_for_ssr:B4a (outer)" | "13_optimize_for_ssr:B4d (outer)"
            ) =>
        {
            Some("KNOWN-IR-ssr-dangling-setter-or-dispatch")
        }

        // `infer_mutation_aliasing_ranges` propagates `mutable_range.end` onto aliased
        // identifiers without initializing `mutable_range.start` when the identifier is not
        // later visited as an operand of an instruction with `effects.is_some()` (or is a
        // phi at eval order 1), leaving a half-unset `[0:N]` range (`C2c`).
        (_, OracleKind::IrVerification)
            if sig.message == "16_infer_mutation_aliasing_ranges:C2c (outer)" =>
        {
            Some("KNOWN-IR-infer-aliasing-ranges-half-unset-start")
        }

        // `memoize_fbt_and_macro_operands_in_same_scope` expands `scope.range.start`
        // without expanding `scope.range.end`.
        (_, OracleKind::IrVerification)
            if sig.message == "21_memoize_fbt_and_macro_operands:D2b (outer)" =>
        {
            Some("KNOWN-IR-memoize-fbt-scope-range-end")
        }

        // `outline_jsx` splices unnumbered/out-of-order `LoadGlobal`/`JsxExpression`
        // nodes with `Effect::Unknown` and `[0:0]` ranges into inner/outlined functions
        // (and carries those missing effects/ranges into `outline_functions`).
        (FuzzProfile::Outlining, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "22_outline_jsx:A8a (inner)"
                    | "22_outline_jsx:C1a (inner)"
                    | "22_outline_jsx:C2d (inner)"
                    | "22b_outlined_jsx_fn:A8a (outlined)"
                    | "22b_outlined_jsx_fn:A8c (outlined)"
                    | "24b_outlined_fn:C1a (outlined)"
                    | "24b_outlined_fn:C2d (outlined)"
            ) =>
        {
            Some("KNOWN-IR-outline-jsx-unnumbered-nodes")
        }

        // `prune_unused_labels_hir` removes unused labeled blocks without rewriting
        // predecessor block keys in downstream phi operands (`B3a`, `B3b`).
        (_, OracleKind::IrVerification)
            if matches!(
                sig.message.as_str(),
                "27_prune_unused_labels_hir:B3a (outer)" | "27_prune_unused_labels_hir:B3b (outer)"
            ) =>
        {
            Some("KNOWN-IR-prune-unused-labels-hir-stale-phi")
        }

        // Experimental `enable_forest` leaves a referenced non-empty scope without a
        // `Scope`/`PrunedScope` terminal on non-final switch defaults (`D4d`).
        (FuzzProfile::Experimental, OracleKind::IrVerification)
            if sig.message == "30_build_reactive_scope_terminals_hir:D4d (outer)" =>
        {
            Some("KNOWN-IR-experimental-forest-missing-scope-terminal")
        }

        // `prune_unused_labels` flattens unused `ReactiveTerminal::Label` blocks
        // without removing trailing `Break { target_kind: Implicit }` statements.
        (_, OracleKind::IrVerification)
            if sig.message == "35_prune_unused_labels:E1a_implicit (outer)" =>
        {
            Some("KNOWN-IR-prune-unused-labels-implicit-break")
        }

        _ => None,
    }
}

/// `setFoo`, `dispatch`, or `fooDispatch`: names bound to a `useState`/`useReducer` updater.
fn is_state_setter_name(name: &str) -> bool {
    name.strip_prefix("set").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()))
        || name == "dispatch"
        || name.ends_with("Dispatch")
}

/// Fixtures skipped by default in fast smoke/mutation sweeps because they either
/// take >10s under debug assertions or trigger Bug 2 (`SIGABRT` stack overflow /
/// >120s hang when `.` is mutated into `?.` on a 500+ link member chain).
pub const KNOWN_PATHOLOGICAL_FIXTURES: [&str; 3] = [
    "cfg-many-sequential-blocks.js",
    "error.todo-member-expression-chain-too-long.js",
    "member-expression-chain-at-limit.js",
];

pub fn is_known_pathological_fixture(path: &str) -> bool {
    KNOWN_PATHOLOGICAL_FIXTURES.iter().any(|name| path.ends_with(name))
}
