//! Structure-aware property-based testing, syntax-preserving fixture mutation,
//! Reactive Scope Plan Guidance, and workspace corpus sweeping for `oxc_react_compiler`.
//!
//! **Build profile note:** the workspace sets `[profile.release] panic = "abort"`,
//! which prevents `std::panic::catch_unwind` from catching compiler panics in
//! `--release` builds. Use `--profile coverage` (optimized with `panic = "unwind"`)
//! or default `dev` builds when running fuzz campaigns.

pub mod corpus;
pub mod generator;
pub mod ir_hook;
pub mod known_issues;
pub mod mutator;
pub mod oracle;
pub mod plan;
pub mod profiles;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use oxc_span::SourceType;
use oxc_tasks_common::project_root;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use rayon::prelude::*;

use crate::corpus::{CorpusFile, discover_corpus};
use crate::generator::{GeneratorConfig, GeneratorMode, GeneratorTemplate, ReactGenerator};
use crate::mutator::{LoadedFixture, MutatorConfig, load_fixtures, mutate_fixture, mutate_source};
use crate::oracle::{FailureBuckets, OracleConfig, OracleRunner};
use crate::plan::PlanCorpus;
use crate::profiles::FuzzProfile;

/// Default path to `oxc_react_compiler`'s fixture corpus.
pub fn default_fixtures_dir() -> PathBuf {
    project_root().join("crates/oxc_react_compiler/fixtures")
}

/// Campaign execution options shared across `pbt`, `mutate`, and `corpus` runners.
#[derive(Clone)]
pub struct CampaignConfig {
    pub seed: u64,
    pub count: usize,
    pub profiles: Vec<FuzzProfile>,
    pub plan_guided: bool,
    pub generator_mode: GeneratorMode,
    pub allow_known_hangs: bool,
    pub oracle: OracleConfig,
}

impl Default for CampaignConfig {
    fn default() -> Self {
        Self {
            seed: 2026,
            count: 200,
            profiles: FuzzProfile::ORTHOGONAL.to_vec(),
            plan_guided: false,
            generator_mode: GeneratorMode::Clean,
            allow_known_hangs: false,
            oracle: OracleConfig::default(),
        }
    }
}

/// Quantitative summary returned by every campaign runner.
#[derive(Debug, Clone)]
pub struct CampaignReport {
    pub mode_name: &'static str,
    pub seed: u64,
    pub inputs_tested: usize,
    pub syntax_valid_inputs: usize,
    pub orig_semantic_clean_inputs: usize,
    pub profile_runs: usize,
    pub rewritten_runs: usize,
    pub baselined_codegen_fps: usize,
    pub elapsed: Duration,
    pub plan_corpus: PlanCorpus,
    pub failures: FailureBuckets,
}

impl CampaignReport {
    /// Percentage of tested inputs that parsed with zero syntax errors (`0.0..=100.0`).
    #[expect(clippy::cast_precision_loss)]
    pub fn syntax_valid_percent(&self) -> f64 {
        if self.inputs_tested == 0 {
            return 100.0;
        }
        (self.syntax_valid_inputs as f64) * 100.0 / (self.inputs_tested as f64)
    }

    pub fn unique_plans(&self) -> usize {
        self.plan_corpus.unique_plans()
    }
}

/// Run a deterministic seeded structure-aware PBT campaign (`pbt_clean` or `adversarial`).
///
/// When `config.plan_guided` is `true`, uses [`PlanCorpus`] to adaptively weight
/// [`GeneratorTemplate`] selection and interleave syntax-preserving mutations of
/// rare/novel plan seeds so fuzzing prioritizes unseen reactive optimization plans.
pub fn run_pbt_campaign(config: &CampaignConfig) -> CampaignReport {
    let start = Instant::now();
    let generator = ReactGenerator::new(GeneratorConfig {
        mode: config.generator_mode,
        allow_known_hangs: config.allow_known_hangs,
    });
    let runner = OracleRunner::new(config.oracle.clone());
    let source_type = SourceType::tsx().with_module(true);

    if config.plan_guided {
        return run_plan_guided_pbt(config, &generator, &runner, source_type, start);
    }

    // Generate all inputs deterministically up-front, then execute profiles in parallel.
    let items: Vec<_> = (0..config.count)
        .map(|i| {
            let item_seed = config.seed.wrapping_add(u64::try_from(i).unwrap_or(0));
            let program = generator.generate(item_seed);
            (i, program)
        })
        .collect();

    let (syntax_valid, sem_clean, profile_runs, rewritten, baselined_fps, plan_corpus, failures) =
        items
            .into_par_iter()
            .map(|(i, prog)| {
                let mut local_plans = PlanCorpus::new(GeneratorTemplate::COUNT, 32);
                let mut local_failures = FailureBuckets::default();
                let mut local_runs = 0_usize;
                let mut local_rewrites = 0_usize;
                let mut local_fps = 0_usize;
                let mut valid = false;
                let mut clean = false;

                let label = format!("pbt_seed{}_case{i}_{}", config.seed, prog.template.as_str());
                for (p_idx, &profile) in config.profiles.iter().enumerate() {
                    let outcome =
                        runner.check(&prog.source, source_type, profile, &label, Some(prog.seed));
                    if p_idx == 0 {
                        valid = outcome.syntax_valid;
                        clean = outcome.orig_semantic_clean;
                    }
                    local_runs += 1;
                    if outcome.rewritten {
                        local_rewrites += 1;
                    }
                    local_fps += outcome.baselined_codegen_fps;
                    if let Some(fp) = outcome.plan_fingerprint {
                        local_plans.observe(fp, prog.template as usize, None);
                    }
                    for fail in outcome.failures {
                        local_failures.record(fail);
                    }
                }
                (
                    usize::from(valid),
                    usize::from(clean),
                    local_runs,
                    local_rewrites,
                    local_fps,
                    local_plans,
                    local_failures,
                )
            })
            .reduce(
                || {
                    (
                        0,
                        0,
                        0,
                        0,
                        0,
                        PlanCorpus::new(GeneratorTemplate::COUNT, 32),
                        FailureBuckets::default(),
                    )
                },
                |mut a, b| {
                    a.0 += b.0;
                    a.1 += b.1;
                    a.2 += b.2;
                    a.3 += b.3;
                    a.4 += b.4;
                    a.5.merge_counts(&b.5);
                    a.6.merge(b.6);
                    a
                },
            );

    CampaignReport {
        mode_name: match config.generator_mode {
            GeneratorMode::Clean => "pbt_clean",
            GeneratorMode::Adversarial => "pbt_adversarial",
        },
        seed: config.seed,
        inputs_tested: config.count,
        syntax_valid_inputs: syntax_valid,
        orig_semantic_clean_inputs: sem_clean,
        profile_runs,
        rewritten_runs: rewritten,
        baselined_codegen_fps: baselined_fps,
        elapsed: start.elapsed(),
        plan_corpus,
        failures,
    }
}

fn run_plan_guided_pbt(
    config: &CampaignConfig,
    generator: &ReactGenerator,
    runner: &OracleRunner,
    source_type: SourceType,
    start: Instant,
) -> CampaignReport {
    const BATCH_SIZE: usize = 8;

    let mut rng = StdRng::seed_from_u64(config.seed);
    let mut plan_corpus = PlanCorpus::new(GeneratorTemplate::COUNT, 256);
    let mut failures = FailureBuckets::default();
    let mut syntax_valid = 0_usize;
    let mut sem_clean = 0_usize;
    let mut profile_runs = 0_usize;
    let mut rewritten = 0_usize;
    let mut baselined_fps = 0_usize;

    let mutator_cfg = MutatorConfig {
        min_ops: 1,
        max_ops: 2,
        splice_probability: 0.0,
        allow_known_hangs: config.allow_known_hangs,
    };

    let mut idx = 0_usize;
    while idx < config.count {
        let batch_end = (idx + BATCH_SIZE).min(config.count);
        let mut batch = Vec::with_capacity(batch_end - idx);

        for i in idx..batch_end {
            let item_seed = config.seed.wrapping_add(u64::try_from(i).unwrap_or(0));

            // Warm up all template families round-robin in the first batch so every
            // structural family gets baseline plan observations before adaptive weighting.
            // Afterwards, 30% mutate a rare/novel plan seed and 70% synthesize from a
            // novelty-weighted template.
            let (template_id, source, label) = if i < GeneratorTemplate::COUNT {
                let tmpl = GeneratorTemplate::from_index(i);
                let prog = generator.generate_with_template(item_seed, tmpl);
                (
                    i,
                    prog.source,
                    format!("pbt_guided_seed{}_case{i}_{}", config.seed, tmpl.as_str()),
                )
            } else if plan_corpus.seed_count() >= 4 && rng.random_bool(0.30) {
                let sample = rng.random::<f64>();
                let seed_entry = plan_corpus.pick_rare_seed(sample).cloned();
                if let Some(entry) = seed_entry {
                    let mutated = mutate_source(&entry.source, source_type, &mut rng, mutator_cfg);
                    (
                        entry.template_id,
                        mutated.source,
                        format!("pbt_guided_seed{}_mut_case{i}", config.seed),
                    )
                } else {
                    let t_idx = plan_corpus.pick_template(rng.random::<f64>());
                    let tmpl = GeneratorTemplate::from_index(t_idx);
                    let prog = generator.generate_with_template(item_seed, tmpl);
                    (
                        t_idx,
                        prog.source,
                        format!("pbt_guided_seed{}_case{i}_{}", config.seed, tmpl.as_str()),
                    )
                }
            } else {
                let t_idx = plan_corpus.pick_template(rng.random::<f64>());
                let tmpl = GeneratorTemplate::from_index(t_idx);
                let prog = generator.generate_with_template(item_seed, tmpl);
                (
                    t_idx,
                    prog.source,
                    format!("pbt_guided_seed{}_case{i}_{}", config.seed, tmpl.as_str()),
                )
            };
            batch.push((item_seed, template_id, source, label));
        }

        // Evaluate the batch in parallel, then fold deterministically in batch order.
        let batch_results: Vec<_> = batch
            .into_par_iter()
            .map(|(item_seed, template_id, source, label)| {
                let outcomes: Vec<_> = config
                    .profiles
                    .iter()
                    .map(|&profile| {
                        runner.check(&source, source_type, profile, &label, Some(item_seed))
                    })
                    .collect();
                (template_id, source, outcomes)
            })
            .collect();

        for (template_id, source, outcomes) in batch_results {
            for (p_idx, outcome) in outcomes.into_iter().enumerate() {
                if p_idx == 0 {
                    if outcome.syntax_valid {
                        syntax_valid += 1;
                    }
                    if outcome.orig_semantic_clean {
                        sem_clean += 1;
                    }
                }
                profile_runs += 1;
                if outcome.rewritten {
                    rewritten += 1;
                }
                baselined_fps += outcome.baselined_codegen_fps;
                if let Some(fp) = outcome.plan_fingerprint {
                    let save_src = if p_idx == 0 { Some(source.as_str()) } else { None };
                    plan_corpus.observe(fp, template_id, save_src);
                }
                for fail in outcome.failures {
                    failures.record(fail);
                }
            }
        }

        idx = batch_end;
    }

    CampaignReport {
        mode_name: match config.generator_mode {
            GeneratorMode::Clean => "pbt_clean_plan_guided",
            GeneratorMode::Adversarial => "pbt_adversarial_plan_guided",
        },
        seed: config.seed,
        inputs_tested: config.count,
        syntax_valid_inputs: syntax_valid,
        orig_semantic_clean_inputs: sem_clean,
        profile_runs,
        rewritten_runs: rewritten,
        baselined_codegen_fps: baselined_fps,
        elapsed: start.elapsed(),
        plan_corpus,
        failures,
    }
}

/// Run a deterministic syntax-preserving fixture mutation campaign.
pub fn run_mutate_campaign(
    config: &CampaignConfig,
    fixtures_dir: &Path,
    fixture_load_limit: Option<usize>,
) -> CampaignReport {
    let fixtures = load_fixtures(fixtures_dir, config.allow_known_hangs, fixture_load_limit);
    run_mutate_campaign_with_fixtures(config, &fixtures)
}

/// Run fixture mutation against an already-loaded slice of [`LoadedFixture`]s.
pub fn run_mutate_campaign_with_fixtures(
    config: &CampaignConfig,
    fixtures: &[LoadedFixture],
) -> CampaignReport {
    let start = Instant::now();
    let runner = OracleRunner::new(config.oracle.clone());
    let mutator_cfg =
        MutatorConfig { allow_known_hangs: config.allow_known_hangs, ..MutatorConfig::default() };

    if fixtures.is_empty() {
        return CampaignReport {
            mode_name: "mutate",
            seed: config.seed,
            inputs_tested: 0,
            syntax_valid_inputs: 0,
            orig_semantic_clean_inputs: 0,
            profile_runs: 0,
            rewritten_runs: 0,
            baselined_codegen_fps: 0,
            elapsed: start.elapsed(),
            plan_corpus: PlanCorpus::new(1, 32),
            failures: FailureBuckets::default(),
        };
    }

    if config.plan_guided {
        return run_plan_guided_mutate(config, fixtures, &runner, mutator_cfg, start);
    }

    let mut rng = StdRng::seed_from_u64(config.seed);
    let mutants: Vec<_> = (0..config.count)
        .filter_map(|i| {
            let m = mutate_fixture(fixtures, &mut rng, mutator_cfg, i)?;
            Some((config.seed.wrapping_add(u64::try_from(i).unwrap_or(0)), m))
        })
        .collect();
    let inputs_tested = mutants.len();

    let (syntax_valid, sem_clean, profile_runs, rewritten, baselined_fps, plan_corpus, failures) =
        mutants
            .into_par_iter()
            .map(|(item_seed, mutant)| {
                let mut local_plans = PlanCorpus::new(1, 32);
                let mut local_failures = FailureBuckets::default();
                let mut local_runs = 0_usize;
                let mut local_rewrites = 0_usize;
                let mut local_fps = 0_usize;
                let mut valid = false;
                let mut clean = false;

                for (p_idx, &profile) in config.profiles.iter().enumerate() {
                    let outcome = runner.check(
                        &mutant.source,
                        mutant.source_type,
                        profile,
                        &mutant.label,
                        Some(item_seed),
                    );
                    if p_idx == 0 {
                        valid = outcome.syntax_valid;
                        clean = outcome.orig_semantic_clean;
                    }
                    local_runs += 1;
                    if outcome.rewritten {
                        local_rewrites += 1;
                    }
                    local_fps += outcome.baselined_codegen_fps;
                    if let Some(fp) = outcome.plan_fingerprint {
                        local_plans.observe(fp, 0, None);
                    }
                    for fail in outcome.failures {
                        local_failures.record(fail);
                    }
                }
                (
                    usize::from(valid),
                    usize::from(clean),
                    local_runs,
                    local_rewrites,
                    local_fps,
                    local_plans,
                    local_failures,
                )
            })
            .reduce(
                || (0, 0, 0, 0, 0, PlanCorpus::new(1, 32), FailureBuckets::default()),
                |mut a, b| {
                    a.0 += b.0;
                    a.1 += b.1;
                    a.2 += b.2;
                    a.3 += b.3;
                    a.4 += b.4;
                    a.5.merge_counts(&b.5);
                    a.6.merge(b.6);
                    a
                },
            );

    CampaignReport {
        mode_name: "mutate",
        seed: config.seed,
        inputs_tested,
        syntax_valid_inputs: syntax_valid,
        orig_semantic_clean_inputs: sem_clean,
        profile_runs,
        rewritten_runs: rewritten,
        baselined_codegen_fps: baselined_fps,
        elapsed: start.elapsed(),
        plan_corpus,
        failures,
    }
}

fn run_plan_guided_mutate(
    config: &CampaignConfig,
    fixtures: &[LoadedFixture],
    runner: &OracleRunner,
    mutator_cfg: MutatorConfig,
    start: Instant,
) -> CampaignReport {
    const BATCH_SIZE: usize = 8;

    let mut rng = StdRng::seed_from_u64(config.seed);
    let mut plan_corpus = PlanCorpus::new(1, 256);
    let mut failures = FailureBuckets::default();
    let mut syntax_valid = 0_usize;
    let mut sem_clean = 0_usize;
    let mut profile_runs = 0_usize;
    let mut rewritten = 0_usize;
    let mut baselined_fps = 0_usize;
    let mut inputs_tested = 0_usize;

    let default_st = SourceType::tsx().with_module(true);

    let mut idx = 0_usize;
    while idx < config.count {
        let batch_end = (idx + BATCH_SIZE).min(config.count);
        let mut batch = Vec::with_capacity(batch_end - idx);

        for i in idx..batch_end {
            let item_seed = config.seed.wrapping_add(u64::try_from(i).unwrap_or(0));
            let mutant = if plan_corpus.seed_count() >= 4 && rng.random_bool(0.35) {
                if let Some(rare) = plan_corpus.pick_rare_seed(rng.random::<f64>()).cloned() {
                    let mut m = mutate_source(&rare.source, default_st, &mut rng, mutator_cfg);
                    m.label = format!("mut_guided_rare_case{i}");
                    Some(m)
                } else {
                    mutate_fixture(fixtures, &mut rng, mutator_cfg, i)
                }
            } else {
                mutate_fixture(fixtures, &mut rng, mutator_cfg, i)
            };

            if let Some(mutant) = mutant {
                batch.push((item_seed, mutant));
            }
        }

        inputs_tested += batch.len();

        let batch_results: Vec<_> = batch
            .into_par_iter()
            .map(|(item_seed, mutant)| {
                let outcomes: Vec<_> = config
                    .profiles
                    .iter()
                    .map(|&profile| {
                        runner.check(
                            &mutant.source,
                            mutant.source_type,
                            profile,
                            &mutant.label,
                            Some(item_seed),
                        )
                    })
                    .collect();
                (mutant.source, outcomes)
            })
            .collect();

        for (source, outcomes) in batch_results {
            for (p_idx, outcome) in outcomes.into_iter().enumerate() {
                if p_idx == 0 {
                    if outcome.syntax_valid {
                        syntax_valid += 1;
                    }
                    if outcome.orig_semantic_clean {
                        sem_clean += 1;
                    }
                }
                profile_runs += 1;
                if outcome.rewritten {
                    rewritten += 1;
                }
                baselined_fps += outcome.baselined_codegen_fps;
                if let Some(fp) = outcome.plan_fingerprint {
                    let save_src = if p_idx == 0 && outcome.syntax_valid {
                        Some(source.as_str())
                    } else {
                        None
                    };
                    plan_corpus.observe(fp, 0, save_src);
                }
                for fail in outcome.failures {
                    failures.record(fail);
                }
            }
        }

        idx = batch_end;
    }

    CampaignReport {
        mode_name: "mutate_plan_guided",
        seed: config.seed,
        inputs_tested,
        syntax_valid_inputs: syntax_valid,
        orig_semantic_clean_inputs: sem_clean,
        profile_runs,
        rewritten_runs: rewritten,
        baselined_codegen_fps: baselined_fps,
        elapsed: start.elapsed(),
        plan_corpus,
        failures,
    }
}

/// Run a parallel workspace corpus sweep across orthogonal profiles.
pub fn run_corpus_campaign(
    config: &CampaignConfig,
    corpus_dir: &Path,
    max_files: Option<usize>,
) -> CampaignReport {
    let mut rng = StdRng::seed_from_u64(config.seed);
    let files = discover_corpus(
        corpus_dir,
        &project_root(),
        config.allow_known_hangs,
        max_files,
        Some(&mut rng),
    );
    run_corpus_campaign_with_files(config, &files)
}

/// Sweep a pre-loaded slice of [`CorpusFile`]s across `config.profiles`.
pub fn run_corpus_campaign_with_files(
    config: &CampaignConfig,
    files: &[CorpusFile],
) -> CampaignReport {
    let start = Instant::now();
    let runner = OracleRunner::new(config.oracle.clone());

    let (syntax_valid, sem_clean, profile_runs, rewritten, baselined_fps, plan_corpus, failures) =
        files
            .par_iter()
            .map(|file| {
                let mut local_plans = PlanCorpus::new(1, 32);
                let mut local_failures = FailureBuckets::default();
                let mut local_runs = 0_usize;
                let mut local_rewrites = 0_usize;
                let mut local_fps = 0_usize;
                let mut valid = false;
                let mut clean = false;

                for (p_idx, &profile) in config.profiles.iter().enumerate() {
                    let outcome =
                        runner.check(&file.source, file.source_type, profile, &file.rel_path, None);
                    if p_idx == 0 {
                        valid = outcome.syntax_valid;
                        clean = outcome.orig_semantic_clean;
                    }
                    local_runs += 1;
                    if outcome.rewritten {
                        local_rewrites += 1;
                    }
                    local_fps += outcome.baselined_codegen_fps;
                    if let Some(fp) = outcome.plan_fingerprint {
                        local_plans.observe(fp, 0, None);
                    }
                    for fail in outcome.failures {
                        local_failures.record(fail);
                    }
                }
                (
                    usize::from(valid),
                    usize::from(clean),
                    local_runs,
                    local_rewrites,
                    local_fps,
                    local_plans,
                    local_failures,
                )
            })
            .reduce(
                || (0, 0, 0, 0, 0, PlanCorpus::new(1, 32), FailureBuckets::default()),
                |mut a, b| {
                    a.0 += b.0;
                    a.1 += b.1;
                    a.2 += b.2;
                    a.3 += b.3;
                    a.4 += b.4;
                    a.5.merge_counts(&b.5);
                    a.6.merge(b.6);
                    a
                },
            );

    CampaignReport {
        mode_name: "corpus",
        seed: config.seed,
        inputs_tested: files.len(),
        syntax_valid_inputs: syntax_valid,
        orig_semantic_clean_inputs: sem_clean,
        profile_runs,
        rewritten_runs: rewritten,
        baselined_codegen_fps: baselined_fps,
        elapsed: start.elapsed(),
        plan_corpus,
        failures,
    }
}
