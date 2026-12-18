// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

//! Compilation pipeline for a single function.
//!
//! Analogous to TS `Pipeline.ts` (`compileFn` → `run` → `runWithEnvironment`).
//! Currently runs BuildHIR (lowering) and PruneMaybeThrows.

use oxc_allocator::GetAllocator;
use oxc_diagnostics::Diagnostics;

use crate::diagnostics;
use crate::react_compiler_hir::environment::Environment;
use crate::react_compiler_hir::environment::OutputMode;
use crate::react_compiler_hir::environment_config::{EnvironmentConfig, ExhaustiveEffectDepsMode};
use crate::react_compiler_hir::{
    HirFunction, InstructionValue, ReactFunctionType, assert_consistent_identifiers,
    assert_terminal_preds_exist, assert_terminal_successors_exist, assert_valid_block_nesting,
    is_use_effect_hook_type, is_use_insertion_effect_hook_type, is_use_layout_effect_hook_type,
};
use crate::react_compiler_inference::align_method_call_scopes;
use crate::react_compiler_inference::align_object_method_scopes;
use crate::react_compiler_inference::align_reactive_scopes_to_block_scopes_hir;
use crate::react_compiler_inference::analyse_functions;
use crate::react_compiler_inference::build_reactive_scope_terminals_hir;
use crate::react_compiler_inference::flatten_reactive_loops_hir;
use crate::react_compiler_inference::flatten_scopes_with_hooks_or_use_hir;
use crate::react_compiler_inference::infer_mutation_aliasing_effects;
use crate::react_compiler_inference::infer_mutation_aliasing_ranges;
use crate::react_compiler_inference::infer_reactive_places;
use crate::react_compiler_inference::infer_reactive_scope_variables;
use crate::react_compiler_inference::memoize_fbt_and_macro_operands_in_same_scope;
use crate::react_compiler_inference::merge_overlapping_reactive_scopes_hir;
use crate::react_compiler_inference::propagate_scope_dependencies_hir;
use crate::react_compiler_lowering::FunctionNode;
use crate::react_compiler_lowering::lower;
use crate::react_compiler_optimization::constant_propagation;
use crate::react_compiler_optimization::dead_code_elimination;
use crate::react_compiler_optimization::drop_manual_memoization;
use crate::react_compiler_optimization::hoist_jsx_prop_literals;
use crate::react_compiler_optimization::inline_immediately_invoked_function_expressions;
use crate::react_compiler_optimization::merge_consecutive_blocks::merge_consecutive_blocks;
use crate::react_compiler_optimization::name_anonymous_functions;
use crate::react_compiler_optimization::optimize_for_ssr;
use crate::react_compiler_optimization::optimize_props_method_calls;
use crate::react_compiler_optimization::outline_functions;
use crate::react_compiler_optimization::outline_jsx;
use crate::react_compiler_optimization::prune_maybe_throws;
use crate::react_compiler_optimization::prune_unused_labels_hir;
use crate::react_compiler_reactive_scopes::assert_scope_instructions_within_scopes;
use crate::react_compiler_reactive_scopes::assert_well_formed_break_targets;
use crate::react_compiler_reactive_scopes::build_reactive_function;
use crate::react_compiler_reactive_scopes::codegen_function;
use crate::react_compiler_reactive_scopes::extract_scope_declarations_from_destructuring;
use crate::react_compiler_reactive_scopes::merge_reactive_scopes_that_invalidate_together;
use crate::react_compiler_reactive_scopes::promote_used_temporaries;
use crate::react_compiler_reactive_scopes::propagate_early_returns;
use crate::react_compiler_reactive_scopes::prune_always_invalidating_scopes;
use crate::react_compiler_reactive_scopes::prune_hoisted_contexts;
use crate::react_compiler_reactive_scopes::prune_non_escaping_scopes;
use crate::react_compiler_reactive_scopes::prune_non_reactive_dependencies;
use crate::react_compiler_reactive_scopes::prune_unused_labels;
use crate::react_compiler_reactive_scopes::prune_unused_lvalues;
use crate::react_compiler_reactive_scopes::prune_unused_scopes;
use crate::react_compiler_reactive_scopes::rename_variables;
use crate::react_compiler_reactive_scopes::stabilize_block_ids;
use crate::react_compiler_ssa::eliminate_redundant_phi;
use crate::react_compiler_ssa::enter_ssa;
use crate::react_compiler_ssa::rewrite_instruction_kinds_based_on_reassignment;
use crate::react_compiler_typeinference::infer_types;
use crate::react_compiler_validation::validate_context_variable_lvalues;
use crate::react_compiler_validation::validate_exhaustive_dependencies;
use crate::react_compiler_validation::validate_hooks_usage;
use crate::react_compiler_validation::validate_locals_not_reassigned_after_render;
use crate::react_compiler_validation::validate_no_capitalized_calls;
use crate::react_compiler_validation::validate_no_derived_computations_in_effects;
use crate::react_compiler_validation::validate_no_derived_computations_in_effects_exp;
use crate::react_compiler_validation::validate_no_freezing_known_mutable_functions;
use crate::react_compiler_validation::validate_no_jsx_in_try_statement;
use crate::react_compiler_validation::validate_no_ref_access_in_render;
use crate::react_compiler_validation::validate_no_set_state_in_effects;
use crate::react_compiler_validation::validate_no_set_state_in_render;
use crate::react_compiler_validation::validate_preserved_manual_memoization;
use crate::react_compiler_validation::validate_static_components;
use crate::react_compiler_validation::validate_use_memo;
#[cfg(any(test, feature = "verify_ir"))]
use crate::react_compiler_verify::{
    self, HirCheckpointConfig, HirStage, ReactiveCheckpointConfig, ReactiveStage,
};
use crate::scope::*;

use super::compile_result::FunctionCompile;
use super::imports::ProgramContext;
use crate::options::CompilerOutputMode;

#[cfg(any(test, feature = "verify_ir"))]
macro_rules! verify_hir_pass {
    ($guard:expr, $hir:expr, $env:expr, $pass:literal, $stage:expr, dom: $dom:expr, nest: $nest:expr, inner: $inner:expr) => {
        if let Some(ref guard) = $guard {
            react_compiler_verify::checkpoint_hir(
                guard,
                $hir,
                $env,
                HirCheckpointConfig {
                    pass: $pass,
                    stage: $stage,
                    check_dominance: $dom,
                    check_nesting: $nest,
                    check_inner: $inner,
                },
            );
        }
    };
}

#[cfg(not(any(test, feature = "verify_ir")))]
macro_rules! verify_hir_pass {
    ($($tt:tt)*) => {};
}

#[cfg(any(test, feature = "verify_ir"))]
macro_rules! verify_reactive_pass {
    ($guard:expr, $rf:expr, $env:expr, $pass:literal, $stage:expr) => {
        if let Some(ref guard) = $guard {
            react_compiler_verify::checkpoint_reactive(
                guard,
                $rf,
                $env,
                ReactiveCheckpointConfig { pass: $pass, stage: $stage },
            );
        }
    };
}

#[cfg(not(any(test, feature = "verify_ir")))]
macro_rules! verify_reactive_pass {
    ($($tt:tt)*) => {};
}

/// Run the compilation pipeline on a single function.
///
/// On failure, returns the diagnostics of the failed compilation attempt.
#[allow(clippy::too_many_arguments)]
pub fn compile_fn<'a, const EMIT: bool>(
    ast: &oxc_ast::builder::AstBuilder<'a>,
    func: &FunctionNode<'_, 'a>,
    scope: &ScopeResolver<'_, 'a>,
    fn_type: ReactFunctionType,
    mode: CompilerOutputMode,
    env_config: &EnvironmentConfig,
    context: &mut ProgramContext<'a>,
    is_symbol_shadowed: bool,
) -> Result<FunctionCompile<'a>, Diagnostics> {
    let mut env = Environment::with_config(ast.allocator(), env_config.clone());
    env.fn_type = fn_type;
    env.output_mode = match mode {
        CompilerOutputMode::Ssr => OutputMode::Ssr,
        CompilerOutputMode::Client => OutputMode::Client,
        CompilerOutputMode::Lint => OutputMode::Lint,
    };
    env.instrument_fn_name = context.instrument_fn_name;
    env.instrument_gating_name = context.instrument_gating_name;
    env.hook_guard_name = context.hook_guard_name;
    env.memo_cache_name = context.memo_cache_name;
    env.is_symbol_shadowed = is_symbol_shadowed;
    env.seed_uid_known_names(context.known_referenced_names());

    #[cfg(any(test, feature = "verify_ir"))]
    let verify_guard = react_compiler_verify::enter_compile_fn();
    #[cfg(any(test, feature = "verify_ir"))]
    let mut hir_stage = HirStage::default();
    #[cfg(any(test, feature = "verify_ir"))]
    let mut rf_stage = ReactiveStage::default();

    let mut hir = lower(func, scope, &mut env)?;

    // Check for Invariant errors after lowering, before logging HIR.
    // In TS, Invariant errors throw from recordError(), aborting lower() before
    // the HIR entry is logged. The thrown error contains ONLY the Invariant error,
    // not other recorded (non-Invariant) errors.
    if env.has_invariant_errors() {
        return Err(env.take_invariant_errors());
    }

    // Lowering flags syntax whose semantics are not yet preserved by a rewrite.
    // Keep the source without a diagnostic so other functions still compile.
    // A rewrite bailout must not suppress read-only lint validation.
    if let Some(reason) = env.skip_compilation_reason
        && env.output_mode != OutputMode::Lint
    {
        return Ok(FunctionCompile::Skipped(reason));
    }

    verify_hir_pass!(verify_guard, &hir, &env, "01_lower", hir_stage, dom: false, nest: false, inner: true);

    prune_maybe_throws(&mut hir, &mut env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "02_prune_maybe_throws_1", hir_stage, dom: false, nest: false, inner: true);

    validate_context_variable_lvalues(&hir, &mut env)?;

    let void_memo_errors = validate_use_memo(&hir, &mut env);
    log_errors_as_events(&void_memo_errors, context);

    drop_manual_memoization(&mut hir, &mut env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "03_drop_manual_memoization", hir_stage, dom: false, nest: false, inner: true);

    inline_immediately_invoked_function_expressions(&mut hir, &mut env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "04_inline_iifes", hir_stage, dom: false, nest: false, inner: true);

    merge_consecutive_blocks(&mut hir, &mut env.functions, env.allocator)?;
    verify_hir_pass!(verify_guard, &hir, &env, "05_merge_consecutive_blocks", hir_stage, dom: false, nest: false, inner: true);

    assert_consistent_identifiers(&hir, &env.identifiers)?;
    assert_terminal_successors_exist(&hir)?;

    enter_ssa(&mut hir, &mut env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_ssa = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "06_enter_ssa", hir_stage, dom: true, nest: false, inner: true);

    eliminate_redundant_phi(&mut hir, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_elim_redundant_phi = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "07_eliminate_redundant_phi", hir_stage, dom: true, nest: false, inner: true);

    assert_consistent_identifiers(&hir, &env.identifiers)?;

    constant_propagation(&mut hir, &mut env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "08_constant_propagation", hir_stage, dom: true, nest: false, inner: true);

    infer_types(&mut hir, &mut env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_infer_types = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "09_infer_types", hir_stage, dom: false, nest: false, inner: true);

    if env.enable_validations() {
        if env.config.validate_hooks_usage {
            validate_hooks_usage(&hir, &mut env)?;
        }

        if env.config.validate_no_capitalized_calls.is_some() {
            validate_no_capitalized_calls(&hir, &mut env)?;
        }
    }

    optimize_props_method_calls(&mut hir, &env);
    verify_hir_pass!(verify_guard, &hir, &env, "10_optimize_props_method_calls", hir_stage, dom: true, nest: false, inner: true);

    // Async function components are Server Components: they render once per
    // request and never re-render, so `Date.now()` / `Math.random()` are not a
    // purity hazard. Nested functions are analysed with this same config, which
    // covers callbacks that run during that render. Async hooks are not
    // components and stay checked. The upstream React Compiler does not
    // special-case this (facebook/react#34834).
    if hir.is_async && env.fn_type == ReactFunctionType::Component {
        env.config.validate_no_impure_functions_in_render = false;
    }

    analyse_functions(&mut hir, &mut env, &mut |_inner_func, _inner_env| {})?;

    if env.has_invariant_errors() {
        return Err(env.take_invariant_errors());
    }
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.inner_post_analyse = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "11_analyse_functions", hir_stage, dom: true, nest: false, inner: true);

    infer_mutation_aliasing_effects(&mut hir, &mut env, false)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_aliasing_effects = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "12_infer_mutation_aliasing_effects", hir_stage, dom: false, nest: false, inner: false);

    if env.output_mode == OutputMode::Ssr {
        optimize_for_ssr(&mut hir, &env);
        verify_hir_pass!(verify_guard, &hir, &env, "13_optimize_for_ssr", hir_stage, dom: true, nest: false, inner: false);
    }

    dead_code_elimination(&mut hir, &env);
    verify_hir_pass!(verify_guard, &hir, &env, "14_dead_code_elimination", hir_stage, dom: true, nest: false, inner: true);

    prune_maybe_throws(&mut hir, &mut env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "15_prune_maybe_throws_2", hir_stage, dom: true, nest: false, inner: true);

    infer_mutation_aliasing_ranges(&mut hir, &mut env, false)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_aliasing_ranges = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "16_infer_mutation_aliasing_ranges", hir_stage, dom: false, nest: false, inner: false);

    if env.enable_validations() {
        validate_locals_not_reassigned_after_render(&hir, &mut env);

        if env.config.validate_ref_access_during_render {
            validate_no_ref_access_in_render(&hir, &mut env);
        }

        if env.config.validate_no_set_state_in_render {
            validate_no_set_state_in_render(&hir, &mut env)?;
        }

        if env.config.validate_no_derived_computations_in_effects_exp
            && env.output_mode == OutputMode::Lint
        {
            let errors = validate_no_derived_computations_in_effects_exp(&hir, &env)?;
            log_errors_as_events(&errors, context);
        } else if env.config.validate_no_derived_computations_in_effects {
            validate_no_derived_computations_in_effects(&hir, &mut env)?;
        }

        if env.config.validate_no_set_state_in_effects && env.output_mode == OutputMode::Lint {
            let errors = validate_no_set_state_in_effects(&hir, &env)?;
            log_errors_as_events(&errors, context);
        }

        if env.config.validate_no_jsx_in_try_statements && env.output_mode == OutputMode::Lint {
            let errors = validate_no_jsx_in_try_statement(&hir, &env.functions);
            log_errors_as_events(&errors, context);
        }

        validate_no_freezing_known_mutable_functions(&hir, &mut env);
    }

    // Lint does not emit a rewrite. Without useMemo/useCallback there is no
    // manual memoization to validate, so callers that do not need `Todo` and
    // `Invariant` diagnostics can skip the reactive-scope passes below, which
    // only report those. Reactive places are still inferred when an effect hook
    // call needs its dependencies checked.
    if !EMIT
        && env.output_mode == OutputMode::Lint
        && context.opts.lint_skip_reactive_scope_passes
        && !hir_has_start_memoize(&hir)
    {
        if env.enable_validations() {
            if env.config.validate_static_components {
                let errors = validate_static_components(&hir, &env.functions);
                log_errors_as_events(&errors, context);
            }
            if env.config.validate_exhaustive_effect_dependencies != ExhaustiveEffectDepsMode::Off
                && calls_effect_hook(&hir, &env)
            {
                infer_reactive_places(&mut hir, &mut env)?;
                #[cfg(any(test, feature = "verify_ir"))]
                {
                    hir_stage.post_reactive_places = true;
                }
                verify_hir_pass!(verify_guard, &hir, &env, "17_infer_reactive_places", hir_stage, dom: false, nest: false, inner: false);
                validate_exhaustive_dependencies(&mut hir, &mut env)?;
            }
        }
        return finish_lint_fn(&mut env, context);
    }

    infer_reactive_places(&mut hir, &mut env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_reactive_places = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "17_infer_reactive_places", hir_stage, dom: false, nest: false, inner: false);

    if env.enable_validations()
        && (env.config.validate_exhaustive_memoization_dependencies
            || env.config.validate_exhaustive_effect_dependencies != ExhaustiveEffectDepsMode::Off)
    {
        validate_exhaustive_dependencies(&mut hir, &mut env)?;
    }

    rewrite_instruction_kinds_based_on_reassignment(&mut hir, &env)?;
    verify_hir_pass!(verify_guard, &hir, &env, "18_rewrite_instruction_kinds", hir_stage, dom: false, nest: false, inner: true);

    if env.enable_validations()
        && env.config.validate_static_components
        && env.output_mode == OutputMode::Lint
    {
        let errors = validate_static_components(&hir, &env.functions);
        log_errors_as_events(&errors, context);
    }

    if env.enable_memoization() {
        // Unlike the TS implementation, hoist pure outer-scope object and array
        // literals passed as JSX props out of nested functions into their enclosing
        // function so reactive scopes can memoize them (e.g., inline Context values
        // inside render helper functions).
        if EMIT {
            hoist_jsx_prop_literals(&mut hir, &mut env, &context.opts);
            #[cfg(any(test, feature = "verify_ir"))]
            {
                hir_stage.post_hoist_jsx_literals = true;
            }
            verify_hir_pass!(verify_guard, &hir, &env, "19_hoist_jsx_prop_literals", hir_stage, dom: true, nest: false, inner: true);
        }
        infer_reactive_scope_variables(&mut hir, &mut env)?;
        #[cfg(any(test, feature = "verify_ir"))]
        {
            hir_stage.post_scope_vars = true;
        }
        verify_hir_pass!(verify_guard, &hir, &env, "20_infer_reactive_scope_variables", hir_stage, dom: false, nest: false, inner: false);
    }

    let fbt_operands = memoize_fbt_and_macro_operands_in_same_scope(&hir, &mut env);
    verify_hir_pass!(verify_guard, &hir, &env, "21_memoize_fbt_and_macro_operands", hir_stage, dom: false, nest: false, inner: false);

    if env.config.enable_jsx_outlining {
        outline_jsx(&mut hir, &mut env);
        verify_hir_pass!(verify_guard, &hir, &env, "22_outline_jsx", hir_stage, dom: true, nest: false, inner: true);
        #[cfg(any(test, feature = "verify_ir"))]
        if let Some(ref guard) = verify_guard {
            let outlined = env.take_outlined_functions();
            react_compiler_verify::checkpoint_outlined_hir(
                guard,
                &outlined,
                &env,
                "22b_outlined_jsx_fn",
                HirStage::for_outlined_jsx(),
            );
            for entry in outlined {
                env.outline_function(entry.func, entry.fn_type);
            }
        }
    }

    if env.config.enable_name_anonymous_functions {
        name_anonymous_functions(&mut hir, &mut env);
        verify_hir_pass!(verify_guard, &hir, &env, "23_name_anonymous_functions", hir_stage, dom: false, nest: false, inner: true);
    }

    if env.config.enable_function_outlining {
        #[cfg(any(test, feature = "verify_ir"))]
        let prev_outlined_count = if verify_guard.is_some() {
            let prev = env.take_outlined_functions();
            let count = prev.len();
            for entry in prev {
                env.outline_function(entry.func, entry.fn_type);
            }
            count
        } else {
            0
        };
        outline_functions(&mut hir, &mut env, &fbt_operands, &context.opts)?;
        verify_hir_pass!(verify_guard, &hir, &env, "24_outline_functions", hir_stage, dom: true, nest: false, inner: true);
        #[cfg(any(test, feature = "verify_ir"))]
        if let Some(ref guard) = verify_guard {
            let outlined = env.take_outlined_functions();
            react_compiler_verify::checkpoint_outlined_hir(
                guard,
                &outlined[prev_outlined_count..],
                &env,
                "24b_outlined_fn",
                HirStage::for_outlined_function(),
            );
            for entry in outlined {
                env.outline_function(entry.func, entry.fn_type);
            }
        }
    }

    align_method_call_scopes(&mut hir, &mut env);
    verify_hir_pass!(verify_guard, &hir, &env, "25_align_method_call_scopes", hir_stage, dom: false, nest: false, inner: true);

    // Unlike the TS implementation, skip `align_object_method_scopes` when
    // memoization is disabled (SSR mode): `infer_reactive_scope_variables` is
    // skipped above, so object expressions and object methods have no scopes.
    if env.enable_memoization() {
        align_object_method_scopes(&mut hir, &mut env);
        verify_hir_pass!(verify_guard, &hir, &env, "26_align_object_method_scopes", hir_stage, dom: false, nest: false, inner: true);
    }

    prune_unused_labels_hir(&mut hir);
    verify_hir_pass!(verify_guard, &hir, &env, "27_prune_unused_labels_hir", hir_stage, dom: true, nest: false, inner: true);

    align_reactive_scopes_to_block_scopes_hir(&mut hir, &mut env);
    verify_hir_pass!(verify_guard, &hir, &env, "28_align_reactive_scopes_to_block_scopes_hir", hir_stage, dom: false, nest: false, inner: false);

    merge_overlapping_reactive_scopes_hir(&mut hir, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_merge_scopes = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "29_merge_overlapping_reactive_scopes_hir", hir_stage, dom: false, nest: true, inner: false);

    assert_valid_block_nesting(&hir, &env)?;

    build_reactive_scope_terminals_hir(&mut hir, &mut env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_scope_terminals = true;
        hir_stage.expect_all_scopes_have_terminals = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "30_build_reactive_scope_terminals_hir", hir_stage, dom: true, nest: true, inner: false);

    assert_valid_block_nesting(&hir, &env)?;

    flatten_reactive_loops_hir(&mut hir);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_flatten_loops = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "31_flatten_reactive_loops_hir", hir_stage, dom: false, nest: false, inner: false);

    flatten_scopes_with_hooks_or_use_hir(&mut hir, &env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.expect_all_scopes_have_terminals = false;
        hir_stage.post_flatten_hooks = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "32_flatten_scopes_with_hooks_or_use_hir", hir_stage, dom: false, nest: false, inner: false);

    assert_terminal_successors_exist(&hir)?;
    assert_terminal_preds_exist(&hir)?;

    propagate_scope_dependencies_hir(&mut hir, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        hir_stage.post_propagate_deps = true;
    }
    verify_hir_pass!(verify_guard, &hir, &env, "33_propagate_scope_dependencies_hir", hir_stage, dom: false, nest: false, inner: false);

    let mut reactive_fn = build_reactive_function(&hir, &env)?;
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "34_build_reactive_function", rf_stage);

    assert_well_formed_break_targets(&reactive_fn, &env)?;

    prune_unused_labels(&mut reactive_fn, &env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_prune_unused_labels = true;
    }
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "35_prune_unused_labels", rf_stage);

    assert_scope_instructions_within_scopes(&reactive_fn, &env)?;

    prune_non_escaping_scopes(&mut reactive_fn, &mut env)?;
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "36_prune_non_escaping_scopes",
        rf_stage
    );

    prune_non_reactive_dependencies(&mut reactive_fn, &mut env);
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "37_prune_non_reactive_dependencies",
        rf_stage
    );

    prune_unused_scopes(&mut reactive_fn, &env)?;
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "38_prune_unused_scopes", rf_stage);

    merge_reactive_scopes_that_invalidate_together(&mut reactive_fn, &mut env)?;
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "39_merge_reactive_scopes_that_invalidate_together",
        rf_stage
    );

    prune_always_invalidating_scopes(&mut reactive_fn, &env)?;
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "40_prune_always_invalidating_scopes",
        rf_stage
    );

    propagate_early_returns(&mut reactive_fn, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_propagate_early_returns = true;
    }
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "41_propagate_early_returns", rf_stage);

    prune_unused_lvalues(&mut reactive_fn, &env);
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "42_prune_unused_lvalues", rf_stage);

    promote_used_temporaries(&mut reactive_fn, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_promote_used_temporaries = true;
    }
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "43_promote_used_temporaries",
        rf_stage
    );

    extract_scope_declarations_from_destructuring(&mut reactive_fn, &mut env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_extract_destructuring = true;
    }
    verify_reactive_pass!(
        verify_guard,
        &reactive_fn,
        &env,
        "44_extract_scope_declarations_from_destructuring",
        rf_stage
    );

    stabilize_block_ids(&mut reactive_fn, &mut env);
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "45_stabilize_block_ids", rf_stage);

    let unique_identifiers = rename_variables(&mut reactive_fn, &mut env);
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_rename_variables = true;
    }
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "46_rename_variables", rf_stage);

    for name in &unique_identifiers {
        context.add_new_reference(*name);
    }

    prune_hoisted_contexts(&mut reactive_fn, &env)?;
    #[cfg(any(test, feature = "verify_ir"))]
    {
        rf_stage.post_prune_hoisted_contexts = true;
    }
    verify_reactive_pass!(verify_guard, &reactive_fn, &env, "47_prune_hoisted_contexts", rf_stage);

    if env.config.enable_preserve_existing_memoization_guarantees
        || env.config.validate_preserve_existing_memoization_guarantees
    {
        validate_preserved_manual_memoization(&reactive_fn, &mut env);
    }

    // NOTE: we intentionally do NOT register the memo cache import here.
    // The local name is reserved up front by `ProgramContext::reserve_memo_cache_name`,
    // and the import itself is registered in `ox_transform_program` only when an applied
    // function uses memo slots. Registering it here would cause a spurious
    // `import { c as _c }` when a function compiles with memo slots but is later
    // discarded (e.g., due to "use no memo" opt-out or errors), while other functions
    // in the same file compile to 0 memo slots.

    // Stage 2 Phase 1: `validate_source_locations` operated on the Babel-shaped
    // codegen result and is disabled while the oxc emission is stubbed. It will be
    // reinstated (or dropped) once the oxc back-end emits real function bodies.

    let output = if EMIT {
        let codegen_fn = codegen_function(
            ast,
            &reactive_fn,
            &mut env,
            unique_identifiers,
            fbt_operands,
            &context.opts,
        )
        .map_err(Diagnostics::from)?;
        #[cfg(any(test, feature = "verify_ir"))]
        if let Some(ref guard) = verify_guard {
            react_compiler_verify::checkpoint_codegen(guard, &reactive_fn, &codegen_fn, &env);
        }
        Some(codegen_fn)
    } else {
        None
    };

    if env.config.throw_unknown_exception_testonly {
        return Err(Diagnostics::from(diagnostics::invariant_unexpected_error()));
    }

    if env.has_errors() {
        // Merge UIDs even on error: in TS, Babel's scope.generateUid() permanently
        // registers names in the scope's `uids` map regardless of whether the function
        // compilation succeeds or fails. Without this merge, failed compilations would
        // "leak" _temp names that subsequent successful compilations wouldn't see,
        // causing numbering mismatches vs TS.
        if let Some(uid_names) = env.take_uid_known_names() {
            context.merge_uid_known_names(&uid_names);
        }
        return Err(env.take_errors());
    }

    if let Some(uid_names) = env.take_uid_known_names() {
        context.merge_uid_known_names(&uid_names);
    }

    if let Some(reason) = env.skip_compilation_reason {
        return Ok(FunctionCompile::Skipped(reason));
    }
    Ok(output.map_or(FunctionCompile::Analyzed, FunctionCompile::Compiled))
}

/// Push a pass's diagnostics (validation / lint / telemetry path),
/// matching TS `env.logErrors()`. No enclosing-function fallback label.
fn log_errors_as_events(errors: &Diagnostics, context: &mut ProgramContext) {
    context.diagnostics.extend(errors.iter().cloned());
}

fn hir_has_start_memoize(hir: &HirFunction<'_>) -> bool {
    hir.instructions
        .iter()
        .any(|instruction| matches!(instruction.value, InstructionValue::StartMemoize { .. }))
}

/// Whether `hir` calls an effect hook, by type — the calls
/// [`validate_exhaustive_dependencies`] checks. Nested functions are not
/// scanned because the validator does not check effect calls inside them.
fn calls_effect_hook(hir: &HirFunction<'_>, env: &Environment<'_>) -> bool {
    hir.instructions.iter().any(|instruction| {
        let callee = match &instruction.value {
            InstructionValue::CallExpression { callee, .. } => callee,
            InstructionValue::MethodCall { property, .. } => property,
            _ => return false,
        };
        let ty = &env.types[env.identifiers[callee.identifier].type_];
        is_use_effect_hook_type(ty)
            || is_use_layout_effect_hook_type(ty)
            || is_use_insertion_effect_hook_type(ty)
    })
}

fn finish_lint_fn<'a>(
    env: &mut Environment<'a>,
    context: &mut ProgramContext<'a>,
) -> Result<FunctionCompile<'a>, Diagnostics> {
    if env.config.throw_unknown_exception_testonly {
        return Err(Diagnostics::from(diagnostics::invariant_unexpected_error()));
    }
    if env.has_errors() {
        if let Some(uid_names) = env.take_uid_known_names() {
            context.merge_uid_known_names(&uid_names);
        }
        return Err(env.take_errors());
    }
    if let Some(uid_names) = env.take_uid_known_names() {
        context.merge_uid_known_names(&uid_names);
    }
    Ok(env.skip_compilation_reason.map_or(FunctionCompile::Analyzed, FunctionCompile::Skipped))
}
