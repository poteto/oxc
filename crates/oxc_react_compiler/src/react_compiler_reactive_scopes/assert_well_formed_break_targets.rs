// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

//! Assert that all break/continue targets reference existent labels.
//!
//! Corresponds to `src/ReactiveScopes/AssertWellFormedBreakTargets.ts`.

use oxc_diagnostics::{OxcDiagnostic, Severity};
use oxc_span::Span;
use rustc_hash::FxHashSet;

use crate::diagnostics::ErrorCategory;
use crate::react_compiler_hir::{
    BlockId, ReactiveFunction, ReactiveTerminal, ReactiveTerminalStatement,
    ReactiveTerminalTargetKind, environment::Environment,
};
use crate::react_compiler_reactive_scopes::visitors::{
    ReactiveFunctionVisitor, visit_reactive_function,
};

/// Assert that all break/continue targets reference existent enclosing labels.
pub fn assert_well_formed_break_targets<'a>(
    func: &ReactiveFunction<'a>,
    env: &Environment<'a>,
) -> Result<(), OxcDiagnostic> {
    let visitor = Visitor { env };
    let mut state = State { seen_labels: FxHashSet::default(), in_switch: false, error: None };
    visit_reactive_function(func, &visitor, &mut state);
    if let Some(error) = state.error {
        return Err(error);
    }
    Ok(())
}

struct State {
    seen_labels: FxHashSet<BlockId>,
    in_switch: bool,
    error: Option<OxcDiagnostic>,
}

struct Visitor<'a, 'e> {
    env: &'e Environment<'a>,
}

impl<'a, 'e> ReactiveFunctionVisitor<'a> for Visitor<'a, 'e> {
    type State = State;

    fn env(&self) -> &Environment<'a> {
        self.env
    }

    fn visit_terminal(&self, stmt: &ReactiveTerminalStatement<'a>, state: &mut State) {
        if state.error.is_some() {
            return;
        }

        // Unlike the TS implementation, recurse into terminal child blocks via
        // `traverse_terminal`, pop labels when exiting their lexical scope, and
        // return an `Invariant` diagnostic instead of panicking. Upstream's
        // `visitTerminal` omits `traverseTerminal`, leaving `break`/`continue`
        // inside `If`/`While`/`For`/`Switch`/`Label`/`Try` unchecked.
        let pushed_label = stmt
            .label
            .as_ref()
            .and_then(|label| state.seen_labels.insert(label.id).then_some(label.id));
        let prev_in_switch = state.in_switch;

        match &stmt.terminal {
            ReactiveTerminal::Switch { .. } => {
                state.in_switch = true;
            }
            ReactiveTerminal::For { .. }
            | ReactiveTerminal::ForOf { .. }
            | ReactiveTerminal::ForIn { .. }
            | ReactiveTerminal::While { .. }
            | ReactiveTerminal::DoWhile { .. } => {
                state.in_switch = false;
            }
            ReactiveTerminal::Break { target, target_kind, .. } => {
                // `build_reactive_function` encodes switch case fallthrough as
                // `Break { target_kind: Implicit }` targeting the next case's
                // block id, which has no `ReactiveLabel` on `ReactiveSwitchCase`.
                let is_switch_fallthrough =
                    state.in_switch && *target_kind == ReactiveTerminalTargetKind::Implicit;
                if !is_switch_fallthrough && !state.seen_labels.contains(target) {
                    state.error = Some(unexpected_break_target(*target, false, stmt.span));
                }
            }
            ReactiveTerminal::Continue { target, .. } if !state.seen_labels.contains(target) => {
                state.error = Some(unexpected_break_target(*target, true, stmt.span));
            }
            _ => {}
        }

        if state.error.is_none() {
            self.traverse_terminal(stmt, state);
        }

        state.in_switch = prev_in_switch;
        if let Some(label_id) = pushed_label {
            state.seen_labels.remove(&label_id);
        }
    }
}

#[cold]
fn unexpected_break_target(target: BlockId, is_continue: bool, span: Span) -> OxcDiagnostic {
    let kind = if is_continue { "continue" } else { "break" };
    let message = format!("Unexpected {kind} to invalid label: bb{}", target.index());
    let mut diagnostic = OxcDiagnostic::error(message.clone())
        .with_severity(Severity::Error)
        .with_error_code("react-compiler", ErrorCategory::Invariant.as_str())
        .with_help(
            "Please report this internal React Compiler error to Oxc with a minimal reproduction",
        )
        .with_note(
            "This is an internal React Compiler error; the component or hook was not optimized",
        )
        .with_url("https://github.com/oxc-project/oxc/issues/new/choose");
    if !span.is_empty() {
        diagnostic = diagnostic.with_label(span.primary_label(message));
    }
    diagnostic
}

#[cfg(test)]
mod tests {
    use oxc_allocator::{Allocator, ArenaBox, ArenaVec};
    use oxc_span::SPAN;

    use super::*;
    use crate::react_compiler_hir::{
        Effect, EvaluationOrder, InstructionValue, Place, PrimitiveValue, ReactiveBlock,
        ReactiveLabel, ReactiveStatement, ReactiveSwitchCase, ReactiveValue,
        environment_config::EnvironmentConfig,
    };

    fn dummy_place(env: &mut Environment<'_>) -> Place {
        let identifier = env.next_identifier_id();
        Place { identifier, effect: Effect::Read, reactive: false, span: None }
    }

    fn dummy_value<'a>() -> ReactiveValue<'a> {
        ReactiveValue::Instruction(InstructionValue::Primitive {
            value: PrimitiveValue::Boolean(true),
            span: None,
        })
    }

    fn terminal_stmt<'a>(
        alloc: &'a Allocator,
        terminal: ReactiveTerminal<'a>,
        label: Option<BlockId>,
    ) -> ReactiveStatement<'a> {
        ReactiveStatement::Terminal(ArenaBox::new_in(
            ReactiveTerminalStatement {
                terminal,
                label: label.map(|id| ReactiveLabel { id, implicit: false }),
                span: SPAN,
            },
            &alloc,
        ))
    }

    fn break_stmt<'a>(
        alloc: &'a Allocator,
        target: BlockId,
        target_kind: ReactiveTerminalTargetKind,
    ) -> ReactiveStatement<'a> {
        terminal_stmt(
            alloc,
            ReactiveTerminal::Break { target, id: EvaluationOrder::from_usize(2), target_kind },
            None,
        )
    }

    fn continue_stmt<'a>(
        alloc: &'a Allocator,
        target: BlockId,
        target_kind: ReactiveTerminalTargetKind,
    ) -> ReactiveStatement<'a> {
        terminal_stmt(
            alloc,
            ReactiveTerminal::Continue { target, id: EvaluationOrder::from_usize(2), target_kind },
            None,
        )
    }

    fn make_reactive_fn<'a>(body: ReactiveBlock<'a>) -> ReactiveFunction<'a> {
        ReactiveFunction {
            span: None,
            body_span: None,
            id: None,
            id_span: None,
            self_binding: None,
            name_hint: None,
            params: Vec::new(),
            generator: false,
            is_async: false,
            body,
            directives: Vec::new(),
        }
    }

    fn assert_invariant_err(result: Result<(), OxcDiagnostic>, expected_substring: &str) {
        let err = result.expect_err("expected Invariant error for malformed break/continue target");
        assert!(
            ErrorCategory::Invariant.matches(&err),
            "expected ErrorCategory::Invariant, got: {err:?}"
        );
        assert!(
            err.message.contains(expected_substring),
            "expected message containing {expected_substring:?}, got {:?}",
            err.message
        );
    }

    #[test]
    fn rejects_malformed_break_inside_if() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = dummy_place(&mut env);
        let invalid = BlockId::from_usize(99);

        let body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::If {
                    test,
                    consequent: ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Labeled)],
                        &alloc,
                    ),
                    consequent_span: None,
                    alternate: None,
                    alternate_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );

        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(body), &env),
            "bb99",
        );
    }

    #[test]
    fn rejects_malformed_break_inside_if_alternate() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = dummy_place(&mut env);
        let invalid = BlockId::from_usize(42);

        let body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::If {
                    test,
                    consequent: ArenaVec::new_in(&alloc),
                    consequent_span: None,
                    alternate: Some(ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Implicit)],
                        &alloc,
                    )),
                    alternate_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );

        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(body), &env),
            "bb42",
        );
    }

    #[test]
    fn rejects_malformed_break_and_continue_inside_while() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let env = Environment::with_config(alloc, EnvironmentConfig::default());
        let invalid = BlockId::from_usize(77);

        let break_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::While {
                    test: dummy_value(),
                    loop_block: ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Unlabeled)],
                        &alloc,
                    ),
                    loop_block_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(break_body), &env),
            "Unexpected break to invalid label: bb77",
        );

        let continue_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::While {
                    test: dummy_value(),
                    loop_block: ArenaVec::from_iter_in(
                        [continue_stmt(alloc, invalid, ReactiveTerminalTargetKind::Unlabeled)],
                        &alloc,
                    ),
                    loop_block_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(continue_body), &env),
            "Unexpected continue to invalid label: bb77",
        );
    }

    #[test]
    fn rejects_malformed_break_inside_for() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let env = Environment::with_config(alloc, EnvironmentConfig::default());
        let invalid = BlockId::from_usize(55);

        let body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::For {
                    init: dummy_value(),
                    test: dummy_value(),
                    update: None,
                    loop_block: ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Labeled)],
                        &alloc,
                    ),
                    loop_block_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );

        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(body), &env),
            "bb55",
        );
    }

    #[test]
    fn rejects_malformed_non_implicit_break_inside_switch_and_allows_implicit_fallthrough() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = dummy_place(&mut env);
        let next_case_block = BlockId::from_usize(88);

        // Implicit break inside a Switch (including nested inside an If) is valid fallthrough.
        let valid_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::Switch {
                    test,
                    cases: ArenaVec::from_iter_in(
                        [ReactiveSwitchCase {
                            test: None,
                            block: Some(ArenaVec::from_iter_in(
                                [terminal_stmt(
                                    alloc,
                                    ReactiveTerminal::If {
                                        test,
                                        consequent: ArenaVec::from_iter_in(
                                            [break_stmt(
                                                alloc,
                                                next_case_block,
                                                ReactiveTerminalTargetKind::Implicit,
                                            )],
                                            &alloc,
                                        ),
                                        consequent_span: None,
                                        alternate: None,
                                        alternate_span: None,
                                        id: EvaluationOrder::from_usize(2),
                                    },
                                    None,
                                )],
                                &alloc,
                            )),
                            span: None,
                        }],
                        &alloc,
                    ),
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert!(assert_well_formed_break_targets(&make_reactive_fn(valid_body), &env).is_ok());

        // Non-implicit break to an unknown target inside a Switch must still fail.
        let invalid_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::Switch {
                    test,
                    cases: ArenaVec::from_iter_in(
                        [ReactiveSwitchCase {
                            test: None,
                            block: Some(ArenaVec::from_iter_in(
                                [break_stmt(
                                    alloc,
                                    next_case_block,
                                    ReactiveTerminalTargetKind::Labeled,
                                )],
                                &alloc,
                            )),
                            span: None,
                        }],
                        &alloc,
                    ),
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(invalid_body), &env),
            "bb88",
        );
    }

    #[test]
    fn rejects_malformed_break_inside_label_and_pops_exited_labels() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = dummy_place(&mut env);
        let exited_label = BlockId::from_usize(10);

        // First statement enters and exits label bb10; second statement breaks to bb10
        // after bb10 is no longer in scope.
        let sibling_body = ArenaVec::from_iter_in(
            [
                terminal_stmt(
                    alloc,
                    ReactiveTerminal::Label {
                        block: ArenaVec::new_in(&alloc),
                        block_span: None,
                        id: EvaluationOrder::from_usize(1),
                    },
                    Some(exited_label),
                ),
                terminal_stmt(
                    alloc,
                    ReactiveTerminal::If {
                        test,
                        consequent: ArenaVec::from_iter_in(
                            [break_stmt(alloc, exited_label, ReactiveTerminalTargetKind::Labeled)],
                            &alloc,
                        ),
                        consequent_span: None,
                        alternate: None,
                        alternate_span: None,
                        id: EvaluationOrder::from_usize(2),
                    },
                    Some(BlockId::from_usize(20)),
                ),
            ],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(sibling_body), &env),
            "bb10",
        );

        // Malformed break directly inside a Label block.
        let nested_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::Label {
                    block: ArenaVec::from_iter_in(
                        [break_stmt(
                            alloc,
                            BlockId::from_usize(99),
                            ReactiveTerminalTargetKind::Labeled,
                        )],
                        &alloc,
                    ),
                    block_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(exited_label),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(nested_body), &env),
            "bb99",
        );
    }

    #[test]
    fn rejects_malformed_break_inside_try_and_catch() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let env = Environment::with_config(alloc, EnvironmentConfig::default());
        let invalid = BlockId::from_usize(66);

        let try_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::Try {
                    block: ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Labeled)],
                        &alloc,
                    ),
                    block_span: None,
                    handler_binding: None,
                    handler: ArenaVec::new_in(&alloc),
                    handler_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(try_body), &env),
            "bb66",
        );

        let catch_body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::Try {
                    block: ArenaVec::new_in(&alloc),
                    block_span: None,
                    handler_binding: None,
                    handler: ArenaVec::from_iter_in(
                        [break_stmt(alloc, invalid, ReactiveTerminalTargetKind::Labeled)],
                        &alloc,
                    ),
                    handler_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(BlockId::from_usize(1)),
            )],
            &alloc,
        );
        assert_invariant_err(
            assert_well_formed_break_targets(&make_reactive_fn(catch_body), &env),
            "bb66",
        );
    }

    #[test]
    fn accepts_valid_nested_break_and_continue() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = dummy_place(&mut env);
        let loop_label = BlockId::from_usize(3);

        let body = ArenaVec::from_iter_in(
            [terminal_stmt(
                alloc,
                ReactiveTerminal::While {
                    test: dummy_value(),
                    loop_block: ArenaVec::from_iter_in(
                        [terminal_stmt(
                            alloc,
                            ReactiveTerminal::If {
                                test,
                                consequent: ArenaVec::from_iter_in(
                                    [break_stmt(
                                        alloc,
                                        loop_label,
                                        ReactiveTerminalTargetKind::Unlabeled,
                                    )],
                                    &alloc,
                                ),
                                consequent_span: None,
                                alternate: Some(ArenaVec::from_iter_in(
                                    [continue_stmt(
                                        alloc,
                                        loop_label,
                                        ReactiveTerminalTargetKind::Unlabeled,
                                    )],
                                    &alloc,
                                )),
                                alternate_span: None,
                                id: EvaluationOrder::from_usize(2),
                            },
                            Some(BlockId::from_usize(4)),
                        )],
                        &alloc,
                    ),
                    loop_block_span: None,
                    id: EvaluationOrder::from_usize(1),
                },
                Some(loop_label),
            )],
            &alloc,
        );

        assert!(assert_well_formed_break_targets(&make_reactive_fn(body), &env).is_ok());
    }
}
