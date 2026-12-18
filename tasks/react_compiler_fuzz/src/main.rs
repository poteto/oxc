#![expect(clippy::print_stdout, clippy::print_stderr)]

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;

use cow_utils::CowUtils as _;
use oxc_react_compiler::CompilationMode;
use oxc_tasks_common::project_root;
use pico_args::Arguments;
use rayon::ThreadPoolBuilder;

use oxc_react_compiler_fuzz::generator::GeneratorMode;
use oxc_react_compiler_fuzz::oracle::OracleConfig;
use oxc_react_compiler_fuzz::profiles::FuzzProfile;
use oxc_react_compiler_fuzz::{
    CampaignConfig, CampaignReport, default_fixtures_dir, run_corpus_campaign, run_mutate_campaign,
    run_pbt_campaign,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliMode {
    Pbt,
    Mutate,
    Corpus,
}

fn print_help() {
    println!(
        "\
oxc_react_compiler_fuzz — structure-aware PBT, fixture mutation, and corpus sweeps for oxc_react_compiler

USAGE:
  cargo run --profile coverage -p oxc_react_compiler_fuzz -- [OPTIONS]

NOTE:
  The workspace sets `[profile.release] panic = \"abort\"`, which disables
  `catch_unwind` panic catching under `--release`. Use `--profile coverage`
  (optimized with unwinding) or default dev builds for fuzz campaigns.

OPTIONS:
  --mode <pbt|mutate|corpus>     Campaign mode (default: pbt)
  --seed <u64>                   Deterministic RNG seed (default: 2026)
  --count <usize>                Number of inputs to generate/mutate/sample (default: 200; 0 = all corpus files)
  --profile <list>               Profile(s): default, all_client, lint, ssr, gating, hook_guards,
                                 outlining, experimental, orthogonal, all (comma-separated; default: orthogonal)
  --plan-guided                  Enable Reactive Scope Plan Guidance (pbt and mutate modes)
  --adversarial                  Use adversarial generator mode instead of pbt_clean
  --compilation-mode <infer|all> Override CompilationMode across profiles (default: infer)
  --corpus-dir <path>            Directory to sweep in corpus mode (default: workspace root)
  --fixtures-dir <path>          Fixtures directory in mutate mode (default: crates/oxc_react_compiler/fixtures)
  --threads <usize>              Rayon worker thread count (default: available parallelism)
  --max-repros <usize>           Maximum failure repros printed per category (default: 5)
  --strict                       Exit non-zero on known HEAD bugs too, not only unexpected bugs
  --allow-known-hangs            Disable guards for known HEAD hang/stack-overflow bugs (Bugs 1 & 2)
  -h, --help                     Show this help message"
    );
}

fn main() -> ExitCode {
    match run_cli() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_cli() -> Result<ExitCode, String> {
    let mut args = Arguments::from_env();
    if args.contains(["-h", "--help"]) {
        print_help();
        return Ok(ExitCode::SUCCESS);
    }

    let mode_str: String = args
        .opt_value_from_str("--mode")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| "pbt".to_owned());
    let mode = match mode_str.cow_to_ascii_lowercase().as_ref() {
        "pbt" => CliMode::Pbt,
        "mutate" => CliMode::Mutate,
        "corpus" => CliMode::Corpus,
        other => return Err(format!("unknown --mode `{other}` (expected pbt, mutate, or corpus)")),
    };

    let seed: u64 = args.opt_value_from_str("--seed").map_err(|e| e.to_string())?.unwrap_or(2026);
    let count: usize =
        args.opt_value_from_str("--count").map_err(|e| e.to_string())?.unwrap_or(200);
    let profile_spec: String = args
        .opt_value_from_str("--profile")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| "orthogonal".to_owned());
    let profiles = FuzzProfile::parse_list(&profile_spec)?;

    let plan_guided = args.contains("--plan-guided");
    let adversarial = args.contains("--adversarial");
    let strict = args.contains("--strict");
    let allow_known_hangs = args.contains("--allow-known-hangs");

    let compilation_mode_override: Option<CompilationMode> = args
        .opt_value_from_str::<_, String>("--compilation-mode")
        .map_err(|e| e.to_string())?
        .map(|s| match s.cow_to_ascii_lowercase().as_ref() {
            "infer" => Ok(CompilationMode::Infer),
            "all" => Ok(CompilationMode::All),
            "annotation" => Ok(CompilationMode::Annotation),
            "syntax" => Ok(CompilationMode::Syntax),
            other => Err(format!("unknown --compilation-mode `{other}`")),
        })
        .transpose()?;

    let corpus_dir: PathBuf = args
        .opt_value_from_str("--corpus-dir")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(project_root);
    let fixtures_dir: PathBuf = args
        .opt_value_from_str("--fixtures-dir")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(default_fixtures_dir);
    let threads: usize = args
        .opt_value_from_str("--threads")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, NonZeroUsize::get));
    let max_repros: usize =
        args.opt_value_from_str("--max-repros").map_err(|e| e.to_string())?.unwrap_or(5);

    let remaining = args.finish();
    if !remaining.is_empty() {
        return Err(format!("unrecognized arguments: {remaining:?}"));
    }

    if cfg!(panic = "abort") {
        eprintln!(
            "warning: built with panic = \"abort\" (e.g. --release); compiler panics will abort the process instead of being caught by the oracle. Use `--profile coverage` for optimized runs with panic catching."
        );
    }

    // Use 16 MiB worker stacks (matching `crates/oxc_react_compiler/tests/snapshot.rs`).
    ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .stack_size(16 * 1024 * 1024)
        .build_global()
        .map_err(|e| format!("failed to initialize rayon thread pool: {e}"))?;

    let config = CampaignConfig {
        seed,
        count,
        profiles,
        plan_guided,
        generator_mode: if adversarial { GeneratorMode::Adversarial } else { GeneratorMode::Clean },
        allow_known_hangs,
        oracle: OracleConfig::default().with_compilation_mode(compilation_mode_override),
    };

    let report = match mode {
        CliMode::Pbt => run_pbt_campaign(&config),
        CliMode::Mutate => run_mutate_campaign(&config, &fixtures_dir, None),
        CliMode::Corpus => {
            let max_files = if count == 0 { None } else { Some(count) };
            run_corpus_campaign(&config, &corpus_dir, max_files)
        }
    };

    print_report(&report, max_repros);

    let unexpected = report.failures.unexpected_hit_count();
    let known = report.failures.known_hit_count();
    if unexpected > 0 || (strict && known > 0) {
        Ok(ExitCode::FAILURE)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn print_report(report: &CampaignReport, max_repros: usize) {
    let secs = report.elapsed.as_secs_f64().max(1e-6);
    #[expect(clippy::cast_precision_loss)]
    let runs_per_sec = (report.profile_runs as f64) / secs;

    println!("=== oxc_react_compiler_fuzz ({}) ===", report.mode_name);
    println!(
        "seed={} inputs={} valid={} ({:.1}%) sem_clean={} profile_runs={} rewritten={} baselined_codegen_fps={} elapsed={:.2}s ({:.1} runs/s)",
        report.seed,
        report.inputs_tested,
        report.syntax_valid_inputs,
        report.syntax_valid_percent(),
        report.orig_semantic_clean_inputs,
        report.profile_runs,
        report.rewritten_runs,
        report.baselined_codegen_fps,
        secs,
        runs_per_sec,
    );
    println!(
        "plans: unique={} rewritten_plans={} early_return_plans={} outlined_plans={} bailout_plans={}",
        report.plan_corpus.unique_plans(),
        report.plan_corpus.rewritten_plans(),
        report.plan_corpus.early_return_plans(),
        report.plan_corpus.outlined_plans(),
        report.plan_corpus.bailout_plans(),
    );

    let top = report.plan_corpus.top_plans(5);
    if !top.is_empty() {
        println!("top compilation plans:");
        for (fp, hits) in top {
            println!("  [{hits:4}x] {fp}");
        }
    }

    let unexpected = report.failures.unexpected_buckets();
    let known = report.failures.known_buckets();
    println!(
        "failures: unexpected={} ({} buckets) | known_head={} ({} buckets)",
        report.failures.unexpected_hit_count(),
        unexpected.len(),
        report.failures.known_hit_count(),
        known.len(),
    );

    if !known.is_empty() {
        println!("\n--- Known HEAD issue buckets ---");
        for bucket in known.iter().take(max_repros) {
            println!(
                "  [{}x] [{}] {} (sample: {})",
                bucket.count,
                bucket.known_issue.unwrap_or("known"),
                bucket.signature,
                bucket.sample.label,
            );
        }
    }

    if !unexpected.is_empty() {
        println!("\n--- Unexpected failure buckets ---");
        for bucket in unexpected.iter().take(max_repros) {
            println!(
                "  [{}x] {} (sample: {}, seed={:?})\n    detail: {}",
                bucket.count,
                bucket.signature,
                bucket.sample.label,
                bucket.sample.seed,
                bucket.sample.detail,
            );
            println!("    source:\n{}", indent_snippet(&bucket.sample.source, 24));
            if let Some(compiled) = &bucket.sample.compiled {
                println!("    compiled:\n{}", indent_snippet(compiled, 24));
            }
        }
    }
}

fn indent_snippet(text: &str, max_lines: usize) -> String {
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines {
            out.push_str("      ... (truncated)\n");
            break;
        }
        out.push_str("      ");
        out.push_str(line);
        out.push('\n');
    }
    out
}
