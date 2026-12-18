//! Exact known-issues baseline allowlist for metamorphic testing.
//!
//! Every currently-known live `HEAD` bug surfaced by the metamorphic suite is
//! listed explicitly as `(RelationId, fixture_rel_path)` with a short comment
//! referencing the bug ID (`A7`, `A11`, `A12`, `A13`, `A14`, `B6`, `D7`, `D8`,
//! and the 2 pre-existing `Invariant` snapshots narrowed by MR1a).
//!
//! The test fails in BOTH directions:
//! - Any unlisted fixture that diverges fails the test (new regression).
//! - Any allowlisted fixture that no longer diverges fails the test (prompting
//!   immediate removal once a bug is fixed).

use crate::oracle::RelationId;

pub const KNOWN_BUGS: &[(RelationId, &str)] = &[
    // =========================================================================
    // MR1a: Alpha-renaming (3 entries — 2 pre-existing `Invariant` bugs)
    // =========================================================================
    // Pre-existing Invariant (`Expected consistent kind for destructuring`) narrowed to shorthand `({a, b} = data)`
    (RelationId::Mr1aAlphaRename, "error.bug-invariant-expected-consistent-destructuring.js"),
    // Pre-existing Invariant (`[InferMutationAliasingEffects] Expected value kind to be initialized`) on shadowed local function name
    (
        RelationId::Mr1aAlphaRename,
        "error.todo-repro-named-function-with-shadowed-local-same-name.js",
    ),
    // Pre-existing Invariant duplicate under `new-mutability/`
    (
        RelationId::Mr1aAlphaRename,
        "new-mutability/error.todo-repro-named-function-with-shadowed-local-same-name.js",
    ),
    // =========================================================================
    // MR2a: EMI dead-branch insertion (1 entry)
    // =========================================================================
    // Incomplete loop-phi fixpoint in `constant_propagation.rs` (dead `if (false)` unlocks a 2nd pass)
    (RelationId::Mr2aDeadBranch, "allow-mutate-global-in-effect-fixpoint.js"),
    // =========================================================================
    // MR3b-expr: Redundant parens on value/member expressions (5 entries)
    // =========================================================================
    // Parenthesized subexpression (`preserve_parens`): `lower_reused_operand` (`build_hir.rs:1218`) omits `.without_parentheses()` on `(ref).current++`
    (RelationId::Mr3bParenExpr, "default-parameter-captures-non-plain-ref-param.js"),
    // Parenthesized subexpression (`preserve_parens`): `lower_member_expression_impl` (`build_hir.rs:1043`) omits `.without_parentheses()` on `x[(0)]`
    (RelationId::Mr3bParenExpr, "preserve-memo-validation/useMemo-dep-array-literal-access.ts"),
    // `is_reorderable_expression` (`build_hir.rs:6059`) member loop stops on `ParenthesizedExpression` in `switch` case
    (RelationId::Mr3bParenExpr, "switch-global-propertyload-case-test.js"),
    // `is_reorderable_expression` (`build_hir.rs:6059`) member loop stops on `ParenthesizedExpression` in default param
    (RelationId::Mr3bParenExpr, "todo-round3_promote_used_temps.js"),
    // `is_reorderable_expression` (`build_hir.rs:6059`) member loop stops on `ParenthesizedExpression` in `switch` case
    (RelationId::Mr3bParenExpr, "ts-enum-inline-switch-case.tsx"),
    // =========================================================================
    // MR3b-callee: Redundant parens on call/method callees (22 entries)
    // =========================================================================
    // Parenthesized hook callee `(useMemo)(...)` hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "dont-memoize-primitive-function-call-non-escaping-useMemo.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `Purity` lint/compile (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "error.invalid-impure-use-memo-capturing-hoisted-function.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "impure-call-in-callback-capturing-hoisted-function.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "infer-compile-hooks-with-multiple-params.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "infer-functions-component-with-hook-call.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "infer-functions-hook-with-hook-call.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "infer-functions-in-parameter-defaults.tsx"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `MemoDependencies` (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "keep-manual-memo-missing-deps-rest-props.jsx"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `Purity` (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "new-date-in-use-memo-callback.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-in-nested-block.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-in-nested-declaration.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-module-global-dependencies.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-arrow.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-declaration.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-effect-runtime.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-expression.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-object-method.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "outlined-function-outer-capture-render-runtime.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "repro-nested-try-catch-in-usememo.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-controlled-by-ref-value.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-via-useEffectEvent-listener.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-via-useEffectEvent-with-ref.js"),
    // =========================================================================
    // MR7b-as-any: Refined TS `as any` casts on pure subexpressions (44 entries)
    // =========================================================================
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "alias-nested-member-path.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "array-map-captures-receiver-noAlias.js"),
    // `TypeCastExpression` breaks reactive scope merging (9 -> 10 slots)
    (RelationId::Mr7bAsAny, "array-pattern-spread-creates-array.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "capturing-arrow-function-1.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "capturing-function-1.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "capturing-function-runs-inference.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "capturing-variable-in-nested-block.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "capturing-variable-in-nested-function.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "constant-propagation-bit-ops.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "constant-propagation-exponent-non-finite.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "constant-propagation-unary-number.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "constant-propagation-unary.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "error.bailout-on-suppression-of-custom-rule.js"),
    // `validate_no_derived_computations_in_effects.rs` ignores `TypeCastExpression`, bypassing `EffectDerivationsOfState`
    (RelationId::Mr7bAsAny, "error.invalid-derived-computation-in-effect.js"),
    // `TypeCastExpression` breaks reactive scope merging (5 -> 7 slots)
    (
        RelationId::Mr7bAsAny,
        "escape-analysis-non-escaping-interleaved-allocating-nested-dependency.js",
    ),
    // `TypeCastExpression` breaks reactive scope merging (8 -> 10 slots)
    (RelationId::Mr7bAsAny, "exhaustive-deps/exhaustive-deps.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "for-of-continue.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 3 slots)
    (RelationId::Mr7bAsAny, "global-types/call-spread-argument-set.ts"),
    // `hoist_jsx_prop_literals.rs` fails to hoist `TypeCastExpression`-wrapped JSX prop literal
    (RelationId::Mr7bAsAny, "hoist-jsx-prop-literal-nested-and-array.js"),
    // `hoist_jsx_prop_literals.rs` fails to hoist `TypeCastExpression`-wrapped JSX prop literal
    (RelationId::Mr7bAsAny, "hoist-jsx-prop-literal-use-callback.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "invalid-jsx-lowercase-localvar.jsx"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "lone-surrogate-property-key-bailout.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "lone-surrogate-string-values.js"),
    // `TypeCastExpression` breaks reactive scope merging (3 -> 4 slots)
    (RelationId::Mr7bAsAny, "maybe-mutate-object-in-callback.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "new-mutability/array-map-captures-receiver-noAlias.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 3 slots)
    (RelationId::Mr7bAsAny, "no-alias-callback-conditional-use-does-not-return-closure.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "object-expression-captures-function-with-global-mutation.js"),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache
    (
        RelationId::Mr7bAsAny,
        "preserve-memo-validation/error.false-positive-useMemo-dropped-infer-always-invalidating.ts",
    ),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache
    (
        RelationId::Mr7bAsAny,
        "preserve-memo-validation/error.todo-useCallback-captures-invalidating-value.ts",
    ),
    // `TypeCastExpression` breaks reactive scope merging (6 -> 7 slots)
    (
        RelationId::Mr7bAsAny,
        "preserve-memo-validation/useCallback-captures-reassigned-context-property.tsx",
    ),
    // `TypeCastExpression` breaks reactive scope merging (3 -> 5 slots)
    (RelationId::Mr7bAsAny, "prop-capturing-function-1.js"),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache (0 -> 2 slots)
    (RelationId::Mr7bAsAny, "prune-scopes-whose-deps-invalidate-array.js"),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache (0 -> 2 slots)
    (RelationId::Mr7bAsAny, "prune-scopes-whose-deps-invalidate-new.js"),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache (0 -> 2 slots)
    (RelationId::Mr7bAsAny, "prune-scopes-whose-deps-invalidate-object.js"),
    // `TypeCastExpression` breaks reactive scope merging (10 -> 12 slots)
    (RelationId::Mr7bAsAny, "reduce-reactive-deps/context-var-granular-dep.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "ref-current-aliased-not-added-to-dep-2.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "ref-current-not-added-to-dep-2.js"),
    // `TypeCastExpression` breaks reactive scope merging (8 -> 9 slots)
    (RelationId::Mr7bAsAny, "repro-context-var-reassign-no-scope.js"),
    // `TypeCastExpression` breaks reactive scope merging (1 -> 2 slots)
    (RelationId::Mr7bAsAny, "ssa-property.js"),
    // `prune_always_invalidating_scopes.rs:68` ignores `TypeCastExpression`, emitting dead `_c(2)` cache (0 -> 2 slots)
    (RelationId::Mr7bAsAny, "unmemoized-nonreactive-dependency-is-pruned-as-dependency.js"),
    // `TypeCastExpression` breaks reactive scope merging (6 -> 8 slots)
    (RelationId::Mr7bAsAny, "update-expression-context-identifier-in-map.js"),
    // `TypeCastExpression` breaks reactive scope merging (2 -> 4 slots)
    (RelationId::Mr7bAsAny, "use-memo-simple.js"),
    // `TypeCastExpression` breaks reactive scope merging
    (RelationId::Mr7bAsAny, "use-memo-static-sibling-computed-dependency.js"),
    // `TypeCastExpression` breaks reactive scope merging (7 -> 8 slots)
    (
        RelationId::Mr7bAsAny,
        "validate-no-set-state-in-render-uncalled-function-with-mutable-range-is-valid.js",
    ),
    // =========================================================================
    // MR4: Filtered double-compilation idempotence (14 entries — 1 D7 + 13 D8)
    // =========================================================================
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp` (0-slot file has no runtime import)
    (RelationId::Mr4DoubleCompile, "async-factory-bound-unused-parameter.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "async-factory-destructured-unused-parameter.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "async-factory-spread-unused-parameter.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "async-set-deferred-clear.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp3`
    (RelationId::Mr4DoubleCompile, "async-sync-wrapper-unused-parameter.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "constant-prop-colliding-identifier.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "default-param-with-reorderable-callback.js"),
    // Pass 2 injects `_c(...)` memoization into pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "preserve-memo-validation/useCallback-infer-scope-global.ts"),
    // Pass 2 fails fatally with `Globals` on pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "reassign-global-hook-arg.js"),
    // Pass 2 fails fatally with `Globals` on pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "reassign-global-return.js"),
    // Pass 2 injects `_c(3)` hook into pass-1 outlined `_temp` called inside `.map()` loop
    (RelationId::Mr4DoubleCompile, "repro-mutable-range-extending-into-ternary.js"),
    // CJS `const { c: _c } = require("react/compiler-runtime")` missed by `has_memo_cache_function_import`, injecting conditional `_c(2)`
    (RelationId::Mr4DoubleCompile, "script-source-type.js"),
    // Pass 2 fails fatally with `Immutability` on pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "useEffect-external-mutate.js"),
    // Pass 2 fails fatally with `Immutability` on pass-1 outlined `_temp`
    (RelationId::Mr4DoubleCompile, "useEffect-method-call.js"),
];
