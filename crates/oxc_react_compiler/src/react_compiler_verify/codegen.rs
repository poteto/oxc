//! Post-codegen memo-cache slot (`E12a`, `E12b`) and AST structural verifier.

use oxc_ast::ast::{
    AssignmentTarget, BindingIdentifier, BindingPattern, CallExpression, ChainElement,
    ChainExpression, ComputedMemberExpression, Expression, Function, FunctionBody,
    IdentifierReference, PrivateFieldExpression, Program, Statement, StaticMemberExpression,
    TemplateLiteral,
};
use oxc_ast_visit::{Visit, walk};
use rustc_hash::FxHashSet;

use crate::react_compiler::entrypoint::compile_result::CodegenFunction;
use crate::react_compiler_hir::{
    ReactiveBlock, ReactiveFunction, ReactiveStatement, ReactiveTerminal, environment::Environment,
};

use super::{IrViolation, VerifyFunctionScope, ViolationSink};

/// Verify post-codegen memo-cache slot bounds (`E12a`, `E12b`) and emitted AST
/// structural integrity on `codegen_fn` and its outlined functions.
pub(crate) fn verify_codegen_output(
    reactive_fn: &ReactiveFunction<'_>,
    codegen_fn: &CodegenFunction<'_>,
    env: &Environment<'_>,
    sink: &mut ViolationSink<'_>,
) {
    // E12a: memo_slots_used == sum(deps + decls + reassignments) over all ReactiveScopeBlocks
    let expected_slots = count_expected_memo_slots(&reactive_fn.body, env);
    if expected_slots != codegen_fn.memo_slots_used {
        sink.record("E12a", || {
            format!(
                "codegen memo_slots_used ({}) != sum of ReactiveScopeBlock slots ({expected_slots})",
                codegen_fn.memo_slots_used
            )
        });
    }

    verify_codegen_fn_body(codegen_fn, env.memo_cache_name.map(|n| n.as_str()), sink);
}

fn count_expected_memo_slots(block: &ReactiveBlock<'_>, env: &Environment<'_>) -> u32 {
    let mut total: u32 = 0;
    for stmt in block {
        match stmt {
            ReactiveStatement::Scope(scope) => {
                let data = &env.scopes[scope.scope];
                total += (data.dependencies.len()
                    + data.declarations.len()
                    + data.reassignments.len()) as u32;
                total += count_expected_memo_slots(&scope.instructions, env);
            }
            ReactiveStatement::PrunedScope(scope) => {
                total += count_expected_memo_slots(&scope.instructions, env);
            }
            ReactiveStatement::Terminal(term) => match &term.terminal {
                ReactiveTerminal::If { consequent, alternate, .. } => {
                    total += count_expected_memo_slots(consequent, env);
                    if let Some(alt) = alternate {
                        total += count_expected_memo_slots(alt, env);
                    }
                }
                ReactiveTerminal::Switch { cases, .. } => {
                    for case in cases {
                        if let Some(b) = &case.block {
                            total += count_expected_memo_slots(b, env);
                        }
                    }
                }
                ReactiveTerminal::For { loop_block, .. }
                | ReactiveTerminal::ForOf { loop_block, .. }
                | ReactiveTerminal::ForIn { loop_block, .. }
                | ReactiveTerminal::While { loop_block, .. }
                | ReactiveTerminal::DoWhile { loop_block, .. } => {
                    total += count_expected_memo_slots(loop_block, env);
                }
                ReactiveTerminal::Label { block: b, .. } => {
                    total += count_expected_memo_slots(b, env);
                }
                ReactiveTerminal::Try { block: b, handler, .. } => {
                    total += count_expected_memo_slots(b, env);
                    total += count_expected_memo_slots(handler, env);
                }
                ReactiveTerminal::Break { .. }
                | ReactiveTerminal::Continue { .. }
                | ReactiveTerminal::Return { .. }
                | ReactiveTerminal::Throw { .. } => {}
            },
            ReactiveStatement::Instruction(_) => {}
        }
    }
    total
}

fn verify_codegen_fn_body(
    codegen_fn: &CodegenFunction<'_>,
    memo_cache_callee: Option<&str>,
    sink: &mut ViolationSink<'_>,
) {
    // E12b: verify cache preface size and every `$[idx]` access is within [0, memo_slots_used)
    if codegen_fn.memo_slots_used > 0 {
        let Some((cache_var, preface_slots)) =
            extract_memo_cache_preface(&codegen_fn.body, memo_cache_callee)
        else {
            sink.record("E12b", || {
                format!(
                    "function uses {} memo slots but is missing `const $ = _c(N)` preface",
                    codegen_fn.memo_slots_used
                )
            });
            return;
        };

        if preface_slots != codegen_fn.memo_slots_used {
            sink.record("E12b", || {
                format!(
                    "memo cache preface allocates {preface_slots} slots but memo_slots_used is {}",
                    codegen_fn.memo_slots_used
                )
            });
        }

        let mut slot_checker =
            MemoSlotChecker { cache_var, memo_slots_used: codegen_fn.memo_slots_used, sink };
        slot_checker.visit_function_body(&codegen_fn.body);
    }

    // AST structural checks on emitted function body
    let mut ast_checker = AstStructureChecker { in_chain_spine: false, sink };
    ast_checker.visit_function_body(&codegen_fn.body);

    for outlined in &codegen_fn.outlined {
        verify_codegen_fn_body(&outlined.func, memo_cache_callee, sink);
    }
}

/// Extract `(cache_var_name, slot_count)` from `const $ = _c(N);` at the top of `body`.
fn extract_memo_cache_preface<'a>(
    body: &'a FunctionBody<'a>,
    memo_cache_callee: Option<&str>,
) -> Option<(&'a str, u32)> {
    let first_stmt = body.statements.first()?;
    let Statement::VariableDeclaration(var_decl) = first_stmt else {
        return None;
    };
    let declarator = var_decl.declarations.first()?;
    let BindingPattern::BindingIdentifier(binding_id) = &declarator.id else {
        return None;
    };
    let Some(Expression::CallExpression(call)) = &declarator.init else {
        return None;
    };
    if let Some(expected_callee) = memo_cache_callee {
        let Expression::Identifier(callee_id) = &call.callee else {
            return None;
        };
        if callee_id.name.as_str() != expected_callee {
            return None;
        }
    }
    let first_arg = call.arguments.first()?;
    let Some(Expression::NumericLiteral(num)) = first_arg.as_expression() else {
        return None;
    };
    if !num.value.is_finite() || num.value < 0.0 || num.value.fract() != 0.0 {
        return None;
    }
    Some((binding_id.name.as_str(), num.value as u32))
}

struct MemoSlotChecker<'a, 's, 'v> {
    cache_var: &'a str,
    memo_slots_used: u32,
    sink: &'s mut ViolationSink<'v>,
}

impl MemoSlotChecker<'_, '_, '_> {
    fn check_computed_member(&mut self, member: &ComputedMemberExpression<'_>) {
        if let Expression::Identifier(obj) = &member.object
            && obj.name.as_str() == self.cache_var
            && let Expression::NumericLiteral(num) = &member.expression
        {
            let valid = num.value.is_finite()
                && num.value >= 0.0
                && num.value.fract() == 0.0
                && (num.value as u64) < u64::from(self.memo_slots_used);
            if !valid {
                self.sink.record("E12b", || {
                    format!(
                        "memo cache access `{}[{}]` out of bounds for memo_slots_used={}",
                        self.cache_var, num.value, self.memo_slots_used
                    )
                });
            }
        }
    }
}

impl<'a> Visit<'a> for MemoSlotChecker<'_, '_, '_> {
    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        self.check_computed_member(it);
        walk::walk_computed_member_expression(self, it);
    }

    fn visit_assignment_target(&mut self, it: &AssignmentTarget<'a>) {
        if let AssignmentTarget::ComputedMemberExpression(member) = it {
            self.check_computed_member(member);
        }
        walk::walk_assignment_target(self, it);
    }

    fn visit_function(&mut self, _it: &Function<'a>, _flags: oxc_syntax::scope::ScopeFlags) {
        // Nested functions have their own lexical scope and cannot read the enclosing
        // component's memo cache array directly (and may shadow `$`).
    }

    fn visit_arrow_function_expression(&mut self, _it: &oxc_ast::ast::ArrowFunctionExpression<'a>) {
        // Same as `visit_function`.
    }
}

/// Verify structural AST invariants on a compiled [`Program`].
///
/// Catches malformed AST nodes that `oxc_codegen` can mask when printing, such as
/// optional `MemberExpression`/`CallExpression` nodes missing an enclosing
/// `ChainExpression` (`M35`-class bugs), malformed `TemplateLiteral` quasi lists,
/// or leaked `#t`/`#T` compiler temporary identifiers.
pub fn verify_program_ast(program: &Program<'_>) -> Vec<IrViolation> {
    let mut seen = FxHashSet::default();
    let mut violations = Vec::new();
    let mut sink = ViolationSink::new(
        "post_compile_ast",
        VerifyFunctionScope::Outer,
        &mut seen,
        &mut violations,
    );
    let mut checker = AstStructureChecker { in_chain_spine: false, sink: &mut sink };
    checker.visit_program(program);
    violations
}

struct AstStructureChecker<'s, 'v> {
    in_chain_spine: bool,
    sink: &'s mut ViolationSink<'v>,
}

impl<'a> Visit<'a> for AstStructureChecker<'_, '_> {
    fn visit_chain_expression(&mut self, it: &ChainExpression<'a>) {
        let prev = self.in_chain_spine;
        self.in_chain_spine = true;
        self.visit_chain_element(&it.expression);
        self.in_chain_spine = prev;
    }

    fn visit_chain_element(&mut self, it: &ChainElement<'a>) {
        match it {
            ChainElement::CallExpression(call) => self.visit_call_expression(call),
            ChainElement::TSNonNullExpression(non_null) => {
                // TSNonNullExpression preserves the chain spine into its inner expression.
                self.visit_expression(&non_null.expression);
            }
            ChainElement::StaticMemberExpression(member) => {
                self.visit_static_member_expression(member);
            }
            ChainElement::ComputedMemberExpression(member) => {
                self.visit_computed_member_expression(member);
            }
            ChainElement::PrivateFieldExpression(member) => {
                self.visit_private_field_expression(member);
            }
        }
    }

    fn visit_expression(&mut self, it: &Expression<'a>) {
        match it {
            Expression::ChainExpression(chain) => self.visit_chain_expression(chain),
            Expression::CallExpression(call) => self.visit_call_expression(call),
            Expression::StaticMemberExpression(member) => {
                self.visit_static_member_expression(member);
            }
            Expression::ComputedMemberExpression(member) => {
                self.visit_computed_member_expression(member);
            }
            Expression::PrivateFieldExpression(member) => {
                self.visit_private_field_expression(member);
            }
            Expression::TSNonNullExpression(non_null) => {
                // `a?.b!.c` keeps `a?.b` on the chain spine when already inside a ChainExpression.
                self.visit_expression(&non_null.expression);
            }
            _ => {
                let prev = self.in_chain_spine;
                self.in_chain_spine = false;
                walk::walk_expression(self, it);
                self.in_chain_spine = prev;
            }
        }
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.sink.record("AST_CHAIN", || {
                format!(
                    "optional CallExpression at {:?} is not enclosed by a ChainExpression",
                    it.span
                )
            });
        }
        // Callee stays on the chain spine; arguments and type args start fresh.
        self.visit_expression(&it.callee);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        if let Some(type_args) = &it.type_arguments {
            self.visit_ts_type_parameter_instantiation(type_args);
        }
        self.visit_arguments(&it.arguments);
        self.in_chain_spine = prev;
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.sink.record("AST_CHAIN", || {
                format!(
                    "optional StaticMemberExpression `.{}` at {:?} is not enclosed by a ChainExpression",
                    it.property.name, it.span
                )
            });
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_identifier_name(&it.property);
        self.in_chain_spine = prev;
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.sink.record("AST_CHAIN", || {
                format!(
                    "optional ComputedMemberExpression at {:?} is not enclosed by a ChainExpression",
                    it.span
                )
            });
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_expression(&it.expression);
        self.in_chain_spine = prev;
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.sink.record("AST_CHAIN", || {
                format!(
                    "optional PrivateFieldExpression `.#{}` at {:?} is not enclosed by a ChainExpression",
                    it.field.name, it.span
                )
            });
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_private_identifier(&it.field);
        self.in_chain_spine = prev;
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        if it.quasis.len() != it.expressions.len() + 1 {
            self.sink.record("AST_TEMPLATE", || {
                format!(
                    "TemplateLiteral has {} quasis for {} expressions",
                    it.quasis.len(),
                    it.expressions.len()
                )
            });
        }
        for (idx, quasi) in it.quasis.iter().enumerate() {
            let expected_tail = idx + 1 == it.quasis.len();
            if quasi.tail != expected_tail {
                self.sink.record("AST_TEMPLATE", || {
                    format!(
                        "TemplateLiteral quasi {idx}/{} has tail={}, expected {expected_tail}",
                        it.quasis.len(),
                        quasi.tail
                    )
                });
            }
        }
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        walk::walk_template_literal(self, it);
        self.in_chain_spine = prev;
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if it.name.starts_with('#') {
            self.sink.record("AST_PROMOTED_NAME", || {
                format!("leaked promoted temporary IdentifierReference `{}`", it.name)
            });
        }
    }

    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        if it.name.starts_with('#') {
            self.sink.record("AST_PROMOTED_NAME", || {
                format!("leaked promoted temporary BindingIdentifier `{}`", it.name)
            });
        }
    }
}
