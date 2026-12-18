//! `ReactiveFunction` (tree-form) invariant verifier covering Family E (`E1`..`E11`).
//!
//! Uses generation-stamped dense `Vec` scratch buffers and an O(1) undo log for
//! temporary-frame (`E8c`) simulation.

use crate::react_compiler_hir::{
    BlockId, DeclarationId, EvaluationOrder, IdentifierId, IdentifierName, InstructionKind,
    InstructionValue, ParamPattern, Place, ReactiveBlock, ReactiveFunction, ReactiveInstruction,
    ReactiveScopeBlock, ReactiveStatement, ReactiveTerminal, ReactiveTerminalStatement,
    ReactiveTerminalTargetKind, ReactiveValue,
    environment::Environment,
    visitors::{
        each_instruction_value_lvalue, each_instruction_value_operand, each_pattern_operand,
    },
};

use super::ViolationSink;

/// Which pipeline invariants are established at a given `ReactiveFunction` checkpoint.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ReactiveStage {
    pub post_prune_unused_labels: bool,
    pub post_propagate_early_returns: bool,
    pub post_promote_used_temporaries: bool,
    pub post_extract_destructuring: bool,
    pub post_rename_variables: bool,
    pub post_prune_hoisted_contexts: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActiveLabel {
    id: BlockId,
    implicit: bool,
    is_loop: bool,
}

/// Reusable generation-stamped dense scratch buffers for `ReactiveFunction` verification.
#[derive(Default)]
pub(crate) struct ReactiveScratch {
    stamp: u32,
    // ScopeId-indexed tables
    existing_scope_stamp: Vec<u32>,
    seen_scope_stamp: Vec<u32>,
    active_scope_stamp: Vec<u32>,
    // DeclarationId-indexed tables
    declared_stamp: Vec<u32>,
    extract_declared_stamp: Vec<u32>,
    temp_present: Vec<bool>,
    temp_undo_stack: Vec<DeclarationId>,
    // Lexical stacks
    label_stack: Vec<ActiveLabel>,
}

impl ReactiveScratch {
    fn next_stamp(&mut self) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.existing_scope_stamp.fill(0);
            self.seen_scope_stamp.fill(0);
            self.active_scope_stamp.fill(0);
            self.declared_stamp.fill(0);
            self.extract_declared_stamp.fill(0);
            self.stamp = 1;
        }
        self.stamp
    }

    fn ensure_capacities(&mut self, num_identifiers: usize, num_scopes: usize) {
        if self.existing_scope_stamp.len() < num_scopes {
            self.existing_scope_stamp.resize(num_scopes, 0);
            self.seen_scope_stamp.resize(num_scopes, 0);
            self.active_scope_stamp.resize(num_scopes, 0);
        }
        if self.declared_stamp.len() < num_identifiers {
            self.declared_stamp.resize(num_identifiers, 0);
            self.extract_declared_stamp.resize(num_identifiers, 0);
            self.temp_present.resize(num_identifiers, false);
        }
    }

    fn push_temp(&mut self, decl_id: DeclarationId) {
        let idx = decl_id.index();
        if idx < self.temp_present.len() && !self.temp_present[idx] {
            self.temp_present[idx] = true;
            self.temp_undo_stack.push(decl_id);
        }
    }

    fn pop_temps_to(&mut self, mark: usize) {
        for decl_id in self.temp_undo_stack.drain(mark..) {
            self.temp_present[decl_id.index()] = false;
        }
    }
}

/// Verify all strict non-convention `ReactiveFunction` invariants applicable at `stage`.
pub(crate) fn verify_reactive_function(
    func: &ReactiveFunction<'_>,
    env: &Environment<'_>,
    stage: ReactiveStage,
    scratch: &mut ReactiveScratch,
    sink: &mut ViolationSink<'_>,
) {
    let stamp = scratch.next_stamp();
    scratch.ensure_capacities(env.identifiers.len(), env.scopes.len());
    scratch.label_stack.clear();
    scratch.pop_temps_to(0);

    // Pass 1: E11 (arena bounds), E3 (unique ScopeId across Scope/PrunedScope),
    // collect existing ReactiveScopeBlock ids (for E4a/E4b), and seed hoisted declarations (for E8a/E8b).
    if !check_bounds_and_collect_scopes(func, env, stamp, scratch, sink) {
        return;
    }

    // Seed params & self_binding into declared sets and temp frames.
    for param in &func.params {
        let place = match param {
            ParamPattern::Place(p) => p,
            ParamPattern::Spread(s) => &s.place,
        };
        let ident = &env.identifiers[place.identifier];
        scratch.declared_stamp[ident.declaration_id.index()] = stamp;
        scratch.extract_declared_stamp[ident.declaration_id.index()] = stamp;
        scratch.push_temp(ident.declaration_id);

        if stage.post_promote_used_temporaries && ident.name.is_none() {
            sink.record("E7a", || {
                format!(
                    "param ${} has name == None after promote_used_temporaries",
                    place.identifier.index()
                )
            });
        }
        if stage.post_rename_variables && matches!(ident.name, Some(IdentifierName::Promoted(_))) {
            sink.record("E7b", || {
                format!(
                    "param ${} still has Promoted name after rename_variables",
                    place.identifier.index()
                )
            });
        }
    }
    if let Some(sb) = &func.self_binding {
        let ident = &env.identifiers[sb.identifier];
        scratch.declared_stamp[ident.declaration_id.index()] = stamp;
        scratch.extract_declared_stamp[ident.declaration_id.index()] = stamp;
        scratch.push_temp(ident.declaration_id);

        if stage.post_rename_variables && matches!(ident.name, Some(IdentifierName::Promoted(_))) {
            sink.record("E7b", || {
                format!(
                    "self_binding ${} still has Promoted name after rename_variables",
                    sb.identifier.index()
                )
            });
        }
    }

    let mut ctx =
        WalkContext { env, stage, stamp, scratch, sink, in_switch: false, active_scope_depth: 0 };
    walk_block(&func.body, &mut ctx);
    ctx.scratch.pop_temps_to(0);
}

fn check_bounds_and_collect_scopes(
    func: &ReactiveFunction<'_>,
    env: &Environment<'_>,
    stamp: u32,
    scratch: &mut ReactiveScratch,
    sink: &mut ViolationSink<'_>,
) -> bool {
    let mut ok = true;
    let ident_len = env.identifiers.len();
    let scope_len = env.scopes.len();
    let fn_len = env.functions.len();

    let mut check_ident = |id: IdentifierId, sink: &mut ViolationSink<'_>| {
        if id.index() >= ident_len {
            ok = false;
            sink.record("E11", || {
                format!(
                    "ReactiveFunction IdentifierId ${} out of bounds (len {ident_len})",
                    id.index()
                )
            });
        }
    };

    for param in &func.params {
        let place = match param {
            ParamPattern::Place(p) => p,
            ParamPattern::Spread(s) => &s.place,
        };
        check_ident(place.identifier, sink);
    }
    if let Some(sb) = &func.self_binding {
        check_ident(sb.identifier, sink);
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_block(
        block: &ReactiveBlock<'_>,
        env: &Environment<'_>,
        ident_len: usize,
        scope_len: usize,
        fn_len: usize,
        stamp: u32,
        scratch: &mut ReactiveScratch,
        sink: &mut ViolationSink<'_>,
        ok: &mut bool,
    ) {
        for stmt in block {
            match stmt {
                ReactiveStatement::Instruction(instr) => {
                    scan_instruction(instr, env, ident_len, fn_len, stamp, scratch, sink, ok);
                }
                ReactiveStatement::Scope(scope) => {
                    let sid = scope.scope;
                    if sid.index() >= scope_len {
                        *ok = false;
                        sink.record("E11", || {
                            format!(
                                "ReactiveScopeBlock ScopeId @{} out of bounds (len {scope_len})",
                                sid.index()
                            )
                        });
                    } else {
                        if scratch.seen_scope_stamp[sid.index()] == stamp {
                            sink.record("E3", || {
                                format!(
                                    "ScopeId @{} appears in multiple ReactiveScopeBlocks",
                                    sid.index()
                                )
                            });
                        } else {
                            scratch.seen_scope_stamp[sid.index()] = stamp;
                        }
                        scratch.existing_scope_stamp[sid.index()] = stamp;

                        let scope_data = &env.scopes[sid];
                        for dep in &scope_data.dependencies {
                            if dep.identifier.index() >= ident_len {
                                *ok = false;
                                sink.record("E11", || {
                                    format!(
                                        "scope @{} dep ${} out of bounds",
                                        sid.index(),
                                        dep.identifier.index()
                                    )
                                });
                            }
                        }
                        for &(_, decl) in &scope_data.declarations {
                            if decl.identifier.index() >= ident_len {
                                *ok = false;
                                sink.record("E11", || {
                                    format!(
                                        "scope @{} decl ${} out of bounds",
                                        sid.index(),
                                        decl.identifier.index()
                                    )
                                });
                            }
                        }
                        for &rid in &scope_data.reassignments {
                            if rid.index() >= ident_len {
                                *ok = false;
                                sink.record("E11", || {
                                    format!(
                                        "scope @{} reassignment ${} out of bounds",
                                        sid.index(),
                                        rid.index()
                                    )
                                });
                            }
                        }
                        if let Some(er) = &scope_data.early_return_value
                            && er.value.index() >= ident_len
                        {
                            *ok = false;
                            sink.record("E11", || {
                                format!(
                                    "scope @{} early_return_value ${} out of bounds",
                                    sid.index(),
                                    er.value.index()
                                )
                            });
                        }
                    }
                    scan_block(
                        &scope.instructions,
                        env,
                        ident_len,
                        scope_len,
                        fn_len,
                        stamp,
                        scratch,
                        sink,
                        ok,
                    );
                }
                ReactiveStatement::PrunedScope(scope) => {
                    let sid = scope.scope;
                    if sid.index() >= scope_len {
                        *ok = false;
                        sink.record("E11", || {
                            format!(
                                "PrunedReactiveScopeBlock ScopeId @{} out of bounds (len {scope_len})",
                                sid.index()
                            )
                        });
                    } else if scratch.seen_scope_stamp[sid.index()] == stamp {
                        sink.record("E3", || {
                            format!("ScopeId @{} appears in multiple scope blocks", sid.index())
                        });
                    } else {
                        scratch.seen_scope_stamp[sid.index()] = stamp;
                    }
                    scan_block(
                        &scope.instructions,
                        env,
                        ident_len,
                        scope_len,
                        fn_len,
                        stamp,
                        scratch,
                        sink,
                        ok,
                    );
                }
                ReactiveStatement::Terminal(term) => {
                    scan_terminal(
                        &term.terminal,
                        env,
                        ident_len,
                        scope_len,
                        fn_len,
                        stamp,
                        scratch,
                        sink,
                        ok,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_instruction(
        instr: &ReactiveInstruction<'_>,
        env: &Environment<'_>,
        ident_len: usize,
        fn_len: usize,
        stamp: u32,
        scratch: &mut ReactiveScratch,
        sink: &mut ViolationSink<'_>,
        ok: &mut bool,
    ) {
        if let Some(lv) = &instr.lvalue
            && lv.identifier.index() >= ident_len
        {
            *ok = false;
            sink.record("E11", || {
                format!("instruction lvalue ${} out of bounds", lv.identifier.index())
            });
        }
        scan_value(&instr.value, env, ident_len, fn_len, stamp, scratch, sink, ok);
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_value(
        value: &ReactiveValue<'_>,
        env: &Environment<'_>,
        ident_len: usize,
        fn_len: usize,
        stamp: u32,
        scratch: &mut ReactiveScratch,
        sink: &mut ViolationSink<'_>,
        ok: &mut bool,
    ) {
        match value {
            ReactiveValue::Instruction(iv) => {
                for lv in each_instruction_value_lvalue(iv) {
                    if lv.identifier.index() >= ident_len {
                        *ok = false;
                        sink.record("E11", || {
                            format!("value lvalue ${} out of bounds", lv.identifier.index())
                        });
                    }
                }
                // Seed hoisted declarations (functions / hoisted lets/consts) for E8a/E8b.
                match iv {
                    InstructionValue::DeclareContext { lvalue, .. }
                    | InstructionValue::StoreContext { lvalue, .. }
                    | InstructionValue::DeclareLocal { lvalue, .. }
                    | InstructionValue::StoreLocal { lvalue, .. }
                        if matches!(
                            lvalue.kind,
                            InstructionKind::HoistedFunction
                                | InstructionKind::HoistedConst
                                | InstructionKind::HoistedLet
                                | InstructionKind::Function
                        ) && lvalue.place.identifier.index() < ident_len =>
                    {
                        let decl_id = env.identifiers[lvalue.place.identifier].declaration_id;
                        scratch.declared_stamp[decl_id.index()] = stamp;
                    }
                    _ => {}
                }
                if let InstructionValue::FunctionExpression { lowered_func, .. }
                | InstructionValue::ObjectMethod { lowered_func, .. } = iv
                {
                    if lowered_func.func.index() >= fn_len {
                        *ok = false;
                        sink.record("E11", || {
                            format!(
                                "ReactiveValue FunctionId {} out of bounds (len {fn_len})",
                                lowered_func.func.index()
                            )
                        });
                        return;
                    }
                    for ctx in &env.functions[lowered_func.func].context {
                        if ctx.identifier.index() >= ident_len {
                            *ok = false;
                            sink.record("E11", || {
                                format!(
                                    "inner function context ${} out of bounds",
                                    ctx.identifier.index()
                                )
                            });
                        }
                    }
                } else {
                    for op in each_instruction_value_operand(iv, env) {
                        if op.identifier.index() >= ident_len {
                            *ok = false;
                            sink.record("E11", || {
                                format!("value operand ${} out of bounds", op.identifier.index())
                            });
                        }
                    }
                }
            }
            ReactiveValue::LogicalExpression { left, right, .. } => {
                scan_value(left, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_value(right, env, ident_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveValue::ConditionalExpression { test, consequent, alternate, .. } => {
                scan_value(test, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_value(consequent, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_value(alternate, env, ident_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveValue::SequenceExpression { instructions, value: inner, .. } => {
                for instr in instructions {
                    scan_instruction(instr, env, ident_len, fn_len, stamp, scratch, sink, ok);
                }
                scan_value(inner, env, ident_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveValue::OptionalExpression { value: inner, .. } => {
                scan_value(inner, env, ident_len, fn_len, stamp, scratch, sink, ok);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_terminal(
        terminal: &ReactiveTerminal<'_>,
        env: &Environment<'_>,
        ident_len: usize,
        scope_len: usize,
        fn_len: usize,
        stamp: u32,
        scratch: &mut ReactiveScratch,
        sink: &mut ViolationSink<'_>,
        ok: &mut bool,
    ) {
        let check_place = |p: &Place, ok: &mut bool, sink: &mut ViolationSink<'_>| {
            if p.identifier.index() >= ident_len {
                *ok = false;
                sink.record("E11", || {
                    format!("terminal place ${} out of bounds", p.identifier.index())
                });
            }
        };
        match terminal {
            ReactiveTerminal::Break { .. } | ReactiveTerminal::Continue { .. } => {}
            ReactiveTerminal::Return { value, .. } | ReactiveTerminal::Throw { value, .. } => {
                check_place(value, ok, sink);
            }
            ReactiveTerminal::If { test, consequent, alternate, .. } => {
                check_place(test, ok, sink);
                scan_block(consequent, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
                if let Some(alt) = alternate {
                    scan_block(alt, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
                }
            }
            ReactiveTerminal::Switch { test, cases, .. } => {
                check_place(test, ok, sink);
                for case in cases {
                    if let Some(t) = &case.test {
                        check_place(t, ok, sink);
                    }
                    if let Some(b) = &case.block {
                        scan_block(b, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
                    }
                }
            }
            ReactiveTerminal::While { test, loop_block, .. }
            | ReactiveTerminal::DoWhile { loop_block, test, .. } => {
                scan_value(test, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_block(loop_block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveTerminal::For { init, test, update, loop_block, .. } => {
                scan_value(init, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_value(test, env, ident_len, fn_len, stamp, scratch, sink, ok);
                if let Some(u) = update {
                    scan_value(u, env, ident_len, fn_len, stamp, scratch, sink, ok);
                }
                scan_block(loop_block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveTerminal::ForOf { init, test, loop_block, .. } => {
                scan_value(init, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_value(test, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_block(loop_block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveTerminal::ForIn { init, loop_block, .. } => {
                scan_value(init, env, ident_len, fn_len, stamp, scratch, sink, ok);
                scan_block(loop_block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveTerminal::Label { block, .. } => {
                scan_block(block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
            ReactiveTerminal::Try { block, handler_binding, handler, .. } => {
                if let Some(binding) = handler_binding {
                    check_place(binding, ok, sink);
                }
                scan_block(block, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
                scan_block(handler, env, ident_len, scope_len, fn_len, stamp, scratch, sink, ok);
            }
        }
    }

    scan_block(&func.body, env, ident_len, scope_len, fn_len, stamp, scratch, sink, &mut ok);
    ok
}

struct WalkContext<'a, 'e, 's, 'v> {
    env: &'e Environment<'a>,
    stage: ReactiveStage,
    stamp: u32,
    scratch: &'s mut ReactiveScratch,
    sink: &'s mut ViolationSink<'v>,
    in_switch: bool,
    active_scope_depth: usize,
}

fn walk_scoped_block(block: &ReactiveBlock<'_>, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    let temp_mark = ctx.scratch.temp_undo_stack.len();
    walk_block(block, ctx);
    ctx.scratch.pop_temps_to(temp_mark);
}

fn walk_block(block: &ReactiveBlock<'_>, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    for stmt in block {
        match stmt {
            ReactiveStatement::Instruction(instr) => walk_instruction(instr, ctx),
            ReactiveStatement::PrunedScope(scope) => {
                // Codegen runs ox_codegen_block_no_reset for PrunedScope (shares temp frame).
                walk_block(&scope.instructions, ctx);
            }
            ReactiveStatement::Scope(scope) => walk_scope(scope, ctx),
            ReactiveStatement::Terminal(term) => walk_terminal(term, ctx),
        }
    }
}

fn walk_scope(scope: &ReactiveScopeBlock<'_>, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    let sid = scope.scope;
    let scope_data = &ctx.env.scopes[sid];

    // E5: after propagate_early_returns, every ReactiveScopeBlock has at least one output
    // (Convention #6 allows temporary empty early-return scopes between passes 38 and 40).
    if ctx.stage.post_propagate_early_returns
        && scope_data.declarations.is_empty()
        && scope_data.reassignments.is_empty()
        && scope_data.early_return_value.is_none()
    {
        ctx.sink.record("E5", || {
            format!(
                "ReactiveScopeBlock @{} has no declarations, reassignments, or early_return_value",
                sid.index()
            )
        });
    }

    // E6b: early_return_value has matching declaration and enclosing Label inside scope body
    if ctx.stage.post_propagate_early_returns
        && let Some(er) = &scope_data.early_return_value
    {
        let er_decl_id = ctx.env.identifiers[er.value].declaration_id;
        let has_decl = scope_data
            .declarations
            .iter()
            .any(|&(_, d)| ctx.env.identifiers[d.identifier].declaration_id == er_decl_id);
        if !has_decl {
            ctx.sink.record("E6b", || {
                format!(
                    "scope @{} early_return_value ${} missing from scope.declarations",
                    sid.index(),
                    er.value.index()
                )
            });
        }
        if !block_contains_label(&scope.instructions, er.label) {
            ctx.sink.record("E6b", || {
                format!(
                    "scope @{} early_return_value label bb{} not found in scope body",
                    sid.index(),
                    er.label.index()
                )
            });
        }
        if ctx.stage.post_promote_used_temporaries && ctx.env.identifiers[er.value].name.is_none() {
            ctx.sink.record("E7a", || {
                format!(
                    "scope @{} early_return_value ${} is unnamed",
                    sid.index(),
                    er.value.index()
                )
            });
        }
        if ctx.stage.post_rename_variables
            && matches!(ctx.env.identifiers[er.value].name, Some(IdentifierName::Promoted(_)))
        {
            ctx.sink.record("E7b", || {
                format!(
                    "scope @{} early_return_value ${} still has Promoted name",
                    sid.index(),
                    er.value.index()
                )
            });
        }
    }

    // E7a / E7b / E8a on scope dependencies
    for dep in &scope_data.dependencies {
        let ident = &ctx.env.identifiers[dep.identifier];
        if ctx.stage.post_promote_used_temporaries && ident.name.is_none() {
            ctx.sink.record("E7a", || {
                format!("scope @{} dependency ${} is unnamed", sid.index(), dep.identifier.index())
            });
        }
        if ctx.stage.post_rename_variables
            && matches!(ident.name, Some(IdentifierName::Promoted(_)))
        {
            ctx.sink.record("E7b", || {
                format!(
                    "scope @{} dependency ${} still has Promoted name",
                    sid.index(),
                    dep.identifier.index()
                )
            });
        }
        if ctx.scratch.declared_stamp[ident.declaration_id.index()] != ctx.stamp {
            ctx.sink.record("E8a", || {
                format!(
                    "scope @{} dependency ${} (decl {}) not declared before scope",
                    sid.index(),
                    dep.identifier.index(),
                    ident.declaration_id.index()
                )
            });
        }
    }

    // E7a / E7b / E8b on scope reassignments
    for &rid in &scope_data.reassignments {
        let ident = &ctx.env.identifiers[rid];
        if ctx.stage.post_promote_used_temporaries && ident.name.is_none() {
            ctx.sink.record("E7a", || {
                format!("scope @{} reassignment ${} is unnamed", sid.index(), rid.index())
            });
        }
        if ctx.stage.post_rename_variables
            && matches!(ident.name, Some(IdentifierName::Promoted(_)))
        {
            ctx.sink.record("E7b", || {
                format!(
                    "scope @{} reassignment ${} still has Promoted name",
                    sid.index(),
                    rid.index()
                )
            });
        }
        if ctx.scratch.declared_stamp[ident.declaration_id.index()] != ctx.stamp {
            ctx.sink.record("E8b", || {
                format!(
                    "scope @{} reassignment ${} (decl {}) not declared before scope",
                    sid.index(),
                    rid.index(),
                    ident.declaration_id.index()
                )
            });
        }
    }

    // E7a / E7b and declare scope.declarations before entering body
    for &(_, decl) in &scope_data.declarations {
        let ident = &ctx.env.identifiers[decl.identifier];
        if ctx.stage.post_promote_used_temporaries && ident.name.is_none() {
            ctx.sink.record("E7a", || {
                format!(
                    "scope @{} declaration ${} is unnamed",
                    sid.index(),
                    decl.identifier.index()
                )
            });
        }
        if ctx.stage.post_rename_variables
            && matches!(ident.name, Some(IdentifierName::Promoted(_)))
        {
            ctx.sink.record("E7b", || {
                format!(
                    "scope @{} declaration ${} still has Promoted name",
                    sid.index(),
                    decl.identifier.index()
                )
            });
        }
        ctx.scratch.declared_stamp[ident.declaration_id.index()] = ctx.stamp;
        ctx.scratch.extract_declared_stamp[ident.declaration_id.index()] = ctx.stamp;
    }

    let prev_active = ctx.scratch.active_scope_stamp[sid.index()];
    ctx.scratch.active_scope_stamp[sid.index()] = ctx.stamp;
    ctx.active_scope_depth += 1;

    // Codegen snapshots cx.temp across ReactiveScopeBlock.
    walk_scoped_block(&scope.instructions, ctx);

    ctx.active_scope_depth -= 1;
    ctx.scratch.active_scope_stamp[sid.index()] = prev_active;
}

fn block_contains_label(block: &ReactiveBlock<'_>, target: BlockId) -> bool {
    for stmt in block {
        match stmt {
            ReactiveStatement::Terminal(term) => {
                if term.label.as_ref().is_some_and(|l| l.id == target) {
                    return true;
                }
                match &term.terminal {
                    ReactiveTerminal::Label { block: b, .. } if block_contains_label(b, target) => {
                        return true;
                    }
                    ReactiveTerminal::If { consequent, alternate, .. }
                        if block_contains_label(consequent, target)
                            || alternate
                                .as_ref()
                                .is_some_and(|a| block_contains_label(a, target)) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            ReactiveStatement::Scope(s) => {
                if block_contains_label(&s.instructions, target) {
                    return true;
                }
            }
            ReactiveStatement::PrunedScope(s) => {
                if block_contains_label(&s.instructions, target) {
                    return true;
                }
            }
            ReactiveStatement::Instruction(_) => {}
        }
    }
    false
}

fn check_scope_containment(
    id: EvaluationOrder,
    place: &Place,
    invariant: &'static str,
    ctx: &mut WalkContext<'_, '_, '_, '_>,
) {
    let ident = &ctx.env.identifiers[place.identifier];
    if let Some(sid) = ident.scope {
        let range = ctx.env.scopes[sid].range;
        if range.contains(id)
            && ctx.scratch.existing_scope_stamp[sid.index()] == ctx.stamp
            && ctx.scratch.active_scope_stamp[sid.index()] != ctx.stamp
        {
            ctx.sink.record(invariant, || {
                format!(
                    "place ${} at eval order {} belongs to active scope @{} [{}:{}] outside its ReactiveScopeBlock",
                    place.identifier.index(),
                    id.index(),
                    sid.index(),
                    range.start.index(),
                    range.end.index()
                )
            });
        }
    }
}

fn check_operand_place(id: EvaluationOrder, place: &Place, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    check_scope_containment(id, place, "E4a", ctx);

    let ident = &ctx.env.identifiers[place.identifier];
    if ctx.stage.post_rename_variables && matches!(ident.name, Some(IdentifierName::Promoted(_))) {
        ctx.sink.record("E7b", || {
            format!(
                "operand ${} at eval order {} still has Promoted name after rename_variables",
                place.identifier.index(),
                id.index()
            )
        });
    }
    // E8c: unnamed temporary must be present in current/enclosing cx.temp frame
    if ctx.stage.post_promote_used_temporaries
        && ident.name.is_none()
        && !ctx.scratch.temp_present[ident.declaration_id.index()]
    {
        ctx.sink.record("E8c", || {
            format!(
                "unnamed temporary ${} (decl {}) read at eval order {} outside its defining temp frame",
                place.identifier.index(),
                ident.declaration_id.index(),
                id.index()
            )
        });
    }
}

fn check_lvalue_place(
    id: EvaluationOrder,
    place: &Place,
    is_value_lvalue: bool,
    ctx: &mut WalkContext<'_, '_, '_, '_>,
) {
    check_scope_containment(id, place, "E4b", ctx);

    let ident = &ctx.env.identifiers[place.identifier];
    if is_value_lvalue && ctx.stage.post_promote_used_temporaries && ident.name.is_none() {
        ctx.sink.record("E7a", || {
            format!(
                "value lvalue ${} at eval order {} is unnamed after promote_used_temporaries",
                place.identifier.index(),
                id.index()
            )
        });
    }
    if ctx.stage.post_rename_variables && matches!(ident.name, Some(IdentifierName::Promoted(_))) {
        ctx.sink.record("E7b", || {
            format!(
                "lvalue ${} at eval order {} still has Promoted name after rename_variables",
                place.identifier.index(),
                id.index()
            )
        });
    }
}

fn walk_instruction(instr: &ReactiveInstruction<'_>, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    // Evaluate operands BEFORE registering lvalues (matching codegen execution order).
    walk_value(instr.id, &instr.value, ctx);

    if let ReactiveValue::Instruction(iv) = &instr.value {
        // E9: no hoisted DeclareContext after prune_hoisted_contexts
        if ctx.stage.post_prune_hoisted_contexts
            && let InstructionValue::DeclareContext { lvalue, .. } = iv
            && matches!(
                lvalue.kind,
                InstructionKind::HoistedLet
                    | InstructionKind::HoistedConst
                    | InstructionKind::HoistedFunction
            )
        {
            ctx.sink.record("E9", || {
                format!(
                    "DeclareContext with hoisted kind {:?} on ${} remains after prune_hoisted_contexts",
                    lvalue.kind,
                    lvalue.place.identifier.index()
                )
            });
        }

        // E10: no Destructure mixing already-declared and undeclared pattern bindings
        if ctx.stage.post_extract_destructuring
            && let InstructionValue::Destructure { lvalue, .. } = iv
        {
            let mut has_declared = false;
            let mut has_undeclared = false;
            for place in each_pattern_operand(&lvalue.pattern) {
                let decl_id = ctx.env.identifiers[place.identifier].declaration_id;
                if ctx.scratch.extract_declared_stamp[decl_id.index()] == ctx.stamp {
                    has_declared = true;
                } else {
                    has_undeclared = true;
                }
            }
            if has_declared && has_undeclared {
                ctx.sink.record("E10", || {
                    format!(
                        "Destructure at eval order {} mixes already-declared and undeclared bindings",
                        instr.id.index()
                    )
                });
            }
        }

        // Check value-level lvalues and register declarations / temp entries
        for lv in each_instruction_value_lvalue(iv) {
            check_lvalue_place(instr.id, &lv, true, ctx);
            let decl_id = ctx.env.identifiers[lv.identifier].declaration_id;
            ctx.scratch.declared_stamp[decl_id.index()] = ctx.stamp;
            ctx.scratch.push_temp(decl_id);
        }

        // Update extract_declared_stamp matching extract_scope_declarations_from_destructuring
        match iv {
            InstructionValue::DeclareContext { lvalue, .. }
            | InstructionValue::StoreContext { lvalue, .. }
            | InstructionValue::DeclareLocal { lvalue, .. }
            | InstructionValue::StoreLocal { lvalue, .. }
                if lvalue.kind != InstructionKind::Reassign =>
            {
                let decl_id = ctx.env.identifiers[lvalue.place.identifier].declaration_id;
                ctx.scratch.extract_declared_stamp[decl_id.index()] = ctx.stamp;
            }
            InstructionValue::Destructure { lvalue, .. }
                if lvalue.kind != InstructionKind::Reassign =>
            {
                for place in each_pattern_operand(&lvalue.pattern) {
                    let decl_id = ctx.env.identifiers[place.identifier].declaration_id;
                    ctx.scratch.extract_declared_stamp[decl_id.index()] = ctx.stamp;
                }
            }
            _ => {}
        }
    }

    if let Some(lv) = &instr.lvalue {
        check_lvalue_place(instr.id, lv, false, ctx);
        let decl_id = ctx.env.identifiers[lv.identifier].declaration_id;
        ctx.scratch.declared_stamp[decl_id.index()] = ctx.stamp;
        ctx.scratch.push_temp(decl_id);
    }
}

fn walk_value(
    id: EvaluationOrder,
    value: &ReactiveValue<'_>,
    ctx: &mut WalkContext<'_, '_, '_, '_>,
) {
    match value {
        ReactiveValue::Instruction(iv) => {
            for op in each_instruction_value_operand(iv, ctx.env) {
                check_operand_place(id, &op, ctx);
            }
        }
        ReactiveValue::LogicalExpression { left, right, .. } => {
            walk_value(id, left, ctx);
            walk_value(id, right, ctx);
        }
        ReactiveValue::ConditionalExpression { test, consequent, alternate, .. } => {
            walk_value(id, test, ctx);
            walk_value(id, consequent, ctx);
            walk_value(id, alternate, ctx);
        }
        ReactiveValue::SequenceExpression { instructions, id: seq_id, value: inner, .. } => {
            for sub in instructions {
                walk_instruction(sub, ctx);
            }
            walk_value(*seq_id, inner, ctx);
        }
        ReactiveValue::OptionalExpression { value: inner, .. } => {
            walk_value(id, inner, ctx);
        }
    }
}

fn walk_terminal(stmt: &ReactiveTerminalStatement<'_>, ctx: &mut WalkContext<'_, '_, '_, '_>) {
    let is_loop = matches!(
        stmt.terminal,
        ReactiveTerminal::For { .. }
            | ReactiveTerminal::ForOf { .. }
            | ReactiveTerminal::ForIn { .. }
            | ReactiveTerminal::While { .. }
            | ReactiveTerminal::DoWhile { .. }
    );

    // E2: no duplicate non-implicit enclosing label id
    let pushed_label = if let Some(label) = &stmt.label {
        if !label.implicit
            && ctx.scratch.label_stack.iter().any(|l| !l.implicit && l.id == label.id)
        {
            ctx.sink.record("E2", || {
                format!("duplicate enclosing non-implicit label bb{}", label.id.index())
            });
        }
        ctx.scratch.label_stack.push(ActiveLabel {
            id: label.id,
            implicit: label.implicit,
            is_loop,
        });
        true
    } else {
        false
    };

    let prev_in_switch = ctx.in_switch;
    if matches!(stmt.terminal, ReactiveTerminal::Switch { .. }) {
        ctx.in_switch = true;
    } else if is_loop {
        ctx.in_switch = false;
    }

    match &stmt.terminal {
        ReactiveTerminal::Break { target, target_kind, .. } => {
            let found = ctx.scratch.label_stack.iter().rev().find(|l| l.id == *target).copied();
            match target_kind {
                ReactiveTerminalTargetKind::Implicit => {
                    // Convention #7: Switch case fallthrough uses Implicit Break to next case block.
                    if !ctx.in_switch && found.is_none() {
                        ctx.sink.record("E1a_implicit", || {
                            format!(
                                "Implicit break targets bb{} which is not an enclosing label",
                                target.index()
                            )
                        });
                    }
                }
                ReactiveTerminalTargetKind::Labeled | ReactiveTerminalTargetKind::Unlabeled => {
                    match found {
                        None => {
                            ctx.sink.record("E1a", || {
                                format!(
                                    "{target_kind} break targets bb{} which is not an enclosing label",
                                    target.index()
                                )
                            });
                        }
                        Some(lbl)
                            if ctx.stage.post_prune_unused_labels
                                && *target_kind == ReactiveTerminalTargetKind::Labeled
                                && lbl.implicit =>
                        {
                            ctx.sink.record("E1c", || {
                                format!(
                                    "Labeled break targets implicit label bb{} after prune_unused_labels",
                                    target.index()
                                )
                            });
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        ReactiveTerminal::Continue { target, target_kind, .. } => {
            let found = ctx.scratch.label_stack.iter().rev().find(|l| l.id == *target).copied();
            match found {
                None => {
                    ctx.sink.record("E1b", || {
                        format!(
                            "continue targets bb{} which is not an enclosing loop label",
                            target.index()
                        )
                    });
                }
                Some(lbl) if !lbl.is_loop => {
                    ctx.sink.record("E1b", || {
                        format!(
                            "continue targets bb{} which is a non-loop enclosing label",
                            target.index()
                        )
                    });
                }
                Some(lbl)
                    if ctx.stage.post_prune_unused_labels
                        && *target_kind == ReactiveTerminalTargetKind::Labeled
                        && lbl.implicit =>
                {
                    ctx.sink.record("E1c", || {
                        format!(
                            "Labeled continue targets implicit label bb{} after prune_unused_labels",
                            target.index()
                        )
                    });
                }
                Some(_) => {}
            }
        }
        ReactiveTerminal::Return { value, id } => {
            if ctx.stage.post_propagate_early_returns && ctx.active_scope_depth > 0 {
                ctx.sink.record("E6a", || {
                    format!(
                        "ReactiveTerminal::Return at eval order {} remains inside a ReactiveScopeBlock after propagate_early_returns",
                        id.index()
                    )
                });
            }
            check_operand_place(*id, value, ctx);
        }
        ReactiveTerminal::Throw { value, id } => {
            check_operand_place(*id, value, ctx);
        }
        ReactiveTerminal::If { test, consequent, alternate, id, .. } => {
            check_operand_place(*id, test, ctx);
            walk_scoped_block(consequent, ctx);
            if let Some(alt) = alternate {
                walk_scoped_block(alt, ctx);
            }
        }
        ReactiveTerminal::Switch { test, cases, id, .. } => {
            check_operand_place(*id, test, ctx);
            for case in cases {
                if let Some(t) = &case.test {
                    check_operand_place(*id, t, ctx);
                }
                if let Some(b) = &case.block {
                    walk_scoped_block(b, ctx);
                }
            }
        }
        ReactiveTerminal::DoWhile { loop_block, test, id, .. } => {
            // Codegen evaluates test before loop_block.
            walk_value(*id, test, ctx);
            walk_scoped_block(loop_block, ctx);
        }
        ReactiveTerminal::While { test, loop_block, id, .. } => {
            walk_value(*id, test, ctx);
            walk_scoped_block(loop_block, ctx);
        }
        ReactiveTerminal::For { init, test, update, loop_block, id, .. } => {
            walk_value(*id, init, ctx);
            walk_value(*id, test, ctx);
            if let Some(u) = update {
                walk_value(*id, u, ctx);
            }
            walk_scoped_block(loop_block, ctx);
        }
        ReactiveTerminal::ForOf { init, test, loop_block, id, .. } => {
            walk_value(*id, init, ctx);
            walk_value(*id, test, ctx);
            walk_scoped_block(loop_block, ctx);
        }
        ReactiveTerminal::ForIn { init, loop_block, id, .. } => {
            walk_value(*id, init, ctx);
            walk_scoped_block(loop_block, ctx);
        }
        ReactiveTerminal::Label { block, .. } => {
            walk_scoped_block(block, ctx);
        }
        ReactiveTerminal::Try { block, handler_binding, handler, id, .. } => {
            if let Some(binding) = handler_binding {
                let ident = &ctx.env.identifiers[binding.identifier];
                ctx.scratch.declared_stamp[ident.declaration_id.index()] = ctx.stamp;
                ctx.scratch.extract_declared_stamp[ident.declaration_id.index()] = ctx.stamp;
                ctx.scratch.push_temp(ident.declaration_id);
                check_lvalue_place(*id, binding, false, ctx);
            }
            walk_scoped_block(block, ctx);
            walk_scoped_block(handler, ctx);
        }
    }

    ctx.in_switch = prev_in_switch;
    if pushed_label {
        ctx.scratch.label_stack.pop();
    }
}
