//! Selective per-pass IR invariant verification for `oxc_react_compiler`.
//!
//! Active only under `#[cfg(any(test, feature = "verify_ir"))]`, adding zero
//! overhead to default production builds. Verifies strict non-convention
//! structural and domain invariants across HIR (CFG), `ReactiveFunction` (tree),
//! and post-codegen AST/memo-cache emission.

pub(crate) mod codegen;
pub(crate) mod hir;
pub(crate) mod reactive;

use std::cell::RefCell;
use std::fmt;

use rustc_hash::FxHashSet;

use crate::react_compiler::entrypoint::compile_result::CodegenFunction;
use crate::react_compiler_hir::{HirFunction, ReactiveFunction, environment::Environment};

pub(crate) use codegen::verify_codegen_output;
pub use codegen::verify_program_ast;
pub(crate) use hir::{HirScratch, HirStage, verify_hir};
pub(crate) use reactive::{ReactiveScratch, ReactiveStage, verify_reactive_function};

/// Which function scope an IR invariant violation occurred in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerifyFunctionScope {
    Outer,
    Inner,
    Outlined,
}

impl fmt::Display for VerifyFunctionScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outer => f.write_str("outer"),
            Self::Inner => f.write_str("inner"),
            Self::Outlined => f.write_str("outlined"),
        }
    }
}

/// A structured IR invariant violation reported by the per-pass verifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrViolation {
    /// Pipeline checkpoint where the violation was detected (e.g. `"13_optimize_for_ssr"`).
    pub pass: &'static str,
    /// Whether the violation occurred in the outer, inner, or outlined function.
    pub scope: VerifyFunctionScope,
    /// Stable invariant catalog ID (e.g. `"A8a"`, `"B3a"`, `"B4d"`, `"C2b"`, `"D2b"`, `"E1a"`).
    pub invariant: &'static str,
    /// Human-readable description identifying the offending block, instruction, or identifier.
    pub message: String,
}

impl fmt::Display for IrViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} {} {}] {}", self.pass, self.scope, self.invariant, self.message)
    }
}

/// Controls whether expensive dominator and block-nesting checks run on every
/// pass or only on passes that mutate CFG, SSA, or scope boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyMode {
    /// Run forward dominator checks only on CFG/SSA-mutating passes, block-nesting
    /// checks only on scope-merging/terminal-building passes, and inner-function
    /// checks only on passes that mutate inner functions.
    #[default]
    Selective,
    /// Run all applicable invariant checks at every checkpoint.
    Full,
}

/// Configuration for per-pass IR verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOptions {
    pub mode: VerifyMode,
    /// When `true` (default), suppress carry-over violations for a `(scope, invariant)`
    /// pair that was already active at the immediately preceding checkpoint of the same
    /// function compilation, attributing each violation to the pass that introduced it.
    pub deduplicate_carryover: bool,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self::selective()
    }
}

impl VerifyOptions {
    /// Selective per-pass verification with carry-over deduplication enabled.
    pub const fn selective() -> Self {
        Self { mode: VerifyMode::Selective, deduplicate_carryover: true }
    }

    /// Full per-pass verification at every checkpoint with carry-over deduplication enabled.
    pub const fn full() -> Self {
        Self { mode: VerifyMode::Full, deduplicate_carryover: true }
    }
}

/// Configuration for a single HIR checkpoint inside `pipeline::compile_fn`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HirCheckpointConfig {
    pub pass: &'static str,
    pub stage: HirStage,
    pub check_dominance: bool,
    pub check_nesting: bool,
    pub check_inner: bool,
}

/// Configuration for a single `ReactiveFunction` checkpoint inside `pipeline::compile_fn`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReactiveCheckpointConfig {
    pub pass: &'static str,
    pub stage: ReactiveStage,
}

/// Sink that records at most one violation per `(scope, invariant)` within a single
/// checkpoint, avoiding redundant `String` allocations on large functions.
pub(crate) struct ViolationSink<'a> {
    pass: &'static str,
    scope: VerifyFunctionScope,
    seen: &'a mut FxHashSet<(VerifyFunctionScope, &'static str)>,
    out: &'a mut Vec<IrViolation>,
}

impl<'a> ViolationSink<'a> {
    pub(crate) fn new(
        pass: &'static str,
        scope: VerifyFunctionScope,
        seen: &'a mut FxHashSet<(VerifyFunctionScope, &'static str)>,
        out: &'a mut Vec<IrViolation>,
    ) -> Self {
        Self { pass, scope, seen, out }
    }

    #[inline]
    pub(crate) fn has_recorded(&self, invariant: &'static str) -> bool {
        self.seen.contains(&(self.scope, invariant))
    }

    pub(crate) fn record(&mut self, invariant: &'static str, message: impl FnOnce() -> String) {
        if self.seen.insert((self.scope, invariant)) {
            self.out.push(IrViolation {
                pass: self.pass,
                scope: self.scope,
                invariant,
                message: message(),
            });
        }
    }
}

struct VerifySession {
    options: VerifyOptions,
    violations: Vec<IrViolation>,
    hir_scratch: HirScratch,
    reactive_scratch: ReactiveScratch,
    /// Per-`compile_fn` stack of violations active at the previous checkpoint,
    /// keyed by `(scope, invariant)` so re-entrant outlined compilations stay isolated.
    prev_active_stack: Vec<FxHashSet<(VerifyFunctionScope, &'static str)>>,
    /// Reusable per-checkpoint buffers to avoid allocating on clean passes.
    checkpoint_seen: FxHashSet<(VerifyFunctionScope, &'static str)>,
    checkpoint_buf: Vec<IrViolation>,
}

impl VerifySession {
    fn new(options: VerifyOptions) -> Self {
        Self {
            options,
            violations: Vec::new(),
            hir_scratch: HirScratch::default(),
            reactive_scratch: ReactiveScratch::default(),
            prev_active_stack: Vec::new(),
            checkpoint_seen: FxHashSet::default(),
            checkpoint_buf: Vec::new(),
        }
    }

    fn commit_checkpoint(&mut self, update_carryover_scopes: &[VerifyFunctionScope]) {
        if self.options.deduplicate_carryover {
            let prev = self.prev_active_stack.last_mut();
            for violation in self.checkpoint_buf.drain(..) {
                let key = (violation.scope, violation.invariant);
                let is_carryover = prev.as_ref().is_some_and(|set| set.contains(&key));
                if !is_carryover {
                    self.violations.push(violation);
                }
            }
            if let Some(prev_set) = prev {
                // Only clear previous entries for scopes actually checked at this checkpoint
                // so skipping inner-function verification on outer-only passes preserves inner
                // carryover state accurately.
                prev_set.retain(|(scope, _)| !update_carryover_scopes.contains(scope));
                for &key in &self.checkpoint_seen {
                    prev_set.insert(key);
                }
            }
        } else {
            self.violations.append(&mut self.checkpoint_buf);
        }
        self.checkpoint_seen.clear();
    }
}

thread_local! {
    static ACTIVE_SESSION: RefCell<Option<VerifySession>> = const { RefCell::new(None) };
}

struct SessionGuard {
    previous: Option<VerifySession>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        ACTIVE_SESSION.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

/// Run `f` with an active per-pass IR verification session on the current thread,
/// returning `f`'s output alongside every collected [`IrViolation`].
pub(crate) fn with_verify_session<R>(
    options: VerifyOptions,
    f: impl FnOnce() -> R,
) -> (R, Vec<IrViolation>) {
    let previous =
        ACTIVE_SESSION.with(|slot| slot.borrow_mut().replace(VerifySession::new(options)));
    let mut guard = SessionGuard { previous };
    let result = f();
    let violations = ACTIVE_SESSION.with(|slot| {
        let finished = slot.borrow_mut().take();
        *slot.borrow_mut() = guard.previous.take();
        finished.map_or_else(Vec::new, |session| session.violations)
    });
    (result, violations)
}

/// RAII guard for a single `pipeline::compile_fn` invocation when verification is active.
pub(crate) struct CompileFnVerifyGuard {
    _private: (),
}

impl Drop for CompileFnVerifyGuard {
    fn drop(&mut self) {
        ACTIVE_SESSION.with(|slot| {
            if let Some(session) = slot.borrow_mut().as_mut() {
                session.prev_active_stack.pop();
            }
        });
    }
}

/// Enter a `compile_fn` verification frame if a thread-local session is active.
/// Returns `None` with minimal overhead when running normal `compile`/`lint`.
#[inline]
pub(crate) fn enter_compile_fn() -> Option<CompileFnVerifyGuard> {
    ACTIVE_SESSION.with(|slot| {
        let mut borrow = slot.borrow_mut();
        if let Some(session) = borrow.as_mut() {
            session.prev_active_stack.push(FxHashSet::default());
            Some(CompileFnVerifyGuard { _private: () })
        } else {
            None
        }
    })
}

pub(crate) fn checkpoint_hir(
    _guard: &CompileFnVerifyGuard,
    func: &HirFunction<'_>,
    env: &Environment<'_>,
    config: HirCheckpointConfig,
) {
    ACTIVE_SESSION.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(session) = borrow.as_mut() else {
            return;
        };
        let full = session.options.mode == VerifyMode::Full;
        let check_dominance = full || config.check_dominance;
        let check_nesting = full || config.check_nesting;
        let check_inner = full || config.check_inner;

        session.checkpoint_seen.clear();
        session.checkpoint_buf.clear();

        {
            let mut sink = ViolationSink::new(
                config.pass,
                VerifyFunctionScope::Outer,
                &mut session.checkpoint_seen,
                &mut session.checkpoint_buf,
            );
            verify_hir(
                func,
                env,
                config.stage,
                VerifyFunctionScope::Outer,
                check_dominance,
                check_nesting,
                &mut session.hir_scratch,
                &mut sink,
            );
        }

        if check_inner {
            let inner_stage = config.stage.for_inner_function();
            let mut inner_worklist = Vec::new();
            hir::collect_direct_inner_functions(func, env, &mut inner_worklist);
            let mut visited_inner = FxHashSet::default();
            while let Some(fid) = inner_worklist.pop() {
                if !visited_inner.insert(fid) {
                    continue;
                }
                let inner_func = &env.functions[fid];
                hir::collect_direct_inner_functions(inner_func, env, &mut inner_worklist);
                let mut sink = ViolationSink::new(
                    config.pass,
                    VerifyFunctionScope::Inner,
                    &mut session.checkpoint_seen,
                    &mut session.checkpoint_buf,
                );
                verify_hir(
                    inner_func,
                    env,
                    inner_stage,
                    VerifyFunctionScope::Inner,
                    check_dominance,
                    false,
                    &mut session.hir_scratch,
                    &mut sink,
                );
            }
            session.commit_checkpoint(&[VerifyFunctionScope::Outer, VerifyFunctionScope::Inner]);
        } else {
            session.commit_checkpoint(&[VerifyFunctionScope::Outer]);
        }
    });
}

pub(crate) fn checkpoint_outlined_hir(
    _guard: &CompileFnVerifyGuard,
    outlined: &[crate::react_compiler_hir::environment::OutlinedFunctionEntry<'_>],
    env: &Environment<'_>,
    pass: &'static str,
    stage: HirStage,
) {
    if outlined.is_empty() {
        return;
    }
    ACTIVE_SESSION.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(session) = borrow.as_mut() else {
            return;
        };
        session.checkpoint_seen.clear();
        session.checkpoint_buf.clear();

        for entry in outlined {
            let mut sink = ViolationSink::new(
                pass,
                VerifyFunctionScope::Outlined,
                &mut session.checkpoint_seen,
                &mut session.checkpoint_buf,
            );
            verify_hir(
                &entry.func,
                env,
                stage,
                VerifyFunctionScope::Outlined,
                true,
                false,
                &mut session.hir_scratch,
                &mut sink,
            );
        }
        session.commit_checkpoint(&[VerifyFunctionScope::Outlined]);
    });
}

pub(crate) fn checkpoint_reactive(
    _guard: &CompileFnVerifyGuard,
    func: &ReactiveFunction<'_>,
    env: &Environment<'_>,
    config: ReactiveCheckpointConfig,
) {
    ACTIVE_SESSION.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(session) = borrow.as_mut() else {
            return;
        };
        session.checkpoint_seen.clear();
        session.checkpoint_buf.clear();
        {
            let mut sink = ViolationSink::new(
                config.pass,
                VerifyFunctionScope::Outer,
                &mut session.checkpoint_seen,
                &mut session.checkpoint_buf,
            );
            verify_reactive_function(
                func,
                env,
                config.stage,
                &mut session.reactive_scratch,
                &mut sink,
            );
        }
        session.commit_checkpoint(&[VerifyFunctionScope::Outer]);
    });
}

pub(crate) fn checkpoint_codegen(
    _guard: &CompileFnVerifyGuard,
    reactive_fn: &ReactiveFunction<'_>,
    codegen_fn: &CodegenFunction<'_>,
    env: &Environment<'_>,
) {
    ACTIVE_SESSION.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(session) = borrow.as_mut() else {
            return;
        };
        session.checkpoint_seen.clear();
        session.checkpoint_buf.clear();
        {
            let mut sink = ViolationSink::new(
                "48_codegen_function",
                VerifyFunctionScope::Outer,
                &mut session.checkpoint_seen,
                &mut session.checkpoint_buf,
            );
            verify_codegen_output(reactive_fn, codegen_fn, env, &mut sink);
        }
        session.commit_checkpoint(&[VerifyFunctionScope::Outer]);
    });
}

#[cfg(test)]
mod tests {
    use oxc_allocator::{Allocator, ArenaBox, ArenaVec};
    use oxc_ast::ast::{Expression, IdentifierName, MemberExpression, Statement};
    use oxc_ast::builder::AstBuilder;
    use oxc_parser::Source;
    use oxc_semantic::SemanticBuilder;
    use oxc_span::{SPAN, SourceType};

    use super::*;
    use crate::options::{CompilationMode, CompilerOutputMode, PluginOptions};
    use crate::react_compiler_hir::{
        BasicBlock, BlockId, BlockKind, Effect, EvaluationOrder, HIR, HirFunction, Instruction,
        InstructionId, InstructionValue, Place, PrimitiveValue, ReactFunctionType, ReactiveLabel,
        ReactiveStatement, ReactiveTerminal, ReactiveTerminalStatement, ReactiveTerminalTargetKind,
        Terminal, environment::Environment, environment_config::EnvironmentConfig,
    };
    use crate::react_compiler_utils::OrderedMap;
    use crate::react_compiler_utils::ordered_map::ArenaOrderedSet;
    use crate::{CompileResult, compile_and_verify};

    #[test]
    fn clean_component_passes_selective_and_full_verification() {
        let source = "\
function Component({ items, prefix, onSelect }) {
  const filtered = [];
  for (let i = 0; i < items.length; i++) {
    const label = items[i]?.name ?? prefix;
    if (label) {
      filtered.push(label);
    }
  }
  return <button onClick={() => onSelect(filtered.length)}>{filtered.join(',')}</button>;
}
";
        for verify_opts in [VerifyOptions::selective(), VerifyOptions::full()] {
            let allocator = Allocator::default();
            let mut program =
                Source::from_str(source, SourceType::tsx(), &allocator).parse().program;
            let (result, violations) = {
                let semantic =
                    SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
                compile_and_verify(
                    &program,
                    &semantic,
                    &allocator,
                    PluginOptions::default(),
                    verify_opts,
                )
            };
            assert!(
                violations.is_empty(),
                "expected 0 violations in {:?} mode, got: {violations:#?}",
                verify_opts.mode
            );
            let CompileResult::Success { output: Some(output), diagnostics } = result else {
                panic!("expected clean compilation");
            };
            assert!(diagnostics.is_empty(), "unexpected diagnostics: {diagnostics:?}");
            output.transform(&mut program);
            let ast_violations = verify_program_ast(&program);
            assert!(
                ast_violations.is_empty(),
                "unexpected post-compile AST violations: {ast_violations:#?}"
            );
        }
    }

    #[test]
    fn verify_hir_detects_stale_phi_operand_keys() {
        use crate::react_compiler_hir::{GotoVariant, Phi, ReturnVariant};
        use crate::react_compiler_utils::ordered_map::ArenaOrderedMap;

        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());

        let bb0 = env.next_block_id();
        let bb1 = env.next_block_id();
        let bb2 = env.next_block_id();
        let bb3 = env.next_block_id();
        let stale_bb = BlockId::from_usize(99);

        let cond_id = env.next_identifier_id();
        let x1_id = env.next_identifier_id();
        let x2_id = env.next_identifier_id();
        let phi_id = env.next_identifier_id();
        let ret_id = env.next_identifier_id();
        let shared_decl = env.identifiers[x1_id].declaration_id;
        env.identifiers[x2_id].declaration_id = shared_decl;
        env.identifiers[phi_id].declaration_id = shared_decl;

        let place =
            |id| Place { identifier: id, effect: Effect::Read, reactive: false, span: None };

        let instructions = ArenaVec::from_iter_in(
            [
                Instruction {
                    id: EvaluationOrder::from_usize(1),
                    lvalue: place(cond_id),
                    value: InstructionValue::Primitive {
                        value: PrimitiveValue::Boolean(true),
                        span: None,
                    },
                    span: None,
                    effects: None,
                },
                Instruction {
                    id: EvaluationOrder::from_usize(3),
                    lvalue: place(x1_id),
                    value: InstructionValue::Primitive {
                        value: PrimitiveValue::Boolean(true),
                        span: None,
                    },
                    span: None,
                    effects: None,
                },
                Instruction {
                    id: EvaluationOrder::from_usize(5),
                    lvalue: place(x2_id),
                    value: InstructionValue::Primitive {
                        value: PrimitiveValue::Boolean(false),
                        span: None,
                    },
                    span: None,
                    effects: None,
                },
            ],
            &alloc,
        );

        let mut preds_bb1 = ArenaOrderedSet::new_in(alloc);
        preds_bb1.insert(bb0);
        let mut preds_bb2 = ArenaOrderedSet::new_in(alloc);
        preds_bb2.insert(bb0);
        let mut preds_bb3 = ArenaOrderedSet::new_in(alloc);
        preds_bb3.insert(bb1);
        preds_bb3.insert(bb2);

        // Deliberately key the phi operand on `stale_bb` instead of `bb1` to trigger B3a and B3b.
        let mut phi_operands = ArenaOrderedMap::new_in(alloc);
        phi_operands.insert(stale_bb, place(x1_id));
        phi_operands.insert(bb2, place(x2_id));
        let phi = Phi { place: place(phi_id), operands: phi_operands };

        let mut blocks = OrderedMap::default();
        blocks.insert(
            bb0,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb0,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(0)], &alloc),
                terminal: Terminal::If {
                    test: place(cond_id),
                    consequent: bb1,
                    consequent_span: None,
                    alternate: bb2,
                    alternate_span: None,
                    fallthrough: bb3,
                    id: EvaluationOrder::from_usize(2),
                    span: None,
                },
                preds: ArenaOrderedSet::new_in(alloc),
                phis: ArenaVec::new_in(&alloc),
            },
        );
        blocks.insert(
            bb1,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb1,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(1)], &alloc),
                terminal: Terminal::Goto {
                    block: bb3,
                    variant: GotoVariant::Break,
                    id: EvaluationOrder::from_usize(4),
                    span: None,
                },
                preds: preds_bb1,
                phis: ArenaVec::new_in(&alloc),
            },
        );
        blocks.insert(
            bb2,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb2,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(2)], &alloc),
                terminal: Terminal::Goto {
                    block: bb3,
                    variant: GotoVariant::Break,
                    id: EvaluationOrder::from_usize(6),
                    span: None,
                },
                preds: preds_bb2,
                phis: ArenaVec::new_in(&alloc),
            },
        );
        blocks.insert(
            bb3,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb3,
                instructions: ArenaVec::new_in(&alloc),
                terminal: Terminal::Return {
                    value: place(phi_id),
                    return_variant: ReturnVariant::Explicit,
                    id: EvaluationOrder::from_usize(7),
                    span: None,
                    effects: None,
                },
                preds: preds_bb3,
                phis: ArenaVec::from_iter_in([phi], &alloc),
            },
        );

        let func = HirFunction {
            body_span: None,
            id: None,
            id_span: None,
            self_binding: None,
            name_hint: None,
            fn_type: ReactFunctionType::Component,
            params: ArenaVec::new_in(&alloc),
            returns: place(ret_id),
            context: ArenaVec::new_in(&alloc),
            has_outer_lexical_reference: false,
            body: HIR { entry: bb0, blocks },
            instructions,
            generator: false,
            is_async: false,
            is_memo_callback: false,
            preserve_memo_callback_scope: false,
            directives: ArenaVec::new_in(&alloc),
            aliasing_effects: None,
            span: None,
        };

        let mut scratch = hir::HirScratch::default();
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        let mut sink =
            ViolationSink::new("test_phi_preds", VerifyFunctionScope::Outer, &mut seen, &mut out);
        hir::verify_hir(
            &func,
            &env,
            hir::HirStage { post_ssa: true, ..hir::HirStage::default() },
            VerifyFunctionScope::Outer,
            false,
            false,
            &mut scratch,
            &mut sink,
        );
        let invariants: Vec<&str> = out.iter().map(|v| v.invariant).collect();
        assert!(invariants.contains(&"B3a"), "expected B3a, got {invariants:?}");
        assert!(invariants.contains(&"B3b"), "expected B3b, got {invariants:?}");
    }

    #[test]
    fn detects_d2_optimize_for_ssr_dangling_dispatch_capture() {
        let source = "\
import { useReducer } from 'react';
function Component() {
  const [state, dispatch] = useReducer((_, next) => next, 0);
  const onChange = (e) => dispatch(e.target.value);
  return <input value={state} onChange={onChange} />;
}
";
        let allocator = Allocator::default();
        let program = Source::from_str(source, SourceType::tsx(), &allocator).parse().program;
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        let options = PluginOptions {
            compilation_mode: CompilationMode::All,
            output_mode: Some(CompilerOutputMode::Ssr),
            ..PluginOptions::default()
        };
        let (_result, violations) = compile_and_verify(
            &program,
            &semantic,
            &allocator,
            options,
            VerifyOptions::selective(),
        );
        assert!(
            violations.iter().any(|v| {
                v.pass == "13_optimize_for_ssr"
                    && v.scope == VerifyFunctionScope::Outer
                    && v.invariant == "B4d"
            }),
            "expected B4d violation at 13_optimize_for_ssr, got: {violations:#?}"
        );
    }

    #[test]
    fn verify_hir_detects_missing_successor_asymmetric_pred_and_dominance_violation() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());

        let bb0 = env.next_block_id();
        let bb1 = env.next_block_id();
        let bb2 = env.next_block_id();
        let missing_bb = BlockId::from_usize(99);

        let cond_id = env.next_identifier_id();
        let def_in_bb1_id = env.next_identifier_id();
        let use_in_bb2_lv = env.next_identifier_id();
        let ret_id = env.next_identifier_id();

        let place =
            |id| Place { identifier: id, effect: Effect::Read, reactive: false, span: None };

        // bb0 branches to bb1 and bb2; bb1 defines def_in_bb1_id; bb2 reads def_in_bb1_id
        // without being dominated by bb1, and bb1 omits bb0 from preds (A4c) and jumps to missing_bb (A3).
        let instructions = ArenaVec::from_iter_in(
            [
                Instruction {
                    id: EvaluationOrder::from_usize(1),
                    lvalue: place(cond_id),
                    value: InstructionValue::Primitive {
                        value: PrimitiveValue::Boolean(true),
                        span: None,
                    },
                    span: None,
                    effects: None,
                },
                Instruction {
                    id: EvaluationOrder::from_usize(3),
                    lvalue: place(def_in_bb1_id),
                    value: InstructionValue::Primitive {
                        value: PrimitiveValue::Undefined,
                        span: None,
                    },
                    span: None,
                    effects: None,
                },
                Instruction {
                    id: EvaluationOrder::from_usize(5),
                    lvalue: place(use_in_bb2_lv),
                    value: InstructionValue::LoadLocal { place: place(def_in_bb1_id), span: None },
                    span: None,
                    effects: None,
                },
            ],
            &alloc,
        );

        let mut blocks = OrderedMap::default();
        blocks.insert(
            bb0,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb0,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(0)], &alloc),
                terminal: Terminal::If {
                    test: place(cond_id),
                    consequent: bb1,
                    consequent_span: None,
                    alternate: bb2,
                    alternate_span: None,
                    fallthrough: missing_bb,
                    id: EvaluationOrder::from_usize(2),
                    span: None,
                },
                preds: ArenaOrderedSet::new_in(alloc),
                phis: ArenaVec::new_in(&alloc),
            },
        );
        // Deliberately leave bb1.preds empty to trigger A4c.
        blocks.insert(
            bb1,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb1,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(1)], &alloc),
                terminal: Terminal::Return {
                    value: place(def_in_bb1_id),
                    return_variant: crate::react_compiler_hir::ReturnVariant::Explicit,
                    id: EvaluationOrder::from_usize(4),
                    span: None,
                    effects: None,
                },
                preds: ArenaOrderedSet::new_in(alloc),
                phis: ArenaVec::new_in(&alloc),
            },
        );
        let mut bb2_preds = ArenaOrderedSet::new_in(alloc);
        bb2_preds.insert(bb0);
        blocks.insert(
            bb2,
            BasicBlock {
                kind: BlockKind::Block,
                id: bb2,
                instructions: ArenaVec::from_iter_in([InstructionId::from_usize(2)], &alloc),
                terminal: Terminal::Return {
                    value: place(use_in_bb2_lv),
                    return_variant: crate::react_compiler_hir::ReturnVariant::Explicit,
                    id: EvaluationOrder::from_usize(6),
                    span: None,
                    effects: None,
                },
                preds: bb2_preds,
                phis: ArenaVec::new_in(&alloc),
            },
        );

        let hir_fn = HirFunction {
            span: None,
            body_span: None,
            id: None,
            id_span: None,
            self_binding: None,
            name_hint: None,
            fn_type: ReactFunctionType::Component,
            params: ArenaVec::new_in(&alloc),
            returns: place(ret_id),
            context: ArenaVec::new_in(&alloc),
            has_outer_lexical_reference: false,
            body: HIR { entry: bb0, blocks },
            instructions,
            generator: false,
            is_async: false,
            is_memo_callback: false,
            preserve_memo_callback_scope: false,
            directives: ArenaVec::new_in(&alloc),
            aliasing_effects: None,
        };

        let mut scratch = HirScratch::default();
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        let mut sink = ViolationSink::new("unit", VerifyFunctionScope::Outer, &mut seen, &mut out);
        let stage =
            HirStage { post_ssa: true, post_elim_redundant_phi: true, ..HirStage::default() };
        verify_hir(
            &hir_fn,
            &env,
            stage,
            VerifyFunctionScope::Outer,
            true,
            false,
            &mut scratch,
            &mut sink,
        );

        let invariants: FxHashSet<&str> = out.iter().map(|v| v.invariant).collect();
        assert!(invariants.contains("A3"), "expected A3 in {out:#?}");
        assert!(invariants.contains("A4c"), "expected A4c in {out:#?}");
        assert!(invariants.contains("B4b"), "expected B4b dominance violation in {out:#?}");
    }

    #[test]
    fn verify_reactive_function_detects_invalid_break_and_non_loop_continue() {
        let allocator = Allocator::default();
        let alloc = &allocator;
        let mut env = Environment::with_config(alloc, EnvironmentConfig::default());
        let test = Place {
            identifier: env.next_identifier_id(),
            effect: Effect::Read,
            reactive: false,
            span: None,
        };
        let if_label = BlockId::from_usize(1);

        let body = ArenaVec::from_iter_in(
            [ReactiveStatement::Terminal(ArenaBox::new_in(
                ReactiveTerminalStatement {
                    terminal: ReactiveTerminal::If {
                        test,
                        consequent: ArenaVec::from_iter_in(
                            [
                                ReactiveStatement::Terminal(ArenaBox::new_in(
                                    ReactiveTerminalStatement {
                                        terminal: ReactiveTerminal::Break {
                                            target: BlockId::from_usize(99),
                                            id: EvaluationOrder::from_usize(2),
                                            target_kind: ReactiveTerminalTargetKind::Labeled,
                                        },
                                        label: None,
                                        span: SPAN,
                                    },
                                    &alloc,
                                )),
                                ReactiveStatement::Terminal(ArenaBox::new_in(
                                    ReactiveTerminalStatement {
                                        terminal: ReactiveTerminal::Continue {
                                            target: if_label,
                                            id: EvaluationOrder::from_usize(3),
                                            target_kind: ReactiveTerminalTargetKind::Labeled,
                                        },
                                        label: None,
                                        span: SPAN,
                                    },
                                    &alloc,
                                )),
                            ],
                            &alloc,
                        ),
                        consequent_span: None,
                        alternate: None,
                        alternate_span: None,
                        id: EvaluationOrder::from_usize(1),
                    },
                    label: Some(ReactiveLabel { id: if_label, implicit: false }),
                    span: SPAN,
                },
                &alloc,
            ))],
            &alloc,
        );

        let rf = ReactiveFunction {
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
        };

        let mut scratch = ReactiveScratch::default();
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        let mut sink = ViolationSink::new("unit", VerifyFunctionScope::Outer, &mut seen, &mut out);
        verify_reactive_function(&rf, &env, ReactiveStage::default(), &mut scratch, &mut sink);

        let invariants: FxHashSet<&str> = out.iter().map(|v| v.invariant).collect();
        assert!(invariants.contains("E1a"), "expected E1a in {out:#?}");
        assert!(invariants.contains("E1b"), "expected E1b in {out:#?}");
    }

    #[test]
    fn verify_program_ast_detects_m35_unenclosed_optional_chain_and_promoted_name() {
        let allocator = Allocator::default();
        let mut program =
            Source::from_str("function f(a) { return a?.b; }", SourceType::tsx(), &allocator)
                .parse()
                .program;

        // Valid AST wrapped in ChainExpression passes.
        assert!(verify_program_ast(&program).is_empty());

        // Inject M35-class corruption: unwrap ChainExpression so optional StaticMemberExpression
        // sits directly in ReturnStatement.argument.
        let ast = AstBuilder::from_program(&allocator, &program);
        if let Statement::FunctionDeclaration(func) = &mut program.body[0]
            && let Some(body) = &mut func.body
            && let Statement::ReturnStatement(ret) = &mut body.statements[0]
            && let Some(arg) = &mut ret.argument
            && let Expression::ChainExpression(chain) = arg
        {
            let inner = match &chain.expression {
                oxc_ast::ast::ChainElement::StaticMemberExpression(member) => {
                    let obj = Expression::new_identifier(SPAN, "a", &ast);
                    let prop = IdentifierName::new(SPAN, member.property.name, &ast);
                    Expression::from(MemberExpression::new_static_member_expression(
                        SPAN, obj, prop, true, &ast,
                    ))
                }
                _ => panic!("expected static member in chain"),
            };
            *arg = inner;
        } else {
            panic!("unexpected parsed AST layout");
        }

        let violations = verify_program_ast(&program);
        assert!(
            violations.iter().any(|v| v.invariant == "AST_CHAIN"),
            "expected AST_CHAIN violation for unenclosed optional member, got: {violations:#?}"
        );

        // Also verify leaked promoted identifier `#t0` is detected.
        if let Statement::FunctionDeclaration(func) = &mut program.body[0]
            && let Some(body) = &mut func.body
            && let Statement::ReturnStatement(ret) = &mut body.statements[0]
        {
            ret.argument = Some(Expression::new_identifier(SPAN, "#t0", &ast));
        }
        let violations = verify_program_ast(&program);
        assert!(
            violations.iter().any(|v| v.invariant == "AST_PROMOTED_NAME"),
            "expected AST_PROMOTED_NAME violation, got: {violations:#?}"
        );
    }
}
