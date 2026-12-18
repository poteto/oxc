//! Exact known-issues baseline allowlist for metamorphic testing.
//!
//! Every currently-known live `HEAD` bug surfaced by the metamorphic suite is
//! listed explicitly as `(RelationId, fixture_rel_path)` with a short comment
//! explaining the underlying compiler limitation.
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
    // MR3b-callee: Redundant parens on call/method callees (122 entries — 100 A7 + 22 A11)
    // =========================================================================
    // Parenthesized method callee `(obj.m)(x)` drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "array-map-captures-receiver-noAlias.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "array-push-effect.js"),
    // Parenthesized method callee triggers false `Immutability` bailout (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "async-set-deferred-clear.js"),
    // Parenthesized method callee bypasses `CapitalizedCalls` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "capitalized-calls-all-caps-method.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "component.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "destructuring-mixed-scope-and-local-variables-with-default.js"),
    // Parenthesized hook callee `(useMemo)(...)` hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "dont-memoize-primitive-function-call-non-escaping-useMemo.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "early-return-nested-early-return-within-reactive-scope.js"),
    // Parenthesized method callee bypasses `EffectDerivationsOfState` lint/validation (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "effect-derived-computations/derived-state-from-prop-setter-ternary.js",
    ),
    // Parenthesized method callee alters `MethodCall` lowering (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.bug-invariant-codegen-methodcall.js"),
    // Parenthesized method callee bypasses `CapitalizedCalls` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.capitalized-method-call.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-bound-closure-later-store.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-bound-closure.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-factory-apply-parameter-capture.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-factory-bound-later-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-factory-bound-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-factory-bound-twice.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-factory-call-parameter-capture.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-filter-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-foreach-array-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-foreach-destructured-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-foreach-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-function-apply-receiver.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-function-call-receiver.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-generator-argument-snapshot.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-generator-direct-resumed.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-generator-later-capture.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-generator-resumed.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-map-foreach-key.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-map-foreach-value.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-map-parameter.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-map-set-foreach.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-parameter-apply-callback.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-parameter-bound-callback.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-parameter-call-callback.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-rest-factory-apply-index-1.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-rest-factory-for-each.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-set-add-foreach.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-set-deferred-add.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-set-foreach-key.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-set-foreach-value.js"),
    // Parenthesized method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "error.invalid-async-sync-wrapper-array-callback.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `Purity` lint/compile (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "error.invalid-impure-use-memo-capturing-hoisted-function.js"),
    // Parenthesized method callee alters nested `MethodCall` lowering (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "error.todo-nested-method-calls-lower-property-load-into-temporary.js",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "escape-analysis-jsx-child.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "fbt/fbt-param-with-newline.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "fbt/fbt-param-with-quotes.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "fbt/fbt-param-with-unicode.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "fbt/fbt-to-string.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "function-expression-prototype-call.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "global-types/map-constructor.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "global-types/set-add-mutate.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "global-types/set-constructor-arg.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "global-types/set-constructor.ts"),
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
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "inner-function/nullable-objects/array-map-simple.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "jsx-outlining-child-stored-in-id.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `MemoDependencies` (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "keep-manual-memo-missing-deps-rest-props.jsx"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "method-call-computed.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "method-call-scope-merge-mutable-range-sync.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery, silencing `Purity` (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "new-date-in-use-memo-callback.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "new-mutability/array-map-captures-receiver-noAlias.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "new-mutability/array-push.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "new-mutability/set-add-mutate.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "new-mutability/transitivity-add-captured-array-to-itself.tsx"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "no-alias-callback-conditional-use-does-not-return-closure.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "object-keys.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "object-values.js"),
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
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "overlapping-scopes-shadowing-within-block.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "overlapping-scopes-within-block.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "pattern4_bare_type.js"),
    // Parenthesized method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "preserve-memo-validation/error.useCallback-property-call-dep.ts",
    ),
    // Parenthesized method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "preserve-memo-validation/error.useMemo-property-call-chained-object.ts",
    ),
    // Parenthesized method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "preserve-memo-validation/error.useMemo-property-call-dep.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "propagate-scope-deps-hir-fork/early-return-nested-early-return-within-reactive-scope.js",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "propagate-scope-deps-hir-fork/infer-component-props-non-null.tsx",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "propagate-scope-deps-hir-fork/infer-non-null-destructure.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "propagate-scope-deps-hir-fork/reduce-reactive-deps/memberexpr-join-optional-chain2.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "propagate-scope-deps-hir-fork/try-catch-maybe-null-dependency.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "propagate-scope-deps-hir-fork/try-catch-mutate-outer-value.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "propagate-scope-deps-hir-fork/try-catch-try-value-modified-in-catch-escaping.js",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "reactive-scopes-if.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "readonly-object-method-calls-mutable-lambda.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-poisoned/break-poisons-outer-scope.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-poisoned/reduce-if-nonexhaustive-poisoned-deps.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-poisoned/reduce-if-nonexhaustive-poisoned-deps1.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-poisoned/return-poisons-outer-scope.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-unpoisoned/else-branch-scope-unpoisoned.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-unpoisoned/reduce-if-exhaustive-nonpoisoned-deps.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr3bParenCallee,
        "reduce-reactive-deps/jump-unpoisoned/reduce-if-exhaustive-nonpoisoned-deps1.ts",
    ),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "reduce-reactive-deps/memberexpr-join-optional-chain2.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "reduce-reactive-deps/reduce-if-exhaustive-poisoned-deps.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "repro-memoize-array-with-immutable-map-after-hook.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "repro-memoize-for-of-collection-when-loop-body-returns.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "repro-nested-try-catch-in-usememo.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "repro-object-fromEntries-entries.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "repro-undefined-expression-of-jsxexpressioncontainer.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "todo-granular-iterator-semantics.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "todo.memoize-loops-that-produce-memoizeable-values.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "try-catch-maybe-null-dependency.ts"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "try-catch-mutate-outer-value.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "try-catch-try-value-modified-in-catch-escaping.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "try-catch-within-mutable-range.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "type-inference-array-from.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "update-expression-context-identifier-in-map.js"),
    // Parenthesized method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr3bParenCallee, "use-operator-in-map.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-controlled-by-ref-value.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-via-useEffectEvent-listener.js"),
    // Parenthesized hook callee hidden from `expr_is_hook` discovery (`program.rs:227`)
    (RelationId::Mr3bParenCallee, "valid-setState-in-useEffect-via-useEffectEvent-with-ref.js"),
    // =========================================================================
    // MR7b-nonnull-callee: TS non-null method callees `obj.m!(x)` (100 entries)
    // =========================================================================
    // Non-null method callee `obj.m!(x)` drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "array-map-captures-receiver-noAlias.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "array-push-effect.js"),
    // Non-null method callee triggers false `Immutability` bailout (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "async-set-deferred-clear.js"),
    // Non-null method callee bypasses `CapitalizedCalls` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "capitalized-calls-all-caps-method.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "component.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "destructuring-mixed-scope-and-local-variables-with-default.js",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "early-return-nested-early-return-within-reactive-scope.js"),
    // Non-null method callee bypasses `EffectDerivationsOfState` lint/validation (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "effect-derived-computations/derived-state-from-prop-setter-ternary.js",
    ),
    // Non-null method callee alters `MethodCall` lowering (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.bug-invariant-codegen-methodcall.js"),
    // Non-null method callee bypasses `CapitalizedCalls` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.capitalized-method-call.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-bound-closure-later-store.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-bound-closure.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-factory-apply-parameter-capture.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-factory-bound-later-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-factory-bound-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-factory-bound-twice.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-factory-call-parameter-capture.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-filter-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-foreach-array-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-foreach-destructured-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-foreach-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-function-apply-receiver.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-function-call-receiver.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-generator-argument-snapshot.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-generator-direct-resumed.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-generator-later-capture.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-generator-resumed.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-map-foreach-key.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-map-foreach-value.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-map-parameter.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-map-set-foreach.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-parameter-apply-callback.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-parameter-bound-callback.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-parameter-call-callback.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-rest-factory-apply-index-1.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-rest-factory-for-each.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-set-add-foreach.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-set-deferred-add.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-set-foreach-key.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-set-foreach-value.js"),
    // Non-null method callee bypasses async `Immutability` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "error.invalid-async-sync-wrapper-array-callback.js"),
    // Non-null method callee alters nested `MethodCall` lowering (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "error.todo-nested-method-calls-lower-property-load-into-temporary.js",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "escape-analysis-jsx-child.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "fbt/fbt-param-with-newline.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "fbt/fbt-param-with-quotes.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "fbt/fbt-param-with-unicode.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "fbt/fbt-to-string.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "function-expression-prototype-call.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "global-types/map-constructor.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "global-types/set-add-mutate.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "global-types/set-constructor-arg.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "global-types/set-constructor.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "inner-function/nullable-objects/array-map-simple.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "jsx-outlining-child-stored-in-id.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "method-call-computed.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "method-call-scope-merge-mutable-range-sync.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "new-mutability/array-map-captures-receiver-noAlias.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "new-mutability/array-push.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "new-mutability/set-add-mutate.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "new-mutability/transitivity-add-captured-array-to-itself.tsx"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "no-alias-callback-conditional-use-does-not-return-closure.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "object-keys.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "object-values.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "overlapping-scopes-shadowing-within-block.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "overlapping-scopes-within-block.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "pattern4_bare_type.js"),
    // Non-null method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "preserve-memo-validation/error.useCallback-property-call-dep.ts",
    ),
    // Non-null method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "preserve-memo-validation/error.useMemo-property-call-chained-object.ts",
    ),
    // Non-null method callee bypasses `PreserveManualMemo` validation (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "preserve-memo-validation/error.useMemo-property-call-dep.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/early-return-nested-early-return-within-reactive-scope.js",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/infer-component-props-non-null.tsx",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "propagate-scope-deps-hir-fork/infer-non-null-destructure.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/reduce-reactive-deps/memberexpr-join-optional-chain2.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/try-catch-maybe-null-dependency.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/try-catch-mutate-outer-value.js",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "propagate-scope-deps-hir-fork/try-catch-try-value-modified-in-catch-escaping.js",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "reactive-scopes-if.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "readonly-object-method-calls-mutable-lambda.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-poisoned/break-poisons-outer-scope.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-poisoned/reduce-if-nonexhaustive-poisoned-deps.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-poisoned/reduce-if-nonexhaustive-poisoned-deps1.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-poisoned/return-poisons-outer-scope.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-unpoisoned/else-branch-scope-unpoisoned.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-unpoisoned/reduce-if-exhaustive-nonpoisoned-deps.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (
        RelationId::Mr7bNonNullCallee,
        "reduce-reactive-deps/jump-unpoisoned/reduce-if-exhaustive-nonpoisoned-deps1.ts",
    ),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "reduce-reactive-deps/memberexpr-join-optional-chain2.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "reduce-reactive-deps/reduce-if-exhaustive-poisoned-deps.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "repro-memoize-array-with-immutable-map-after-hook.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "repro-memoize-for-of-collection-when-loop-body-returns.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "repro-object-fromEntries-entries.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "repro-undefined-expression-of-jsxexpressioncontainer.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "todo-granular-iterator-semantics.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "todo.memoize-loops-that-produce-memoizeable-values.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "try-catch-maybe-null-dependency.ts"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "try-catch-mutate-outer-value.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "try-catch-try-value-modified-in-catch-escaping.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "try-catch-within-mutable-range.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "type-inference-array-from.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "update-expression-context-identifier-in-map.js"),
    // Non-null method callee drops `MethodCall` receiver (`build_hir.rs:3937`)
    (RelationId::Mr7bNonNullCallee, "use-operator-in-map.js"),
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
    // MR4: Filtered double-compilation idempotence (15 entries — 1 B6 + 1 D7 + 13 D8)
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
    // Pass 2 crashes with fatal `Invariant` (`Unexpected empty block with goto terminal`) on `for`-update sequence
    (RelationId::Mr4DoubleCompile, "for-logical.js"),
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
