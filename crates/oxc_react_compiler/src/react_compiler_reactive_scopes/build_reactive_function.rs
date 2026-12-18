// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

//! Converts the HIR CFG into a tree-structured ReactiveFunction.
//!
//! Corresponds to `src/ReactiveScopes/BuildReactiveFunction.ts`.

use std::mem::discriminant;

use oxc_ast::ast::LogicalOperator;
use oxc_diagnostics::OxcDiagnostic;
use rustc_hash::FxHashSet;

use crate::diagnostics;
use crate::react_compiler_hir::environment::Environment;
use crate::react_compiler_hir::{
    BasicBlock, BlockId, Case, EvaluationOrder, GotoVariant, HirFunction, InstructionId,
    InstructionValue, Place, PrimitiveValue, PrunedReactiveScopeBlock, ReactiveBlock,
    ReactiveFunction, ReactiveInstruction, ReactiveLabel, ReactiveScopeBlock, ReactiveStatement,
    ReactiveSwitchCase, ReactiveTerminal, ReactiveTerminalStatement, ReactiveTerminalTargetKind,
    ReactiveValue, ScopeId, Terminal,
};
use oxc_allocator::{ArenaBox, ArenaVec, CloneIn};
use oxc_span::Span;

/// Convert the HIR CFG into a tree-structured ReactiveFunction.
pub fn build_reactive_function<'a>(
    hir: &HirFunction<'a>,
    env: &Environment<'a>,
) -> Result<ReactiveFunction<'a>, OxcDiagnostic> {
    let alloc = env.allocator;
    let mut ctx = Context::new(hir);
    let mut driver = Driver { cx: &mut ctx, hir, env };

    let entry_block_id = hir.body.entry;
    let mut body = ArenaVec::new_in(&alloc);
    driver.visit_block(entry_block_id, &mut body)?;

    Ok(ReactiveFunction {
        span: hir.span,
        body_span: hir.body_span,
        id: hir.id,
        id_span: hir.id_span,
        self_binding: hir.self_binding,
        name_hint: hir.name_hint,
        params: hir.params.iter().copied().collect(),
        generator: hir.generator,
        is_async: hir.is_async,
        body,
        directives: hir.directives.iter().copied().collect(),
    })
}

// =============================================================================
// ControlFlowTarget
// =============================================================================

#[derive(Debug)]
enum ControlFlowTarget {
    If {
        block: BlockId,
        id: u32,
    },
    Switch {
        block: BlockId,
        id: u32,
    },
    Case {
        block: BlockId,
        id: u32,
    },
    Loop {
        block: BlockId,
        continue_block: BlockId,
        loop_block: Option<BlockId>,
        owns_loop: bool,
        id: u32,
    },
}

impl ControlFlowTarget {
    fn block(&self) -> BlockId {
        match self {
            ControlFlowTarget::If { block, .. }
            | ControlFlowTarget::Switch { block, .. }
            | ControlFlowTarget::Case { block, .. }
            | ControlFlowTarget::Loop { block, .. } => *block,
        }
    }

    fn id(&self) -> u32 {
        match self {
            ControlFlowTarget::If { id, .. }
            | ControlFlowTarget::Switch { id, .. }
            | ControlFlowTarget::Case { id, .. }
            | ControlFlowTarget::Loop { id, .. } => *id,
        }
    }

    fn is_loop(&self) -> bool {
        matches!(self, ControlFlowTarget::Loop { .. })
    }
}

// =============================================================================
// Context
// =============================================================================

struct Context<'a, 'h> {
    ir: &'h HirFunction<'a>,
    next_schedule_id: u32,
    emitted: FxHashSet<BlockId>,
    scope_fallthroughs: FxHashSet<BlockId>,
    scheduled: FxHashSet<BlockId>,
    catch_handlers: FxHashSet<BlockId>,
    control_flow_stack: Vec<ControlFlowTarget>,
}

impl<'a, 'h> Context<'a, 'h> {
    fn new(ir: &'h HirFunction<'a>) -> Self {
        Self {
            ir,
            next_schedule_id: 0,
            emitted: FxHashSet::default(),
            scope_fallthroughs: FxHashSet::default(),
            scheduled: FxHashSet::default(),
            catch_handlers: FxHashSet::default(),
            control_flow_stack: Vec::new(),
        }
    }

    fn block(&self, id: BlockId) -> &BasicBlock<'_> {
        &self.ir.body.blocks[&id]
    }

    fn schedule_catch_handler(&mut self, block: BlockId) {
        self.catch_handlers.insert(block);
    }

    fn reachable(&self, id: BlockId) -> bool {
        let block = self.block(id);
        !matches!(block.terminal, Terminal::Unreachable { .. })
    }

    fn schedule(&mut self, block: BlockId, target_type: &str) -> Result<u32, OxcDiagnostic> {
        let id = self.next_schedule_id;
        self.next_schedule_id += 1;
        if self.scheduled.contains(&block) {
            return Err(diagnostics::break_block_already_scheduled(block.index()));
        }
        self.scheduled.insert(block);
        let target = match target_type {
            "if" => ControlFlowTarget::If { block, id },
            "switch" => ControlFlowTarget::Switch { block, id },
            "case" => ControlFlowTarget::Case { block, id },
            _ => {
                return Err(diagnostics::unknown_target_type(target_type));
            }
        };
        self.control_flow_stack.push(target);
        Ok(id)
    }

    fn schedule_loop(
        &mut self,
        fallthrough_block: BlockId,
        continue_block: BlockId,
        loop_block: Option<BlockId>,
    ) -> Result<u32, OxcDiagnostic> {
        let id = self.next_schedule_id;
        self.next_schedule_id += 1;
        self.scheduled.insert(fallthrough_block);
        if self.scheduled.contains(&continue_block) {
            return Err(diagnostics::continue_block_already_scheduled(continue_block.index()));
        }
        self.scheduled.insert(continue_block);
        let mut owns_loop = false;
        if let Some(lb) = loop_block {
            owns_loop = !self.scheduled.contains(&lb);
            self.scheduled.insert(lb);
        }

        self.control_flow_stack.push(ControlFlowTarget::Loop {
            block: fallthrough_block,
            continue_block,
            loop_block,
            owns_loop,
            id,
        });
        Ok(id)
    }

    fn unschedule(&mut self, schedule_id: u32) -> Result<(), OxcDiagnostic> {
        let last = self.control_flow_stack.pop().expect("Can only unschedule the last target");
        if last.id() != schedule_id {
            return Err(diagnostics::invariant_can_only_unschedule_last_target());
        }
        match &last {
            ControlFlowTarget::Loop { block, continue_block, loop_block, owns_loop, .. } => {
                // TS: always removes block from scheduled for loops
                // (ownsBlock is boolean, so `!== null` is always true)
                self.scheduled.remove(block);
                self.scheduled.remove(continue_block);
                if *owns_loop && let Some(lb) = loop_block {
                    self.scheduled.remove(lb);
                }
            }
            _ => {
                self.scheduled.remove(&last.block());
            }
        }
        Ok(())
    }

    fn unschedule_all(&mut self, schedule_ids: &[u32]) -> Result<(), OxcDiagnostic> {
        for &id in schedule_ids.iter().rev() {
            self.unschedule(id)?;
        }
        Ok(())
    }

    fn is_scheduled(&self, block: BlockId) -> bool {
        self.scheduled.contains(&block) || self.catch_handlers.contains(&block)
    }

    fn get_break_target(
        &self,
        block: BlockId,
    ) -> Result<(BlockId, ReactiveTerminalTargetKind), OxcDiagnostic> {
        let mut has_preceding_loop = false;
        for i in (0..self.control_flow_stack.len()).rev() {
            let target = &self.control_flow_stack[i];
            if target.block() == block {
                let kind = if target.is_loop() {
                    if has_preceding_loop {
                        ReactiveTerminalTargetKind::Labeled
                    } else {
                        ReactiveTerminalTargetKind::Unlabeled
                    }
                } else if i == self.control_flow_stack.len() - 1 {
                    ReactiveTerminalTargetKind::Implicit
                } else {
                    ReactiveTerminalTargetKind::Labeled
                };
                return Ok((target.block(), kind));
            }
            // Ported from upstream facebook/react#38546 (`1b7f0e2940`): an enclosing
            // `switch` also captures unlabeled `break`, so breaking to an outer loop
            // across a `switch` must stay labeled.
            has_preceding_loop = has_preceding_loop
                || target.is_loop()
                || matches!(target, ControlFlowTarget::Switch { .. });
        }
        Err(diagnostics::expected_break_target(block.index()))
    }

    fn get_continue_target(&self, block: BlockId) -> Option<(BlockId, ReactiveTerminalTargetKind)> {
        let mut has_preceding_loop = false;
        for i in (0..self.control_flow_stack.len()).rev() {
            let target = &self.control_flow_stack[i];
            if let ControlFlowTarget::Loop { block: fallthrough_block, continue_block, .. } = target
                && *continue_block == block
            {
                let kind = if has_preceding_loop {
                    ReactiveTerminalTargetKind::Labeled
                } else if i == self.control_flow_stack.len() - 1 {
                    ReactiveTerminalTargetKind::Implicit
                } else {
                    ReactiveTerminalTargetKind::Unlabeled
                };
                return Some((*fallthrough_block, kind));
            }
            has_preceding_loop = has_preceding_loop || target.is_loop();
        }
        None
    }
}

// =============================================================================
// Driver
// =============================================================================

struct Driver<'a, 'b, 'h> {
    cx: &'b mut Context<'a, 'h>,
    hir: &'h HirFunction<'a>,
    env: &'h Environment<'a>,
}

impl<'a, 'b, 'h> Driver<'a, 'b, 'h> {
    /// Allocate `value` into the arena and wrap it in an arena `Box`.
    #[inline]
    fn box_in<T>(&self, value: T) -> ArenaBox<'a, T> {
        ArenaBox::new_in(value, &self.env.allocator)
    }

    fn visit_block(
        &mut self,
        root_block_id: BlockId,
        root_block_value: &mut ReactiveBlock<'a>,
    ) -> Result<(), OxcDiagnostic> {
        let mut frames: Vec<BlockFrame<'a>> = Vec::new();
        let mut cur_block_value =
            std::mem::replace(root_block_value, ArenaVec::new_in(&self.env.allocator));
        let mut next_block = Some(root_block_id);

        loop {
            if let Some(block_id) = next_block {
                next_block = None;

                // Extract data from block before any mutable operations
                let block = &self.hir.body.blocks[&block_id];
                let block_id_val = block.id;
                let instructions: Vec<_> = block.instructions.iter().copied().collect();
                let terminal = block.terminal.clone_in(self.env.allocator);
                let terminal_source_span = terminal.span().copied().unwrap_or_default();

                if !self.cx.emitted.insert(block_id_val) {
                    return Err(diagnostics::block_already_emitted(block_id_val.index()));
                }

                // Emit instructions
                for instr_id in &instructions {
                    let instr = &self.hir.instructions[instr_id.index()];
                    cur_block_value.push(ReactiveStatement::Instruction(ReactiveInstruction {
                        id: instr.id,
                        lvalue: Some(instr.lvalue),
                        value: ReactiveValue::Instruction(instr.value.clone_in(self.env.allocator)),
                        span: instr.span,
                    }));
                }

                // Process terminal
                let mut schedule_ids: Vec<u32> = Vec::new();

                match &terminal {
                    Terminal::If {
                        test,
                        consequent,
                        consequent_span,
                        alternate,
                        alternate_span,
                        fallthrough,
                        id,
                        ..
                    } => {
                        let fallthrough_id = if self.cx.reachable(*fallthrough)
                            && !self.cx.is_scheduled(*fallthrough)
                        {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        let alternate_id =
                            if *alternate != *fallthrough { Some(*alternate) } else { None };

                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                        }

                        if self.cx.is_scheduled(*consequent) {
                            return Err(diagnostics::if_consequent_already_scheduled(
                                consequent.index(),
                            ));
                        }

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::IfConsequent {
                                test: *test,
                                consequent_span: *consequent_span,
                                alternate_id,
                                alternate_span: *alternate_span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(*consequent);
                    }

                    Terminal::Switch { test, cases, fallthrough, id, .. } => {
                        let fallthrough_id = if self.cx.reachable(*fallthrough)
                            && !self.cx.is_scheduled(*fallthrough)
                        {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        // Schedule the switch even when its fallthrough is unreachable so
                        // `get_break_target` still sees the enclosing `switch`
                        // (upstream facebook/react#38546, `1b7f0e2940`).
                        if !self.cx.is_scheduled(*fallthrough) {
                            schedule_ids.push(self.cx.schedule(*fallthrough, "switch")?);
                        }

                        let cases_rev: Vec<Case> = cases.iter().rev().copied().collect();
                        let reactive_cases = ArenaVec::new_in(&self.env.allocator);
                        let mut next_idx = 0usize;
                        let mut first_case: Option<Case> = None;
                        while next_idx < cases_rev.len() {
                            let case = cases_rev[next_idx];
                            next_idx += 1;
                            if self.cx.is_scheduled(case.block) {
                                if case.block != *fallthrough {
                                    return Err(diagnostics::invariant_unexpected_switch_where_case_already_scheduled_and_block_not_fallthrough());
                                }
                                continue;
                            }
                            first_case = Some(case);
                            break;
                        }

                        if let Some(case) = first_case {
                            let parent_value = std::mem::replace(
                                &mut cur_block_value,
                                ArenaVec::new_in(&self.env.allocator),
                            );
                            frames.push(BlockFrame {
                                block_value: parent_value,
                                pending: PendingBlockTerminal::SwitchCase {
                                    test: *test,
                                    cases_rev,
                                    next_idx,
                                    reactive_cases,
                                    current_case: case,
                                    fallthrough: *fallthrough,
                                    fallthrough_id,
                                    id: *id,
                                    span: terminal_source_span,
                                    schedule_ids,
                                },
                            });
                            next_block = Some(case.block);
                        } else {
                            self.cx.unschedule_all(&schedule_ids)?;
                            cur_block_value.push(ReactiveStatement::Terminal(
                                self.box_in(ReactiveTerminalStatement {
                                    terminal: ReactiveTerminal::Switch {
                                        test: *test,
                                        cases: reactive_cases,
                                        id: *id,
                                    },
                                    label: fallthrough_id
                                        .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                    span: terminal_source_span,
                                }),
                            ));
                            next_block = fallthrough_id;
                        }
                    }

                    Terminal::DoWhile {
                        loop_block,
                        loop_block_span,
                        test,
                        fallthrough,
                        id,
                        span,
                    } => {
                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        let loop_id =
                            if !self.cx.is_scheduled(*loop_block) && *loop_block != *fallthrough {
                                Some(*loop_block)
                            } else {
                                None
                            };

                        schedule_ids.push(self.cx.schedule_loop(
                            *fallthrough,
                            *test,
                            Some(*loop_block),
                        )?);

                        let Some(lid) = loop_id else {
                            return Err(
                                diagnostics::invariant_unexpected_do_while_where_loop_already_scheduled(),
                            );
                        };

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::DoWhileBody {
                                loop_block_span: *loop_block_span,
                                test: *test,
                                term_span: *span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(lid);
                    }

                    Terminal::While {
                        test,
                        loop_block,
                        loop_block_span,
                        fallthrough,
                        id,
                        span,
                    } => {
                        let fallthrough_id = if self.cx.reachable(*fallthrough)
                            && !self.cx.is_scheduled(*fallthrough)
                        {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        let loop_id =
                            if !self.cx.is_scheduled(*loop_block) && *loop_block != *fallthrough {
                                Some(*loop_block)
                            } else {
                                None
                            };

                        schedule_ids.push(self.cx.schedule_loop(
                            *fallthrough,
                            *test,
                            Some(*loop_block),
                        )?);

                        let test_result = self.visit_value_block(*test, *span, None)?;

                        let Some(lid) = loop_id else {
                            return Err(
                                diagnostics::invariant_unexpected_while_where_loop_already_scheduled(),
                            );
                        };

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::WhileBody {
                                test_value: test_result.value,
                                loop_block_span: *loop_block_span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(lid);
                    }

                    Terminal::For {
                        init,
                        test,
                        update,
                        loop_block,
                        loop_block_span,
                        fallthrough,
                        id,
                        span,
                    } => {
                        let loop_id =
                            if !self.cx.is_scheduled(*loop_block) && *loop_block != *fallthrough {
                                Some(*loop_block)
                            } else {
                                None
                            };

                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };

                        let continue_block = update.unwrap_or(*test);
                        schedule_ids.push(self.cx.schedule_loop(
                            *fallthrough,
                            continue_block,
                            Some(*loop_block),
                        )?);

                        let init_result = self.visit_value_block(*init, *span, None)?;
                        let init_value = self.value_block_result_to_sequence(init_result, *span);

                        let test_result = self.visit_value_block(*test, *span, None)?;

                        let update_result = match update {
                            Some(u) => Some(self.visit_value_block(*u, *span, None)?),
                            None => None,
                        };

                        let Some(lid) = loop_id else {
                            return Err(
                                diagnostics::invariant_unexpected_where_loop_already_scheduled(),
                            );
                        };

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::ForBody {
                                init_value,
                                test_value: test_result.value,
                                update_value: update_result.map(|r| r.value),
                                loop_block_span: *loop_block_span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(lid);
                    }

                    Terminal::ForOf {
                        init,
                        test,
                        loop_block,
                        loop_block_span,
                        left_span,
                        fallthrough,
                        id,
                        span,
                    } => {
                        let loop_id =
                            if !self.cx.is_scheduled(*loop_block) && *loop_block != *fallthrough {
                                Some(*loop_block)
                            } else {
                                None
                            };

                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };

                        schedule_ids.push(self.cx.schedule_loop(
                            *fallthrough,
                            *init,
                            Some(*loop_block),
                        )?);

                        let init_result = self.visit_value_block(*init, *span, None)?;
                        let init_value = self.value_block_result_to_sequence(init_result, *span);

                        let test_result = self.visit_value_block(*test, *span, None)?;
                        let test_value = self.value_block_result_to_sequence(test_result, *span);

                        let Some(lid) = loop_id else {
                            return Err(
                                diagnostics::invariant_unexpected_where_loop_already_scheduled_2(),
                            );
                        };

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::ForOfBody {
                                init_value,
                                test_value,
                                loop_block_span: *loop_block_span,
                                left_span: *left_span,
                                term_span: *span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(lid);
                    }

                    Terminal::ForIn {
                        init,
                        loop_block,
                        loop_block_span,
                        left_span,
                        fallthrough,
                        id,
                        span,
                    } => {
                        let loop_id =
                            if !self.cx.is_scheduled(*loop_block) && *loop_block != *fallthrough {
                                Some(*loop_block)
                            } else {
                                None
                            };

                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };

                        schedule_ids.push(self.cx.schedule_loop(
                            *fallthrough,
                            *init,
                            Some(*loop_block),
                        )?);

                        let init_result = self.visit_value_block(*init, *span, None)?;
                        let init_value = self.value_block_result_to_sequence(init_result, *span);

                        let Some(lid) = loop_id else {
                            return Err(
                                diagnostics::invariant_unexpected_where_loop_already_scheduled_3(),
                            );
                        };

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::ForInBody {
                                init_value,
                                loop_block_span: *loop_block_span,
                                left_span: *left_span,
                                term_span: *span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(lid);
                    }

                    Terminal::Label { block: label_block, block_span, fallthrough, id, .. } => {
                        let fallthrough_id = if self.cx.reachable(*fallthrough)
                            && !self.cx.is_scheduled(*fallthrough)
                        {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                        }

                        if self.cx.is_scheduled(*label_block) {
                            return Err(
                                diagnostics::invariant_unexpected_label_where_block_already_scheduled(),
                            );
                        }

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::LabelBody {
                                block_span: *block_span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(*label_block);
                    }

                    Terminal::Sequence { .. }
                    | Terminal::Optional { .. }
                    | Terminal::Ternary { .. }
                    | Terminal::Logical { .. } => {
                        let fallthrough = match &terminal {
                            Terminal::Sequence { fallthrough, .. }
                            | Terminal::Optional { fallthrough, .. }
                            | Terminal::Ternary { fallthrough, .. }
                            | Terminal::Logical { fallthrough, .. } => *fallthrough,
                            _ => unreachable!(),
                        };
                        let fallthrough_id = if !self.cx.is_scheduled(fallthrough) {
                            Some(fallthrough)
                        } else {
                            None
                        };
                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                        }

                        let result = self.visit_value_block_terminal(&terminal)?;
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Instruction(ReactiveInstruction {
                            id: result.id,
                            lvalue: Some(result.place),
                            value: result.value,
                            span: *terminal_span(&terminal),
                        }));

                        next_block = fallthrough_id;
                    }

                    Terminal::Goto { block: goto_block, variant, id, .. } => match variant {
                        GotoVariant::Break => {
                            if let Some(stmt) =
                                self.visit_break(*goto_block, *id, terminal_source_span)?
                            {
                                cur_block_value.push(stmt);
                            }
                        }
                        GotoVariant::Continue => {
                            let stmt =
                                self.visit_continue(*goto_block, *id, terminal_source_span)?;
                            cur_block_value.push(stmt);
                        }
                        GotoVariant::Try => {}
                    },

                    Terminal::MaybeThrow { continuation, .. } => {
                        if !self.cx.is_scheduled(*continuation) {
                            next_block = Some(*continuation);
                        }
                    }

                    Terminal::Try {
                        block: try_block,
                        block_span,
                        handler_binding,
                        handler,
                        handler_span,
                        fallthrough,
                        id,
                        ..
                    } => {
                        let fallthrough_id = if self.cx.reachable(*fallthrough)
                            && !self.cx.is_scheduled(*fallthrough)
                        {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                        }
                        self.cx.schedule_catch_handler(*handler);

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::TryBody {
                                block_span: *block_span,
                                handler_binding: *handler_binding,
                                handler: *handler,
                                handler_span: *handler_span,
                                fallthrough_id,
                                id: *id,
                                span: terminal_source_span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(*try_block);
                    }

                    Terminal::Scope { fallthrough, block: scope_block, scope, .. } => {
                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                            self.cx.scope_fallthroughs.insert(ft);
                        }

                        if self.cx.is_scheduled(*scope_block) {
                            return Err(
                                diagnostics::invariant_unexpected_scope_where_block_already_scheduled(),
                            );
                        }

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::ScopeBody {
                                scope: *scope,
                                fallthrough_id,
                                schedule_ids,
                            },
                        });
                        next_block = Some(*scope_block);
                    }

                    Terminal::PrunedScope { fallthrough, block: scope_block, scope, .. } => {
                        let fallthrough_id = if !self.cx.is_scheduled(*fallthrough) {
                            Some(*fallthrough)
                        } else {
                            None
                        };
                        if let Some(ft) = fallthrough_id {
                            schedule_ids.push(self.cx.schedule(ft, "if")?);
                            self.cx.scope_fallthroughs.insert(ft);
                        }

                        if self.cx.is_scheduled(*scope_block) {
                            return Err(
                                diagnostics::invariant_unexpected_scope_where_block_already_scheduled_2(),
                            );
                        }

                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::PrunedScopeBody {
                                scope: *scope,
                                fallthrough_id,
                                schedule_ids,
                            },
                        });
                        next_block = Some(*scope_block);
                    }

                    Terminal::Return { value, id, .. } => {
                        cur_block_value.push(ReactiveStatement::Terminal(self.box_in(
                            ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::Return { value: *value, id: *id },
                                label: None,
                                span: terminal_source_span,
                            },
                        )));
                    }

                    Terminal::Throw { value, id, .. } => {
                        cur_block_value.push(ReactiveStatement::Terminal(self.box_in(
                            ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::Throw { value: *value, id: *id },
                                label: None,
                                span: terminal_source_span,
                            },
                        )));
                    }

                    Terminal::Unreachable { .. } => {}

                    Terminal::Branch { test, consequent, alternate, id, .. } => {
                        let alloc = self.env.allocator;
                        if self.cx.is_scheduled(*consequent) {
                            let consequent_block = if let Some(stmt) =
                                self.visit_break(*consequent, *id, terminal_source_span)?
                            {
                                ArenaVec::from_iter_in([stmt], &alloc)
                            } else {
                                ArenaVec::new_in(&alloc)
                            };
                            if self.cx.is_scheduled(*alternate) {
                                return Err(diagnostics::invariant_unexpected_branch_where_alternate_already_scheduled());
                            }
                            let parent_value = std::mem::replace(
                                &mut cur_block_value,
                                ArenaVec::new_in(&self.env.allocator),
                            );
                            frames.push(BlockFrame {
                                block_value: parent_value,
                                pending: PendingBlockTerminal::BranchAlternate {
                                    test: *test,
                                    consequent_block,
                                    id: *id,
                                    span: terminal_source_span,
                                },
                            });
                            next_block = Some(*alternate);
                        } else {
                            let parent_value = std::mem::replace(
                                &mut cur_block_value,
                                ArenaVec::new_in(&self.env.allocator),
                            );
                            frames.push(BlockFrame {
                                block_value: parent_value,
                                pending: PendingBlockTerminal::BranchConsequent {
                                    test: *test,
                                    alternate: *alternate,
                                    id: *id,
                                    span: terminal_source_span,
                                },
                            });
                            next_block = Some(*consequent);
                        }
                    }
                }
            } else if let Some(frame) = frames.pop() {
                let completed_child = cur_block_value;
                cur_block_value = frame.block_value;
                match frame.pending {
                    PendingBlockTerminal::IfConsequent {
                        test,
                        consequent_span,
                        alternate_id,
                        alternate_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        if let Some(alt) = alternate_id {
                            if self.cx.is_scheduled(alt) {
                                return Err(diagnostics::if_alternate_already_scheduled(
                                    alt.index(),
                                ));
                            }
                            let parent_value = std::mem::replace(
                                &mut cur_block_value,
                                ArenaVec::new_in(&self.env.allocator),
                            );
                            frames.push(BlockFrame {
                                block_value: parent_value,
                                pending: PendingBlockTerminal::IfAlternate {
                                    test,
                                    consequent_block: completed_child,
                                    consequent_span,
                                    alternate_span,
                                    fallthrough_id,
                                    id,
                                    span,
                                    schedule_ids,
                                },
                            });
                            next_block = Some(alt);
                        } else {
                            self.cx.unschedule_all(&schedule_ids)?;
                            cur_block_value.push(ReactiveStatement::Terminal(
                                self.box_in(ReactiveTerminalStatement {
                                    terminal: ReactiveTerminal::If {
                                        test,
                                        consequent: completed_child,
                                        consequent_span,
                                        alternate: None,
                                        alternate_span,
                                        id,
                                    },
                                    label: fallthrough_id
                                        .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                    span,
                                }),
                            ));
                            next_block = fallthrough_id;
                        }
                    }

                    PendingBlockTerminal::IfAlternate {
                        test,
                        consequent_block,
                        consequent_span,
                        alternate_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::If {
                                    test,
                                    consequent: consequent_block,
                                    consequent_span,
                                    alternate: Some(completed_child),
                                    alternate_span,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::SwitchCase {
                        test,
                        cases_rev,
                        mut next_idx,
                        mut reactive_cases,
                        current_case,
                        fallthrough,
                        fallthrough_id,
                        id,
                        span,
                        mut schedule_ids,
                    } => {
                        let case_schedule_id = self.cx.schedule(current_case.block, "case")?;
                        schedule_ids.push(case_schedule_id);
                        reactive_cases.push(ReactiveSwitchCase {
                            test: current_case.test,
                            block: Some(completed_child),
                            span: current_case.span,
                        });

                        let mut next_case: Option<Case> = None;
                        while next_idx < cases_rev.len() {
                            let case = cases_rev[next_idx];
                            next_idx += 1;
                            if self.cx.is_scheduled(case.block) {
                                if case.block != fallthrough {
                                    return Err(diagnostics::invariant_unexpected_switch_where_case_already_scheduled_and_block_not_fallthrough());
                                }
                                continue;
                            }
                            next_case = Some(case);
                            break;
                        }

                        if let Some(case) = next_case {
                            let parent_value = std::mem::replace(
                                &mut cur_block_value,
                                ArenaVec::new_in(&self.env.allocator),
                            );
                            frames.push(BlockFrame {
                                block_value: parent_value,
                                pending: PendingBlockTerminal::SwitchCase {
                                    test,
                                    cases_rev,
                                    next_idx,
                                    reactive_cases,
                                    current_case: case,
                                    fallthrough,
                                    fallthrough_id,
                                    id,
                                    span,
                                    schedule_ids,
                                },
                            });
                            next_block = Some(case.block);
                        } else {
                            reactive_cases.reverse();
                            self.cx.unschedule_all(&schedule_ids)?;
                            cur_block_value.push(ReactiveStatement::Terminal(
                                self.box_in(ReactiveTerminalStatement {
                                    terminal: ReactiveTerminal::Switch {
                                        test,
                                        cases: reactive_cases,
                                        id,
                                    },
                                    label: fallthrough_id
                                        .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                    span,
                                }),
                            ));
                            next_block = fallthrough_id;
                        }
                    }

                    PendingBlockTerminal::DoWhileBody {
                        loop_block_span,
                        test,
                        term_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        let test_result = self.visit_value_block(test, term_span, None)?;
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::DoWhile {
                                    loop_block: completed_child,
                                    loop_block_span,
                                    test: test_result.value,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::WhileBody {
                        test_value,
                        loop_block_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::While {
                                    test: test_value,
                                    loop_block: completed_child,
                                    loop_block_span,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::ForBody {
                        init_value,
                        test_value,
                        update_value,
                        loop_block_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::For {
                                    init: init_value,
                                    test: test_value,
                                    update: update_value,
                                    loop_block: completed_child,
                                    loop_block_span,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::ForOfBody {
                        init_value,
                        test_value,
                        loop_block_span,
                        left_span,
                        term_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::ForOf {
                                    init: init_value,
                                    test: test_value,
                                    loop_block: completed_child,
                                    loop_block_span,
                                    left_span,
                                    id,
                                    span: term_span,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::ForInBody {
                        init_value,
                        loop_block_span,
                        left_span,
                        term_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::ForIn {
                                    init: init_value,
                                    loop_block: completed_child,
                                    loop_block_span,
                                    left_span,
                                    id,
                                    span: term_span,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::LabelBody {
                        block_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::Label {
                                    block: completed_child,
                                    block_span,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::TryBody {
                        block_span,
                        handler_binding,
                        handler,
                        handler_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::TryHandler {
                                try_body: completed_child,
                                block_span,
                                handler_binding,
                                handler_span,
                                fallthrough_id,
                                id,
                                span,
                                schedule_ids,
                            },
                        });
                        next_block = Some(handler);
                    }

                    PendingBlockTerminal::TryHandler {
                        try_body,
                        block_span,
                        handler_binding,
                        handler_span,
                        fallthrough_id,
                        id,
                        span,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Terminal(
                            self.box_in(ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::Try {
                                    block: try_body,
                                    block_span,
                                    handler_binding,
                                    handler: completed_child,
                                    handler_span,
                                    id,
                                },
                                label: fallthrough_id
                                    .map(|ft| ReactiveLabel { id: ft, implicit: false }),
                                span,
                            }),
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::ScopeBody { scope, fallthrough_id, schedule_ids } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::Scope(ReactiveScopeBlock {
                            scope,
                            instructions: completed_child,
                        }));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::PrunedScopeBody {
                        scope,
                        fallthrough_id,
                        schedule_ids,
                    } => {
                        self.cx.unschedule_all(&schedule_ids)?;
                        cur_block_value.push(ReactiveStatement::PrunedScope(
                            PrunedReactiveScopeBlock { scope, instructions: completed_child },
                        ));
                        next_block = fallthrough_id;
                    }

                    PendingBlockTerminal::BranchConsequent { test, alternate, id, span } => {
                        if self.cx.is_scheduled(alternate) {
                            return Err(diagnostics::invariant_unexpected_branch_where_alternate_already_scheduled());
                        }
                        let parent_value = std::mem::replace(
                            &mut cur_block_value,
                            ArenaVec::new_in(&self.env.allocator),
                        );
                        frames.push(BlockFrame {
                            block_value: parent_value,
                            pending: PendingBlockTerminal::BranchAlternate {
                                test,
                                consequent_block: completed_child,
                                id,
                                span,
                            },
                        });
                        next_block = Some(alternate);
                    }

                    PendingBlockTerminal::BranchAlternate { test, consequent_block, id, span } => {
                        cur_block_value.push(ReactiveStatement::Terminal(self.box_in(
                            ReactiveTerminalStatement {
                                terminal: ReactiveTerminal::If {
                                    test,
                                    consequent: consequent_block,
                                    alternate: Some(completed_child),
                                    consequent_span: None,
                                    alternate_span: None,
                                    id,
                                },
                                label: None,
                                span,
                            },
                        )));
                    }
                }
            } else {
                *root_block_value = cur_block_value;
                return Ok(());
            }
        }
    }

    // =========================================================================
    // Value block processing
    // =========================================================================

    fn visit_value_block(
        &mut self,
        block_id: BlockId,
        span: Option<Span>,
        fallthrough: Option<BlockId>,
    ) -> Result<ValueBlockResult<'a>, OxcDiagnostic> {
        let mut frames = Vec::new();
        match self.run_value_block_machine(
            ValueMachineStart::Block { block_id, span, fallthrough },
            &mut frames,
        )? {
            ValueMachineOutput::Block(res) => Ok(res),
            ValueMachineOutput::Terminal(_) => unreachable!(),
        }
    }

    fn visit_value_block_terminal(
        &mut self,
        terminal: &Terminal<'a>,
    ) -> Result<ValueTerminalResult<'a>, OxcDiagnostic> {
        let mut frames = Vec::new();
        match self.run_value_block_machine(ValueMachineStart::Terminal(terminal), &mut frames)? {
            ValueMachineOutput::Terminal(res) => Ok(res),
            ValueMachineOutput::Block(_) => unreachable!(),
        }
    }

    fn run_value_block_machine(
        &mut self,
        start: ValueMachineStart<'_, 'a>,
        frames: &mut Vec<ValueFrame<'a>>,
    ) -> Result<ValueMachineOutput<'a>, OxcDiagnostic> {
        enum PendingStep<'a> {
            EvalBlock { block_id: BlockId, span: Option<Span>, fallthrough: Option<BlockId> },
            GotBlock(ValueBlockResult<'a>),
            GotTerminal(ValueTerminalResult<'a>, Option<AfterValueTerminal>),
        }

        let mut step = match start {
            ValueMachineStart::Block { block_id, span, fallthrough } => {
                PendingStep::EvalBlock { block_id, span, fallthrough }
            }
            ValueMachineStart::Terminal(terminal) => {
                let (block_id, span, fallthrough) =
                    Self::push_value_terminal_frame(terminal, None, frames)?;
                PendingStep::EvalBlock { block_id, span, fallthrough }
            }
        };

        loop {
            match step {
                PendingStep::EvalBlock { block_id, span, fallthrough } => {
                    let block = &self.hir.body.blocks[&block_id];
                    let block_id_val = block.id;
                    let terminal = block.terminal.clone_in(self.env.allocator);
                    let instructions: Vec<_> = block.instructions.iter().copied().collect();

                    if let Some(ft) = fallthrough
                        && block_id == ft
                    {
                        return Err(diagnostics::unexpected_value_block_fallthrough(
                            block_id.index(),
                        ));
                    }

                    match &terminal {
                        Terminal::Branch { test, id: term_id, .. } => {
                            let res = if instructions.is_empty() {
                                ValueBlockResult {
                                    block: block_id_val,
                                    place: *test,
                                    value: ReactiveValue::Instruction(
                                        InstructionValue::LoadLocal {
                                            place: *test,
                                            span: test.span,
                                        },
                                    ),
                                    id: *term_id,
                                }
                            } else {
                                self.extract_value_block_result(&instructions, block_id_val)
                            };
                            step = PendingStep::GotBlock(res);
                        }
                        Terminal::Goto { .. } => {
                            if instructions.is_empty() {
                                return Err(diagnostics::empty_goto(block_id.index(), None));
                            }
                            step = PendingStep::GotBlock(
                                self.extract_value_block_result(&instructions, block_id_val),
                            );
                        }
                        Terminal::MaybeThrow { continuation, .. } => {
                            let continuation_id = *continuation;
                            let continuation_block = self.cx.block(continuation_id);
                            let cont_instructions_empty =
                                continuation_block.instructions.is_empty();
                            let cont_is_goto =
                                matches!(continuation_block.terminal, Terminal::Goto { .. });
                            let cont_block_id = continuation_block.id;

                            if cont_instructions_empty && cont_is_goto {
                                step = PendingStep::GotBlock(
                                    self.extract_value_block_result(&instructions, cont_block_id),
                                );
                            } else {
                                frames.push(ValueFrame::MaybeThrowCont { instructions });
                                step = PendingStep::EvalBlock {
                                    block_id: continuation_id,
                                    span,
                                    fallthrough,
                                };
                            }
                        }
                        _ => {
                            let outer = Some(AfterValueTerminal { instructions, span });
                            let (child_block, child_span, child_ft) =
                                Self::push_value_terminal_frame(&terminal, outer, frames)?;
                            step = PendingStep::EvalBlock {
                                block_id: child_block,
                                span: child_span,
                                fallthrough: child_ft,
                            };
                        }
                    }
                }
                PendingStep::GotBlock(result) => {
                    let Some(frame) = frames.pop() else {
                        return Ok(ValueMachineOutput::Block(result));
                    };
                    match frame {
                        ValueFrame::MaybeThrowCont { instructions } => {
                            step = PendingStep::GotBlock(
                                self.wrap_with_sequence(&instructions, result),
                            );
                        }
                        ValueFrame::AfterInitFallthrough { instructions, init_instr } => {
                            let alloc = self.env.allocator;
                            let mut all_instrs: ArenaVec<'a, ReactiveInstruction<'a>> =
                                ArenaVec::from_iter_in(
                                    instructions.iter().map(|iid| {
                                        let instr = &self.hir.instructions[iid.index()];
                                        ReactiveInstruction {
                                            id: instr.id,
                                            lvalue: Some(instr.lvalue),
                                            value: ReactiveValue::Instruction(
                                                instr.value.clone_in(alloc),
                                            ),
                                            span: instr.span,
                                        }
                                    }),
                                    &alloc,
                                );
                            all_instrs.push(init_instr);
                            let res = if all_instrs.is_empty() {
                                result
                            } else {
                                ValueBlockResult {
                                    block: result.block,
                                    place: result.place,
                                    value: ReactiveValue::SequenceExpression {
                                        instructions: all_instrs,
                                        id: result.id,
                                        value: self.box_in(result.value),
                                    },
                                    id: result.id,
                                }
                            };
                            step = PendingStep::GotBlock(res);
                        }
                        ValueFrame::Sequence { fallthrough, id, outer } => {
                            step = PendingStep::GotTerminal(
                                ValueTerminalResult {
                                    value: result.value,
                                    place: result.place,
                                    fallthrough,
                                    id,
                                },
                                outer,
                            );
                        }
                        ValueFrame::OptionalTest { optional, fallthrough, id, span, outer } => {
                            let test_result = self.finish_test_block(result, "optional")?;
                            let consequent = test_result.consequent;
                            frames.push(ValueFrame::OptionalConsequent {
                                optional,
                                test_result,
                                fallthrough,
                                id,
                                outer,
                            });
                            step = PendingStep::EvalBlock {
                                block_id: consequent,
                                span,
                                fallthrough: Some(fallthrough),
                            };
                        }
                        ValueFrame::OptionalConsequent {
                            optional,
                            test_result,
                            fallthrough,
                            id,
                            outer,
                        } => {
                            let call = ReactiveValue::SequenceExpression {
                                instructions: ArenaVec::from_iter_in(
                                    [ReactiveInstruction {
                                        id: test_result.test.id,
                                        lvalue: Some(test_result.test.place),
                                        value: test_result.test.value,
                                        span: test_result.branch_span,
                                    }],
                                    &self.env.allocator,
                                ),
                                id: result.id,
                                value: self.box_in(result.value),
                            };
                            step = PendingStep::GotTerminal(
                                ValueTerminalResult {
                                    place: result.place,
                                    value: ReactiveValue::OptionalExpression {
                                        optional,
                                        value: self.box_in(call),
                                    },
                                    fallthrough,
                                    id,
                                },
                                outer,
                            );
                        }
                        ValueFrame::LogicalTest { operator, fallthrough, id, span, outer } => {
                            let test_result = self.finish_test_block(result, "logical")?;
                            let consequent = test_result.consequent;
                            frames.push(ValueFrame::LogicalLeft {
                                operator,
                                test_result,
                                fallthrough,
                                id,
                                span,
                                outer,
                            });
                            step = PendingStep::EvalBlock {
                                block_id: consequent,
                                span,
                                fallthrough: Some(fallthrough),
                            };
                        }
                        ValueFrame::LogicalLeft {
                            operator,
                            test_result,
                            fallthrough,
                            id,
                            span,
                            outer,
                        } => {
                            let alternate = test_result.alternate;
                            frames.push(ValueFrame::LogicalRight {
                                operator,
                                test_result,
                                left_final: result,
                                fallthrough,
                                id,
                                span,
                                outer,
                            });
                            step = PendingStep::EvalBlock {
                                block_id: alternate,
                                span,
                                fallthrough: Some(fallthrough),
                            };
                        }
                        ValueFrame::LogicalRight {
                            operator,
                            test_result,
                            left_final,
                            fallthrough,
                            id,
                            span,
                            outer,
                        } => {
                            let left = ReactiveValue::SequenceExpression {
                                instructions: ArenaVec::from_iter_in(
                                    [ReactiveInstruction {
                                        id: test_result.test.id,
                                        lvalue: Some(test_result.test.place),
                                        value: test_result.test.value,
                                        span,
                                    }],
                                    &self.env.allocator,
                                ),
                                id: left_final.id,
                                value: self.box_in(left_final.value),
                            };
                            step = PendingStep::GotTerminal(
                                ValueTerminalResult {
                                    place: left_final.place,
                                    value: ReactiveValue::LogicalExpression {
                                        operator,
                                        left: self.box_in(left),
                                        right: self.box_in(result.value),
                                    },
                                    fallthrough,
                                    id,
                                },
                                outer,
                            );
                        }
                        ValueFrame::TernaryTest { fallthrough, id, span, outer } => {
                            let test_result = self.finish_test_block(result, "ternary")?;
                            let consequent = test_result.consequent;
                            frames.push(ValueFrame::TernaryConsequent {
                                test_result,
                                fallthrough,
                                id,
                                span,
                                outer,
                            });
                            step = PendingStep::EvalBlock {
                                block_id: consequent,
                                span,
                                fallthrough: Some(fallthrough),
                            };
                        }
                        ValueFrame::TernaryConsequent {
                            test_result,
                            fallthrough,
                            id,
                            span,
                            outer,
                        } => {
                            let alternate = test_result.alternate;
                            frames.push(ValueFrame::TernaryAlternate {
                                test_result,
                                consequent: result,
                                fallthrough,
                                id,
                                outer,
                            });
                            step = PendingStep::EvalBlock {
                                block_id: alternate,
                                span,
                                fallthrough: Some(fallthrough),
                            };
                        }
                        ValueFrame::TernaryAlternate {
                            test_result,
                            consequent,
                            fallthrough,
                            id,
                            outer,
                        } => {
                            step = PendingStep::GotTerminal(
                                ValueTerminalResult {
                                    place: consequent.place,
                                    value: ReactiveValue::ConditionalExpression {
                                        test: self.box_in(test_result.test.value),
                                        consequent: self.box_in(consequent.value),
                                        alternate: self.box_in(result.value),
                                    },
                                    fallthrough,
                                    id,
                                },
                                outer,
                            );
                        }
                    }
                }
                PendingStep::GotTerminal(init, outer) => {
                    let Some(AfterValueTerminal { instructions, span }) = outer else {
                        return Ok(ValueMachineOutput::Terminal(init));
                    };
                    let init_fallthrough = init.fallthrough;
                    // Unlike the TS implementation, a value terminal at the end of a value
                    // block (such as a `for`-update sequence expression `x = x + (c ? 1 : 2), x`)
                    // can leave an empty fallthrough `Goto` block when the trailing unnamed-
                    // temporary load is elided. Mirror the `MaybeThrow` arm above and return
                    // `init` directly instead of failing with `empty_goto`.
                    let fallthrough_block = self.cx.block(init_fallthrough);
                    if fallthrough_block.instructions.is_empty()
                        && matches!(fallthrough_block.terminal, Terminal::Goto { .. })
                    {
                        step = PendingStep::GotBlock(self.wrap_with_sequence(
                            &instructions,
                            ValueBlockResult {
                                block: init_fallthrough,
                                place: init.place,
                                value: init.value,
                                id: init.id,
                            },
                        ));
                    } else {
                        let init_instr = ReactiveInstruction {
                            id: init.id,
                            lvalue: Some(init.place),
                            value: init.value,
                            span,
                        };
                        frames.push(ValueFrame::AfterInitFallthrough { instructions, init_instr });
                        step = PendingStep::EvalBlock {
                            block_id: init_fallthrough,
                            span,
                            fallthrough: None,
                        };
                    }
                }
            }
        }
    }

    fn finish_test_block(
        &self,
        test: ValueBlockResult<'a>,
        terminal_kind: &str,
    ) -> Result<TestBlockResult<'a>, OxcDiagnostic> {
        let test_block = &self.hir.body.blocks[&test.block];
        match &test_block.terminal {
            Terminal::Branch { consequent, alternate, span: branch_span, .. } => {
                Ok(TestBlockResult {
                    test,
                    consequent: *consequent,
                    alternate: *alternate,
                    branch_span: *branch_span,
                })
            }
            other => Err(diagnostics::expected_branch_terminal(terminal_kind, discriminant(other))),
        }
    }

    fn push_value_terminal_frame(
        terminal: &Terminal<'a>,
        outer: Option<AfterValueTerminal>,
        frames: &mut Vec<ValueFrame<'a>>,
    ) -> Result<(BlockId, Option<Span>, Option<BlockId>), OxcDiagnostic> {
        match terminal {
            Terminal::Sequence { block, fallthrough, id, span } => {
                frames.push(ValueFrame::Sequence { fallthrough: *fallthrough, id: *id, outer });
                Ok((*block, *span, Some(*fallthrough)))
            }
            Terminal::Optional { optional, test, fallthrough, id, span } => {
                frames.push(ValueFrame::OptionalTest {
                    optional: *optional,
                    fallthrough: *fallthrough,
                    id: *id,
                    span: *span,
                    outer,
                });
                Ok((*test, *span, None))
            }
            Terminal::Logical { operator, test, fallthrough, id, span } => {
                frames.push(ValueFrame::LogicalTest {
                    operator: *operator,
                    fallthrough: *fallthrough,
                    id: *id,
                    span: *span,
                    outer,
                });
                Ok((*test, *span, None))
            }
            Terminal::Ternary { test, fallthrough, id, span } => {
                frames.push(ValueFrame::TernaryTest {
                    fallthrough: *fallthrough,
                    id: *id,
                    span: *span,
                    outer,
                });
                Ok((*test, *span, None))
            }
            Terminal::MaybeThrow { .. } => {
                Err(diagnostics::invariant_unexpected_maybe_throw_visit_value_block_terminal())
            }
            Terminal::Label { .. } => Err(
                diagnostics::todo_support_labeled_statements_combined_value_blocks_not_yet_implemented(),
            ),
            _ => Err(diagnostics::invariant_unsupported_terminal_kind_value_block()),
        }
    }

    fn extract_value_block_result(
        &self,
        instructions: &[InstructionId],
        block_id: BlockId,
    ) -> ValueBlockResult<'a> {
        let last_id = instructions.last().expect("Expected non-empty instructions");
        let last_instr = &self.hir.instructions[last_id.index()];

        let alloc = self.env.allocator;
        let remaining: ArenaVec<'a, ReactiveInstruction<'a>> = ArenaVec::from_iter_in(
            instructions[..instructions.len() - 1].iter().map(|iid| {
                let instr = &self.hir.instructions[iid.index()];
                ReactiveInstruction {
                    id: instr.id,
                    lvalue: Some(instr.lvalue),
                    value: ReactiveValue::Instruction(instr.value.clone_in(alloc)),
                    span: instr.span,
                }
            }),
            &alloc,
        );

        // If the last instruction is a StoreLocal to a temporary (unnamed identifier),
        // convert it to a LoadLocal of the value being stored, matching the TS behavior.
        let (value, place) = match &last_instr.value {
            InstructionValue::StoreLocal { lvalue, value: store_value, .. } => {
                let ident = &self.env.identifiers[lvalue.place.identifier];
                if ident.name.is_none() {
                    (
                        ReactiveValue::Instruction(InstructionValue::LoadLocal {
                            place: *store_value,
                            span: store_value.span,
                        }),
                        lvalue.place,
                    )
                } else {
                    (
                        ReactiveValue::Instruction(last_instr.value.clone_in(self.env.allocator)),
                        last_instr.lvalue,
                    )
                }
            }
            _ => (
                ReactiveValue::Instruction(last_instr.value.clone_in(self.env.allocator)),
                last_instr.lvalue,
            ),
        };
        let id = last_instr.id;

        if remaining.is_empty() {
            ValueBlockResult { block: block_id, place, value, id }
        } else {
            ValueBlockResult {
                block: block_id,
                place,
                value: ReactiveValue::SequenceExpression {
                    instructions: remaining,
                    id,
                    value: self.box_in(value),
                },
                id,
            }
        }
    }

    fn wrap_with_sequence(
        &self,
        instructions: &[InstructionId],
        continuation: ValueBlockResult<'a>,
    ) -> ValueBlockResult<'a> {
        if instructions.is_empty() {
            return continuation;
        }

        let alloc = self.env.allocator;
        let reactive_instrs: ArenaVec<'a, ReactiveInstruction<'a>> = ArenaVec::from_iter_in(
            instructions.iter().map(|iid| {
                let instr = &self.hir.instructions[iid.index()];
                ReactiveInstruction {
                    id: instr.id,
                    lvalue: Some(instr.lvalue),
                    value: ReactiveValue::Instruction(instr.value.clone_in(alloc)),
                    span: instr.span,
                }
            }),
            &alloc,
        );

        ValueBlockResult {
            block: continuation.block,
            place: continuation.place,
            value: ReactiveValue::SequenceExpression {
                instructions: reactive_instrs,
                id: continuation.id,
                value: self.box_in(continuation.value),
            },
            id: continuation.id,
        }
    }

    /// Converts the result of visit_value_block into a SequenceExpression that includes
    /// the instruction with its lvalue. This is needed for for/for-of/for-in init/test
    /// blocks where the instruction's lvalue assignment must be preserved.
    ///
    /// This also flattens nested SequenceExpressions that can occur from MaybeThrow
    /// handling in try-catch blocks.
    ///
    /// TS: valueBlockResultToSequence()
    fn value_block_result_to_sequence(
        &self,
        result: ValueBlockResult<'a>,
        span: Option<Span>,
    ) -> ReactiveValue<'a> {
        // Collect all instructions from potentially nested SequenceExpressions
        let mut instructions: ArenaVec<'a, ReactiveInstruction<'a>> =
            ArenaVec::new_in(&self.env.allocator);
        let mut inner_value = result.value;

        // Flatten nested SequenceExpressions
        while let ReactiveValue::SequenceExpression { instructions: seq_instrs, value, .. } =
            inner_value
        {
            instructions.extend(seq_instrs);
            inner_value = value.unbox();
        }

        // Only add the final instruction if the innermost value is not just a LoadLocal
        // of the same place we're storing to (which would be a no-op).
        let is_load_of_same_place = match &inner_value {
            ReactiveValue::Instruction(InstructionValue::LoadLocal { place, .. }) => {
                place.identifier == result.place.identifier
            }
            _ => false,
        };

        if !is_load_of_same_place {
            instructions.push(ReactiveInstruction {
                id: result.id,
                lvalue: Some(result.place),
                value: inner_value,
                span,
            });
        }

        ReactiveValue::SequenceExpression {
            instructions,
            id: result.id,
            value: self.box_in(ReactiveValue::Instruction(InstructionValue::Primitive {
                value: PrimitiveValue::Undefined,
                span,
            })),
        }
    }

    fn visit_break(
        &self,
        block: BlockId,
        id: EvaluationOrder,
        span: Span,
    ) -> Result<Option<ReactiveStatement<'a>>, OxcDiagnostic> {
        let (target_block, target_kind) = self.cx.get_break_target(block)?;
        if self.cx.scope_fallthroughs.contains(&target_block) {
            if target_kind != ReactiveTerminalTargetKind::Implicit {
                return Err(
                    diagnostics::invariant_expected_reactive_scope_implicitly_break_fallthrough(),
                );
            }
            return Ok(None);
        }
        Ok(Some(ReactiveStatement::Terminal(self.box_in(ReactiveTerminalStatement {
            terminal: ReactiveTerminal::Break { target: target_block, id, target_kind },
            label: None,
            span,
        }))))
    }

    fn visit_continue(
        &self,
        block: BlockId,
        id: EvaluationOrder,
        span: Span,
    ) -> Result<ReactiveStatement<'a>, OxcDiagnostic> {
        let (target_block, target_kind) = match self.cx.get_continue_target(block) {
            Some(result) => result,
            None => {
                return Err(diagnostics::expected_continue_target(block.index()));
            }
        };

        Ok(ReactiveStatement::Terminal(self.box_in(ReactiveTerminalStatement {
            terminal: ReactiveTerminal::Continue { target: target_block, id, target_kind },
            label: None,
            span,
        })))
    }
}

// =============================================================================
// Helper types
// =============================================================================

struct BlockFrame<'a> {
    block_value: ReactiveBlock<'a>,
    pending: PendingBlockTerminal<'a>,
}

enum PendingBlockTerminal<'a> {
    IfConsequent {
        test: Place,
        consequent_span: Option<Span>,
        alternate_id: Option<BlockId>,
        alternate_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    IfAlternate {
        test: Place,
        consequent_block: ReactiveBlock<'a>,
        consequent_span: Option<Span>,
        alternate_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    SwitchCase {
        test: Place,
        cases_rev: Vec<Case>,
        next_idx: usize,
        reactive_cases: ArenaVec<'a, ReactiveSwitchCase<'a>>,
        current_case: Case,
        fallthrough: BlockId,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    DoWhileBody {
        loop_block_span: Option<Span>,
        test: BlockId,
        term_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    WhileBody {
        test_value: ReactiveValue<'a>,
        loop_block_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    ForBody {
        init_value: ReactiveValue<'a>,
        test_value: ReactiveValue<'a>,
        update_value: Option<ReactiveValue<'a>>,
        loop_block_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    ForOfBody {
        init_value: ReactiveValue<'a>,
        test_value: ReactiveValue<'a>,
        loop_block_span: Option<Span>,
        left_span: Option<Span>,
        term_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    ForInBody {
        init_value: ReactiveValue<'a>,
        loop_block_span: Option<Span>,
        left_span: Option<Span>,
        term_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    LabelBody {
        block_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    TryBody {
        block_span: Option<Span>,
        handler_binding: Option<Place>,
        handler: BlockId,
        handler_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    TryHandler {
        try_body: ReactiveBlock<'a>,
        block_span: Option<Span>,
        handler_binding: Option<Place>,
        handler_span: Option<Span>,
        fallthrough_id: Option<BlockId>,
        id: EvaluationOrder,
        span: Span,
        schedule_ids: Vec<u32>,
    },
    ScopeBody {
        scope: ScopeId,
        fallthrough_id: Option<BlockId>,
        schedule_ids: Vec<u32>,
    },
    PrunedScopeBody {
        scope: ScopeId,
        fallthrough_id: Option<BlockId>,
        schedule_ids: Vec<u32>,
    },
    BranchConsequent {
        test: Place,
        alternate: BlockId,
        id: EvaluationOrder,
        span: Span,
    },
    BranchAlternate {
        test: Place,
        consequent_block: ReactiveBlock<'a>,
        id: EvaluationOrder,
        span: Span,
    },
}

enum ValueMachineStart<'t, 'a> {
    Block { block_id: BlockId, span: Option<Span>, fallthrough: Option<BlockId> },
    Terminal(&'t Terminal<'a>),
}

enum ValueMachineOutput<'a> {
    Block(ValueBlockResult<'a>),
    Terminal(ValueTerminalResult<'a>),
}

struct AfterValueTerminal {
    instructions: Vec<InstructionId>,
    span: Option<Span>,
}

enum ValueFrame<'a> {
    MaybeThrowCont {
        instructions: Vec<InstructionId>,
    },
    AfterInitFallthrough {
        instructions: Vec<InstructionId>,
        init_instr: ReactiveInstruction<'a>,
    },
    Sequence {
        fallthrough: BlockId,
        id: EvaluationOrder,
        outer: Option<AfterValueTerminal>,
    },
    OptionalTest {
        optional: bool,
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    OptionalConsequent {
        optional: bool,
        test_result: TestBlockResult<'a>,
        fallthrough: BlockId,
        id: EvaluationOrder,
        outer: Option<AfterValueTerminal>,
    },
    LogicalTest {
        operator: LogicalOperator,
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    LogicalLeft {
        operator: LogicalOperator,
        test_result: TestBlockResult<'a>,
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    LogicalRight {
        operator: LogicalOperator,
        test_result: TestBlockResult<'a>,
        left_final: ValueBlockResult<'a>,
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    TernaryTest {
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    TernaryConsequent {
        test_result: TestBlockResult<'a>,
        fallthrough: BlockId,
        id: EvaluationOrder,
        span: Option<Span>,
        outer: Option<AfterValueTerminal>,
    },
    TernaryAlternate {
        test_result: TestBlockResult<'a>,
        consequent: ValueBlockResult<'a>,
        fallthrough: BlockId,
        id: EvaluationOrder,
        outer: Option<AfterValueTerminal>,
    },
}

struct ValueBlockResult<'a> {
    block: BlockId,
    place: Place,
    value: ReactiveValue<'a>,
    id: EvaluationOrder,
}

struct TestBlockResult<'a> {
    test: ValueBlockResult<'a>,
    consequent: BlockId,
    alternate: BlockId,
    branch_span: Option<Span>,
}

struct ValueTerminalResult<'a> {
    value: ReactiveValue<'a>,
    place: Place,
    fallthrough: BlockId,
    id: EvaluationOrder,
}

/// Helper to get span from a terminal
fn terminal_span<'t>(terminal: &'t Terminal<'_>) -> &'t Option<Span> {
    match terminal {
        Terminal::If { span, .. }
        | Terminal::Branch { span, .. }
        | Terminal::Logical { span, .. }
        | Terminal::Ternary { span, .. }
        | Terminal::Optional { span, .. }
        | Terminal::Throw { span, .. }
        | Terminal::Return { span, .. }
        | Terminal::Goto { span, .. }
        | Terminal::Switch { span, .. }
        | Terminal::DoWhile { span, .. }
        | Terminal::While { span, .. }
        | Terminal::For { span, .. }
        | Terminal::ForOf { span, .. }
        | Terminal::ForIn { span, .. }
        | Terminal::Label { span, .. }
        | Terminal::Sequence { span, .. }
        | Terminal::Unreachable { span, .. }
        | Terminal::MaybeThrow { span, .. }
        | Terminal::Scope { span, .. }
        | Terminal::PrunedScope { span, .. }
        | Terminal::Try { span, .. } => span,
    }
}
