// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

//! Optimizes the code for running in an SSR environment.
//!
//! Assumes that setState will not be called during render during initial mount,
//! which allows inlining useState/useReducer.
//!
//! Optimizations:
//! - Inline useState/useReducer (when neither the tuple nor dropped bindings remain used)
//! - Remove effects (useEffect, useLayoutEffect, useInsertionEffect)
//! - Remove event handlers (functions that call setState, dispatch, or startTransition)
//! - Remove known event handler props and ref props from builtin JSX tags
//! - Inline useEffectEvent to its argument
//!
//! Ported from TypeScript `src/Optimization/OptimizeForSSR.ts`.

use oxc_allocator::ArenaVec;
use rustc_hash::FxHashMap;

use crate::react_compiler_hir::environment::Environment;
use crate::react_compiler_hir::object_shape::HookKind;
use crate::react_compiler_hir::visitors::{
    each_instruction_value_lvalue, each_instruction_value_operand, each_terminal_operand,
};
use crate::react_compiler_hir::{
    ArrayPatternElement, DeclarationId, HirFunction, IdentifierId, InstructionId, InstructionValue,
    JsxAttribute, JsxTag, LValue, Pattern, Place, PlaceOrSpread, PrimitiveValue, is_array_type,
    is_dispatch_type, is_plain_object_type, is_primitive_type, is_set_state_type,
    is_start_transition_type,
};
use oxc_span::Span;

/// Optimizes a function for SSR by inlining state hooks, removing effects,
/// removing event handlers, and stripping known event handler / ref JSX props.
///
/// Corresponds to TS `optimizeForSSR(fn: HIRFunction): void`.
pub fn optimize_for_ssr<'a>(func: &mut HirFunction<'a>, env: &Environment<'a>) {
    // Phase 1: Prune non-render constructs first so event handlers and effects
    // that only referenced a state setter or reducer dispatcher are removed
    // before we check whether dropped destructure bindings still have live uses.
    //
    // - Replace FunctionExpression with Primitive(undefined) if it calls setState/dispatch/startTransition
    // - Remove known event handler props and ref props from builtin JSX tags
    // - Replace useEffectEvent(fn) with LoadLocal(fn)
    // - Replace useEffect/useLayoutEffect/useInsertionEffect with Primitive(undefined)
    for (_block_id, block) in &mut func.body.blocks {
        for &instr_id in &block.instructions {
            let instr = &mut func.instructions[instr_id.index()];
            match &instr.value {
                InstructionValue::FunctionExpression { lowered_func, span, .. } => {
                    let inner_func = &env.functions[lowered_func.func];
                    if has_known_non_render_call(inner_func, env) {
                        let span = *span;
                        instr.value =
                            InstructionValue::Primitive { value: PrimitiveValue::Undefined, span };
                    }
                }
                InstructionValue::JsxExpression { tag: JsxTag::Builtin(builtin), .. } => {
                    // Only optimize non-custom-element builtin tags
                    if !builtin.name.contains('-') {
                        // Retain only props that are not known event handlers and not "ref"
                        if let InstructionValue::JsxExpression { props, .. } = &mut instr.value {
                            props.retain(|prop| match prop {
                                JsxAttribute::SpreadAttribute { .. } => true,
                                JsxAttribute::Attribute { name, .. } => {
                                    !is_known_event_handler(name) && name != "ref"
                                }
                            });
                        }
                    }
                }
                InstructionValue::MethodCall { property, args, span, .. }
                | InstructionValue::CallExpression { callee: property, args, span, .. } => {
                    let callee_id = property.identifier;
                    let hook_kind = get_hook_kind(env, callee_id);
                    match hook_kind {
                        Some(HookKind::UseEffectEvent) => {
                            if args.len() == 1
                                && let PlaceOrSpread::Place(arg) = &args[0]
                            {
                                let span = *span;
                                instr.value = InstructionValue::LoadLocal { place: *arg, span };
                            }
                        }
                        Some(
                            HookKind::UseEffect
                            | HookKind::UseLayoutEffect
                            | HookKind::UseInsertionEffect,
                        ) => {
                            let span = *span;
                            instr.value = InstructionValue::Primitive {
                                value: PrimitiveValue::Undefined,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    // Phase 2: Identify useState/useReducer calls that can be safely inlined.
    //
    // For useState(initialValue) where initialValue is primitive/object/array,
    // store a LoadLocal of the initial value.
    //
    // For useReducer(reducer, initialArg) store a LoadLocal of initialArg.
    // For useReducer(reducer, initialArg, init) store a CallExpression of init(initialArg).
    //
    // Unlike the TS implementation, we also track every dropped binding from
    // `arr.items[1..]` (such as `setVal` or `dispatch`) and cancel inlining if
    // any surviving instruction, closure capture, phi, or terminal still
    // references it. This avoids emitting undeclared identifiers or leaving
    // dangling SSA references in the IR.
    let mut inlined_state: FxHashMap<IdentifierId, InlinedStateReplacement> = FxHashMap::default();
    let mut destructured_state: FxHashMap<IdentifierId, InstructionId> = FxHashMap::default();
    let mut dropped_id_to_state: FxHashMap<IdentifierId, IdentifierId> = FxHashMap::default();
    let mut dropped_decl_to_state: FxHashMap<DeclarationId, IdentifierId> = FxHashMap::default();

    for (_block_id, block) in &func.body.blocks {
        if !inlined_state.is_empty() {
            for phi in &block.phis {
                for operand in phi.operands.values() {
                    let id = env.identifiers[operand.identifier].id;
                    inlined_state.remove(&id);
                }
            }
        }
        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            match &instr.value {
                InstructionValue::Destructure { value, lvalue, .. } => {
                    let value_id = env.identifiers[value.identifier].id;
                    if inlined_state.contains_key(&value_id)
                        && !destructured_state.contains_key(&value_id)
                        && let Pattern::Array(arr) = &lvalue.pattern
                        && !arr.items.is_empty()
                        && let ArrayPatternElement::Place(_) = &arr.items[0]
                    {
                        destructured_state.insert(value_id, instr_id);
                        for item in &arr.items[1..] {
                            let place = match item {
                                ArrayPatternElement::Place(p) => p,
                                ArrayPatternElement::Spread(s) => &s.place,
                                ArrayPatternElement::Hole => continue,
                            };
                            let ident = &env.identifiers[place.identifier];
                            dropped_id_to_state.insert(ident.id, value_id);
                            dropped_decl_to_state.insert(ident.declaration_id, value_id);
                        }
                        // Allow single destructuring of inlined state tuple
                        continue;
                    }
                }
                InstructionValue::MethodCall { property, args, .. }
                | InstructionValue::CallExpression { callee: property, args, .. } => {
                    let callee_id = property.identifier;
                    let hook_kind = get_hook_kind(env, callee_id);
                    match hook_kind {
                        Some(HookKind::UseReducer) => {
                            if args.len() == 2 {
                                if let (PlaceOrSpread::Place(_), PlaceOrSpread::Place(arg)) =
                                    (&args[0], &args[1])
                                {
                                    let lvalue_id = env.identifiers[instr.lvalue.identifier].id;
                                    inlined_state.insert(
                                        lvalue_id,
                                        InlinedStateReplacement::LoadLocal {
                                            place: *arg,
                                            span: arg.span,
                                        },
                                    );
                                }
                            } else if args.len() == 3
                                && let (
                                    PlaceOrSpread::Place(_),
                                    PlaceOrSpread::Place(arg),
                                    PlaceOrSpread::Place(initializer),
                                ) = (&args[0], &args[1], &args[2])
                            {
                                let lvalue_id = env.identifiers[instr.lvalue.identifier].id;
                                let call_span = instr.value.span().copied();
                                inlined_state.insert(
                                    lvalue_id,
                                    InlinedStateReplacement::CallExpression {
                                        callee: *initializer,
                                        arg: *arg,
                                        span: call_span,
                                    },
                                );
                            }
                        }
                        Some(HookKind::UseState) if args.len() == 1 => {
                            if let PlaceOrSpread::Place(arg) = &args[0] {
                                let arg_type = &env.types[env.identifiers[arg.identifier].type_];
                                if is_primitive_type(arg_type)
                                    || is_plain_object_type(arg_type)
                                    || is_array_type(arg_type)
                                {
                                    let lvalue_id = env.identifiers[instr.lvalue.identifier].id;
                                    inlined_state.insert(
                                        lvalue_id,
                                        InlinedStateReplacement::LoadLocal {
                                            place: *arg,
                                            span: arg.span,
                                        },
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }

            // Any use of useState/useReducer return besides destructuring prevents inlining
            if !inlined_state.is_empty() {
                let operands = each_instruction_value_operand(&instr.value, env);
                for operand in &operands {
                    let id = env.identifiers[operand.identifier].id;
                    inlined_state.remove(&id);
                }
            }
        }
        if !inlined_state.is_empty() {
            let operands = each_terminal_operand(&block.terminal);
            for operand in &operands {
                let id = env.identifiers[operand.identifier].id;
                inlined_state.remove(&id);
            }
        }
    }

    // Cancel inlining for any state hook whose dropped setter/dispatch/rest
    // binding is still referenced anywhere in the function after Phase 1.
    if !inlined_state.is_empty() && !dropped_decl_to_state.is_empty() {
        let cancel_if_dropped =
            |place: &Place,
             inlined_state: &mut FxHashMap<IdentifierId, InlinedStateReplacement>| {
                let ident = &env.identifiers[place.identifier];
                if let Some(state_id) = dropped_id_to_state.get(&ident.id) {
                    inlined_state.remove(state_id);
                }
                if let Some(state_id) = dropped_decl_to_state.get(&ident.declaration_id) {
                    inlined_state.remove(state_id);
                }
            };

        for (_block_id, block) in &func.body.blocks {
            if inlined_state.is_empty() {
                break;
            }
            for phi in &block.phis {
                cancel_if_dropped(&phi.place, &mut inlined_state);
                for operand in phi.operands.values() {
                    cancel_if_dropped(operand, &mut inlined_state);
                }
            }
            for &instr_id in &block.instructions {
                let instr = &func.instructions[instr_id.index()];
                for operand in &each_instruction_value_operand(&instr.value, env) {
                    cancel_if_dropped(operand, &mut inlined_state);
                }
                let is_state_destructure = matches!(&instr.value, InstructionValue::Destructure { value, .. }
                        if destructured_state.get(&env.identifiers[value.identifier].id)
                            == Some(&instr_id));
                if !is_state_destructure {
                    for lvalue in &each_instruction_value_lvalue(&instr.value) {
                        cancel_if_dropped(lvalue, &mut inlined_state);
                    }
                }
            }
            for operand in &each_terminal_operand(&block.terminal) {
                cancel_if_dropped(operand, &mut inlined_state);
            }
        }
    }

    if inlined_state.is_empty() {
        return;
    }

    // Phase 3: Apply state hook inlining.
    // - Replace Destructure of inlined state with StoreLocal
    // - Replace useState/useReducer with their inlined replacement
    for (_block_id, block) in &mut func.body.blocks {
        for &instr_id in &block.instructions {
            let instr = &mut func.instructions[instr_id.index()];
            match &instr.value {
                InstructionValue::Destructure { value, lvalue, span } => {
                    let value_id = env.identifiers[value.identifier].id;
                    if inlined_state.contains_key(&value_id)
                        && let Pattern::Array(arr) = &lvalue.pattern
                        && !arr.items.is_empty()
                        && let ArrayPatternElement::Place(first_place) = &arr.items[0]
                    {
                        let span = *span;
                        let kind = lvalue.kind;
                        instr.value = InstructionValue::StoreLocal {
                            lvalue: LValue { place: *first_place, kind },
                            value: *value,
                            span,
                        };
                    }
                }
                InstructionValue::MethodCall { property, .. }
                | InstructionValue::CallExpression { callee: property, .. } => {
                    let callee_id = property.identifier;
                    let hook_kind = get_hook_kind(env, callee_id);
                    if matches!(hook_kind, Some(HookKind::UseReducer | HookKind::UseState)) {
                        let lvalue_id = env.identifiers[instr.lvalue.identifier].id;
                        if let Some(replacement) = inlined_state.get(&lvalue_id) {
                            instr.value = match replacement {
                                InlinedStateReplacement::LoadLocal { place, span } => {
                                    InstructionValue::LoadLocal { place: *place, span: *span }
                                }
                                InlinedStateReplacement::CallExpression { callee, arg, span } => {
                                    InstructionValue::CallExpression {
                                        callee: *callee,
                                        args: ArenaVec::from_array_in(
                                            [PlaceOrSpread::Place(*arg)],
                                            &env.allocator,
                                        ),
                                        span: *span,
                                    }
                                }
                            };
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Replacement values for inlined useState/useReducer calls.
#[derive(Debug, Clone)]
enum InlinedStateReplacement {
    /// Replace with `LoadLocal { place }` — used for useState and useReducer(reducer, initialArg)
    LoadLocal { place: Place, span: Option<Span> },
    /// Replace with `CallExpression { callee, args: [arg] }` — used for useReducer(reducer, initialArg, init)
    CallExpression { callee: Place, arg: Place, span: Option<Span> },
}

/// Returns true if the function body contains a call to setState, dispatch, or
/// startTransition. This identifies functions that are event handlers and can
/// be replaced with undefined during SSR.
///
/// Corresponds to TS `hasKnownNonRenderCall(fn: HIRFunction): boolean`.
fn has_known_non_render_call(func: &HirFunction, env: &Environment) -> bool {
    for (_block_id, block) in &func.body.blocks {
        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            if let InstructionValue::CallExpression { callee, .. } = &instr.value {
                let callee_type = &env.types[env.identifiers[callee.identifier].type_];
                // Unlike the TS implementation, also recognize `BuiltInDispatch`
                // from `useReducer` so event handlers calling `dispatch(...)`
                // are pruned consistently with `setState(...)`.
                if is_set_state_type(callee_type)
                    || is_dispatch_type(callee_type)
                    || is_start_transition_type(callee_type)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns true if the prop name matches the known event handler pattern `on[A-Z]`.
fn is_known_event_handler(prop: &str) -> bool {
    if prop.len() < 3 {
        return false;
    }
    if !prop.starts_with("on") {
        return false;
    }
    let third_char = prop.as_bytes()[2];
    third_char.is_ascii_uppercase()
}

/// Get the hook kind for an identifier, if its type represents a hook.
fn get_hook_kind(env: &Environment, identifier_id: IdentifierId) -> Option<HookKind> {
    env.get_hook_kind_for_id(identifier_id).ok().flatten().cloned()
}
