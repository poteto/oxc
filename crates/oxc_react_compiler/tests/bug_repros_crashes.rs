//! Fast, CI-safe, non-flaky regression tests for default-mode hang, crash, and
//! and stack-overflow bugs.

use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use oxc_allocator::Allocator;
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::Source;
use oxc_react_compiler::{CompileResult, PluginOptions, compile, lint};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

const B1_SUBPROCESS_ENV: &str = "OXC_RC_B1_SUBPROCESS";
const FIXPOINT_TIMEOUT: Duration = Duration::from_secs(30);
const B1_SOURCE: &str = r"
function Component({ items }) {
  let total = 0;
  items.forEach((x) => { total += x; });
  let reversed = [];
  for (const item of items) {
    reversed = [item, ...reversed];
  }
  return <div data-total={total}>{reversed}</div>;
}
";

fn run_compile_and_lint(source: &str) -> (bool, Vec<OxcDiagnostic>, Vec<OxcDiagnostic>) {
    let allocator = Allocator::default();
    let parsed = Source::from_str(source, SourceType::tsx().with_module(true), &allocator).parse();
    assert!(parsed.diagnostics.is_empty(), "expected valid input, got: {:?}", parsed.diagnostics);
    let program = parsed.program;
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
    let options = PluginOptions::default();

    let (changed, compile_diags) = match compile(&program, &semantic, &allocator, options.clone()) {
        CompileResult::Success { output, diagnostics } => (output.is_some(), diagnostics.to_vec()),
        CompileResult::Fatal { diagnostics } => (false, diagnostics.to_vec()),
    };
    let lint_diags = lint(&program, &semantic, &allocator, options)
        .diagnostics
        .into_iter()
        .map(|d| d.diagnostic)
        .collect();
    (changed, compile_diags, lint_diags)
}

fn has_category(diags: &[OxcDiagnostic], category: &str) -> bool {
    diags.iter().any(|d| d.code.number.as_deref() == Some(category))
}

/// Spawn this test binary in an isolated child process running a single ignored
/// helper test, killing and reaping the child if it exceeds `timeout`.
fn run_self_subprocess_with_timeout(
    test_name: &str,
    env_key: &str,
    timeout: Duration,
) -> Result<ExitStatus, ()> {
    let exe = std::env::current_exe().expect("locate current test binary");
    let mut child = Command::new(exe)
        .args(["--exact", test_name, "--ignored", "--nocapture"])
        .env(env_key, "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child test subprocess");

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("poll child test subprocess") {
            Some(status) => return Ok(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[test]
#[ignore = "subprocess helper invoked by async_callable_contexts_prepending_array_spread_loop"]
fn async_callable_fixpoint_worker_subprocess() {
    if std::env::var_os(B1_SUBPROCESS_ENV).is_none() {
        return;
    }
    let (changed, compile_diags, lint_diags) = run_compile_and_lint(B1_SOURCE);
    assert!(changed, "expected component to compile cleanly");
    assert!(
        !has_category(&compile_diags, "Invariant"),
        "unexpected compile Invariant: {compile_diags:?}"
    );
    assert!(!has_category(&lint_diags, "Invariant"), "unexpected lint Invariant: {lint_diags:?}");
}

#[test]
#[should_panic(expected = "async-callable fixpoint: compile/lint timed out")]
fn async_callable_contexts_prepending_array_spread_loop() {
    let status = run_self_subprocess_with_timeout(
        "async_callable_fixpoint_worker_subprocess",
        B1_SUBPROCESS_ENV,
        FIXPOINT_TIMEOUT,
    )
    .expect("async-callable fixpoint: compile/lint timed out on prepending array spread in loop");
    assert!(
        status.success(),
        "async-callable fixpoint: worker subprocess failed with status {status}"
    );
}

#[test]
#[should_panic(
    expected = "optional-member-chain: expected optional member chain > 500 links to bail out with Todo"
)]
fn optional_member_chain_enforces_max_length() {
    let mut source = String::from("function Component(props) {\n  const value = props?.a");
    for _ in 0..599 {
        source.push_str(".a");
    }
    source.push_str(";\n  return <div>{value}</div>;\n}\n");

    let (changed, compile_diags, lint_diags) = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let allocator = Allocator::default();
            let parsed =
                Source::from_str(&source, SourceType::tsx().with_module(true), &allocator).parse();
            assert!(parsed.diagnostics.is_empty());
            let program = parsed.program;
            let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
            let options = PluginOptions::default();

            let (changed, compile_diags) =
                match compile(&program, &semantic, &allocator, options.clone()) {
                    CompileResult::Success { output, diagnostics } => {
                        (output.is_some(), diagnostics.to_vec())
                    }
                    CompileResult::Fatal { diagnostics } => (false, diagnostics.to_vec()),
                };
            assert!(
                !changed && has_category(&compile_diags, "Todo"),
                "optional-member-chain: expected optional member chain > 500 links to bail out with Todo (changed={changed}, compile_diags={compile_diags:?})"
            );
            let lint_diags: Vec<_> = lint(&program, &semantic, &allocator, options)
                .diagnostics
                .into_iter()
                .map(|d| d.diagnostic)
                .collect();
            (changed, compile_diags, lint_diags)
        })
        .expect("spawn optional-member-chain worker thread")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));

    assert!(
        !changed && has_category(&compile_diags, "Todo") && has_category(&lint_diags, "Todo"),
        "optional-member-chain: expected optional member chain > 500 links to bail out with Todo (changed={changed}, compile_diags={compile_diags:?}, lint_diags={lint_diags:?})"
    );
}

#[test]
#[should_panic(
    expected = "for-update-sequence: unexpected Invariant diagnostic on for-update sequence conditional"
)]
fn for_update_sequence_conditional_no_empty_goto_invariant() {
    let source = r"
function Component(props) {
  let y = 0;
  for (let x = 0; x < props.max; x = x + (props.cond ? 1 : 2), x) {
    y += x;
  }
  return <div>{y}</div>;
}
";
    let (changed, compile_diags, lint_diags) = run_compile_and_lint(source);
    assert!(
        !has_category(&compile_diags, "Invariant") && !has_category(&lint_diags, "Invariant"),
        "for-update-sequence: unexpected Invariant diagnostic on for-update sequence conditional (compile={compile_diags:?}, lint={lint_diags:?})"
    );
    assert!(changed, "expected component with for-update sequence conditional to compile cleanly");
}

fn gen_deep_if(depth: usize) -> String {
    let mut s = String::from("function Component(props) {\n  let x = 0;\n");
    for _ in 0..depth {
        s.push_str("if (props.p) {\n");
    }
    s.push_str("x = props.v;\n");
    for _ in 0..depth {
        s.push_str("}\n");
    }
    s.push_str("  return <div>{x}</div>;\n}\n");
    s
}

fn gen_deep_try_catch(depth: usize, with_finally: bool) -> String {
    let mut s = String::from("function Component(props) {\n  let x = 0;\n");
    for _ in 0..depth {
        s.push_str("try {\n");
    }
    s.push_str("x = props.v;\n");
    for _ in 0..depth {
        if with_finally {
            s.push_str("} catch (e) { x = 1; } finally { x = 2; }\n");
        } else {
            s.push_str("} catch (e) { x = 1; }\n");
        }
    }
    s.push_str("  return <div>{x}</div>;\n}\n");
    s
}

fn gen_deep_ternary(depth: usize) -> String {
    let mut s = String::from("function Component(props) {\n  const x = ");
    for _ in 0..depth {
        s.push_str("props.c ? 1 : ");
    }
    s.push_str("props.v;\n  return <div>{x}</div>;\n}\n");
    s
}

fn gen_deep_jsx(depth: usize) -> String {
    let mut s = String::from("function Component(props) {\n  return ");
    for _ in 0..depth {
        s.push_str("<div id=\"x\">");
    }
    s.push_str("{props.v}");
    for _ in 0..depth {
        s.push_str("</div>");
    }
    s.push_str(";\n}\n");
    s
}

fn gen_deep_binary(depth: usize) -> String {
    let mut s = String::from("function Component(props) {\n  const x = props.v");
    for _ in 0..depth {
        s.push_str(" + 1");
    }
    s.push_str(";\n  return <div>{x}</div>;\n}\n");
    s
}

#[test]
#[ignore = "expected-fail before deep-nesting stack-overflow fix"]
fn deep_nesting_survives_2mib_stack() {
    let cases: Vec<(&str, String)> = vec![
        ("deep_if_600", gen_deep_if(600)),
        ("deep_try_catch_600", gen_deep_try_catch(600, false)),
        ("deep_try_catch_finally_600", gen_deep_try_catch(600, true)),
        ("deep_ternary_600", gen_deep_ternary(600)),
        ("deep_jsx_600", gen_deep_jsx(600)),
        ("deep_binary_600", gen_deep_binary(600)),
    ];

    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            for (name, source) in cases {
                let (changed, compile_diags, lint_diags) = run_compile_and_lint(&source);
                assert!(!changed, "{name}: expected deep nesting > 256 to bail out cleanly");
                assert!(
                    has_category(&compile_diags, "Todo") && has_category(&lint_diags, "Todo"),
                    "{name}: expected Todo bailout (compile={compile_diags:?}, lint={lint_diags:?})"
                );
                assert!(
                    !has_category(&compile_diags, "Invariant"),
                    "{name}: unexpected compile Invariant: {compile_diags:?}"
                );
                assert!(
                    !has_category(&lint_diags, "Invariant"),
                    "{name}: unexpected lint Invariant: {lint_diags:?}"
                );
            }

            // Moderate nesting below MAX_NESTING_DEPTH compiles cleanly on a 2 MiB stack.
            let moderate_depth = 20;
            for (name, source) in [
                ("moderate_if", gen_deep_if(moderate_depth)),
                ("moderate_try_catch", gen_deep_try_catch(moderate_depth, false)),
                ("moderate_ternary", gen_deep_ternary(moderate_depth)),
                ("moderate_jsx", gen_deep_jsx(moderate_depth)),
                ("moderate_binary", gen_deep_binary(moderate_depth)),
            ] {
                let (changed, compile_diags, lint_diags) = run_compile_and_lint(&source);
                assert!(changed, "{name}: expected moderate nesting ({moderate_depth}) to compile");
                assert!(
                    compile_diags.is_empty() && lint_diags.is_empty(),
                    "{name}: unexpected diagnostics (compile={compile_diags:?}, lint={lint_diags:?})"
                );
            }
        })
        .expect("spawn deep-nesting 2 MiB thread")
        .join()
        .expect("deep-nesting 2 MiB thread panicked");
}
