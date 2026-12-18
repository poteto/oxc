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
        // `memoize_fbt_and_macro_operands_in_same_scope` expands `scope.range.start`
        // without expanding `scope.range.end`.
        AllowlistGroup {
            bug_id: "fbt-scope-range-end",
            pass: "21_memoize_fbt_and_macro_operands",
            scope: VerifyFunctionScope::Outer,
            invariants: &["D2b"],
            fixtures: &["method-call-scope-merge-mutable-range-sync.js"],
        },
        // `outline_jsx` splices unnumbered `LoadGlobal`/`JsxExpression` nodes with
        // `Effect::Unknown` and `[0:0]` ranges into inner functions, emits unnumbered
        // and out-of-order `EvaluationOrder`s into outlined JSX functions, and those
        // missing effects/ranges carry into `outline_functions` when the caller is outlined.
        AllowlistGroup {
            bug_id: "outline_jsx-inner",
            pass: "22_outline_jsx",
            scope: VerifyFunctionScope::Inner,
            invariants: &["A8a", "C1a", "C2d"],
            fixtures: ALLOWLIST_OUTLINE_JSX_ALL,
        },
        AllowlistGroup {
            bug_id: "outline_jsx-outlined-unset",
            pass: "22b_outlined_jsx_fn",
            scope: VerifyFunctionScope::Outlined,
            invariants: &["A8a"],
            fixtures: ALLOWLIST_OUTLINE_JSX_ALL,
        },
        AllowlistGroup {
            bug_id: "outline_jsx-outlined-decreasing",
            pass: "22b_outlined_jsx_fn",
            scope: VerifyFunctionScope::Outlined,
            invariants: &["A8c"],
            fixtures: &[
                "jsx-outlining-child-stored-in-id.js",
                "jsx-outlining-dup-key-diff-value.js",
                "jsx-outlining-dupe-attr-after-rename.js",
                "jsx-outlining-dupe-key-dupe-component.js",
                "jsx-outlining-duplicate-prop.js",
                "jsx-outlining-jsx-stored-in-id.js",
                "jsx-outlining-recompiles-outlined-component.js",
                "jsx-outlining-separate-nested.js",
                "jsx-outlining-simple.js",
                "jsx-outlining-with-non-jsx-children.js",
                "shadowed-symbol-jsx-outlining.js",
            ],
        },
        AllowlistGroup {
            bug_id: "outline_jsx-carried-to-outline_functions",
            pass: "24b_outlined_fn",
            scope: VerifyFunctionScope::Outlined,
            invariants: &["C1a", "C2d"],
            fixtures: &[
                "jsx-outlining-hyphenated-attr.js",
                "jsx-outlining-safe-binding-names.js",
                "shadowed-symbol-jsx-outlining.js",
            ],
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
        // `prune_unused_labels` flattens unused `ReactiveTerminal::Label` blocks
        // without removing trailing `Break { target_kind: Implicit }` statements.
        AllowlistGroup {
            bug_id: "prune_unused_labels-implicit-break",
            pass: "35_prune_unused_labels",
            scope: VerifyFunctionScope::Outer,
            invariants: &["E1a_implicit"],
            fixtures: ALLOWLIST_PRUNE_LABELS_IMPLICIT_BREAK,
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

#[cfg(feature = "verify_ir")]
const ALLOWLIST_OUTLINE_JSX_ALL: &[&str] = &[
    "jsx-outlining-child-stored-in-id.js",
    "jsx-outlining-dup-key-diff-value.js",
    "jsx-outlining-dupe-attr-after-rename.js",
    "jsx-outlining-dupe-key-dupe-component.js",
    "jsx-outlining-duplicate-prop.js",
    "jsx-outlining-hyphenated-attr.js",
    "jsx-outlining-jsx-stored-in-id.js",
    "jsx-outlining-recompiles-outlined-component.js",
    "jsx-outlining-safe-binding-names.js",
    "jsx-outlining-separate-nested.js",
    "jsx-outlining-simple.js",
    "jsx-outlining-with-non-jsx-children.js",
    "shadowed-symbol-jsx-outlining.js",
];

#[cfg(feature = "verify_ir")]
const ALLOWLIST_PRUNE_LABELS_IMPLICIT_BREAK: &[&str] = &[
    "allocating-logical-expression-instruction-scope.ts",
    "allow-assigning-ref-accessing-function-to-object-property-if-not-mutated.js",
    "allow-global-mutation-in-effect-indirect-usecallback.js",
    "allow-global-mutation-in-effect-indirect.js",
    "allow-global-reassignment-in-effect-indirect.js",
    "allow-global-reassignment-in-effect.js",
    "allow-jsx-callback-ref-member-expression.tsx",
    "allow-merge-refs-pattern.js",
    "allow-mutate-global-in-effect-fixpoint.js",
    "allow-mutating-ref-in-callback-passed-to-jsx-indirect.tsx",
    "allow-mutating-ref-in-callback-passed-to-jsx.tsx",
    "allow-mutating-ref-property-in-callback-passed-to-jsx-indirect.tsx",
    "allow-mutating-ref-property-in-callback-passed-to-jsx.tsx",
    "allow-passing-ref-to-render-helper.js",
    "allow-passing-refs-as-props.js",
    "allow-ref-access-in-effect-indirect.js",
    "allow-ref-access-in-effect.js",
    "allow-ref-access-in-unused-callback-nested.js",
    "allow-ref-access-in-web-observers.js",
    "allow-ref-lazy-initialization-logical-assignment.js",
    "allow-ref-lazy-initialization-with-logical.js",
    "allow-ref-type-cast-in-render.js",
    "array-from-arg1-captures-arg0.js",
    "array-from-captures-arg0.js",
    "array-from-maybemutates-arg0.js",
    "babel-existing-react-import.js",
    "babel-existing-react-kitchensink-import.js",
    "bug-ref-prefix-postfix-operator.js",
    "call-spread-argument-mutable-iterator.js",
    "callback-parameter-reassigned-by-nested-closure.js",
    "callback-reads-untyped-ref-current.js",
    "capture-ref-for-later-mutation.tsx",
    "captured-callback-overwritten-before-wrapper-escapes.js",
    "concise-arrow-expr.js",
    "conditional-set-state-in-render.js",
    "constant-propagate-global-phis-constant.js",
    "constant-propagate-global-phis.js",
    "controlled-input.js",
    "destructuring-mixed-scope-and-local-variables-with-default.js",
    "destructuring-mixed-scope-declarations-and-locals.js",
    "ecma/error.reserved-words.ts",
    "effect-derived-computations/derived-state-conditionally-in-effect.js",
    "effect-derived-computations/derived-state-from-default-props.js",
    "effect-derived-computations/derived-state-from-local-state-in-effect.js",
    "effect-derived-computations/derived-state-from-prop-local-state-and-component-scope.js",
    "effect-derived-computations/derived-state-from-prop-setter-call-outside-effect-no-error.js",
    "effect-derived-computations/derived-state-from-prop-setter-ternary.js",
    "effect-derived-computations/derived-state-from-prop-setter-used-outside-effect-no-error.js",
    "effect-derived-computations/derived-state-from-prop-with-side-effect.js",
    "effect-derived-computations/derived-state-from-ref-and-state-no-error.js",
    "effect-derived-computations/effect-contains-local-function-call.js",
    "effect-derived-computations/effect-contains-prop-function-call-no-error.js",
    "effect-derived-computations/effect-used-in-dep-array-still-errors.js",
    "effect-derived-computations/effect-with-cleanup-function-depending-on-derived-computation-value.js",
    "effect-derived-computations/effect-with-global-function-call-no-error.js",
    "effect-derived-computations/function-expression-mutation-edge-case.js",
    "effect-derived-computations/invalid-derived-computation-in-effect.js",
    "effect-derived-computations/invalid-derived-state-from-computed-props.js",
    "effect-derived-computations/invalid-derived-state-from-destructured-props.js",
    "effect-derived-computations/ref-conditional-in-effect-no-error.js",
    "effect-derived-computations/usestate-derived-from-prop-no-show-in-data-flow-tree.js",
    "effect-local-reassigned-by-interval-callback.js",
    "effect-local-reassigned-in-async-callback.js",
    "error.bug-infer-mutation-aliasing-effects.js",
    "error.bug-prune-non-escaping-scopes-iife-try-catch-ternary.js",
    "error.capture-ref-for-mutation.tsx",
    "error.fault-tolerance-reports-multiple-errors.js",
    "error.hook-call-freezes-captured-identifier.tsx",
    "error.hook-call-freezes-captured-memberexpr.jsx",
    "error.hook-property-load-local-hook.js",
    "error.hook-ref-value.js",
    "error.invalid-access-ref-during-render.js",
    "error.invalid-access-ref-in-reducer-init.js",
    "error.invalid-access-ref-in-reducer.js",
    "error.invalid-access-ref-in-state-initializer.js",
    "error.invalid-aliased-ref-in-callback-invoked-during-render-.js",
    "error.invalid-assign-hook-to-local.js",
    "error.invalid-conditional-call-aliased-hook-import.js",
    "error.invalid-conditional-call-aliased-react-hook.js",
    "error.invalid-conditional-call-non-hook-imported-as-hook.js",
    "error.invalid-conditional-set-state-in-memo-with-captured-local.js",
    "error.invalid-conditional-setState-in-useMemo.js",
    "error.invalid-conditional-tagged-template-hook.js",
    "error.invalid-derived-computation-in-effect-single-dependency.js",
    "error.invalid-derived-computation-in-effect.js",
    "error.invalid-disallow-mutating-ref-in-render.js",
    "error.invalid-disallow-mutating-refs-in-render-transitive.js",
    "error.invalid-dynamic-tagged-template-hook.js",
    "error.invalid-enum-bailout-set-state-in-render.tsx",
    "error.invalid-function-expression-mutates-immutable-value.js",
    "error.invalid-global-reassignment-indirect.js",
    "error.invalid-hoisting-setstate.js",
    "error.invalid-hook-function-argument-mutates-local-variable.js",
    "error.invalid-hook-reference-in-tagged-template-interpolation.js",
    "error.invalid-jsx-captures-context-variable.js",
    "error.invalid-jsx-default-set-state-in-render.jsx",
    "error.invalid-memo-closure-reassigns-render-local.js",
    "error.invalid-mutate-context-in-callback.js",
    "error.invalid-mutate-context.js",
    "error.invalid-mutate-phi-which-could-be-frozen.js",
    "error.invalid-non-imported-reanimated-shared-value-writes.jsx",
    "error.invalid-pass-ref-to-function.js",
    "error.invalid-reassign-local-variable-in-hook-argument.js",
    "error.invalid-ref-in-callback-invoked-during-render.js",
    "error.invalid-ref-logical-or-assignment-in-render.js",
    "error.invalid-ref-value-as-props.js",
    "error.invalid-ref-value-phi-with-ref-reversed.js",
    "error.invalid-ref-value-phi-with-ref.js",
    "error.invalid-return-mutable-function-from-hook.js",
    "error.invalid-set-and-read-ref-during-render.js",
    "error.invalid-set-and-read-ref-nested-property-during-render.js",
    "error.invalid-set-state-in-memo-with-captured-local.js",
    "error.invalid-setState-in-render-unbound-state.js",
    "error.invalid-setState-in-useMemo-indirect-useCallback.js",
    "error.invalid-setState-in-useMemo.js",
    "error.invalid-setstate-unconditional-with-keyed-state.js",
    "error.invalid-ternary-with-hook-values.js",
    "error.invalid-type-provider-nonhook-name-typed-as-hook.js",
    "error.invalid-unconditional-set-state-hook-return-in-render.js",
    "error.invalid-unconditional-set-state-in-render.js",
    "error.invalid-use-ref-added-to-dep-without-type-info.js",
    "error.invalid-write-but-dont-read-ref-in-render.js",
    "error.modify-state-2.js",
    "error.modify-state.js",
    "error.modify-useReducer-state.js",
    "error.propertyload-hook.js",
    "error.ref-like-name-not-Ref.js",
    "error.ref-like-name-not-a-ref.js",
    "error.ref-optional.js",
    "error.repro-preserve-memoization-inner-destructured-value-mistaken-as-dependency-mutated-dep.js",
    "error.todo-allow-assigning-to-inferred-ref-prop-in-callback.js",
    "error.todo-for-in-loop-with-context-variable-iterator.js",
    "error.todo-for-loop-with-context-variable-iterator.js",
    "error.todo-for-of-loop-with-context-variable-iterator.js",
    "error.todo-kitchensink.js",
    "error.todo-repro-unmemoized-callback-captured-in-context-variable.tsx",
    "error.todo-useCallback-set-ref-nested-property-ref-modified-later-preserve-memoization.js",
    "error.unconditional-set-state-in-render-after-loop-break.js",
    "error.unconditional-set-state-in-render-after-loop.js",
    "error.unconditional-set-state-in-render-with-loop-throw.js",
    "error.unconditional-set-state-lambda.js",
    "error.unconditional-set-state-nested-function-expressions.js",
    "error.useCallback-accesses-ref-mutated-later-via-function-preserve-memoization.js",
    "error.useCallback-set-ref-nested-property-dont-preserve-memoization.js",
    "error.useMemo-non-literal-depslist.ts",
    "exhaustive-deps/error.exhaustive-deps-effect-events.js",
    "exhaustive-deps/error.invalid-dep-on-ref-current-value.js",
    "exhaustive-deps/error.invalid-exhaustive-deps-disallow-unused-stable-types.js",
    "exhaustive-deps/error.invalid-exhaustive-deps.js",
    "exhaustive-deps/error.invalid-missing-nonreactive-dep-unmemoized.js",
    "exhaustive-deps/exhaustive-deps-allow-nonreactive-stable-types-as-extra-deps.js",
    "exhaustive-deps/exhaustive-deps-effect-events.js",
    "exhaustive-deps/exhaustive-deps.js",
    "exhaustive-deps/lint-effect-deps-without-manual-memo.js",
    "exhaustive-deps/lint-try-finally-dependencies.js",
    "existing-variables-with-c-name.js",
    "fast-refresh-dont-refresh-const-changes-prod.js",
    "fast-refresh-refresh-on-const-changes-dev.js",
    "fast-refresh-reloading.js",
    "fault-tolerance/error.try-finally-and-ref-access.js",
    "fault-tolerance/error.try-finally-ref-access-and-mutation.js",
    "fault-tolerance/error.var-declaration-and-ref-access.js",
    "fbt/repro-macro-property-not-handled.tsx",
    "fbt/repro-separately-memoized-fbt-param.js",
    "flag-enable-emit-hook-guards.ts",
    "frozen-after-alias.js",
    "function-decl-shadowed-by-inner-const.js",
    "function-expression-maybe-mutates-hook-return-value.js",
    "gating/gating-nonreferenced-identifier-collision.js",
    "global-types/call-spread-argument-set.ts",
    "global-types/repro-array-filter-capture-mutate-bug.tsx",
    "global-types/repro-array-filter-known-nonmutate-Boolean.tsx",
    "global-types/repro-array-map-capture-mutate-bug.tsx",
    "global-types/repro-array-map-known-mutate-shape.tsx",
    "global-types/set-for-of-iterate-values.ts",
    "global-types/set-foreach-mutate.tsx",
    "globals-dont-resolve-local-useState.js",
    "hoist-jsx-prop-literal-context-in-render-helper.js",
    "hoist-jsx-prop-literal-nested-and-array.js",
    "hoist-jsx-prop-literal-skip-unsafe.js",
    "hoist-jsx-prop-literal-skip-use-no-memo.js",
    "hoist-jsx-prop-literal-use-callback.js",
    "hoisted-context-variable-in-outlined-fn.js",
    "hoisting-setstate-captured-indirectly-jsx.js",
    "hook-call-freezes-captured-memberexpr.tsx",
    "hook-call-in-memoized-object-literal.js",
    "hook-call.js",
    "hook-noAlias.js",
    "hook-ref-callback.js",
    "hooks-freeze-arguments.js",
    "hooks-freeze-possibly-mutable-arguments.js",
    "iife-return-modified-later-phi.js",
    "immutable-hooks.js",
    "import-as-local.tsx",
    "impure-call-in-callback-capturing-hoisted-function.js",
    "inadvertent-mutability-readonly-class.js",
    "inadvertent-mutability-readonly-lambda.js",
    "infer-compile-hooks-with-multiple-params.js",
    "infer-functions-component-with-hook-call.js",
    "infer-functions-component-with-parenthesized-hook-call.js",
    "infer-functions-hook-with-hook-call.js",
    "inner-function/nullable-objects/assume-invoked/conditional-call-chain.tsx",
    "inner-function/nullable-objects/assume-invoked/conditional-call.ts",
    "inner-function/nullable-objects/assume-invoked/direct-call.ts",
    "inner-function/nullable-objects/assume-invoked/hook-call.ts",
    "inner-function/nullable-objects/assume-invoked/use-memo-returned.ts",
    "inner-memo-value-not-promoted-to-outer-scope-dynamic.js",
    "invalid-set-state-in-effect-verbose-derived-event.js",
    "invalid-set-state-in-effect-verbose-force-update.js",
    "invalid-set-state-in-effect-verbose-non-local-derived.js",
    "invalid-setState-in-useEffect-new-expression-default-param.js",
    "invalid-setState-in-useEffect-transitive.js",
    "invalid-setState-in-useEffect-via-useEffectEvent.js",
    "invalid-setState-in-useEffect.js",
    "invariant-local-or-context-references.js",
    "jsx-outlining-child-stored-in-id.js",
    "jsx-outlining-dup-key-diff-value.js",
    "jsx-outlining-dupe-attr-after-rename.js",
    "jsx-outlining-dupe-key-dupe-component.js",
    "jsx-outlining-duplicate-prop.js",
    "jsx-outlining-jsx-stored-in-id.js",
    "jsx-outlining-separate-nested.js",
    "jsx-outlining-simple.js",
    "jsx-outlining-with-non-jsx-children.js",
    "keep-manual-memo-set-state-still-bails.jsx",
    "log-pruned-memoization.js",
    "memo-initialized-local-reassigned-by-returned-closure.js",
    "memo-local-reassigned-by-returned-closure.js",
    "memo-snapshot-store-updates.jsx",
    "merge-consecutive-scopes-deps-subset-of-decls.js",
    "merge-consecutive-scopes-objects.js",
    "merge-consecutive-scopes.js",
    "method-call-scope-merge-mutable-range-sync.js",
    "mixedreadonly-mutating-map.js",
    "module-scoped-bindings.js",
    "multiple-calls-to-hoisted-callback-from-other-callback.js",
    "multiple-components-first-is-invalid.js",
    "name-anonymous-functions.js",
    "nested-function-shadowed-identifiers.js",
    "nested-scopes-hook-call.js",
    "new-mutability/array-filter.js",
    "new-mutability/error.mutate-frozen-value.js",
    "new-mutability/iife-return-modified-later-phi.js",
    "new-mutability/nullable-objects-assume-invoked-direct-call.js",
    "new-mutability/reactive-ref.js",
    "new-mutability/repro-mutate-new-set-of-frozen-items-in-callback.js",
    "new-mutability/set-add-mutate.js",
    "new-mutability/typed-identity-function-frozen-input.js",
    "no-flow-bailout-unrelated.js",
    "nonmutated-spread-hook-return.js",
    "object-method-shorthand-hook-dep.js",
    "object-shorthand-method-nested.js",
    "optional-call-chain-in-logical-expr.ts",
    "optional-call-chain-in-ternary.ts",
    "optional-call-logical.js",
    "optional-chain-on-known-nonnull.js",
    "optional-member-expression.js",
    "original-reactive-scopes-fork/capture-ref-for-later-mutation.tsx",
    "outlined-function-outer-capture-effect-runtime.js",
    "outlined-function-outer-capture-render-runtime.js",
    "preserve-computed-property-access.js",
    "preserve-memo-validation/error.false-positive-useMemo-dropped-infer-always-invalidating.ts",
    "preserve-memo-validation/error.maybe-mutable-ref-not-preserved.ts",
    "preserve-memo-validation/error.preserve-use-memo-ref-missing-reactive.ts",
    "preserve-memo-validation/error.todo-useCallback-captures-invalidating-value.ts",
    "preserve-memo-validation/preserve-use-callback-stable-built-ins.ts",
    "preserve-memo-validation/preserve-use-memo-ref-missing-ok.ts",
    "preserve-memo-validation/preserve-use-memo-transition.ts",
    "preserve-memo-validation/prune-nonescaping-useMemo-mult-returns-primitive.ts",
    "preserve-memo-validation/prune-nonescaping-useMemo-mult-returns.ts",
    "preserve-memo-validation/repro-maybe-invalid-useCallback-read-maybeRef.ts",
    "preserve-memo-validation/repro-maybe-invalid-useMemo-read-maybeRef.ts",
    "preserve-memo-validation/useCallback-dep-scope-pruned.ts",
    "preserve-memo-validation/useCallback-in-other-reactive-block.ts",
    "preserve-memo-validation/useMemo-in-other-reactive-block.ts",
    "preserve-use-memo-transition-no-ispending.js",
    "preserve-use-memo-unused-state.js",
    "propagate-scope-deps-hir-fork/iife-return-modified-later-phi.js",
    "propagate-scope-deps-hir-fork/infer-non-null-destructure.ts",
    "propagate-scope-deps-hir-fork/reduce-reactive-deps/infer-function-uncond-access-hoists-other-dep.tsx",
    "propagate-scope-deps-hir-fork/reduce-reactive-deps/infer-function-uncond-optional-hoists-other-dep.tsx",
    "propagate-scope-deps-hir-fork/repro-scope-missing-mutable-range.js",
    "propagate-scope-deps-hir-fork/todo-optional-call-chain-in-optional.ts",
    "prune-scopes-whose-deps-invalidate-array.js",
    "prune-scopes-whose-deps-invalidate-jsx.js",
    "prune-scopes-whose-deps-invalidate-new.js",
    "prune-scopes-whose-deps-invalidate-object.js",
    "prune-scopes-whose-deps-invalidate-typecast.tsx",
    "prune-scopes-whose-deps-may-invalidate-array.js",
    "reactive-control-dependency-phi-setState-type.js",
    "reactive-ref-param.tsx",
    "reactive-ref.tsx",
    "readonly-object-method-calls-mutable-lambda.js",
    "readonly-object-method-calls.js",
    "reanimated-no-memo-arg.js",
    "reanimated-shared-value-writes.jsx",
    "reassign-global-hook-arg.js",
    "ref-access-after-logical-assignment-reported-once.ts",
    "ref-accessing-function-assigned-to-function-property.js",
    "ref-current-aliased-no-added-to-dep.js",
    "ref-current-aliased-not-added-to-dep-2.js",
    "ref-current-field-not-added-to-dep.js",
    "ref-current-field-write-not-added-to-dep.js",
    "ref-current-not-added-to-dep-2.js",
    "ref-current-not-added-to-dep.js",
    "ref-current-optional-field-no-added-to-dep.js",
    "ref-current-write-not-added-to-dep.js",
    "ref-in-effect.js",
    "ref-like-name-in-effect.js",
    "ref-like-name-in-useCallback-2.js",
    "ref-like-name-in-useCallback.js",
    "ref-read-with-captured-catch-param.jsx",
    "ref-type-callback-nullish-guard.jsx",
    "ref-type-convergence-with-phi-join.js",
    "relay-transitive-mixeddata.js",
    "renaming-jsx-tag-lowercase.tsx",
    "repro-allocating-ternary-test-instruction-scope.ts",
    "repro-context-var-reassign-no-scope.js",
    "repro-dispatch-spread-event-marks-event-frozen.js",
    "repro-duplicate-import-specifier.ts",
    "repro-false-positive-ref-validation-in-use-effect.js",
    "repro-instruction-part-of-already-closed-scope.js",
    "repro-invalid-phi-as-dependency.tsx",
    "repro-invalid-pruned-scope-leaks-value-via-alias.ts",
    "repro-invalid-pruned-scope-leaks-value.ts",
    "repro-invalid-reactivity-value-block.ts",
    "repro-invalid-scope-merging-value-blocks.ts",
    "repro-memoize-for-of-collection-when-loop-body-returns.js",
    "repro-mutable-range-extending-into-ternary.js",
    "repro-nested-try-catch-in-usememo.js",
    "repro-no-declarations-in-reactive-scope-with-early-return.js",
    "repro-preserve-memoization-inner-destructured-value-mistaken-as-dependency.js",
    "repro-reassign-props.js",
    "repro-ref-like-name-non-ascii.js",
    "repro-retain-source-when-bailout.js",
    "repro-returned-inner-fn-reassigns-context.js",
    "repro-scope-missing-mutable-range.js",
    "repro-stale-closure-forward-reference.js",
    "repro-useMemo-if-else-both-early-return.js",
    "resolve-react-hooks-based-on-import-name.js",
    "round3_effect_read_vs_capture_v2.js",
    "rules-of-hooks/error.bail.rules-of-hooks-3d692676194b.js",
    "rules-of-hooks/error.bail.rules-of-hooks-8503ca76d6f8.js",
    "rules-of-hooks/error.invalid-conditionally-call-prop-named-like-hook.js",
    "rules-of-hooks/error.invalid-condtionally-call-hooklike-property-of-local.js",
    "rules-of-hooks/error.invalid-dynamic-hook-via-hooklike-local.js",
    "rules-of-hooks/error.invalid-hook-after-early-return.js",
    "rules-of-hooks/error.invalid-hook-as-prop.js",
    "rules-of-hooks/error.invalid-hook-from-hook-return.js",
    "rules-of-hooks/error.invalid-hook-from-property-of-other-hook.js",
    "rules-of-hooks/error.invalid-hook-if-alternate.js",
    "rules-of-hooks/error.invalid-hook-if-consequent.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-2aabd222fc6a.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-49d341e5d68f.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-9718e30b856c.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-c906cace44e9.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-d740d54e9c21.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-ea7c2fb545a9.js",
    "rules-of-hooks/error.invalid-rules-of-hooks-f3d6c5e9c83d.js",
    "rules-of-hooks/error.invalid.invalid-rules-of-hooks-0a1dbff27ba0.js",
    "rules-of-hooks/error.invalid.invalid-rules-of-hooks-0de1224ce64b.js",
    "rules-of-hooks/error.invalid.invalid-rules-of-hooks-d842d36db450.js",
    "rules-of-hooks/error.invalid.invalid-rules-of-hooks-d952b82c2597.js",
    "rules-of-hooks/rules-of-hooks-0e2214abc294.js",
    "rules-of-hooks/rules-of-hooks-1ff6c3fbbc94.js",
    "rules-of-hooks/rules-of-hooks-4f6c78a14bf7.js",
    "rules-of-hooks/rules-of-hooks-69521d94fa03.js",
    "rules-of-hooks/rules-of-hooks-844a496db20b.js",
    "rules-of-hooks/rules-of-hooks-9a47e97b5d13.js",
    "rules-of-hooks/rules-of-hooks-9d7879272ff6.js",
    "rules-of-hooks/rules-of-hooks-c1e8c7f4c191.js",
    "rules-of-hooks/rules-of-hooks-c5d1f3143c4c.js",
    "rules-of-hooks/rules-of-hooks-cfdfe5572fc7.js",
    "rules-of-hooks/rules-of-hooks-e66a744cffbe.js",
    "rules-of-hooks/rules-of-hooks-eacfcaa6ef89.js",
    "rules-of-hooks/todo.bail.rules-of-hooks-28a78701970c.js",
    "rules-of-hooks/todo.bail.rules-of-hooks-6949b255e7eb.js",
    "rules-of-hooks/todo.bail.rules-of-hooks-e0a5db3ae21e.js",
    "rules-of-hooks/todo.bail.rules-of-hooks-e9f9bac89f8f.js",
    "rules-of-hooks/todo.bail.rules-of-hooks-fadd52c1e460.js",
    "rules-of-hooks/todo.error.invalid-rules-of-hooks-368024110a58.js",
    "rules-of-hooks/todo.error.invalid-rules-of-hooks-8566f9a360e2.js",
    "rules-of-hooks/todo.error.rules-of-hooks-27c18dc8dad2.js",
    "rules-of-hooks/todo.error.rules-of-hooks-d0935abedc42.js",
    "rules-of-hooks/todo.error.rules-of-hooks-e29c874aa913.js",
    "rules-of-hooks/todo.invalid.invalid-rules-of-hooks-5a7ac9a6e8fa.js",
    "rules-of-hooks/todo.invalid.invalid-rules-of-hooks-a63fd4f9dcc0.js",
    "rules-of-hooks/todo.invalid.invalid-rules-of-hooks-c59788ef5676.js",
    "rules-of-hooks/todo.invalid.invalid-rules-of-hooks-e675f0a672d8.js",
    "tagged-template-escaped.js",
    "tagged-template-hook.jsx",
    "tagged-template-in-hook.js",
    "tagged-template-invalid-escape.js",
    "template-literal.js",
    "todo-granular-iterator-semantics.js",
    "todo-optional-call-chain-in-optional.ts",
    "todo.memoize-loops-that-produce-memoizeable-values.js",
    "todo.unnecessary-lambda-memoization.js",
    "try-catch-retry-after-throw.js",
    "ts-export-assignment.ts",
    "ts-import-equals-declaration.ts",
    "type-inference-array-from.js",
    "unknown-hooks-do-not-assert.js",
    "unlabeled-break-within-label-loop.ts",
    "unmemoized-nonreactive-dependency-is-pruned-as-dependency.js",
    "use-callback-simple.js",
    "use-effect-cleanup-reassigns.js",
    "use-memo-result-passed-to-set-state.js",
    "use-no-forget-multiple-with-eslint-suppression.js",
    "use-no-forget-with-eslint-suppression.js",
    "use-operator-call-expression.js",
    "use-operator-in-local-callback.js",
    "use-operator-in-map.js",
    "useActionState-dispatch-considered-as-non-reactive.js",
    "useCallback-call-second-function-which-captures-maybe-mutable-value-dont-preserve-memoization.js",
    "useCallback-call-second-function-which-captures-maybe-mutable-value-preserve-memoization.js",
    "useCallback-maybe-modify-free-variable-dont-preserve-memoization-guarantee.js",
    "useCallback-maybe-modify-free-variable-preserve-memoization-guarantee.js",
    "useCallback-multiple-callbacks-modifying-same-ref-preserve-memoization.js",
    "useCallback-set-ref-nested-property-preserve-memoization.js",
    "useCallback-set-ref-nested-property.js",
    "useCallback-set-ref-value-dont-preserve-memoization.js",
    "useCallback-set-ref-value-preserve-memoization.js",
    "useContext-maybe-mutate-context-in-callback.js",
    "useContext-read-context-in-callback-if-condition.js",
    "useContext-read-context-in-callback.js",
    "useEffect-arg-memoized.js",
    "useEffect-nested-lambdas.js",
    "useEffect-snap-test.js",
    "useMemo-mabye-modified-free-variable-dont-preserve-memoization-guarantees.js",
    "useMemo-mabye-modified-free-variable-preserve-memoization-guarantees.js",
    "useReducer-returned-dispatcher-is-non-reactive.js",
    "valid-set-state-in-useEffect-from-ref.js",
    "valid-setState-in-effect-from-ref-arithmetic.js",
    "valid-setState-in-effect-from-ref-array-index.js",
    "valid-setState-in-effect-from-ref-function-call.js",
    "valid-setState-in-useEffect-controlled-by-ref-value.js",
    "valid-setState-in-useEffect-listener-transitive.js",
    "valid-setState-in-useEffect-listener.js",
    "valid-setState-in-useEffect-via-useEffectEvent-listener.js",
    "valid-setState-in-useEffect-via-useEffectEvent-with-ref.js",
    "valid-setState-in-useLayoutEffect-from-ref.js",
    "validate-no-set-state-in-render-uncalled-function-with-mutable-range-is-valid.js",
    "validate-no-set-state-in-render-unconditional-lambda-which-conditionally-sets-state-ok.js",
    "value-block-mutates-outer-value.ts",
];
