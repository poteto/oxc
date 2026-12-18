//! Fast deterministic CI smoke tests for `oxc_react_compiler_fuzz`.
//!
//! Covers:
//! - Deterministic structure-aware React TSX generation (`pbt_clean` + `adversarial`)
//! - Reactive Scope Plan Guidance fingerprinting and plan-guided discovery
//! - Syntax-preserving AST-span fixture mutation over `crates/oxc_react_compiler/fixtures/`
//! - Workspace corpus sweep across orthogonal compiler profiles
//! - Zero-FP oracle guarantees (`Codegen(orig_ast)` baseline, filtered `U_compiled \ U_orig`,
//!   panic catching/bucketing, and the `IrVerifierHook` extension boundary)

use std::sync::Arc;

use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_parser::Source;
use oxc_react_compiler::{CompilationMode, PluginOptions};
use oxc_semantic::Semantic;
use oxc_span::SourceType;
use oxc_tasks_common::project_root;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use rustc_hash::FxHashSet;

use oxc_react_compiler_fuzz::generator::{
    GeneratorConfig, GeneratorMode, GeneratorTemplate, ReactGenerator,
};
use oxc_react_compiler_fuzz::ir_hook::{IrVerificationFailure, IrVerifierHook};
use oxc_react_compiler_fuzz::known_issues::match_known_issue;
use oxc_react_compiler_fuzz::mutator::{MutatorConfig, load_fixtures, mutate_source};
use oxc_react_compiler_fuzz::oracle::{
    FailureSignature, OracleConfig, OracleFailure, OracleKind, OracleRunner,
};
use oxc_react_compiler_fuzz::profiles::FuzzProfile;
use oxc_react_compiler_fuzz::{
    CampaignConfig, default_fixtures_dir, run_corpus_campaign, run_mutate_campaign,
    run_pbt_campaign,
};

fn assert_no_unexpected_failures(failures: &[OracleFailure]) {
    let unexpected: Vec<_> = failures.iter().filter(|f| f.known_issue.is_none()).collect();
    assert!(unexpected.is_empty(), "unexpected failures: {unexpected:?}");
}

fn with_large_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked")
}

#[test]
fn generator_determinism_and_syntax_validity() {
    with_large_stack(|| {
        let clean_gen = ReactGenerator::new(GeneratorConfig {
            mode: GeneratorMode::Clean,
            allow_known_hangs: false,
        });
        let adv_gen = ReactGenerator::new(GeneratorConfig {
            mode: GeneratorMode::Adversarial,
            allow_known_hangs: false,
        });

        // Deterministic reproducibility across calls.
        for seed in [1_u64, 42, 1337, 2026] {
            let a = clean_gen.generate(seed);
            let b = clean_gen.generate(seed);
            assert_eq!(a.template, b.template);
            assert_eq!(a.source, b.source);
        }

        // Verify all 8 templates produce >=95% (expected ~100%) parse-valid TSX in both modes.
        let st = SourceType::tsx().with_module(true);

        let mut clean_valid = 0_usize;
        let clean_total = GeneratorTemplate::COUNT * 8;
        for (t_idx, &tmpl) in GeneratorTemplate::ALL.iter().enumerate() {
            for k in 0..8_u64 {
                let seed = 10_000 + (t_idx as u64) * 100 + k;
                let prog = clean_gen.generate_with_template(seed, tmpl);
                let alloc = Allocator::default();
                if Source::from_str(&prog.source, st, &alloc).parse().diagnostics.is_empty() {
                    clean_valid += 1;
                }
            }
        }
        assert!(
            clean_valid * 100 / clean_total >= 95,
            "expected >=95% clean syntax validity, got {clean_valid}/{clean_total}"
        );

        let mut adv_valid = 0_usize;
        let adv_total = GeneratorTemplate::COUNT * 5;
        for (t_idx, &tmpl) in GeneratorTemplate::ALL.iter().enumerate() {
            for k in 0..5_u64 {
                let seed = 20_000 + (t_idx as u64) * 100 + k;
                let prog = adv_gen.generate_with_template(seed, tmpl);
                let alloc = Allocator::default();
                if Source::from_str(&prog.source, st, &alloc).parse().diagnostics.is_empty() {
                    adv_valid += 1;
                }
            }
        }
        assert!(
            adv_valid * 100 / adv_total >= 95,
            "expected >=95% adversarial syntax validity, got {adv_valid}/{adv_total}"
        );
    });
}

#[test]
fn plan_guidance_fingerprints_and_discovery() {
    with_large_stack(|| {
        let runner = OracleRunner::default();
        let st = SourceType::tsx().with_module(true);

        // 1. Standard memoized component -> slots > 0, scope guards > 0.
        let basic = r#"
import { useState } from "react";
export function Basic({ a, b }: any) {
  const [count] = useState(0);
  const obj = { a, b, count };
  return <div data-o={obj}>{String(a)}</div>;
}
"#;
        let res = runner.check(basic, st, FuzzProfile::Default, "plan_basic", None);
        assert_no_unexpected_failures(&res.failures);
        let metrics = res.plan_metrics.expect("plan metrics");
        assert!(metrics.rewritten);
        assert!(metrics.cache_slots > 0, "expected memo cache slots > 0");
        assert!(metrics.scope_guards > 0, "expected reactive scope guards > 0");

        // 2. Early-returning component inside a reactive scope -> detects `react.early_return_sentinel`.
        let early_ret = r"
export function EarlyReturn(props: any) {
  const x: any[] = [];
  if (props.cond) {
    x.push(props.a);
    return <span>{x}</span>;
  }
  x.push(props.b);
  return <div>{x}</div>;
}
";
        let early_res = runner.check(early_ret, st, FuzzProfile::Default, "plan_early_ret", None);
        assert_no_unexpected_failures(&early_res.failures);
        let early_metrics = early_res.plan_metrics.expect("early return metrics");
        assert!(early_metrics.rewritten);
        assert!(
            early_metrics.has_early_return_sentinel,
            "expected early_return_sentinel to be fingerprinted"
        );

        // 3. Outlined callback & JSX -> detects outlined helper function `_temp*` / `_Temp*`.
        let outlined_fn = r"
export function OutlinedFn({ items }: any) {
  const mapped = items.map((x: any) => x + 1);
  return <div>{mapped}</div>;
}
";
        let out_fn_res =
            runner.check(outlined_fn, st, FuzzProfile::Default, "plan_outlined_fn", None);
        assert_no_unexpected_failures(&out_fn_res.failures);
        let out_fn_metrics = out_fn_res.plan_metrics.expect("function outlining metrics");
        assert!(out_fn_metrics.rewritten);
        assert!(
            out_fn_metrics.outlined_helpers > 0,
            "expected outlined helper count > 0 for callback outlining"
        );

        let outlined_jsx = r"
function Row({ tag, children }: any) {
  return <li><span>{tag}</span>{children}</li>;
}
function Cell({ item }: any) {
  return <em>{item}</em>;
}
export function OutlinedJsx({ items, tag }: any) {
  const mapped = items.map((item: any, idx: number) => (
    <Row key={idx} tag={tag}><Cell item={item} /></Row>
  ));
  return <ul>{mapped}</ul>;
}
";
        let out_jsx_res =
            runner.check(outlined_jsx, st, FuzzProfile::Outlining, "plan_outlined_jsx", None);
        assert_no_unexpected_failures(&out_jsx_res.failures);
        let out_jsx_metrics = out_jsx_res.plan_metrics.expect("jsx outlining metrics");
        assert!(out_jsx_metrics.rewritten);
        assert!(
            out_jsx_metrics.outlined_helpers > 0,
            "expected outlined helper count > 0 for JSX outlining"
        );

        // 4. Rules-of-Hooks bailout -> records non-zero bailout category mask.
        let bailout = r#"
import { useState } from "react";
export function BadHooks({ cond }: any) {
  if (cond) {
    const [x] = useState(0);
    return <div>{x}</div>;
  }
  return <div />;
}
"#;
        let bail_res = runner.check(bailout, st, FuzzProfile::Default, "plan_bailout", None);
        let bail_metrics = bail_res.plan_metrics.expect("bailout metrics");
        assert_ne!(bail_metrics.bailout_mask, 0, "expected bailout category bitmask");

        // 5. Plan-guided PBT discovers diverse compilation plans with zero unexpected failures.
        let guided = run_pbt_campaign(&CampaignConfig {
            seed: 2026,
            count: 24,
            profiles: vec![FuzzProfile::Default, FuzzProfile::Outlining],
            plan_guided: true,
            generator_mode: GeneratorMode::Clean,
            allow_known_hangs: false,
            oracle: OracleConfig::default(),
        });
        assert!(
            guided.syntax_valid_percent() >= 95.0,
            "plan-guided syntax validity too low: {:.1}%",
            guided.syntax_valid_percent()
        );
        assert!(
            guided.unique_plans() >= 8,
            "expected >=8 distinct compilation plans, got {}",
            guided.unique_plans()
        );
        assert!(
            guided.plan_corpus.early_return_plans() >= 1,
            "expected at least one early-return compilation plan"
        );
        assert!(
            guided.plan_corpus.outlined_plans() >= 1,
            "expected at least one outlined compilation plan"
        );
        assert_eq!(
            guided.failures.unexpected_hit_count(),
            0,
            "unexpected plan-guided PBT failures: {:?}",
            guided.failures.unexpected_buckets()
        );
    });
}

#[test]
fn pbt_clean_and_adversarial_smoke_across_orthogonal_profiles() {
    with_large_stack(|| {
        let profiles = FuzzProfile::ALL.to_vec();

        let clean_report = run_pbt_campaign(&CampaignConfig {
            seed: 2026,
            count: 16,
            profiles: profiles.clone(),
            plan_guided: false,
            generator_mode: GeneratorMode::Clean,
            allow_known_hangs: false,
            oracle: OracleConfig::default(),
        });
        assert!(
            clean_report.syntax_valid_percent() >= 95.0,
            "clean PBT syntax validity {:.1}% < 95%",
            clean_report.syntax_valid_percent()
        );
        assert!(clean_report.rewritten_runs > 0, "expected compiled rewrites");
        assert!(
            clean_report.unique_plans() >= 6,
            "expected >=6 unique plans, got {}",
            clean_report.unique_plans()
        );
        assert_eq!(
            clean_report.failures.unexpected_hit_count(),
            0,
            "unexpected clean PBT failures: {:?}",
            clean_report.failures.unexpected_buckets()
        );

        let adv_report = run_pbt_campaign(&CampaignConfig {
            seed: 1337,
            count: 12,
            profiles,
            plan_guided: false,
            generator_mode: GeneratorMode::Adversarial,
            allow_known_hangs: false,
            oracle: OracleConfig::default(),
        });
        assert!(
            adv_report.syntax_valid_percent() >= 95.0,
            "adversarial PBT syntax validity {:.1}% < 95%",
            adv_report.syntax_valid_percent()
        );
        assert_eq!(
            adv_report.failures.unexpected_hit_count(),
            0,
            "unexpected adversarial PBT failures: {:?}",
            adv_report.failures.unexpected_buckets()
        );
    });
}

#[test]
fn fixture_mutator_smoke_and_syntax_preservation() {
    with_large_stack(|| {
        let fixtures_dir = default_fixtures_dir();
        let fixtures = load_fixtures(&fixtures_dir, false, Some(60));
        assert!(
            fixtures.len() >= 40,
            "expected >=40 parse-valid fixtures under {}, found {}",
            fixtures_dir.display(),
            fixtures.len()
        );

        // Quick direct mutator operator check.
        let mut rng = StdRng::seed_from_u64(99);
        let sample = r#"
import { useMemo } from "react";
export function Comp(props: any) {
  const x = useMemo(() => props.a.b, [props]);
  if (props.cond) {
    return <div>{x}</div>;
  } else {
    return <span>{props.fallback ? x : 0}</span>;
  }
}
"#;
        let mutated = mutate_source(
            sample,
            SourceType::tsx().with_module(true),
            &mut rng,
            MutatorConfig::default(),
        );
        assert!(!mutated.ops.is_empty(), "expected at least one AST mutation op");
        assert_ne!(mutated.source, sample, "expected source to be mutated");

        // Run a deterministic plan-guided fixture mutation campaign across orthogonal profiles.
        let report = run_mutate_campaign(
            &CampaignConfig {
                seed: 777,
                count: 16,
                profiles: FuzzProfile::ORTHOGONAL.to_vec(),
                plan_guided: true,
                generator_mode: GeneratorMode::Clean,
                allow_known_hangs: false,
                oracle: OracleConfig::default().with_compilation_mode(Some(CompilationMode::All)),
            },
            &fixtures_dir,
            Some(80),
        );
        assert!(
            report.syntax_valid_percent() >= 85.0,
            "mutator syntax validity {:.1}% < 85%",
            report.syntax_valid_percent()
        );
        assert!(report.rewritten_runs > 0, "expected compiled rewrites in mutation smoke");
        assert!(
            report.unique_plans() >= 4,
            "expected >=4 unique plans from fixture mutation, got {}",
            report.unique_plans()
        );
        assert_eq!(
            report.failures.unexpected_hit_count(),
            0,
            "unexpected mutation failures: {:?}",
            report.failures.unexpected_buckets()
        );
    });
}

#[test]
fn workspace_corpus_smoke_orthogonal_profiles() {
    with_large_stack(|| {
        let fixtures_dir = default_fixtures_dir();
        let report = run_corpus_campaign(
            &CampaignConfig {
                seed: 4242,
                count: 24,
                profiles: FuzzProfile::ALL.to_vec(),
                plan_guided: false,
                generator_mode: GeneratorMode::Clean,
                allow_known_hangs: false,
                oracle: OracleConfig::default(),
            },
            &fixtures_dir,
            Some(24),
        );
        assert_eq!(report.inputs_tested, 24);
        assert!(report.rewritten_runs > 0);
        assert_eq!(
            report.failures.unexpected_hit_count(),
            0,
            "unexpected corpus failures on fixtures: {:?}",
            report.failures.unexpected_buckets()
        );

        // Also sweep a small deterministic sample from across the wider workspace.
        let repo_report = run_corpus_campaign(
            &CampaignConfig {
                seed: 31415,
                count: 16,
                profiles: vec![
                    FuzzProfile::Default,
                    FuzzProfile::Outlining,
                    FuzzProfile::Lint,
                    FuzzProfile::Experimental,
                ],
                plan_guided: false,
                generator_mode: GeneratorMode::Clean,
                allow_known_hangs: false,
                oracle: OracleConfig::default(),
            },
            &project_root().join("crates/oxc_semantic/tests/fixtures"),
            Some(16),
        );
        assert!(repo_report.inputs_tested > 0);
        assert_eq!(
            repo_report.failures.unexpected_hit_count(),
            0,
            "unexpected wider corpus failures: {:?}",
            repo_report.failures.unexpected_buckets()
        );
    });
}

struct MockIrVerifier;

impl IrVerifierHook for MockIrVerifier {
    fn name(&self) -> &'static str {
        "mock_pr1_verifier"
    }

    fn verify_ir<'a>(
        &self,
        _program: &Program<'a>,
        _semantic: &Semantic<'_>,
        _allocator: &'a Allocator,
        _options: &PluginOptions,
    ) -> Result<(), Vec<IrVerificationFailure>> {
        Err(vec![IrVerificationFailure {
            pass_name: "prune_unused_labels_hir".to_owned(),
            scope: "outer".to_owned(),
            invariant_id: "B3a".to_owned(),
            message: "stale predecessor key in phi.operands".to_owned(),
        }])
    }
}

struct PanickingIrVerifier;

impl IrVerifierHook for PanickingIrVerifier {
    fn name(&self) -> &'static str {
        "panicking_mock_verifier"
    }

    fn verify_ir<'a>(
        &self,
        _program: &Program<'a>,
        _semantic: &Semantic<'_>,
        _allocator: &'a Allocator,
        _options: &PluginOptions,
    ) -> Result<(), Vec<IrVerificationFailure>> {
        panic!("simulated verifier panic for oracle test");
    }
}

#[test]
fn oracles_zero_fp_and_true_positive_self_tests() {
    with_large_stack(|| {
        let runner = OracleRunner::default();
        let st = SourceType::tsx().with_module(true);

        // 1. Zero-FP Codegen(orig_ast) baseline: pre-existing oxc_codegen bug `(type) as unknown;`
        // must NOT be falsely blamed on `oxc_react_compiler`.
        let codegen_fp_case = r"
export function Component(props: any) {
  const type = props.x;
  (type) as unknown;
  return <div>{type}</div>;
}
";
        let fp_res = runner.check(codegen_fp_case, st, FuzzProfile::Default, "codegen_fp", None);
        assert!(
            fp_res.failures.iter().all(|f| f.signature.oracle_kind != OracleKind::ReparseError),
            "Codegen(orig_ast) baseline failed to suppress pre-existing codegen printer bug: {:?}",
            fp_res.failures
        );

        // 2. Zero-FP synthesized globals: Symbol.for / undefined introduced by compiler must not trigger.
        let synth_globals = r"
export function GlobalsOk({ x = 1 }: any) {
  const box = { v: x };
  return <div>{box.v}</div>;
}
";
        let g_res = runner.check(synth_globals, st, FuzzProfile::Default, "synth_globals", None);
        assert!(g_res.rewritten);
        assert!(
            g_res.failures.is_empty(),
            "unexpected FP on synthesized globals: {:?}",
            g_res.failures
        );

        // 3. SSR object method regression (formerly Bug 6) compiles cleanly, and panic
        //    catching + bucketing works via `catch_unwind`.
        let ssr_method = r"
export function SsrMethod() {
  const o = { m() { return 1; } };
  return <div>{o.m()}</div>;
}
";
        let ssr_method_res = runner.check(ssr_method, st, FuzzProfile::Ssr, "ssr_method", None);
        assert!(ssr_method_res.rewritten);
        assert!(
            ssr_method_res.failures.is_empty(),
            "expected SSR object method to compile cleanly, got: {:?}",
            ssr_method_res.failures
        );

        let panic_runner = OracleRunner::new(
            OracleConfig::default().with_ir_verifier(Arc::new(PanickingIrVerifier)),
        );
        let panic_res = panic_runner.check(synth_globals, st, FuzzProfile::Default, "panic", None);
        assert!(
            panic_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::Panic
                    && f.signature.message.contains("simulated verifier panic for oracle test")
                    && f.known_issue.is_none()
            }),
            "expected caught panic bucketed as unexpected, got: {:?}",
            panic_res.failures
        );

        // 4. Inline reassignment with a promoted temporary (formerly Bug 3) now compiles
        // cleanly with zero newly unresolved references.
        let bug3_repro = r"
export function InlineAssign({ pos }: any) {
  let start;
  const obj = {
    start: (start = pos + 1),
    range: [start],
  };
  return <div data={obj} />;
}
";
        let bug3_res = runner.check(bug3_repro, st, FuzzProfile::Default, "bug3", None);
        assert!(bug3_res.rewritten, "expected InlineAssign to be compiled");
        assert!(
            bug3_res.failures.is_empty(),
            "expected fixed Bug 3 repro to have zero failures, got: {:?}",
            bug3_res.failures
        );

        // 5. True-positive SemanticError detection (known Bug 10 gating TS overloads).
        let bug10_repro = r"
export function Overloaded(props: { a: string }): any;
export function Overloaded(props: { a: number }): any;
export function Overloaded(props: { a: string | number }) {
  return <div>{props.a}</div>;
}
";
        let bug10_res = runner.check(bug10_repro, st, FuzzProfile::Gating, "bug10", None);
        assert!(
            bug10_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::SemanticError
                    && f.known_issue == Some("KNOWN-BUG-10-gating-duplicate-const-decl")
            }),
            "expected Bug 10 duplicate const semantic error, got: {:?}",
            bug10_res.failures
        );

        // 6. True-positive newly-discovered bug detection (NOT allowlisted -> `known_issue: None`):
        // dead outer `let` before `try { x = ... } catch { x = ... }` emits block-scoped `let x`
        // inside `try`, leaving `x` undeclared in `catch`.
        let try_catch_bug = r"
export function TryCatchUndeclared(props: any) {
  let parsed: any = null;
  try {
    parsed = JSON.stringify(props.a);
  } catch (err) {
    parsed = String(err);
  }
  return <div>{props.a}</div>;
}
";
        let tc_res = runner.check(try_catch_bug, st, FuzzProfile::Default, "try_catch_bug", None);
        assert!(
            tc_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::NewlyUnresolvedReference
                    && f.signature.message.contains("parsed")
                    && f.known_issue.is_none()
            }),
            "expected unexpected NewlyUnresolvedReference for try/catch bug, got: {:?}",
            tc_res.failures
        );

        // 7. `IrVerifierHook` extension boundary test.
        let ir_runner =
            OracleRunner::new(OracleConfig::default().with_ir_verifier(Arc::new(MockIrVerifier)));
        let ir_res = ir_runner.check(synth_globals, st, FuzzProfile::Default, "ir_hook", None);
        assert!(
            ir_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::IrVerification
                    && f.signature.message.contains("prune_unused_labels_hir:B3a")
                    && f.known_issue.is_none()
            }),
            "expected unlisted IrVerifierHook failure to be captured as unexpected, got: {:?}",
            ir_res.failures
        );

        // 8. Known-issue matcher precision: Bug 7 must NOT mask non-setter identifiers containing
        //    `set` (like `offset`, `dataset`, `Settings`) under SSR, and Bug 11 must NOT mask
        //    unresolved identifiers/types that are not declared function generic type parameters.
        for non_setter in ["offset", "dataset", "Settings"] {
            let ssr_try_catch = format!(
                r"
export function TryCatchSsr(props: any) {{
  let {non_setter}: any = null;
  try {{
    {non_setter} = JSON.stringify(props.a);
  }} catch (err) {{
    {non_setter} = String(err);
  }}
  return <div>{{props.a}}</div>;
}}
"
            );
            let ssr_res =
                runner.check(&ssr_try_catch, st, FuzzProfile::Ssr, "ssr_non_setter_bug", None);
            assert!(
                ssr_res.failures.iter().any(|f| {
                    f.signature.oracle_kind == OracleKind::NewlyUnresolvedReference
                        && f.signature.message.contains(non_setter)
                        && f.known_issue.is_none()
                }),
                "Bug 7 rule must not mask `{non_setter}` under SSR, got: {:?}",
                ssr_res.failures
            );
        }

        // Genuine SSR dropped state setter still matches KNOWN-BUG-7.
        let bug7_repro = r#"
import { useState } from "react";
export function SsrSetter(props: any) {
  const [val, setVal] = useState(0);
  if (props.cond) {
    setVal(props.a);
  }
  return <div>{val}</div>;
}
"#;
        let bug7_res = runner.check(bug7_repro, st, FuzzProfile::Ssr, "ssr_bug7", None);
        assert!(
            bug7_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::NewlyUnresolvedReference
                    && f.known_issue == Some("KNOWN-BUG-7-ssr-dropped-state-setter")
            }),
            "expected genuine SSR dropped state setter to match KNOWN-BUG-7, got: {:?}",
            bug7_res.failures
        );

        // Genuine leaked generic `<T>` parameter under Gating still matches KNOWN-BUG-11.
        let bug11_repro = r"
export function GenericGated<T>({ item }: { item: T }) {
  return <div>{String(item)}</div>;
}
";
        let bug11_res = runner.check(bug11_repro, st, FuzzProfile::Gating, "gating_bug11", None);
        assert!(
            bug11_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::NewlyUnresolvedTypeReference
                    && f.signature.message == "unresolved type ref(s): T"
                    && f.known_issue == Some("KNOWN-BUG-11-gating-dropped-generic-type-params")
            }),
            "expected leaked generic <T> under Gating to match KNOWN-BUG-11, got: {:?}",
            bug11_res.failures
        );

        // Unrelated unresolved value ref under Gating is unexpected (not masked by KNOWN-BUG-11).
        let gating_val_res =
            runner.check(try_catch_bug, st, FuzzProfile::Gating, "gating_unrelated_val", None);
        assert!(
            gating_val_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::NewlyUnresolvedReference
                    && f.signature.message.contains("parsed")
                    && f.known_issue.is_none()
            }),
            "expected unrelated value ref under Gating to be unexpected, got: {:?}",
            gating_val_res.failures
        );

        // Unrelated unresolved type ref under Gating (not a declared function type parameter)
        // must NOT match KNOWN-BUG-11.
        let declared_t: FxHashSet<String> = std::iter::once("T".to_owned()).collect();
        let unrelated_type_sig = FailureSignature {
            profile: FuzzProfile::Gating,
            oracle_kind: OracleKind::NewlyUnresolvedTypeReference,
            message: "unresolved type ref(s): MissingLocalType".to_owned(),
        };
        assert_eq!(match_known_issue(&unrelated_type_sig, &declared_t), None);
        let mixed_type_sig = FailureSignature {
            profile: FuzzProfile::Gating,
            oracle_kind: OracleKind::NewlyUnresolvedTypeReference,
            message: "unresolved type ref(s): MissingLocalType, T".to_owned(),
        };
        assert_eq!(match_known_issue(&mixed_type_sig, &declared_t), None);
        let valid_t_sig = FailureSignature {
            profile: FuzzProfile::Gating,
            oracle_kind: OracleKind::NewlyUnresolvedTypeReference,
            message: "unresolved type ref(s): T".to_owned(),
        };
        assert_eq!(
            match_known_issue(&valid_t_sig, &declared_t),
            Some("KNOWN-BUG-11-gating-dropped-generic-type-params")
        );
    });
}

#[cfg(feature = "verify_ir")]
#[test]
fn verify_ir_end_to_end_catches_real_violations() {
    use oxc_react_compiler_fuzz::ir_hook::{OxcIrVerifier, default_ir_verifier};

    with_large_stack(|| {
        let default_hook = default_ir_verifier().expect("verify_ir feature enables default hook");
        assert_eq!(default_hook.name(), "oxc_react_compiler::verify_ir");

        let runner = OracleRunner::default();
        let full_runner = OracleRunner::new(
            OracleConfig::default().with_ir_verifier(Arc::new(OxcIrVerifier::full())),
        );
        let st = SourceType::tsx().with_module(true);

        // 1. Clean component passes both selective and full per-pass IR verification + AST check.
        let clean_src = r"
export function Clean({ items, prefix, onSelect }: any) {
  const filtered: any[] = [];
  for (let i = 0; i < items.length; i++) {
    const label = items[i]?.name ?? prefix;
    if (label) {
      filtered.push(label);
    }
  }
  return <button onClick={() => onSelect(filtered.length)}>{filtered.join(',')}</button>;
}
";
        let clean_sel = runner.check(clean_src, st, FuzzProfile::Default, "verify_clean_sel", None);
        assert!(clean_sel.rewritten);
        assert!(
            clean_sel.failures.is_empty(),
            "expected zero IR violations on clean component (selective), got: {:?}",
            clean_sel.failures
        );
        let clean_full =
            full_runner.check(clean_src, st, FuzzProfile::Default, "verify_clean_full", None);
        assert!(clean_full.rewritten);
        assert!(
            clean_full.failures.is_empty(),
            "expected zero IR violations on clean component (full), got: {:?}",
            clean_full.failures
        );

        // 2. Fixed Bug C1 (`prune_unused_labels_hir` phi operand key rewrite): now passes
        // IR verification cleanly in both compile (`Default`) and read-only lint (`Lint`) profiles.
        let c1_src = r"
export function LabeledPhi({ cond, a, b }: any) {
  let x = 0;
  if (cond) {
    lbl: {
      x = a;
    }
  } else {
    x = b;
  }
  return <div>{x}</div>;
}
";
        for profile in [FuzzProfile::Default, FuzzProfile::Lint] {
            let c1_res = runner.check(c1_src, st, profile, "verify_c1", None);
            assert!(
                c1_res.failures.is_empty(),
                "expected zero IR violations after C1 fix under {profile:?}, got: {:?}",
                c1_res.failures
            );
        }

        // 3. Real Bug D2 (`optimize_for_ssr` dangling dispatch capture B4d) caught under SSR.
        let d2_src = r#"
import { useReducer } from "react";
export function SsrReducer() {
  const [state, dispatch] = useReducer((_: any, next: any) => next, 0);
  const onChange = (e: any) => dispatch(e.target.value);
  return <input value={state} onChange={onChange} />;
}
"#;
        let d2_res = runner.check(d2_src, st, FuzzProfile::Ssr, "verify_d2", None);
        assert!(
            d2_res.failures.iter().any(|f| {
                f.signature.oracle_kind == OracleKind::IrVerification
                    && f.signature.message == "13_optimize_for_ssr:B4d (outer)"
                    && f.known_issue == Some("KNOWN-IR-ssr-dangling-setter-or-dispatch")
            }),
            "expected real D2 B4d IR violation under SSR, got: {:?}",
            d2_res.failures
        );
    });
}

#[test]
#[ignore = "extended multi-profile fuzz sweep; run with `-- --ignored`"]
fn extended_fuzz_sweep_across_all_profiles() {
    with_large_stack(|| {
        let fixtures_dir = default_fixtures_dir();
        let pbt = run_pbt_campaign(&CampaignConfig {
            seed: 2026,
            count: 100,
            profiles: FuzzProfile::ALL.to_vec(),
            plan_guided: true,
            generator_mode: GeneratorMode::Clean,
            allow_known_hangs: false,
            oracle: OracleConfig::default(),
        });
        assert_eq!(
            pbt.failures.unexpected_hit_count(),
            0,
            "{:?}",
            pbt.failures.unexpected_buckets()
        );

        let mutate = run_mutate_campaign(
            &CampaignConfig {
                seed: 777,
                count: 100,
                profiles: FuzzProfile::ORTHOGONAL.to_vec(),
                plan_guided: true,
                generator_mode: GeneratorMode::Clean,
                allow_known_hangs: false,
                oracle: OracleConfig::default().with_compilation_mode(Some(CompilationMode::All)),
            },
            &fixtures_dir,
            None,
        );
        assert_eq!(
            mutate.failures.unexpected_hit_count(),
            0,
            "{:?}",
            mutate.failures.unexpected_buckets()
        );

        let corpus = run_corpus_campaign(
            &CampaignConfig {
                seed: 4242,
                count: 200,
                profiles: FuzzProfile::ALL.to_vec(),
                plan_guided: false,
                generator_mode: GeneratorMode::Clean,
                allow_known_hangs: false,
                oracle: OracleConfig::default(),
            },
            &fixtures_dir,
            Some(200),
        );
        assert_eq!(
            corpus.failures.unexpected_hit_count(),
            0,
            "{:?}",
            corpus.failures.unexpected_buckets()
        );
    });
}
