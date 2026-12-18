// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

//! Flattens labeled terminals where the label is not reachable, and
//! nulls out labels for other terminals where the label is unused.
//!
//! Corresponds to `src/ReactiveScopes/PruneUnusedLabels.ts`.

use rustc_hash::FxHashSet;

use oxc_diagnostics::OxcDiagnostic;

use crate::react_compiler_hir::{
    BlockId, ReactiveBlock, ReactiveFunction, ReactiveStatement, ReactiveTerminal,
    ReactiveTerminalStatement, ReactiveTerminalTargetKind, environment::Environment,
};

use crate::react_compiler_reactive_scopes::visitors::{
    ReactiveFunctionTransform, Transformed, transform_reactive_function,
};

/// Prune unused labels from a reactive function.
pub fn prune_unused_labels<'a>(
    func: &mut ReactiveFunction<'a>,
    env: &Environment<'a>,
) -> Result<(), OxcDiagnostic> {
    let mut transform = Transform { env, flattened_labels: FxHashSet::default() };
    let mut labels: FxHashSet<BlockId> = FxHashSet::default();
    transform_reactive_function(func, &mut transform, &mut labels)?;
    // Unlike the TS implementation (whose `last.terminal.target === null` check
    // is dead code because `target` is always a `BlockId`), strip implicit breaks
    // targeting flattened labels in a single linear pass so no dangling implicit
    // breaks remain in the `ReactiveFunction` tree.
    if !transform.flattened_labels.is_empty() {
        remove_implicit_breaks(&mut func.body, &transform.flattened_labels);
    }
    Ok(())
}

struct Transform<'a, 'e> {
    env: &'e Environment<'a>,
    flattened_labels: FxHashSet<BlockId>,
}

impl<'a, 'e> ReactiveFunctionTransform<'a> for Transform<'a, 'e> {
    type State = FxHashSet<BlockId>;

    fn env(&self) -> &Environment<'a> {
        self.env
    }

    fn transform_terminal(
        &mut self,
        stmt: &mut ReactiveTerminalStatement<'a>,
        state: &mut FxHashSet<BlockId>,
    ) -> Result<Transformed<ReactiveStatement<'a>>, OxcDiagnostic> {
        // Traverse children first
        self.traverse_terminal(stmt, state)?;

        // Collect labeled break/continue targets
        match &stmt.terminal {
            ReactiveTerminal::Break {
                target,
                target_kind: ReactiveTerminalTargetKind::Labeled,
                ..
            }
            | ReactiveTerminal::Continue {
                target,
                target_kind: ReactiveTerminalTargetKind::Labeled,
                ..
            } => {
                state.insert(*target);
            }
            _ => {}
        }

        // Is this terminal reachable via a break/continue to its label?
        let is_reachable_label = stmt.label.as_ref().is_some_and(|label| state.contains(&label.id));

        if let ReactiveTerminal::Label { block, .. } = &mut stmt.terminal
            && !is_reachable_label
        {
            if let Some(label) = &stmt.label {
                self.flattened_labels.insert(label.id);
            }
            // ReplaceMany keeps a std `Vec`; drain the arena block into one.
            let flattened = block.drain(..).collect::<Vec<_>>();
            return Ok(Transformed::ReplaceMany(flattened));
        }

        if !is_reachable_label && let Some(label) = &mut stmt.label {
            label.implicit = true;
        }

        Ok(Transformed::Keep)
    }
}

fn remove_implicit_breaks(block: &mut ReactiveBlock<'_>, flattened_labels: &FxHashSet<BlockId>) {
    block.retain(|stmt| {
        !matches!(
            stmt,
            ReactiveStatement::Terminal(term)
                if matches!(
                    &term.terminal,
                    ReactiveTerminal::Break {
                        target,
                        target_kind: ReactiveTerminalTargetKind::Implicit,
                        ..
                    } if flattened_labels.contains(target)
                )
        )
    });
    for stmt in block.iter_mut() {
        match stmt {
            ReactiveStatement::Instruction(_) => {}
            ReactiveStatement::Scope(scope) => {
                remove_implicit_breaks(&mut scope.instructions, flattened_labels);
            }
            ReactiveStatement::PrunedScope(scope) => {
                remove_implicit_breaks(&mut scope.instructions, flattened_labels);
            }
            ReactiveStatement::Terminal(term) => match &mut term.terminal {
                ReactiveTerminal::If { consequent, alternate, .. } => {
                    remove_implicit_breaks(consequent, flattened_labels);
                    if let Some(alt) = alternate {
                        remove_implicit_breaks(alt, flattened_labels);
                    }
                }
                ReactiveTerminal::Switch { cases, .. } => {
                    for case in cases.iter_mut() {
                        if let Some(case_block) = &mut case.block {
                            remove_implicit_breaks(case_block, flattened_labels);
                        }
                    }
                }
                ReactiveTerminal::While { loop_block, .. }
                | ReactiveTerminal::DoWhile { loop_block, .. }
                | ReactiveTerminal::For { loop_block, .. }
                | ReactiveTerminal::ForOf { loop_block, .. }
                | ReactiveTerminal::ForIn { loop_block, .. } => {
                    remove_implicit_breaks(loop_block, flattened_labels);
                }
                ReactiveTerminal::Label { block: inner, .. } => {
                    remove_implicit_breaks(inner, flattened_labels);
                }
                ReactiveTerminal::Try { block: try_block, handler, .. } => {
                    remove_implicit_breaks(try_block, flattened_labels);
                    remove_implicit_breaks(handler, flattened_labels);
                }
                ReactiveTerminal::Break { .. }
                | ReactiveTerminal::Continue { .. }
                | ReactiveTerminal::Return { .. }
                | ReactiveTerminal::Throw { .. } => {}
            },
        }
    }
}
