//! HIR (CFG-form) invariant verifier covering Families A, B, C, and D.
//!
//! Uses generation-stamped dense `Vec` scratch buffers reused across passes to
//! minimize allocations during per-pass verification.

use rustc_hash::FxHashSet;

use crate::react_compiler_hir::{
    AliasingEffect, BlockId, DeclarationId, DependencyPathEntry, Effect, EvaluationOrder,
    FunctionId, HirFunction, IdentifierId, IdentifierName, InstructionValue, ParamPattern, Place,
    ScopeId, Terminal, Type, assert_valid_block_nesting,
    environment::Environment,
    instruction_contains_hook_or_use,
    visitors::{
        TerminalBlockList, each_instruction_lvalue, each_instruction_operand,
        each_instruction_value_lvalue, each_instruction_value_operand,
        each_terminal_all_successors, each_terminal_operand, each_terminal_successor,
        terminal_fallthrough,
    },
};

use super::{VerifyFunctionScope, ViolationSink};

/// Which pipeline invariants are established at a given HIR checkpoint.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HirStage {
    pub post_ssa: bool,
    pub post_elim_redundant_phi: bool,
    pub post_infer_types: bool,
    pub post_aliasing_effects: bool,
    pub post_aliasing_ranges: bool,
    pub post_reactive_places: bool,
    pub post_hoist_jsx_literals: bool,
    pub post_scope_vars: bool,
    pub post_merge_scopes: bool,
    pub post_scope_terminals: bool,
    pub expect_all_scopes_have_terminals: bool,
    pub post_flatten_loops: bool,
    pub post_flatten_hooks: bool,
    pub post_propagate_deps: bool,
    pub inner_post_analyse: bool,
}

impl HirStage {
    /// Derive the applicable stage for inner functions (which run through
    /// `analyse_functions`, not outer reactive-scope terminal passes).
    pub(crate) const fn for_inner_function(self) -> Self {
        Self {
            post_ssa: self.post_ssa,
            post_elim_redundant_phi: self.post_elim_redundant_phi,
            post_infer_types: self.post_infer_types,
            post_aliasing_effects: self.inner_post_analyse,
            post_aliasing_ranges: self.inner_post_analyse,
            post_reactive_places: false,
            post_hoist_jsx_literals: self.post_hoist_jsx_literals,
            post_scope_vars: self.inner_post_analyse,
            post_merge_scopes: false,
            post_scope_terminals: false,
            expect_all_scopes_have_terminals: false,
            post_flatten_loops: false,
            post_flatten_hooks: false,
            post_propagate_deps: false,
            inner_post_analyse: self.inner_post_analyse,
        }
    }

    /// Stage for freshly outlined functions created by `outline_jsx` (not yet
    /// run through outer reactive-scope passes).
    pub(crate) const fn for_outlined_jsx() -> Self {
        Self {
            post_ssa: true,
            post_elim_redundant_phi: true,
            post_infer_types: true,
            post_aliasing_effects: false,
            post_aliasing_ranges: false,
            post_reactive_places: false,
            post_hoist_jsx_literals: false,
            post_scope_vars: false,
            post_merge_scopes: false,
            post_scope_terminals: false,
            expect_all_scopes_have_terminals: false,
            post_flatten_loops: false,
            post_flatten_hooks: false,
            post_propagate_deps: false,
            inner_post_analyse: false,
        }
    }

    /// Stage for outlined functions extracted from already-analysed inner functions
    /// by `outline_functions`.
    pub(crate) const fn for_outlined_function() -> Self {
        Self {
            post_ssa: true,
            post_elim_redundant_phi: true,
            post_infer_types: true,
            post_aliasing_effects: true,
            post_aliasing_ranges: true,
            post_reactive_places: false,
            post_hoist_jsx_literals: false,
            post_scope_vars: true,
            post_merge_scopes: false,
            post_scope_terminals: false,
            expect_all_scopes_have_terminals: false,
            post_flatten_loops: false,
            post_flatten_hooks: false,
            post_propagate_deps: false,
            inner_post_analyse: true,
        }
    }
}

/// Reusable generation-stamped dense scratch buffers for HIR verification.
#[derive(Default)]
pub(crate) struct HirScratch {
    stamp: u32,
    // BlockId-indexed tables
    block_idx_stamp: Vec<u32>,
    block_idx: Vec<u32>,
    reachable_stamp: Vec<u32>,
    ref_target_stamp: Vec<u32>,
    fallthrough_seen_stamp: Vec<u32>,
    // InstructionId-indexed table
    instr_seen_stamp: Vec<u32>,
    // IdentifierId-indexed tables
    lvalue_seen_stamp: Vec<u32>,
    context_id_stamp: Vec<u32>,
    captured_ctx_stamp: Vec<u32>,
    def_stamp: Vec<u32>,
    def_block: Vec<BlockId>,
    def_pos: Vec<u32>,
    // DeclarationId-indexed earliest definition order (for D7e/D7f)
    decl_def_stamp: Vec<u32>,
    decl_first_order: Vec<EvaluationOrder>,
    // IdentifierId-indexed freeze order (for C5a)
    freeze_stamp: Vec<u32>,
    freeze_order: Vec<EvaluationOrder>,
    // ScopeId-indexed tables
    scope_seen_stamp: Vec<u32>,
    scope_terminal_stamp: Vec<u32>,
    scope_ref_stamp: Vec<u32>,
    // TypeId-indexed table and shared Type::Phi DAG deduplication (for C3c)
    type_checked_stamp: Vec<u32>,
    seen_phi_ptrs: FxHashSet<usize>,
    // BlockId-indexed scope begin/end tracking (for D4c)
    scope_block_stamp: Vec<u32>,
    scope_block_info: Vec<(ScopeId, bool)>, // (scope_id, is_begin)
    // Worklists and dominator buffers
    worklist: Vec<BlockId>,
    dfs_stack: Vec<(BlockId, TerminalBlockList, usize)>,
    dom_visited_stamp: Vec<u32>,
    dom_rpo_blocks: Vec<BlockId>,
    dom_rpo_stamp: Vec<u32>,
    dom_rpo_index: Vec<u32>,
    dom_idom: Vec<u32>,
    active_scopes: Vec<ScopeId>,
    active_loops: Vec<BlockId>,
    active_unpruned_scopes: Vec<BlockId>,
    referenced_scopes: Vec<ScopeId>,
    scope_terminals: Vec<ScopeId>,
}

impl HirScratch {
    fn next_stamp(&mut self) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.block_idx_stamp.fill(0);
            self.reachable_stamp.fill(0);
            self.ref_target_stamp.fill(0);
            self.fallthrough_seen_stamp.fill(0);
            self.instr_seen_stamp.fill(0);
            self.lvalue_seen_stamp.fill(0);
            self.context_id_stamp.fill(0);
            self.captured_ctx_stamp.fill(0);
            self.def_stamp.fill(0);
            self.decl_def_stamp.fill(0);
            self.freeze_stamp.fill(0);
            self.scope_seen_stamp.fill(0);
            self.scope_terminal_stamp.fill(0);
            self.scope_ref_stamp.fill(0);
            self.type_checked_stamp.fill(0);
            self.scope_block_stamp.fill(0);
            self.dom_visited_stamp.fill(0);
            self.dom_rpo_stamp.fill(0);
            self.stamp = 1;
        }
        self.stamp
    }

    fn ensure_block_capacity(&mut self, len: usize) {
        if self.block_idx_stamp.len() < len {
            self.block_idx_stamp.resize(len, 0);
            self.block_idx.resize(len, 0);
            self.reachable_stamp.resize(len, 0);
            self.ref_target_stamp.resize(len, 0);
            self.fallthrough_seen_stamp.resize(len, 0);
            self.scope_block_stamp.resize(len, 0);
            self.scope_block_info.resize(len, (ScopeId::from_usize(0), false));
            self.dom_visited_stamp.resize(len, 0);
            self.dom_rpo_stamp.resize(len, 0);
            self.dom_rpo_index.resize(len, 0);
        }
    }

    fn ensure_instr_capacity(&mut self, len: usize) {
        if self.instr_seen_stamp.len() < len {
            self.instr_seen_stamp.resize(len, 0);
        }
    }

    fn ensure_ident_capacity(&mut self, len: usize) {
        if self.lvalue_seen_stamp.len() < len {
            self.lvalue_seen_stamp.resize(len, 0);
            self.context_id_stamp.resize(len, 0);
            self.captured_ctx_stamp.resize(len, 0);
            self.def_stamp.resize(len, 0);
            self.def_block.resize(len, BlockId::ENTRY);
            self.def_pos.resize(len, 0);
            self.decl_def_stamp.resize(len, 0);
            self.decl_first_order.resize(len, EvaluationOrder::UNSET);
            self.freeze_stamp.resize(len, 0);
            self.freeze_order.resize(len, EvaluationOrder::UNSET);
        }
    }

    fn ensure_scope_capacity(&mut self, len: usize) {
        if self.scope_seen_stamp.len() < len {
            self.scope_seen_stamp.resize(len, 0);
            self.scope_terminal_stamp.resize(len, 0);
            self.scope_ref_stamp.resize(len, 0);
        }
    }

    fn ensure_type_capacity(&mut self, len: usize) {
        if self.type_checked_stamp.len() < len {
            self.type_checked_stamp.resize(len, 0);
        }
    }
}

/// Collect direct inner `FunctionId`s from live instructions in `func`.
pub(crate) fn collect_direct_inner_functions(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    out: &mut Vec<FunctionId>,
) {
    let fn_len = env.functions.len();
    for block in func.body.blocks.values() {
        for &instr_id in &block.instructions {
            let Some(instr) = func.instructions.get(instr_id.index()) else {
                continue;
            };
            if let InstructionValue::FunctionExpression { lowered_func, .. }
            | InstructionValue::ObjectMethod { lowered_func, .. } = &instr.value
                && lowered_func.func.index() < fn_len
            {
                out.push(lowered_func.func);
            }
        }
    }
}

/// Verify all strict non-convention HIR invariants applicable at `stage`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_hir(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stage: HirStage,
    fn_scope: VerifyFunctionScope,
    check_dominance: bool,
    check_nesting: bool,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) {
    let stamp = scratch.next_stamp();
    let max_block_id = func
        .body
        .blocks
        .keys()
        .map(|b| b.index() + 1)
        .max()
        .unwrap_or(0)
        .max(env.next_block_id_counter as usize)
        .max(func.body.entry.index() + 1);
    scratch.ensure_block_capacity(max_block_id);
    scratch.ensure_instr_capacity(func.instructions.len());
    scratch.ensure_ident_capacity(env.identifiers.len());
    scratch.ensure_scope_capacity(env.scopes.len());
    scratch.ensure_type_capacity(env.types.len());

    // Family A: Arena bounds (A9, A10) and instruction index bounds (A7a, A7b)
    // must be checked before indexing into arenas.
    if !check_arena_and_instr_bounds(func, env, stamp, scratch, sink) {
        return;
    }

    // Mark identifiers captured from enclosing functions: their mutable ranges and
    // reactive scopes live in the enclosing function's EvaluationOrder coordinate space.
    for ctx in &func.context {
        scratch.captured_ctx_stamp[ctx.identifier.index()] = stamp;
    }

    // Family A (A1..A8c) & B1a/B1b
    let Some(max_eval_order) = check_cfg_and_eval_orders(func, env, stamp, scratch, sink) else {
        return;
    };

    // Family B: SSA invariants (B2, B3a..e, B4a, B4b, B4d)
    if stage.post_ssa {
        check_ssa(func, env, stage, check_dominance, stamp, scratch, sink);
    }

    // Family C: Effect, type, alias, reactivity, and MutableRange invariants
    check_effects_types_ranges(func, env, stage, fn_scope, max_eval_order, stamp, scratch, sink);

    // Family D: ReactiveScope HIR invariants
    if stage.post_scope_vars && env.enable_memoization() {
        check_reactive_scopes(
            func,
            env,
            stage,
            fn_scope,
            check_nesting,
            max_eval_order,
            stamp,
            scratch,
            sink,
        );
    }
}

/// Checks `A7a`, `A7b`, `A9`, and `A10`. Returns `false` if any out-of-bounds
/// reference was found so downstream passes do not panic on arena indexing.
fn check_arena_and_instr_bounds(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stamp: u32,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) -> bool {
    let ident_len = env.identifiers.len();
    let scope_len = env.scopes.len();
    let fn_len = env.functions.len();
    let type_len = env.types.len();
    let instr_len = func.instructions.len();
    let mut bounds_ok = true;

    let check_ident = |id: IdentifierId, bounds_ok: &mut bool, sink: &mut ViolationSink<'_>| {
        if id.index() >= ident_len {
            *bounds_ok = false;
            sink.record("A9", || {
                format!("IdentifierId ${} out of bounds (len {ident_len})", id.index())
            });
            return;
        }
        let ident = &env.identifiers[id];
        if ident.id != id {
            sink.record("A10", || {
                format!("env.identifiers[${}].id mismatch: got ${}", id.index(), ident.id.index())
            });
        }
        if ident.type_.index() >= type_len {
            *bounds_ok = false;
            sink.record("A9", || {
                format!(
                    "TypeId {} on ${} out of bounds (len {type_len})",
                    ident.type_.index(),
                    id.index()
                )
            });
        }
        if let Some(sid) = ident.scope {
            if sid.index() >= scope_len {
                *bounds_ok = false;
                sink.record("A9", || {
                    format!(
                        "ScopeId @{} on ${} out of bounds (len {scope_len})",
                        sid.index(),
                        id.index()
                    )
                });
            } else if env.scopes[sid].id != sid {
                sink.record("A10", || {
                    format!(
                        "env.scopes[@{}].id mismatch: got @{}",
                        sid.index(),
                        env.scopes[sid].id.index()
                    )
                });
            }
        }
    };

    for param in &func.params {
        let place = match param {
            ParamPattern::Place(p) => p,
            ParamPattern::Spread(s) => &s.place,
        };
        check_ident(place.identifier, &mut bounds_ok, sink);
    }
    if let Some(self_binding) = &func.self_binding {
        check_ident(self_binding.identifier, &mut bounds_ok, sink);
    }
    check_ident(func.returns.identifier, &mut bounds_ok, sink);
    for ctx in &func.context {
        check_ident(ctx.identifier, &mut bounds_ok, sink);
    }

    for block in func.body.blocks.values() {
        for phi in &block.phis {
            check_ident(phi.place.identifier, &mut bounds_ok, sink);
            for operand in phi.operands.values() {
                check_ident(operand.identifier, &mut bounds_ok, sink);
            }
        }
        for &instr_id in &block.instructions {
            let idx = instr_id.index();
            if idx >= instr_len {
                bounds_ok = false;
                sink.record("A7a", || {
                    format!(
                        "bb{} references InstructionId {idx} out of bounds (len {instr_len})",
                        block.id.index()
                    )
                });
                continue;
            }
            if scratch.instr_seen_stamp[idx] == stamp {
                sink.record("A7b", || {
                    format!(
                        "InstructionId {idx} appears more than once (duplicate in bb{})",
                        block.id.index()
                    )
                });
            } else {
                scratch.instr_seen_stamp[idx] = stamp;
            }

            let instr = &func.instructions[idx];
            for lv in each_instruction_lvalue(instr) {
                check_ident(lv.identifier, &mut bounds_ok, sink);
            }
            if let InstructionValue::FunctionExpression { lowered_func, .. }
            | InstructionValue::ObjectMethod { lowered_func, .. } = &instr.value
            {
                if lowered_func.func.index() >= fn_len {
                    bounds_ok = false;
                    sink.record("A9", || {
                        format!(
                            "FunctionId {} in bb{} out of bounds (len {fn_len})",
                            lowered_func.func.index(),
                            block.id.index()
                        )
                    });
                } else {
                    for ctx in &env.functions[lowered_func.func].context {
                        check_ident(ctx.identifier, &mut bounds_ok, sink);
                    }
                }
            } else {
                for op in each_instruction_operand(instr, env) {
                    check_ident(op.identifier, &mut bounds_ok, sink);
                }
            }
        }
        if let Terminal::Scope { scope, .. } | Terminal::PrunedScope { scope, .. } = &block.terminal
        {
            if scope.index() >= scope_len {
                bounds_ok = false;
                sink.record("A9", || {
                    format!(
                        "ScopeId @{} on terminal in bb{} out of bounds (len {scope_len})",
                        scope.index(),
                        block.id.index()
                    )
                });
            } else if env.scopes[*scope].id != *scope {
                sink.record("A10", || {
                    format!(
                        "env.scopes[@{}].id mismatch: got @{}",
                        scope.index(),
                        env.scopes[*scope].id.index()
                    )
                });
            }
        }
        for op in each_terminal_operand(&block.terminal) {
            check_ident(op.identifier, &mut bounds_ok, sink);
        }
    }

    bounds_ok
}

/// Checks `A1`..`A6b`, `A8a`..`A8c`, `B1a`, `B1b`. Returns `Some(max_eval_order)`
/// if `entry` exists, else `None`.
fn check_cfg_and_eval_orders(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stamp: u32,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) -> Option<EvaluationOrder> {
    if !func.body.blocks.contains_key(&func.body.entry) {
        sink.record("A1", || {
            format!("entry block bb{} missing from func.body.blocks", func.body.entry.index())
        });
        return None;
    }

    // Record block iteration order indices and verify A2.
    for (pos, (&key, block)) in func.body.blocks.iter().enumerate() {
        if block.id != key {
            sink.record("A2", || {
                format!(
                    "block map key bb{} disagrees with block.id bb{}",
                    key.index(),
                    block.id.index()
                )
            });
        }
        let k_idx = key.index();
        scratch.block_idx_stamp[k_idx] = stamp;
        scratch.block_idx[k_idx] = pos as u32;
    }

    // Compute reachability from entry via each_terminal_successor (iterative BFS/DFS).
    scratch.worklist.clear();
    scratch.worklist.push(func.body.entry);
    scratch.reachable_stamp[func.body.entry.index()] = stamp;
    while let Some(bid) = scratch.worklist.pop() {
        let Some(block) = func.body.blocks.get(&bid) else {
            continue;
        };
        for target in each_terminal_all_successors(&block.terminal) {
            let t_idx = target.index();
            if t_idx < scratch.ref_target_stamp.len() {
                scratch.ref_target_stamp[t_idx] = stamp;
            }
        }
        for succ in each_terminal_successor(&block.terminal) {
            let s_idx = succ.index();
            if s_idx < scratch.reachable_stamp.len()
                && func.body.blocks.contains_key(&succ)
                && scratch.reachable_stamp[s_idx] != stamp
            {
                scratch.reachable_stamp[s_idx] = stamp;
                scratch.worklist.push(succ);
            }
        }
    }

    // A4d: entry block has empty preds
    if !func.body.blocks[&func.body.entry].preds.is_empty() {
        sink.record("A4d", || {
            format!(
                "entry block bb{} has non-empty preds (len {})",
                func.body.entry.index(),
                func.body.blocks[&func.body.entry].preds.len()
            )
        });
    }

    let mut prev_eval_order = EvaluationOrder::UNSET;
    let mut max_eval_order = EvaluationOrder::UNSET;

    for (&key, block) in &func.body.blocks {
        let is_reachable = scratch.reachable_stamp[key.index()] == stamp;

        // A5a / A5b / A4e
        if !is_reachable {
            if scratch.ref_target_stamp[key.index()] != stamp {
                sink.record("A5a", || {
                    format!("block bb{} is neither reachable nor a terminal target", key.index())
                });
            }
            if !block.preds.is_empty() {
                sink.record("A4e", || {
                    format!(
                        "unreachable block bb{} has non-empty preds (len {})",
                        key.index(),
                        block.preds.len()
                    )
                });
            }
            if !block.instructions.is_empty()
                || !block.phis.is_empty()
                || !matches!(block.terminal, Terminal::Unreachable { .. })
            {
                sink.record("A5b", || {
                    format!(
                        "unreachable block bb{} is non-empty or has terminal '{}'",
                        key.index(),
                        block.terminal
                    )
                });
            }
        }

        // A3: every terminal block reference exists
        for target in each_terminal_all_successors(&block.terminal) {
            if !func.body.blocks.contains_key(&target) {
                sink.record("A3", || {
                    format!(
                        "bb{} terminal '{}' references missing block bb{}",
                        key.index(),
                        block.terminal,
                        target.index()
                    )
                });
            }
        }

        // A4a / A4b: every pred exists and lists this block in each_terminal_successor
        for &pred in &block.preds {
            let Some(pred_block) = func.body.blocks.get(&pred) else {
                sink.record("A4a", || {
                    format!("bb{} lists non-existent pred bb{}", key.index(), pred.index())
                });
                continue;
            };
            if !each_terminal_successor(&pred_block.terminal).contains(&key) {
                sink.record("A4b", || {
                    format!(
                        "bb{} lists pred bb{} whose '{}' terminal does not list bb{} as a successor",
                        key.index(),
                        pred.index(),
                        pred_block.terminal,
                        key.index()
                    )
                });
            }
        }

        // A4c: every successor of a reachable block lists this block in succ.preds
        if is_reachable {
            for succ in each_terminal_successor(&block.terminal) {
                if let Some(succ_block) = func.body.blocks.get(&succ)
                    && !succ_block.preds.contains(&key)
                {
                    sink.record("A4c", || {
                        format!(
                            "reachable bb{} has successor bb{} missing bb{} in succ.preds",
                            key.index(),
                            succ.index(),
                            key.index()
                        )
                    });
                }
            }
        }

        // A6a / A6b: non-Branch fallthrough ordering and uniqueness (Convention #1 exempts Branch)
        if !matches!(block.terminal, Terminal::Branch { .. })
            && let Some(ft) = terminal_fallthrough(&block.terminal)
        {
            let ft_idx = ft.index();
            if ft_idx < scratch.block_idx_stamp.len() && scratch.block_idx_stamp[ft_idx] == stamp {
                if scratch.block_idx[key.index()] >= scratch.block_idx[ft_idx] {
                    sink.record("A6a", || {
                        format!(
                            "bb{} '{}' fallthrough bb{} does not appear after bb{} in RPO order",
                            key.index(),
                            block.terminal,
                            ft.index(),
                            key.index()
                        )
                    });
                }
                if scratch.fallthrough_seen_stamp[ft_idx] == stamp {
                    sink.record("A6b", || {
                        format!(
                            "fallthrough block bb{} is targeted by multiple non-Branch terminals (duplicate at bb{})",
                            ft.index(),
                            key.index()
                        )
                    });
                } else {
                    scratch.fallthrough_seen_stamp[ft_idx] = stamp;
                }
            }
        }

        // A8a/A8b/A8c + B1a/B1b across live instructions
        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            let order = instr.id;
            if order == EvaluationOrder::UNSET {
                sink.record("A8a", || {
                    format!(
                        "bb{} instr {} has UNSET evaluation order",
                        key.index(),
                        instr_id.index()
                    )
                });
            } else {
                if prev_eval_order != EvaluationOrder::UNSET {
                    if order == prev_eval_order {
                        sink.record("A8b", || {
                            format!(
                                "bb{} instr {} duplicates evaluation order {}",
                                key.index(),
                                instr_id.index(),
                                order.index()
                            )
                        });
                    } else if order < prev_eval_order {
                        sink.record("A8c", || {
                            format!(
                                "bb{} instr {} evaluation order {} < prev {}",
                                key.index(),
                                instr_id.index(),
                                order.index(),
                                prev_eval_order.index()
                            )
                        });
                    }
                }
                prev_eval_order = order;
                if order > max_eval_order {
                    max_eval_order = order;
                }
            }

            // B1a: unique top-level instr.lvalue.identifier
            let lv_id = instr.lvalue.identifier;
            if scratch.lvalue_seen_stamp[lv_id.index()] == stamp {
                sink.record("B1a", || {
                    format!(
                        "duplicate top-level instruction lvalue ${} in bb{} instr {}",
                        lv_id.index(),
                        key.index(),
                        instr_id.index()
                    )
                });
            } else {
                scratch.lvalue_seen_stamp[lv_id.index()] = stamp;
            }

            // B1b: top-level instr.lvalue must not have IdentifierName::Named
            // (Convention #7 allows IdentifierName::Promoted from hoisting/outlining).
            if let Some(IdentifierName::Named(name)) = env.identifiers[lv_id].name {
                sink.record("B1b", || {
                    format!(
                        "top-level instruction lvalue ${} in bb{} has Named('{name}')",
                        lv_id.index(),
                        key.index()
                    )
                });
            }
        }

        // Terminal evaluation order (A8a/A8b/A8c)
        let term_order = block.terminal.evaluation_order();
        if term_order == EvaluationOrder::UNSET {
            sink.record("A8a", || {
                format!(
                    "bb{} terminal '{}' has UNSET evaluation order",
                    key.index(),
                    block.terminal
                )
            });
        } else {
            if prev_eval_order != EvaluationOrder::UNSET {
                if term_order == prev_eval_order {
                    sink.record("A8b", || {
                        format!(
                            "bb{} terminal '{}' duplicates evaluation order {}",
                            key.index(),
                            block.terminal,
                            term_order.index()
                        )
                    });
                } else if term_order < prev_eval_order {
                    sink.record("A8c", || {
                        format!(
                            "bb{} terminal '{}' evaluation order {} < prev {}",
                            key.index(),
                            block.terminal,
                            term_order.index(),
                            prev_eval_order.index()
                        )
                    });
                }
            }
            prev_eval_order = term_order;
            if term_order > max_eval_order {
                max_eval_order = term_order;
            }
        }
    }

    Some(max_eval_order)
}

/// Checks Family B SSA invariants (`B2`, `B3a`..`B3e`, `B4a`, `B4b`, `B4d`).
fn check_ssa(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stage: HirStage,
    check_dominance: bool,
    stamp: u32,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) {
    // Pass 1: Identify context variables (exempt from SSA single-definition & dominance).
    for ctx in &func.context {
        scratch.context_id_stamp[ctx.identifier.index()] = stamp;
    }
    for block in func.body.blocks.values() {
        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            match &instr.value {
                InstructionValue::DeclareContext { lvalue, .. }
                | InstructionValue::StoreContext { lvalue, .. } => {
                    scratch.context_id_stamp[lvalue.place.identifier.index()] = stamp;
                }
                InstructionValue::LoadContext { place, .. } => {
                    scratch.context_id_stamp[place.identifier.index()] = stamp;
                }
                InstructionValue::PrefixUpdateContext { lvalue, value, .. }
                | InstructionValue::PostfixUpdateContext { lvalue, value, .. } => {
                    scratch.context_id_stamp[lvalue.identifier.index()] = stamp;
                    scratch.context_id_stamp[value.identifier.index()] = stamp;
                }
                _ => {}
            }
        }
    }

    // Pass 2: Record all static definitions and check B2 (single static def for non-context ids)
    // plus B3a..B3e on phi nodes.
    let entry = func.body.entry;
    let record_def = |id: IdentifierId,
                      block_id: BlockId,
                      pos: u32,
                      is_context_op: bool,
                      scratch: &mut HirScratch,
                      sink: &mut ViolationSink<'_>| {
        let idx = id.index();
        let is_ctx = is_context_op || scratch.context_id_stamp[idx] == stamp;
        if scratch.def_stamp[idx] == stamp {
            if !is_ctx {
                let prev_block = scratch.def_block[idx];
                sink.record("B2", || {
                    format!(
                        "non-context SSA identifier ${idx} defined multiple times (bb{} and bb{})",
                        prev_block.index(),
                        block_id.index()
                    )
                });
            }
        } else {
            scratch.def_stamp[idx] = stamp;
            scratch.def_block[idx] = block_id;
            scratch.def_pos[idx] = pos;
        }
    };

    for param in &func.params {
        let place = match param {
            ParamPattern::Place(p) => p,
            ParamPattern::Spread(s) => &s.place,
        };
        record_def(place.identifier, entry, 0, false, scratch, sink);
    }
    if let Some(self_binding) = &func.self_binding {
        record_def(self_binding.identifier, entry, 0, false, scratch, sink);
    }
    for ctx in &func.context {
        record_def(ctx.identifier, entry, 0, true, scratch, sink);
    }

    for (&bid, block) in &func.body.blocks {
        for phi in &block.phis {
            let phi_id = phi.place.identifier;
            let phi_decl = env.identifiers[phi_id].declaration_id;
            record_def(phi_id, bid, 0, false, scratch, sink);

            // B3c: non-empty operands
            if phi.operands.is_empty() {
                sink.record("B3c", || {
                    format!("bb{} phi ${} has empty operands", bid.index(), phi_id.index())
                });
            }

            // B3a & B3d
            for (&pred_id, operand) in &phi.operands {
                if !block.preds.contains(&pred_id) {
                    sink.record("B3a", || {
                        format!(
                            "bb{} phi ${} has operand key bb{} not in block.preds",
                            bid.index(),
                            phi_id.index(),
                            pred_id.index()
                        )
                    });
                }
                let op_decl = env.identifiers[operand.identifier].declaration_id;
                if op_decl != phi_decl {
                    sink.record("B3d", || {
                        format!(
                            "bb{} phi ${} (decl {}) has operand ${} with mismatched decl {}",
                            bid.index(),
                            phi_id.index(),
                            phi_decl.index(),
                            operand.identifier.index(),
                            op_decl.index()
                        )
                    });
                }
            }

            // B3b: every block.pred has a phi operand entry
            for &pred_id in &block.preds {
                if !phi.operands.contains_key(&pred_id) {
                    sink.record("B3b", || {
                        format!(
                            "bb{} phi ${} missing operand for pred bb{}",
                            bid.index(),
                            phi_id.index(),
                            pred_id.index()
                        )
                    });
                }
            }

            // B3e: no trivial/redundant phi after eliminate_redundant_phi
            if stage.post_elim_redundant_phi && !phi.operands.is_empty() {
                let mut same: Option<IdentifierId> = None;
                let mut is_redundant = true;
                for operand in phi.operands.values() {
                    if operand.identifier == phi_id {
                        continue;
                    }
                    match same {
                        Some(prev) if prev == operand.identifier => {}
                        Some(_) => {
                            is_redundant = false;
                            break;
                        }
                        None => {
                            same = Some(operand.identifier);
                        }
                    }
                }
                if is_redundant {
                    sink.record("B3e", || {
                        format!("bb{} phi ${} is redundant", bid.index(), phi_id.index())
                    });
                }
            }
        }

        for (i, &instr_id) in block.instructions.iter().enumerate() {
            let pos = (i as u32) + 1;
            let instr = &func.instructions[instr_id.index()];
            record_def(instr.lvalue.identifier, bid, pos, false, scratch, sink);
            let is_ctx_instr = matches!(
                instr.value,
                InstructionValue::DeclareContext { .. }
                    | InstructionValue::StoreContext { .. }
                    | InstructionValue::PrefixUpdateContext { .. }
                    | InstructionValue::PostfixUpdateContext { .. }
            );
            for lv in each_instruction_value_lvalue(&instr.value) {
                record_def(lv.identifier, bid, pos, is_ctx_instr, scratch, sink);
            }
        }
    }

    // Convention #5: transient context-var phis exist between 06_enter_ssa and
    // 07_eliminate_redundant_phi; check B4a/B4b/B4d from 07_eliminate_redundant_phi onward.
    if !stage.post_elim_redundant_phi {
        return;
    }

    // Compute forward dominators on dense RPO indices only when requested.
    let dom_ready = check_dominance && compute_forward_dominators(func, stamp, scratch);

    for (&bid, block) in &func.body.blocks {
        if scratch.reachable_stamp[bid.index()] != stamp {
            continue;
        }

        // Check phi operands (each operand must be defined and dominate its incoming pred block).
        for phi in &block.phis {
            for (&pred_id, operand) in &phi.operands {
                let op_id = operand.identifier;
                let op_idx = op_id.index();
                if scratch.def_stamp[op_idx] != stamp {
                    if !env.has_errors() {
                        sink.record("B4a", || {
                            format!(
                                "bb{} phi ${} operand ${} (from pred bb{}) has no definition",
                                bid.index(),
                                phi.place.identifier.index(),
                                op_idx,
                                pred_id.index()
                            )
                        });
                    }
                } else if dom_ready
                    && scratch.context_id_stamp[op_idx] != stamp
                    && scratch.dom_rpo_stamp[pred_id.index()] == stamp
                {
                    let def_bid = scratch.def_block[op_idx];
                    if scratch.dom_rpo_stamp[def_bid.index()] != stamp
                        || !dominates_rpo(
                            scratch.dom_rpo_index[def_bid.index()],
                            scratch.dom_rpo_index[pred_id.index()],
                            &scratch.dom_idom,
                        )
                    {
                        sink.record("B4b", || {
                            format!(
                                "bb{} phi ${} operand ${} (def in bb{}) does not dominate pred bb{}",
                                bid.index(),
                                phi.place.identifier.index(),
                                op_idx,
                                def_bid.index(),
                                pred_id.index()
                            )
                        });
                    }
                }
            }
        }

        let use_rpo = if dom_ready && scratch.dom_rpo_stamp[bid.index()] == stamp {
            Some(scratch.dom_rpo_index[bid.index()])
        } else {
            None
        };

        for (i, &instr_id) in block.instructions.iter().enumerate() {
            let use_pos = (i as u32) + 1;
            let instr = &func.instructions[instr_id.index()];

            // FunctionExpression/ObjectMethod context captures are bindings (B4d),
            // which may be declared later in the function, so check existence only.
            if let InstructionValue::FunctionExpression { lowered_func, .. }
            | InstructionValue::ObjectMethod { lowered_func, .. } = &instr.value
            {
                for ctx_place in &env.functions[lowered_func.func].context {
                    let ctx_idx = ctx_place.identifier.index();
                    if scratch.def_stamp[ctx_idx] != stamp {
                        sink.record("B4d", || {
                            format!(
                                "bb{} instr {} captured context operand ${ctx_idx} has no definition",
                                bid.index(),
                                instr_id.index()
                            )
                        });
                    }
                }
                continue;
            }

            for op in each_instruction_value_operand(&instr.value, env) {
                let op_idx = op.identifier.index();
                if scratch.def_stamp[op_idx] != stamp {
                    if !env.has_errors() {
                        sink.record("B4a", || {
                            format!(
                                "bb{} instr {} operand ${op_idx} has no definition",
                                bid.index(),
                                instr_id.index()
                            )
                        });
                    }
                } else if let Some(u_rpo) = use_rpo
                    && scratch.context_id_stamp[op_idx] != stamp
                {
                    let def_bid = scratch.def_block[op_idx];
                    let def_pos = scratch.def_pos[op_idx];
                    let dom_ok = if def_bid == bid {
                        def_pos < use_pos
                    } else {
                        scratch.dom_rpo_stamp[def_bid.index()] == stamp
                            && dominates_rpo(
                                scratch.dom_rpo_index[def_bid.index()],
                                u_rpo,
                                &scratch.dom_idom,
                            )
                    };
                    if !dom_ok {
                        sink.record("B4b", || {
                            format!(
                                "bb{} instr {} operand ${op_idx} (def in bb{} pos {def_pos}) is not dominated",
                                bid.index(),
                                instr_id.index(),
                                def_bid.index()
                            )
                        });
                    }
                }
            }
        }

        // Terminal operands
        let term_pos = (block.instructions.len() as u32) + 1;
        for op in each_terminal_operand(&block.terminal) {
            let op_idx = op.identifier.index();
            if scratch.def_stamp[op_idx] != stamp {
                if !env.has_errors() {
                    sink.record("B4a", || {
                        format!(
                            "bb{} terminal '{}' operand ${op_idx} has no definition",
                            bid.index(),
                            block.terminal
                        )
                    });
                }
            } else if let Some(u_rpo) = use_rpo
                && scratch.context_id_stamp[op_idx] != stamp
            {
                let def_bid = scratch.def_block[op_idx];
                let def_pos = scratch.def_pos[op_idx];
                let dom_ok = if def_bid == bid {
                    def_pos < term_pos
                } else {
                    scratch.dom_rpo_stamp[def_bid.index()] == stamp
                        && dominates_rpo(
                            scratch.dom_rpo_index[def_bid.index()],
                            u_rpo,
                            &scratch.dom_idom,
                        )
                };
                if !dom_ok {
                    sink.record("B4b", || {
                        format!(
                            "bb{} terminal '{}' operand ${op_idx} (def in bb{} pos {def_pos}) is not dominated",
                            bid.index(),
                            block.terminal,
                            def_bid.index()
                        )
                    });
                }
            }
        }
    }
}

/// Computes forward dominators from `func.body.entry` using iterative DFS postorder
/// and Cooper/Harvey/Kennedy on dense RPO indices stored in `scratch`.
fn compute_forward_dominators(
    func: &HirFunction<'_>,
    stamp: u32,
    scratch: &mut HirScratch,
) -> bool {
    scratch.dom_rpo_blocks.clear();
    scratch.dfs_stack.clear();

    let entry = func.body.entry;
    let Some(entry_block) = func.body.blocks.get(&entry) else {
        return false;
    };
    scratch.dom_visited_stamp[entry.index()] = stamp;
    scratch.dfs_stack.push((entry, each_terminal_successor(&entry_block.terminal), 0));

    while let Some((bid, succs, next_idx)) = scratch.dfs_stack.last_mut() {
        if *next_idx < succs.len() {
            let succ = succs[*next_idx];
            *next_idx += 1;
            let s_idx = succ.index();
            if s_idx < scratch.dom_visited_stamp.len()
                && scratch.dom_visited_stamp[s_idx] != stamp
                && let Some(succ_block) = func.body.blocks.get(&succ)
            {
                scratch.dom_visited_stamp[s_idx] = stamp;
                let succ_children = each_terminal_successor(&succ_block.terminal);
                scratch.dfs_stack.push((succ, succ_children, 0));
            }
        } else {
            let finished = *bid;
            scratch.dfs_stack.pop();
            scratch.dom_rpo_blocks.push(finished);
        }
    }

    scratch.dom_rpo_blocks.reverse();
    let rpo_len = scratch.dom_rpo_blocks.len();
    if rpo_len == 0 {
        return false;
    }

    for (i, &bid) in scratch.dom_rpo_blocks.iter().enumerate() {
        scratch.dom_rpo_stamp[bid.index()] = stamp;
        scratch.dom_rpo_index[bid.index()] = i as u32;
    }

    scratch.dom_idom.clear();
    scratch.dom_idom.resize(rpo_len, u32::MAX);
    scratch.dom_idom[0] = 0;

    let mut changed = true;
    while changed {
        changed = false;
        for i in 1..rpo_len {
            let bid = scratch.dom_rpo_blocks[i];
            let block = &func.body.blocks[&bid];
            let mut new_idom = u32::MAX;
            for &pred in &block.preds {
                let p_idx = pred.index();
                if p_idx >= scratch.dom_rpo_stamp.len() || scratch.dom_rpo_stamp[p_idx] != stamp {
                    continue;
                }
                let pred_rpo = scratch.dom_rpo_index[p_idx];
                if scratch.dom_idom[pred_rpo as usize] == u32::MAX {
                    continue;
                }
                new_idom = if new_idom == u32::MAX {
                    pred_rpo
                } else {
                    intersect_rpo(pred_rpo, new_idom, &scratch.dom_idom)
                };
            }
            if new_idom != u32::MAX && scratch.dom_idom[i] != new_idom {
                scratch.dom_idom[i] = new_idom;
                changed = true;
            }
        }
    }

    true
}

#[inline]
fn intersect_rpo(mut a: u32, mut b: u32, idom: &[u32]) -> u32 {
    while a != b {
        while a > b {
            let next = idom[a as usize];
            if next >= a || next == u32::MAX {
                return 0;
            }
            a = next;
        }
        while b > a {
            let next = idom[b as usize];
            if next >= b || next == u32::MAX {
                return 0;
            }
            b = next;
        }
    }
    a
}

#[inline]
fn dominates_rpo(def_rpo: u32, mut cur: u32, idom: &[u32]) -> bool {
    while cur > def_rpo {
        let next = idom[cur as usize];
        if next >= cur || next == u32::MAX {
            return false;
        }
        cur = next;
    }
    cur == def_rpo
}

/// Checks Family C invariants (`C1a`, `C1b`, `C2a`..`C2d`, `C3c`, `C4a`, `C5a`, `C5b`).
#[allow(clippy::too_many_arguments)]
fn check_effects_types_ranges(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stage: HirStage,
    fn_scope: VerifyFunctionScope,
    max_eval_order: EvaluationOrder,
    stamp: u32,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) {
    // C4a: all outer function params are reactive after infer_reactive_places
    if stage.post_reactive_places && fn_scope == VerifyFunctionScope::Outer {
        for param in &func.params {
            let place = match param {
                ParamPattern::Place(p) => p,
                ParamPattern::Spread(s) => &s.place,
            };
            if !place.reactive {
                sink.record("C4a", || {
                    format!(
                        "outer param ${} has reactive == false after infer_reactive_places",
                        place.identifier.index()
                    )
                });
            }
        }
    }

    // C1b / C5b on function-level aliasing_effects
    if stage.post_aliasing_effects
        && let Some(effects) = &func.aliasing_effects
    {
        check_aliasing_effects_slice(effects, stage, env, "function", sink);
    }

    let check_range = |id: IdentifierId,
                       is_instr_lvalue: bool,
                       scratch: &HirScratch,
                       sink: &mut ViolationSink<'_>| {
        // Convention #2: synthetic hir.returns has start == UNSET with end != UNSET.
        // Captured context identifiers are owned by an enclosing function and live in
        // that enclosing function's EvaluationOrder coordinate space.
        if id == func.returns.identifier || scratch.captured_ctx_stamp[id.index()] == stamp {
            return;
        }
        let mr = env.identifiers[id].mutable_range;
        if mr.start > mr.end {
            sink.record("C2a", || {
                format!(
                    "ident ${} has inverted mutable_range [{}:{}]",
                    id.index(),
                    mr.start.index(),
                    mr.end.index()
                )
            });
        }
        // Skip stale non-canonical `mutable_range.end` bounds after
        // `build_reactive_scope_terminals_hir` (which renumbers instructions while
        // only updating canonical `scope.range`s) and on inner functions after
        // `hoist_jsx_prop_literals` (no downstream pass reads inner range coords).
        let check_range_upper_bound = !stage.post_scope_terminals
            && !(stage.post_hoist_jsx_literals && fn_scope == VerifyFunctionScope::Inner);
        if check_range_upper_bound
            && (mr.start != EvaluationOrder::UNSET || mr.end != EvaluationOrder::UNSET)
            && mr.end.index() > max_eval_order.index() + 1
        {
            sink.record("C2b", || {
                format!(
                    "ident ${} mutable_range [{}:{}] exceeds max_eval+1 ({})",
                    id.index(),
                    mr.start.index(),
                    mr.end.index(),
                    max_eval_order.index() + 1
                )
            });
        }
        if mr.start == EvaluationOrder::UNSET && mr.end != EvaluationOrder::UNSET {
            sink.record("C2c", || {
                format!(
                    "ident ${} has half-unset mutable_range [{}:{}]",
                    id.index(),
                    mr.start.index(),
                    mr.end.index()
                )
            });
        }
        if is_instr_lvalue
            && (mr.start == EvaluationOrder::UNSET || mr.end == EvaluationOrder::UNSET)
        {
            sink.record("C2d", || {
                format!(
                    "defined instruction lvalue ${} has unset mutable_range [{}:{}]",
                    id.index(),
                    mr.start.index(),
                    mr.end.index()
                )
            });
        }
    };

    if stage.post_aliasing_ranges {
        for param in &func.params {
            let place = match param {
                ParamPattern::Place(p) => p,
                ParamPattern::Spread(s) => &s.place,
            };
            check_range(place.identifier, false, scratch, sink);
        }
        if let Some(sb) = &func.self_binding {
            check_range(sb.identifier, false, scratch, sink);
        }
    }

    if stage.post_infer_types {
        scratch.seen_phi_ptrs.clear();
    }

    // Track already-checked TypeIds per checkpoint and deduplicate shared Type::Phi DAGs.
    let check_place_common = |place: &Place,
                              eval_order: EvaluationOrder,
                              ctx_desc: &str,
                              scratch: &mut HirScratch,
                              sink: &mut ViolationSink<'_>| {
        if stage.post_aliasing_ranges && place.effect == Effect::Unknown {
            sink.record("C1a", || {
                format!("{ctx_desc} place ${} has Effect::Unknown", place.identifier.index())
            });
        }
        if stage.post_infer_types && !sink.has_recorded("C3c") {
            let type_id = env.identifiers[place.identifier].type_;
            if scratch.type_checked_stamp[type_id.index()] != stamp {
                scratch.type_checked_stamp[type_id.index()] = stamp;
                check_type_shapes(
                    &env.types[type_id],
                    env,
                    place.identifier,
                    &mut scratch.seen_phi_ptrs,
                    sink,
                );
            }
        }
        // C5a: no Effect::Freeze followed by a mutable effect within mutable_range
        if stage.post_aliasing_ranges
            && fn_scope == VerifyFunctionScope::Outer
            && !env.has_errors()
            && eval_order != EvaluationOrder::UNSET
        {
            let idx = place.identifier.index();
            if place.effect == Effect::Freeze {
                if scratch.freeze_stamp[idx] != stamp {
                    scratch.freeze_stamp[idx] = stamp;
                    scratch.freeze_order[idx] = eval_order;
                }
            } else if place.effect.is_mutable() && scratch.freeze_stamp[idx] == stamp {
                let freeze_at = scratch.freeze_order[idx];
                let mr = env.identifiers[place.identifier].mutable_range;
                if eval_order > freeze_at && mr.contains(eval_order) {
                    sink.record("C5a", || {
                        format!(
                            "ident ${idx} frozen at {} then mutated ({}) at {} within mutable_range [{}:{}]",
                            freeze_at.index(),
                            place.effect,
                            eval_order.index(),
                            mr.start.index(),
                            mr.end.index()
                        )
                    });
                }
            }
        }
    };

    for (&bid, block) in &func.body.blocks {
        let block_first_order = block.instructions.first().map_or_else(
            || block.terminal.evaluation_order(),
            |iid| func.instructions[iid.index()].id,
        );

        for phi in &block.phis {
            if stage.post_aliasing_ranges {
                check_range(phi.place.identifier, false, scratch, sink);
            }
            check_place_common(&phi.place, block_first_order, "phi", scratch, sink);
            for op in phi.operands.values() {
                check_place_common(op, block_first_order, "phi operand", scratch, sink);
            }
        }

        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            let order = instr.id;

            if stage.post_aliasing_effects
                && let Some(effects) = &instr.effects
            {
                check_aliasing_effects_slice(effects, stage, env, "instruction", sink);
            }

            if stage.post_aliasing_ranges {
                check_range(instr.lvalue.identifier, true, scratch, sink);
                for lv in each_instruction_value_lvalue(&instr.value) {
                    check_range(lv.identifier, false, scratch, sink);
                }
            }

            for lv in each_instruction_lvalue(instr) {
                check_place_common(&lv, order, "instruction lvalue", scratch, sink);
            }
            for op in each_instruction_operand(instr, env) {
                check_place_common(&op, order, "instruction operand", scratch, sink);
            }
        }

        let term_order = block.terminal.evaluation_order();
        if stage.post_aliasing_effects {
            match &block.terminal {
                Terminal::Return { effects: Some(effects), .. }
                | Terminal::MaybeThrow { effects: Some(effects), .. } => {
                    check_aliasing_effects_slice(effects, stage, env, "terminal", sink);
                }
                _ => {}
            }
        }
        for op in each_terminal_operand(&block.terminal) {
            check_place_common(&op, term_order, "terminal operand", scratch, sink);
        }
        let _ = bid;
    }
}

fn check_aliasing_effects_slice(
    effects: &[AliasingEffect<'_>],
    stage: HirStage,
    env: &Environment<'_>,
    origin: &str,
    sink: &mut ViolationSink<'_>,
) {
    for effect in effects {
        match effect {
            AliasingEffect::Apply { .. } => {
                sink.record("C1b", || {
                    format!("unresolved AliasingEffect::Apply remains on {origin}")
                });
            }
            AliasingEffect::MutateFrozen { place, .. }
                if stage.post_aliasing_ranges && !env.has_errors() =>
            {
                sink.record("C5b", || {
                    format!(
                        "AliasingEffect::MutateFrozen on ${} remains on {origin} with no recorded errors",
                        place.identifier.index()
                    )
                });
            }
            _ => {}
        }
    }
}

fn check_type_shapes(
    ty: &Type<'_>,
    env: &Environment<'_>,
    ident_id: IdentifierId,
    seen_phi_ptrs: &mut FxHashSet<usize>,
    sink: &mut ViolationSink<'_>,
) {
    let mut stack = vec![ty];
    while let Some(cur) = stack.pop() {
        match cur {
            Type::Object { shape_id: Some(sid) } => {
                if env.shapes.get(sid.as_str()).is_none() {
                    sink.record("C3c", || {
                        format!(
                            "ident ${} Type::Object references unknown shape '{sid}'",
                            ident_id.index()
                        )
                    });
                    return;
                }
            }
            Type::Function { shape_id, return_type, .. } => {
                if let Some(sid) = shape_id
                    && env.shapes.get(sid.as_str()).is_none()
                {
                    sink.record("C3c", || {
                        format!(
                            "ident ${} Type::Function references unknown shape '{sid}'",
                            ident_id.index()
                        )
                    });
                    return;
                }
                stack.push(return_type);
            }
            Type::Property { object_type, .. } => {
                stack.push(object_type);
            }
            Type::Phi { operands } => {
                // `Type::Phi.operands` is a shared `Arc` DAG across join points;
                // deduplicate by pointer so diamond chains stay linear.
                let ptr = std::sync::Arc::as_ptr(operands) as *const Type<'_> as usize;
                if seen_phi_ptrs.insert(ptr) {
                    for op in operands.iter() {
                        stack.push(op);
                    }
                }
            }
            Type::Primitive
            | Type::Poly
            | Type::Var { .. }
            | Type::Object { shape_id: None }
            | Type::ObjectMethod => {}
        }
    }
}

/// Checks Family D ReactiveScope HIR invariants (`D1a`..`D7f`).
#[allow(clippy::too_many_arguments)]
fn check_reactive_scopes(
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    stage: HirStage,
    fn_scope: VerifyFunctionScope,
    check_nesting: bool,
    max_eval_order: EvaluationOrder,
    stamp: u32,
    scratch: &mut HirScratch,
    sink: &mut ViolationSink<'_>,
) {
    scratch.referenced_scopes.clear();
    scratch.scope_terminals.clear();

    // Collect earliest defining evaluation order per DeclarationId for D7e/D7f.
    if stage.post_propagate_deps {
        let record_decl = |id: IdentifierId, order: EvaluationOrder, scratch: &mut HirScratch| {
            let decl_idx = env.identifiers[id].declaration_id.index();
            if decl_idx < scratch.decl_def_stamp.len() {
                if scratch.decl_def_stamp[decl_idx] != stamp {
                    scratch.decl_def_stamp[decl_idx] = stamp;
                    scratch.decl_first_order[decl_idx] = order;
                } else if order < scratch.decl_first_order[decl_idx] {
                    scratch.decl_first_order[decl_idx] = order;
                }
            }
        };
        for param in &func.params {
            let place = match param {
                ParamPattern::Place(p) => p,
                ParamPattern::Spread(s) => &s.place,
            };
            record_decl(place.identifier, EvaluationOrder::UNSET, scratch);
        }
        if let Some(sb) = &func.self_binding {
            record_decl(sb.identifier, EvaluationOrder::UNSET, scratch);
        }
        for ctx in &func.context {
            record_decl(ctx.identifier, EvaluationOrder::UNSET, scratch);
        }
        for block in func.body.blocks.values() {
            let block_order = block.instructions.first().map_or_else(
                || block.terminal.evaluation_order(),
                |iid| func.instructions[iid.index()].id,
            );
            for phi in &block.phis {
                record_decl(phi.place.identifier, block_order, scratch);
            }
            for &instr_id in &block.instructions {
                let instr = &func.instructions[instr_id.index()];
                for lv in each_instruction_lvalue(instr) {
                    record_decl(lv.identifier, instr.id, scratch);
                }
            }
        }
    }

    // Check D1a/D1b, D2a, D2b on every identifier referenced in func.
    let check_ident_scope = |id: IdentifierId,
                             scratch: &mut HirScratch,
                             sink: &mut ViolationSink<'_>| {
        if scratch.captured_ctx_stamp[id.index()] == stamp {
            return;
        }
        let ident = &env.identifiers[id];
        let Some(sid) = ident.scope else {
            return;
        };
        let scope = &env.scopes[sid];
        if scratch.scope_ref_stamp[sid.index()] != stamp {
            scratch.scope_ref_stamp[sid.index()] = stamp;
            scratch.referenced_scopes.push(sid);
        }

        // Inner functions after `hoist_jsx_prop_literals` have their instruction IDs
        // compacted without remapping unused inner scope/mutable range coordinates.
        let inner_coords_compacted =
            stage.post_hoist_jsx_literals && fn_scope == VerifyFunctionScope::Inner;

        let scope_non_empty = scope.range.start != scope.range.end;
        // D1a/D1b on non-empty referenced scopes
        if scope_non_empty {
            if scope.range.start == EvaluationOrder::UNSET || scope.range.start >= scope.range.end {
                sink.record("D1a", || {
                    format!(
                        "scope @{} has invalid range [{}:{}]",
                        sid.index(),
                        scope.range.start.index(),
                        scope.range.end.index()
                    )
                });
            }
            if !inner_coords_compacted && scope.range.end.index() > max_eval_order.index() + 1 {
                sink.record("D1b", || {
                    format!(
                        "scope @{} range [{}:{}] exceeds max_eval+1 ({})",
                        sid.index(),
                        scope.range.start.index(),
                        scope.range.end.index(),
                        max_eval_order.index() + 1
                    )
                });
            }
        }

        // D2a: MutableRangeId sync
        if !inner_coords_compacted
            && ident.mutable_range.id == scope.range.id
            && (ident.mutable_range.start != scope.range.start
                || ident.mutable_range.end != scope.range.end)
        {
            sink.record("D2a", || {
                format!(
                    "ident ${} shares MutableRangeId with scope @{} but has [{}:{}] vs [{}:{}]",
                    id.index(),
                    sid.index(),
                    ident.mutable_range.start.index(),
                    ident.mutable_range.end.index(),
                    scope.range.start.index(),
                    scope.range.end.index()
                )
            });
        }

        // D2b: ident mutable_range contained within scope.range (for non-canonical
        // merged-scope identifiers, skip after `build_reactive_scope_terminals_hir`
        // since downstream passes only read canonical `scope.range` coordinates).
        if !inner_coords_compacted
            && (!stage.post_scope_terminals || ident.mutable_range.id == scope.range.id)
            && scope_non_empty
            && ident.mutable_range.start != EvaluationOrder::UNSET
            && ident.mutable_range.end != EvaluationOrder::UNSET
            && (ident.mutable_range.start < scope.range.start
                || ident.mutable_range.end > scope.range.end)
        {
            sink.record("D2b", || {
                format!(
                    "ident ${} mutable_range [{}:{}] extends outside scope @{} range [{}:{}]",
                    id.index(),
                    ident.mutable_range.start.index(),
                    ident.mutable_range.end.index(),
                    sid.index(),
                    scope.range.start.index(),
                    scope.range.end.index()
                )
            });
        }
    };

    for block in func.body.blocks.values() {
        for phi in &block.phis {
            check_ident_scope(phi.place.identifier, scratch, sink);
            for op in phi.operands.values() {
                check_ident_scope(op.identifier, scratch, sink);
            }
        }
        for &instr_id in &block.instructions {
            let instr = &func.instructions[instr_id.index()];
            for lv in each_instruction_lvalue(instr) {
                check_ident_scope(lv.identifier, scratch, sink);
            }
            for op in each_instruction_operand(instr, env) {
                check_ident_scope(op.identifier, scratch, sink);
            }
        }
        for op in each_terminal_operand(&block.terminal) {
            check_ident_scope(op.identifier, scratch, sink);
        }
    }

    // D3: block/scope nesting
    if stage.post_merge_scopes
        && check_nesting
        && let Err(diag) = assert_valid_block_nesting(func, env)
    {
        sink.record("D3", || format!("invalid block/scope nesting: {}", diag.message));
    }

    if !stage.post_scope_terminals {
        return;
    }

    // D4a, D4b, D4c, D5, D6
    scratch.active_scopes.clear();
    scratch.active_loops.clear();
    scratch.active_unpruned_scopes.clear();

    for (&bid, block) in &func.body.blocks {
        // D4c: check Begin/End LIFO order
        if scratch.scope_block_stamp[bid.index()] == stamp {
            let (sid, is_begin) = scratch.scope_block_info[bid.index()];
            if is_begin {
                scratch.active_scopes.push(sid);
            } else if scratch.active_scopes.last() != Some(&sid) {
                sink.record("D4c", || {
                    format!(
                        "scope @{} fallthrough at bb{} does not match active top {:?}",
                        sid.index(),
                        bid.index(),
                        scratch.active_scopes.last()
                    )
                });
            } else {
                scratch.active_scopes.pop();
            }
        }

        // Update D5/D6 active stacks
        if stage.post_flatten_loops {
            scratch.active_loops.retain(|&ft| ft != bid);
        }
        if stage.post_flatten_hooks {
            scratch.active_unpruned_scopes.retain(|&ft| ft != bid);
            if !scratch.active_unpruned_scopes.is_empty() && !sink.has_recorded("D6") {
                for &instr_id in &block.instructions {
                    let instr = &func.instructions[instr_id.index()];
                    if matches!(instruction_contains_hook_or_use(&instr.value, env), Ok(true)) {
                        sink.record("D6", || {
                            format!(
                                "bb{} instr {} calls a hook or use() inside an active unpruned Scope",
                                bid.index(),
                                instr_id.index()
                            )
                        });
                        break;
                    }
                }
            }
        }

        match &block.terminal {
            Terminal::DoWhile { fallthrough, .. }
            | Terminal::For { fallthrough, .. }
            | Terminal::ForIn { fallthrough, .. }
            | Terminal::ForOf { fallthrough, .. }
            | Terminal::While { fallthrough, .. }
                if stage.post_flatten_loops =>
            {
                scratch.active_loops.push(*fallthrough);
            }
            Terminal::Scope { block: scope_block, fallthrough, scope, id, .. }
            | Terminal::PrunedScope { block: scope_block, fallthrough, scope, id, .. } => {
                let is_unpruned = matches!(block.terminal, Terminal::Scope { .. });
                let sid = *scope;

                if is_unpruned {
                    if stage.post_flatten_loops && !scratch.active_loops.is_empty() {
                        sink.record("D5", || {
                            format!(
                                "unpruned Scope @{} at bb{} lies inside an active loop",
                                sid.index(),
                                bid.index()
                            )
                        });
                    }
                    if stage.post_flatten_hooks {
                        scratch.active_unpruned_scopes.push(*fallthrough);
                    }
                }

                // D4b: each ScopeId appears in at most one Scope/PrunedScope terminal
                if scratch.scope_terminal_stamp[sid.index()] == stamp {
                    sink.record("D4b", || {
                        format!("Scope @{} appears in multiple scope terminals", sid.index())
                    });
                } else {
                    scratch.scope_terminal_stamp[sid.index()] = stamp;
                    scratch.scope_terminals.push(sid);
                }

                // D4a: scope.range matches (terminal.id, first_eval(fallthrough))
                if let Some(ft_block) = func.body.blocks.get(fallthrough) {
                    let ft_first = ft_block.instructions.first().map_or_else(
                        || ft_block.terminal.evaluation_order(),
                        |iid| func.instructions[iid.index()].id,
                    );
                    let range = env.scopes[sid].range;
                    if range.start != *id || range.end != ft_first {
                        sink.record("D4a", || {
                            format!(
                                "Scope @{} range [{}:{}] disagrees with terminal bb{} ({}:{})",
                                sid.index(),
                                range.start.index(),
                                range.end.index(),
                                bid.index(),
                                id.index(),
                                ft_first.index()
                            )
                        });
                    }
                }

                // D4c: unique begin/end blocks
                let sb_idx = scope_block.index();
                let ft_idx = fallthrough.index();
                if scratch.scope_block_stamp[sb_idx] == stamp
                    || scratch.scope_block_stamp[ft_idx] == stamp
                {
                    sink.record("D4c", || {
                        format!(
                            "Scope @{} begin bb{} or fallthrough bb{} collides with another scope",
                            sid.index(),
                            sb_idx,
                            ft_idx
                        )
                    });
                } else {
                    scratch.scope_block_stamp[sb_idx] = stamp;
                    scratch.scope_block_info[sb_idx] = (sid, true);
                    scratch.scope_block_stamp[ft_idx] = stamp;
                    scratch.scope_block_info[ft_idx] = (sid, false);
                }
            }
            _ => {}
        }
    }

    if !scratch.active_scopes.is_empty() {
        sink.record("D4c", || {
            format!("unclosed active scopes at end of CFG: {:?}", scratch.active_scopes)
        });
    }

    // D4d: before flatten_scopes_with_hooks_or_use_hir, every referenced non-empty scope
    // has a Scope or PrunedScope terminal.
    if stage.expect_all_scopes_have_terminals {
        for &sid in &scratch.referenced_scopes {
            let range = env.scopes[sid].range;
            if range.start != range.end && scratch.scope_terminal_stamp[sid.index()] != stamp {
                sink.record("D4d", || {
                    format!(
                        "referenced non-empty scope @{} [{}:{}] has no Scope/PrunedScope terminal",
                        sid.index(),
                        range.start.index(),
                        range.end.index()
                    )
                });
            }
        }
    }

    // D7a..D7f: scope dependency / declaration / reassignment well-formedness
    if stage.post_propagate_deps {
        for &sid in &scratch.scope_terminals {
            let scope = &env.scopes[sid];

            // D7a: no duplicate (declaration_id, path) in scope.dependencies
            for (i, dep_a) in scope.dependencies.iter().enumerate() {
                let decl_a = env.identifiers[dep_a.identifier].declaration_id;
                for dep_b in &scope.dependencies[i + 1..] {
                    let decl_b = env.identifiers[dep_b.identifier].declaration_id;
                    if decl_a == decl_b && same_dep_path(&dep_a.path, &dep_b.path) {
                        sink.record("D7a", || {
                            format!(
                                "scope @{} has duplicate dependency for decl {}",
                                sid.index(),
                                decl_a.index()
                            )
                        });
                    }
                }
                // D7e: dependency defined before scope.range.start
                let d_idx = decl_a.index();
                if d_idx < scratch.decl_def_stamp.len()
                    && scratch.decl_def_stamp[d_idx] == stamp
                    && scratch.decl_first_order[d_idx] >= scope.range.start
                {
                    sink.record("D7e", || {
                        format!(
                            "scope @{} dependency ${} (decl {}) first defined at {} >= scope start {}",
                            sid.index(),
                            dep_a.identifier.index(),
                            d_idx,
                            scratch.decl_first_order[d_idx].index(),
                            scope.range.start.index()
                        )
                    });
                }
            }

            // D7b: no duplicate declaration_id in scope.declarations
            let mut decl_ids: FxHashSet<DeclarationId> = FxHashSet::default();
            for &(_, decl) in &scope.declarations {
                let d_id = env.identifiers[decl.identifier].declaration_id;
                if !decl_ids.insert(d_id) {
                    sink.record("D7b", || {
                        format!(
                            "scope @{} has duplicate declaration for decl {}",
                            sid.index(),
                            d_id.index()
                        )
                    });
                }
            }

            // D7c, D7d, D7f on scope.reassignments
            let mut reassign_ids: FxHashSet<DeclarationId> = FxHashSet::default();
            for &rid in &scope.reassignments {
                let d_id = env.identifiers[rid].declaration_id;
                if !reassign_ids.insert(d_id) {
                    sink.record("D7c", || {
                        format!(
                            "scope @{} has duplicate reassignment for decl {}",
                            sid.index(),
                            d_id.index()
                        )
                    });
                }
                if decl_ids.contains(&d_id) {
                    sink.record("D7d", || {
                        format!(
                            "scope @{} lists decl {} in both declarations and reassignments",
                            sid.index(),
                            d_id.index()
                        )
                    });
                }
                let d_idx = d_id.index();
                if d_idx < scratch.decl_def_stamp.len()
                    && scratch.decl_def_stamp[d_idx] == stamp
                    && scratch.decl_first_order[d_idx] >= scope.range.start
                {
                    sink.record("D7f", || {
                        format!(
                            "scope @{} reassignment ${} (decl {}) first declared at {} >= scope start {}",
                            sid.index(),
                            rid.index(),
                            d_idx,
                            scratch.decl_first_order[d_idx].index(),
                            scope.range.start.index()
                        )
                    });
                }
            }
        }
    }
}

fn same_dep_path(a: &[DependencyPathEntry<'_>], b: &[DependencyPathEntry<'_>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.property == y.property && x.computed == y.computed && x.optional == y.optional
        })
}
