//! Snapshot tests over the upstream React Compiler fixture corpus.
//!
//! Each input under `fixtures/` (copied from upstream
//! `babel-plugin-react-compiler/src/__tests__/fixtures/compiler`) is parsed,
//! analysed, and run through [`oxc_react_compiler::compile`]; the compiled output
//! plus diagnostics are snapshotted with `insta` into `tests/snapshots/`.
//!
//! Per-fixture options come from the first-line `// @directive` pragmas, mirroring
//! the upstream `snap` runner: the base config is `compilationMode: all` /
//! `panicThreshold: all_errors`, then each recognised directive overrides a
//! `PluginOptions` or `EnvironmentConfig` field. Unmodelled directives are ignored,
//! as upstream ignores unknown keys.
//!
//! The snapshots are oxc's *own* golden output, so any change in compiler behaviour
//! surfaces as a diff. Regenerate with `cargo insta accept` after reviewing.

use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
};

use cow_utils::CowUtils;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BindingIdentifier, CallExpression, ChainElement, ChainExpression, ComputedMemberExpression,
    Expression, IdentifierReference, PrivateFieldExpression, Program, StaticMemberExpression,
    TemplateLiteral,
};
use oxc_ast_visit::{Visit, walk};
use oxc_codegen::Codegen;
use oxc_parser::Source;
use oxc_react_compiler::{CompileResult, CompilerOutputMode, compile, lint};
use oxc_semantic::SemanticBuilder;

mod common;

use common::parse_pragma;

#[test]
fn snapshots() {
    // Deeply nested fixtures can overflow libtest's default 2 MiB stack during
    // semantic analysis on s390x. Match the formatter conformance suite's stack size.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(run_snapshots)
        .unwrap()
        .join()
        .unwrap();
}

fn run_snapshots() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures");
    insta::glob!(fixtures, "**/*.{js,cjs,mjs,ts,cts,mts,jsx,tsx}", |path| {
        let source = fs::read_to_string(path).unwrap();
        let source = normalize_newlines(&source);
        let snapshot = run_fixture(&source, path);
        insta::with_settings!({ prepend_module_to_snapshot => false, snapshot_suffix => "", omit_expression => true }, {
            insta::assert_snapshot!(snapshot_name(path), snapshot);
        });
    });
}

fn normalize_newlines(source: &str) -> String {
    source.cow_replace("\r\n", "\n").cow_replace('\r', "\n").into_owned()
}

/// Parse, analyse, compile, and render the compiled program + diagnostics, plus any
/// divergence between the read-only `lint` entry point and `compile`.
fn run_fixture(source: &str, path: &Path) -> String {
    let (source_type, options) = parse_pragma(source);
    // In lint output mode the compiler validates without rewriting the program, so
    // `changed` is always false. Upstream's `snap` runner still emits the (unmodified)
    // code in that mode alongside the reported findings, so mirror that here rather
    // than collapsing to "No changes." — otherwise every lint fixture would look like a
    // bail-out even though the compiler ran to completion.
    let lint_mode = CompilerOutputMode::from_opts(&options) == CompilerOutputMode::Lint;

    let allocator = Allocator::default();
    let parsed = Source::from_str(source, source_type, &allocator).parse();
    let mut program = parsed.program;

    let mut out = String::new();
    // Surface parse failures rather than silently compiling a recovered/dummy AST.
    push_diagnostics(&mut out, "Parse errors", parsed.diagnostics.as_slice());

    // `compile` and `lint` both borrow a `Semantic` built from the pristine program;
    // scope the borrow so it ends before the output rewrites the program. `compile`
    // runs first on the untouched allocator so its output stays byte-identical to a
    // compile-only run; `lint` then re-runs the same pipeline read-only so we can
    // cross-check its diagnostics against `compile`'s below.
    let (output, diagnostics, fatal, lint_result, orig_semantic_clean) = {
        let semantic_ret = SemanticBuilder::new()
            .with_build_nodes(true)
            .with_check_syntax_error(true)
            .build(&program);
        let orig_semantic_clean = semantic_ret.diagnostics.is_empty();
        let semantic = semantic_ret.semantic;
        let (output, diagnostics, fatal) =
            match compile(&program, &semantic, &allocator, options.clone()) {
                CompileResult::Success { output, diagnostics } => (output, diagnostics, false),
                CompileResult::Fatal { diagnostics } => (None, diagnostics, true),
            };
        let lint_result = lint(&program, &semantic, &allocator, options);
        (output, diagnostics, fatal, lint_result, orig_semantic_clean)
    };
    let changed = output.is_some();
    if let Some(output) = output {
        output.transform(&mut program);
    }

    // Verify post-compile semantic validity and structural AST invariants on
    // every cleanly compiled rewrite.
    if changed && parsed.diagnostics.is_empty() && !fatal {
        assert_post_compile_ast_valid(&program, orig_semantic_clean, path);
    }

    push_diagnostics(&mut out, "Diagnostics", diagnostics.as_slice());
    // Mirror the upstream `snap` runner, which always re-emits the program as
    // `## Code` unless a hard error turns the output into `## Error`. So when the
    // compiler cleanly declines to change anything (e.g. `@expectNothingCompiled`,
    // or a file with no React-like functions), or when a lint-mode run reports
    // findings without rewriting the program, echo the reprinted source rather than
    // the `No changes.` marker. The marker is kept only when a non-lint run is
    // fatal (a parse failure or an escalated compile diagnostic), where upstream
    // emits no code — and echoing a parse-recovered AST would be misleading.
    let clean = parsed.diagnostics.is_empty() && !fatal;
    if changed || clean || lint_mode {
        out.push_str(&Codegen::new().build(&program).code);
    } else {
        out.push_str("No changes.");
    }

    // Cross-check the read-only `lint` entry point against `compile`. Both funnel
    // through the same pipeline, so their diagnostics are identical for almost
    // every fixture. They diverge only where the pipeline gates a validation on lint
    // output mode: `@validateNoSetStateInEffects` / `@validateNoJSXInTryStatements` /
    // `@validateStaticComponents` / `@validateNoDerivedComputationsInEffectsExp` fixtures
    // gain lint-only findings, while `@enableEmitHookGuards` conversely errors only when
    // emitting. Surface any divergence in the snapshot so it stays reviewed rather than
    // drifting silently.
    let transform_body = diagnostics_body(diagnostics.as_slice());
    // `lint` wraps each compiler diagnostic with its category for routing. Compare
    // only the wrapped diagnostic so lint and transform modes remain byte-identical.
    let lint_diagnostics = lint_result
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.clone())
        .collect::<Vec<_>>();
    let lint_body = diagnostics_body(&lint_diagnostics);
    // A fatal compile may originate from codegen, which lint intentionally does not
    // run, and may replace diagnostics accumulated by earlier passes. A rewrite
    // bailout can preserve the source while lint continues to report errors;
    // under all_errors, those additional lint diagnostics can also be fatal.
    if !fatal && lint_body != transform_body {
        out.push_str("\n\nLint-mode diagnostics (differ from transform):\n\n");
        out.push_str(if lint_body.is_empty() { "(none)\n" } else { &lint_body });
    }
    if !fatal && lint_result.fatal {
        assert_ne!(lint_body, transform_body, "fatality differs without additional diagnostics");
        out.push_str("\nLint mode is fatal.\n");
    }
    out
}

/// Assert that a compiled [`Program`] passes `SemanticBuilder::with_check_syntax_error(true)`
/// (whenever the pristine source did) and satisfies structural AST invariants that
/// `oxc_codegen` printing could otherwise mask (such as `ChainExpression` enclosure of
/// optional member/call expressions).
fn assert_post_compile_ast_valid(program: &Program<'_>, orig_semantic_clean: bool, path: &Path) {
    if orig_semantic_clean {
        let post = SemanticBuilder::new().with_check_syntax_error(true).build(program);
        assert!(
            post.diagnostics.is_empty(),
            "post-compile semantic syntax errors in {}:\n{:?}",
            path.display(),
            post.diagnostics
        );
    }

    let mut checker = PostCompileAstChecker { in_chain_spine: false, errors: Vec::new() };
    checker.visit_program(program);
    assert!(
        checker.errors.is_empty(),
        "post-compile AST structural violation(s) in {}:\n{}",
        path.display(),
        checker.errors.join("\n")
    );
}

struct PostCompileAstChecker {
    in_chain_spine: bool,
    errors: Vec<String>,
}

impl<'a> Visit<'a> for PostCompileAstChecker {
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
            self.errors.push(format!(
                "optional CallExpression at {:?} is missing enclosing ChainExpression",
                it.span
            ));
        }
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
            self.errors.push(format!(
                "optional StaticMemberExpression `.{}` at {:?} is missing enclosing ChainExpression",
                it.property.name, it.span
            ));
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_identifier_name(&it.property);
        self.in_chain_spine = prev;
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.errors.push(format!(
                "optional ComputedMemberExpression at {:?} is missing enclosing ChainExpression",
                it.span
            ));
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_expression(&it.expression);
        self.in_chain_spine = prev;
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        if it.optional && !self.in_chain_spine {
            self.errors.push(format!(
                "optional PrivateFieldExpression `.#{}` at {:?} is missing enclosing ChainExpression",
                it.field.name, it.span
            ));
        }
        self.visit_expression(&it.object);
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        self.visit_private_identifier(&it.field);
        self.in_chain_spine = prev;
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        if it.quasis.len() != it.expressions.len() + 1 {
            self.errors.push(format!(
                "TemplateLiteral has {} quasis for {} expressions",
                it.quasis.len(),
                it.expressions.len()
            ));
        }
        for (idx, quasi) in it.quasis.iter().enumerate() {
            let expected_tail = idx + 1 == it.quasis.len();
            if quasi.tail != expected_tail {
                self.errors.push(format!(
                    "TemplateLiteral quasi {idx}/{} has tail={}, expected {expected_tail}",
                    it.quasis.len(),
                    quasi.tail
                ));
            }
        }
        let prev = self.in_chain_spine;
        self.in_chain_spine = false;
        walk::walk_template_literal(self, it);
        self.in_chain_spine = prev;
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if it.name.starts_with('#') {
            self.errors
                .push(format!("leaked promoted temporary IdentifierReference `{}`", it.name));
        }
    }

    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        if it.name.starts_with('#') {
            self.errors.push(format!("leaked promoted temporary BindingIdentifier `{}`", it.name));
        }
    }
}

/// Append a `"{label}:\n\n{diag}\n…\n"` section, or nothing when there are none.
fn push_diagnostics(out: &mut String, label: &str, diagnostics: &[impl std::fmt::Debug]) {
    let body = diagnostics_body(diagnostics);
    if body.is_empty() {
        return;
    }
    out.push_str(label);
    out.push_str(":\n\n");
    out.push_str(&body);
    out.push('\n');
}

/// Render diagnostics as one `{diag:?}` line each, or `""` when there are none.
fn diagnostics_body(diagnostics: &[impl std::fmt::Debug]) -> String {
    let mut body = String::new();
    for diagnostic in diagnostics {
        body.push_str(&format!("{diagnostic:?}\n"));
    }
    body
}

/// Snapshot name = fixture path under `fixtures/`, extension dropped and path
/// separators replaced with `__`, so nested fixtures with the same basename
/// don't collide.
fn snapshot_name(path: &Path) -> String {
    let components = path.components().collect::<Vec<_>>();
    let start = components
        .iter()
        .rposition(|component| {
            matches!(component, Component::Normal(part) if *part == OsStr::new("fixtures"))
        })
        .map_or(0, |index| index + 1);

    let mut rel = PathBuf::new();
    for component in &components[start..] {
        rel.push(component.as_os_str());
    }
    rel.set_extension("");

    rel.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("__")
}

#[cfg(feature = "verify_ir")]
#[test]
fn ir_invariants() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(run_ir_invariants)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "verify_ir")]
fn collect_fixture_paths(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_fixture_paths(&path, out);
        } else if let Some(ext) = path.extension().and_then(OsStr::to_str)
            && matches!(ext, "js" | "cjs" | "mjs" | "ts" | "cts" | "mts" | "jsx" | "tsx")
        {
            out.push(path);
        }
    }
}

#[cfg(feature = "verify_ir")]
struct AllowlistGroup {
    bug_id: &'static str,
    pass: &'static str,
    scope: oxc_react_compiler::VerifyFunctionScope,
    invariants: &'static [&'static str],
    fixtures: &'static [&'static str],
}

#[cfg(feature = "verify_ir")]
fn run_ir_invariants() {
    use oxc_react_compiler::{VerifyFunctionScope, VerifyOptions, compile_and_verify};
    use std::collections::BTreeSet;

    // Exact allowlist for pre-existing IR invariant violations on `HEAD`.
    // Every `(pass, scope, invariant, fixture)` entry is checked in both directions:
    // - any unlisted violation fails the test;
    // - any allowlisted entry that no longer fires is flagged as stale so entries
    //   are deleted as soon as the underlying bug is fixed.
    let allowlist: &[AllowlistGroup] = &[
        // Pre-existing `merge_consecutive_blocks` bug: merging blocks without
        // renumbering evaluation orders leaves non-monotonic instruction IDs (`A8c`).
        AllowlistGroup {
            bug_id: "pre-existing merge_consecutive_blocks (A8c)",
            pass: "05_merge_consecutive_blocks",
            scope: VerifyFunctionScope::Outer,
            invariants: &["A8c"],
            fixtures: &["error.bug-invariant-undefined-break-label.jsx"],
        },
        // Pre-existing `Invariant`-bailing SSA fixtures: lowering/SSA leaves an undefined
        // local/context reference that later crashes in `infer_mutation_aliasing_effects`
        // (`Expected value kind to be initialized`) or `prune_non_escaping_scopes`
        // (`Expected a node for all identifiers`).
        AllowlistGroup {
            bug_id: "pre-existing SSA Invariant (B4a)",
            pass: "07_eliminate_redundant_phi",
            scope: VerifyFunctionScope::Outer,
            invariants: &["B4a"],
            fixtures: &[
                "error.todo-repro-named-function-with-shadowed-local-same-name.js",
                "new-mutability/error.todo-repro-named-function-with-shadowed-local-same-name.js",
            ],
        },
        AllowlistGroup {
            bug_id: "pre-existing SSA Invariant (B4d)",
            pass: "07_eliminate_redundant_phi",
            scope: VerifyFunctionScope::Outer,
            invariants: &["B4d"],
            fixtures: &["default-parameter-captures-non-plain-ref-param.js"],
        },
        // `optimize_for_ssr` deletes `useReducer` `dispatch` definitions while leaving
        // live closure captures referencing the deleted identifier.
        AllowlistGroup {
            bug_id: "optimize_for_ssr-dropped-dispatch",
            pass: "13_optimize_for_ssr",
            scope: VerifyFunctionScope::Outer,
            invariants: &["B4d"],
            fixtures: &["ssr/ssr-use-reducer-initializer.js", "ssr/ssr-use-reducer.js"],
        },
        // Pre-existing `build_reactive_function` bug: emits a labeled break to a
        // non-enclosing label (`E1a`), which `assert_well_formed_break_targets`
        // immediately rejects with an `Invariant` diagnostic.
        AllowlistGroup {
            bug_id: "pre-existing build_reactive_function undefined break label (E1a)",
            pass: "34_build_reactive_function",
            scope: VerifyFunctionScope::Outer,
            invariants: &["E1a"],
            fixtures: &["error.bug-invariant-undefined-break-label.jsx"],
        },
    ];

    // Build exact expected set `(pass, scope_str, invariant, fixture)` and check no duplicates.
    let mut expected: BTreeSet<(&'static str, &'static str, &'static str, &'static str)> =
        BTreeSet::new();
    for group in allowlist {
        let scope_str = match group.scope {
            VerifyFunctionScope::Outer => "outer",
            VerifyFunctionScope::Inner => "inner",
            VerifyFunctionScope::Outlined => "outlined",
        };
        for &inv in group.invariants {
            for &fixture in group.fixtures {
                assert!(
                    expected.insert((group.pass, scope_str, inv, fixture)),
                    "duplicate allowlist entry in {} for ({}, {}, {}, {})",
                    group.bug_id,
                    group.pass,
                    scope_str,
                    inv,
                    fixture
                );
            }
        }
    }

    let fixtures_root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures"));
    let mut paths = Vec::new();
    collect_fixture_paths(fixtures_root, &mut paths);
    paths.sort();

    let mut observed: BTreeSet<(&'static str, &'static str, &'static str, String)> =
        BTreeSet::new();
    let mut unexpected: Vec<String> = Vec::new();

    for path in &paths {
        let rel = path
            .strip_prefix(fixtures_root)
            .unwrap()
            .to_string_lossy()
            .cow_replace('\\', "/")
            .into_owned();
        let source = normalize_newlines(&fs::read_to_string(path).unwrap());
        let (source_type, options) = parse_pragma(&source);
        let allocator = Allocator::default();
        let parsed = Source::from_str(&source, source_type, &allocator).parse();
        let program = parsed.program;
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        let (_result, violations) = compile_and_verify(
            &program,
            &semantic,
            &allocator,
            options,
            VerifyOptions::selective(),
        );

        for v in violations {
            let scope_str = match v.scope {
                VerifyFunctionScope::Outer => "outer",
                VerifyFunctionScope::Inner => "inner",
                VerifyFunctionScope::Outlined => "outlined",
            };
            if expected.contains(&(v.pass, scope_str, v.invariant, rel.as_str())) {
                observed.insert((v.pass, scope_str, v.invariant, rel.clone()));
            } else {
                unexpected.push(format!("{rel}: {v}"));
            }
        }
    }

    let mut stale: Vec<String> = Vec::new();
    for &(pass, scope_str, inv, fixture) in &expected {
        if !observed.contains(&(pass, scope_str, inv, fixture.to_string())) {
            stale.push(format!("{fixture}: [{pass} {scope_str} {inv}]"));
        }
    }

    assert!(
        unexpected.is_empty(),
        "Found {} unexpected IR invariant violation(s):\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );
    assert!(
        stale.is_empty(),
        "Found {} stale IR allowlist entry/entries (remove fixed fixtures from tests/snapshot.rs):\n{}",
        stale.len(),
        stale.join("\n")
    );
}
