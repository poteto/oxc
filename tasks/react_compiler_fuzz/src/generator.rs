//! Deterministic seeded structure-aware React TSX generator.
//!
//! Supports two complementary generation modes:
//! - [`GeneratorMode::Clean`] (`pbt_clean`): Rules-of-React-compliant multi-function
//!   React TSX modules (components, custom hooks, and plain helper functions) designed
//!   for high compilation yield under `CompilationMode::Infer` so inputs reach deep
//!   SSA, aliasing, reactive-scope, outlining, and codegen passes.
//! - [`GeneratorMode::Adversarial`]: Unrestricted scope-tracked React TSX modules
//!   that also synthesize Rules-of-React violations, conditional hooks, async
//!   components with `await`, inline assignments inside literals/JSX, parenthesized
//!   callees, TS generics/casts, and directives to stress validation and lowering.

use std::fmt::Write as _;

use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};

/// Generation mode controlling Rules-of-React compliance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratorMode {
    /// Rules-of-React-compliant components/hooks (`pbt_clean`).
    Clean,
    /// Unrestricted adversarial patterns stressing validators, lowering, and codegen.
    Adversarial,
}

/// High-level structural template families weighted by Reactive Scope Plan Guidance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeneratorTemplate {
    BasicMemoAndProps = 0,
    StatefulHooksAndEvents = 1,
    EarlyReturnAndControlFlow = 2,
    LoopsAndMutations = 3,
    OptionalChainsAndNullish = 4,
    TryCatchAndLabeledBlocks = 5,
    OutliningAndNestedClosures = 6,
    ComplexExpressionsAndShadowing = 7,
}

impl GeneratorTemplate {
    pub const ALL: [Self; 8] = [
        Self::BasicMemoAndProps,
        Self::StatefulHooksAndEvents,
        Self::EarlyReturnAndControlFlow,
        Self::LoopsAndMutations,
        Self::OptionalChainsAndNullish,
        Self::TryCatchAndLabeledBlocks,
        Self::OutliningAndNestedClosures,
        Self::ComplexExpressionsAndShadowing,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn from_index(idx: usize) -> Self {
        Self::ALL[idx % Self::ALL.len()]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BasicMemoAndProps => "basic_memo_and_props",
            Self::StatefulHooksAndEvents => "stateful_hooks_and_events",
            Self::EarlyReturnAndControlFlow => "early_return_and_control_flow",
            Self::LoopsAndMutations => "loops_and_mutations",
            Self::OptionalChainsAndNullish => "optional_chains_and_nullish",
            Self::TryCatchAndLabeledBlocks => "try_catch_and_labeled_blocks",
            Self::OutliningAndNestedClosures => "outlining_and_nested_closures",
            Self::ComplexExpressionsAndShadowing => "complex_expressions_and_shadowing",
        }
    }
}

/// Configuration for [`ReactGenerator`].
#[derive(Debug, Clone, Copy)]
pub struct GeneratorConfig {
    pub mode: GeneratorMode,
    /// When `false` (default), avoids emitting `[item, ...sameArr]` prepending
    /// self-spread inside loops, which triggers known `HEAD` Bug 1 (infinite loop
    /// in `async_callable_contexts.rs`).
    pub allow_known_hangs: bool,
}

impl Default for GeneratorConfig {
    fn default() -> Self {
        Self { mode: GeneratorMode::Clean, allow_known_hangs: false }
    }
}

/// One generated TSX program along with provenance metadata.
#[derive(Debug, Clone)]
pub struct GeneratedProgram {
    pub seed: u64,
    pub template: GeneratorTemplate,
    pub source: String,
}

/// Scope-tracked variable environment for one function body.
#[derive(Debug, Clone, Default)]
struct ScopeEnv {
    next_id: usize,
    readable: Vec<String>,
    mutable_locals: Vec<String>,
    arrays: Vec<String>,
    objects: Vec<String>,
    state_setters: Vec<String>,
    refs: Vec<String>,
    callbacks: Vec<String>,
    jsx_nodes: Vec<String>,
    has_rest: bool,
    is_async: bool,
}

#[derive(Clone)]
struct ScopeSnapshot {
    readable: usize,
    mutable: usize,
    arrays: usize,
    objects: usize,
    callbacks: usize,
    jsx: usize,
}

impl ScopeEnv {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("{prefix}{id}")
    }

    fn snapshot(&self) -> ScopeSnapshot {
        ScopeSnapshot {
            readable: self.readable.len(),
            mutable: self.mutable_locals.len(),
            arrays: self.arrays.len(),
            objects: self.objects.len(),
            callbacks: self.callbacks.len(),
            jsx: self.jsx_nodes.len(),
        }
    }

    fn restore(&mut self, snap: &ScopeSnapshot) {
        self.readable.truncate(snap.readable);
        self.mutable_locals.truncate(snap.mutable);
        self.arrays.truncate(snap.arrays);
        self.objects.truncate(snap.objects);
        self.callbacks.truncate(snap.callbacks);
        self.jsx_nodes.truncate(snap.jsx);
    }

    fn add_const(&mut self, name: String) {
        self.readable.push(name);
    }

    fn add_let(&mut self, name: String) {
        self.readable.push(name.clone());
        self.mutable_locals.push(name);
    }

    fn pick_readable(&self, rng: &mut StdRng) -> String {
        if self.readable.is_empty() {
            return "0".to_owned();
        }
        let idx = rng.random_range(0..self.readable.len());
        self.readable[idx].clone()
    }

    fn pick_array(&self, rng: &mut StdRng) -> String {
        if self.arrays.is_empty() {
            return "[1, 2, 3]".to_owned();
        }
        let idx = rng.random_range(0..self.arrays.len());
        self.arrays[idx].clone()
    }

    fn pick_object(&self, rng: &mut StdRng) -> Option<String> {
        if self.objects.is_empty() {
            return None;
        }
        let idx = rng.random_range(0..self.objects.len());
        Some(self.objects[idx].clone())
    }

    fn pick_mutable(&self, rng: &mut StdRng) -> Option<String> {
        if self.mutable_locals.is_empty() {
            return None;
        }
        let idx = rng.random_range(0..self.mutable_locals.len());
        Some(self.mutable_locals[idx].clone())
    }

    fn pick_callback(&self, rng: &mut StdRng) -> Option<String> {
        if self.callbacks.is_empty() {
            return None;
        }
        let idx = rng.random_range(0..self.callbacks.len());
        Some(self.callbacks[idx].clone())
    }
}

/// Deterministic seeded structure-aware React TSX generator.
pub struct ReactGenerator {
    config: GeneratorConfig,
}

impl ReactGenerator {
    pub const fn new(config: GeneratorConfig) -> Self {
        Self { config }
    }

    /// Deterministically generate one React TSX program from `seed`.
    pub fn generate(&self, seed: u64) -> GeneratedProgram {
        let mut rng = StdRng::seed_from_u64(seed);
        let template = GeneratorTemplate::from_index(rng.random_range(0..GeneratorTemplate::COUNT));
        self.generate_with_template(seed, template)
    }

    /// Deterministically generate a React TSX program targeting a specific [`GeneratorTemplate`].
    pub fn generate_with_template(
        &self,
        seed: u64,
        template: GeneratorTemplate,
    ) -> GeneratedProgram {
        // Mix template index into RNG seed so different templates with the same base seed differ.
        let mixed_seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((template as u64) + 1);
        let mut rng = StdRng::seed_from_u64(mixed_seed);
        let mut out = String::with_capacity(1024);

        // Module header: React hook imports + small shared pure helper.
        out.push_str(
            "import { useState, useRef, useMemo, useCallback, useEffect } from \"react\";\n\n",
        );

        // Multi-function module: plain utility function (tests `CompilationMode::Infer` skipping).
        let has_helper = rng.random_bool(0.75);
        if has_helper {
            emit_plain_helper(&mut out, &mut rng);
        }

        // Optional custom hook (tests hook discovery under `CompilationMode::Infer`).
        let has_custom_hook = matches!(
            template,
            GeneratorTemplate::StatefulHooksAndEvents
                | GeneratorTemplate::ComplexExpressionsAndShadowing
        ) || rng.random_bool(0.4);
        if has_custom_hook {
            self.emit_custom_hook(&mut out, &mut rng);
        }

        // Optional child component for prop passing and multi-component compilation.
        let has_child = matches!(
            template,
            GeneratorTemplate::BasicMemoAndProps | GeneratorTemplate::OutliningAndNestedClosures
        ) || rng.random_bool(0.45);
        if has_child {
            emit_child_component(&mut out, &mut rng);
        }

        // Main exported component exercising `template`.
        self.emit_main_component(
            &mut out,
            &mut rng,
            template,
            has_helper,
            has_custom_hook,
            has_child,
        );

        GeneratedProgram { seed, template, source: out }
    }

    fn emit_custom_hook(&self, out: &mut String, rng: &mut StdRng) {
        let mut env = ScopeEnv::default();
        env.add_const("input".to_owned());
        env.add_const("fallback".to_owned());

        out.push_str("function useDerivedValue(input: any, fallback = 0) {\n");
        let st = env.fresh("hs");
        let set_st = format!("set{}", capitalize(&st));
        let _ = writeln!(out, "  const [{st}, {set_st}] = useState(() => input ?? fallback);");
        env.add_const(st.clone());
        env.state_setters.push(set_st.clone());

        let r = env.fresh("href");
        let _ = writeln!(out, "  const {r} = useRef(fallback);");
        env.refs.push(r.clone());

        let memo_v = env.fresh("hmemo");
        let _ = writeln!(
            out,
            "  const {memo_v} = useMemo(() => ({{ value: {st}, raw: input }}), [{st}, input]);"
        );
        env.add_const(memo_v.clone());
        env.objects.push(memo_v.clone());

        if rng.random_bool(0.6) {
            let _ = writeln!(out, "  useEffect(() => {{\n    {r}.current = {st};\n  }}, [{st}]);");
        }

        let update_cb = env.fresh("hcb");
        let _ = writeln!(
            out,
            "  const {update_cb} = useCallback((next: any) => {{\n    {set_st}(next ?? fallback);\n  }}, [fallback]);"
        );

        if self.config.mode == GeneratorMode::Adversarial && rng.random_bool(0.25) {
            let _ = writeln!(out, "  if (input) {{\n    {r}.current = input;\n  }}");
        }

        let _ = writeln!(out, "  return [{memo_v}, {update_cb}] as const;\n}}\n");
    }

    fn emit_main_component(
        &self,
        out: &mut String,
        rng: &mut StdRng,
        template: GeneratorTemplate,
        has_helper: bool,
        has_custom_hook: bool,
        has_child: bool,
    ) {
        let mut env = ScopeEnv::default();
        let is_adversarial = self.config.mode == GeneratorMode::Adversarial;

        // Occasional async component in adversarial mode (exercises async lowering & hook guards).
        let is_async = is_adversarial && rng.random_bool(0.15);
        env.is_async = is_async;

        // Occasional generic TS signature in adversarial mode.
        let use_generic = is_adversarial && rng.random_bool(0.18);

        let async_kw = if is_async { "async " } else { "" };
        let sig_style = rng.random_range(0..3);
        match sig_style {
            0 => {
                // Destructured props with defaults and rest.
                if use_generic {
                    let _ = writeln!(
                        out,
                        "export {async_kw}function Component<T>({{ a, b = 1, items = [], onSelect, ...rest }}: {{ a: T; b?: number; items?: any[]; onSelect?: (v: any) => void; [k: string]: any }}) {{"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "export {async_kw}function Component({{ a, b = 1, items = [], onSelect, ...rest }}: any = {{}}) {{"
                    );
                }
                env.add_const("a".to_owned());
                // `b` is a destructured parameter binding (mutable via reassignment only in adversarial mode).
                env.add_const("b".to_owned());
                env.add_const("items".to_owned());
                env.arrays.push("items".to_owned());
                env.add_const("onSelect".to_owned());
                env.callbacks.push("onSelect".to_owned());
                env.add_const("rest".to_owned());
                env.objects.push("rest".to_owned());
                env.has_rest = true;
            }
            1 => {
                // Plain `props` object (great for optional chains and member-expression tracking).
                if use_generic {
                    let _ = writeln!(
                        out,
                        "export {async_kw}function Component<T>(props: {{ a: T; b?: number; items?: any[]; onSelect?: (v: any) => void; user?: {{ name?: string }} }}) {{"
                    );
                } else {
                    let _ = writeln!(out, "export {async_kw}function Component(props: any) {{");
                }
                env.add_const("props".to_owned());
                env.objects.push("props".to_owned());
                out.push_str("  const a = props?.a;\n");
                out.push_str("  const b = props?.b ?? 1;\n");
                out.push_str("  const items = props?.items ?? [];\n");
                out.push_str("  const onSelect = props?.onSelect;\n");
                env.add_const("a".to_owned());
                env.add_const("b".to_owned());
                env.add_const("items".to_owned());
                env.arrays.push("items".to_owned());
                env.add_const("onSelect".to_owned());
                env.callbacks.push("onSelect".to_owned());
            }
            _ => {
                // Nested destructuring + default object.
                let _ = writeln!(
                    out,
                    "export {async_kw}function Component({{ a, meta: {{ label = \"x\", flag = false }} = {{}}, items = [], onSelect }}: any) {{"
                );
                env.add_const("a".to_owned());
                env.add_const("label".to_owned());
                env.add_const("flag".to_owned());
                env.add_const("items".to_owned());
                env.arrays.push("items".to_owned());
                env.add_const("onSelect".to_owned());
                env.callbacks.push("onSelect".to_owned());
            }
        }

        // Optional directive in adversarial mode (tests annotation/gating/opt-out directives).
        if is_adversarial && rng.random_bool(0.15) {
            match rng.random_range(0..3) {
                0 => out.push_str("  \"use memo\";\n"),
                1 => out.push_str("  \"use no memo\";\n"),
                _ => out.push_str("  \"use memo if(flag)\";\n"),
            }
        }

        // Top-level hooks (always at top level in Clean mode so hooks validation passes!).
        self.emit_top_level_hooks(out, rng, &mut env, template, has_custom_hook);

        // Template-focused body statements.
        self.emit_template_body(out, rng, &mut env, template, has_helper);

        // Additional random compositional statements (1..=3) for structural richness.
        let extra_stmts = rng.random_range(1..=3);
        for _ in 0..extra_stmts {
            emit_random_statement(out, rng, &mut env, 0, has_helper);
        }

        // Adversarial stress injections (only in Adversarial mode).
        if is_adversarial {
            emit_adversarial_snippet(out, rng, &mut env);
        }

        // Final JSX return expression referencing live computed values, callbacks, and child.
        emit_jsx_return(out, rng, &env, has_child);
        out.push_str("}\n");
    }

    fn emit_top_level_hooks(
        &self,
        out: &mut String,
        rng: &mut StdRng,
        env: &mut ScopeEnv,
        template: GeneratorTemplate,
        has_custom_hook: bool,
    ) {
        let is_adversarial = self.config.mode == GeneratorMode::Adversarial;

        // 1. Custom hook call if emitted.
        if has_custom_hook && rng.random_bool(0.8) {
            let dv = env.fresh("derived");
            let du = env.fresh("updateDerived");
            let arg = env.pick_readable(rng);
            let _ = writeln!(out, "  const [{dv}, {du}] = useDerivedValue({arg}, 1);");
            env.add_const(dv.clone());
            env.objects.push(dv);
            env.add_const(du.clone());
            env.callbacks.push(du);
        }

        // 2. `useState` (0..=2).
        let state_count = match template {
            GeneratorTemplate::StatefulHooksAndEvents => rng.random_range(1..=2),
            _ => rng.random_range(0..=2),
        };
        for _ in 0..state_count {
            let st = env.fresh("state");
            let setter = format!("set{}", capitalize(&st));
            let init = match rng.random_range(0..4) {
                0 => "0".to_owned(),
                1 => "\"init\"".to_owned(),
                2 => format!("() => ({} ?? 0)", env.pick_readable(rng)),
                _ => {
                    if env.is_async && is_adversarial && rng.random_bool(0.35) {
                        format!("await Promise.resolve({})", env.pick_readable(rng))
                    } else {
                        "false".to_owned()
                    }
                }
            };
            let _ = writeln!(out, "  const [{st}, {setter}] = useState({init});");
            env.add_const(st);
            env.state_setters.push(setter);
        }

        // 3. `useRef` (0..=1).
        if matches!(
            template,
            GeneratorTemplate::StatefulHooksAndEvents | GeneratorTemplate::TryCatchAndLabeledBlocks
        ) || rng.random_bool(0.45)
        {
            let r = env.fresh("ref");
            let init = if env.is_async && is_adversarial && rng.random_bool(0.4) {
                format!("await Promise.resolve({})", env.pick_readable(rng))
            } else {
                "null".to_owned()
            };
            let _ = writeln!(out, "  const {r} = useRef<any>({init});");
            env.refs.push(r);
        }

        // 4. `useMemo` (0..=1).
        if matches!(
            template,
            GeneratorTemplate::BasicMemoAndProps
                | GeneratorTemplate::ComplexExpressionsAndShadowing
        ) || rng.random_bool(0.55)
        {
            let m = env.fresh("memo");
            let dep1 = env.pick_readable(rng);
            let dep2 = env.pick_readable(rng);
            let body = match rng.random_range(0..3) {
                0 => format!("{{ primary: {dep1}, secondary: {dep2} }}"),
                1 => format!("[{dep1}, {dep2}]"),
                _ => format!("String({dep1}) + \":\" + String({dep2})"),
            };
            let paren_body = if body.starts_with('{') { format!("({body})") } else { body };
            let deps = if dep1 == dep2 { dep1 } else { format!("{dep1}, {dep2}") };
            let _ = writeln!(out, "  const {m} = useMemo(() => {paren_body}, [{deps}]);");
            env.add_const(m.clone());
            if paren_body.starts_with('(') {
                env.objects.push(m);
            } else if paren_body.starts_with('[') {
                env.arrays.push(m);
            }
        }

        // 5. `useCallback` (0..=1).
        if matches!(
            template,
            GeneratorTemplate::StatefulHooksAndEvents
                | GeneratorTemplate::OutliningAndNestedClosures
        ) || rng.random_bool(0.45)
        {
            let cb = env.fresh("handler");
            let dep = env.pick_readable(rng);
            let mut body_lines = Vec::new();
            let mut deps = vec![dep.clone()];
            if let Some(setter) = env.state_setters.first().cloned() {
                body_lines.push(format!("    {setter}((prev: any) => prev ?? value);"));
            }
            if let Some(r) = env.refs.first().cloned() {
                body_lines.push(format!("    {r}.current = value;"));
            }
            if let Some(ext_cb) = env.callbacks.first().cloned() {
                body_lines.push(format!("    {ext_cb}?.(value ?? {dep});"));
                // Keep manual deps exhaustive in Clean mode so components reach codegen.
                if !is_adversarial && !deps.contains(&ext_cb) {
                    deps.push(ext_cb);
                }
            }
            if body_lines.is_empty() {
                body_lines.push(format!("    return [value, {dep}];"));
            }
            let _ = writeln!(out, "  const {cb} = useCallback((value: any) => {{");
            for line in body_lines {
                let _ = writeln!(out, "{line}");
            }
            let _ = writeln!(out, "  }}, [{}]);", deps.join(", "));
            env.add_const(cb.clone());
            env.callbacks.push(cb);
        }

        // 6. `useEffect` (0..=1).
        if matches!(template, GeneratorTemplate::StatefulHooksAndEvents) || rng.random_bool(0.4) {
            let dep = env.pick_readable(rng);
            let _ = writeln!(out, "  useEffect(() => {{");
            if let Some(r) = env.refs.first().cloned() {
                let _ = writeln!(out, "    {r}.current = {dep};");
            } else {
                let tmp = env.fresh("eff");
                let _ = writeln!(out, "    const {tmp} = String({dep});");
                let _ = writeln!(out, "    void {tmp};");
            }
            if rng.random_bool(0.4) {
                out.push_str("    return () => {};\n");
            }
            let _ = writeln!(out, "  }}, [{dep}]);");
        }
    }

    fn emit_template_body(
        &self,
        out: &mut String,
        rng: &mut StdRng,
        env: &mut ScopeEnv,
        template: GeneratorTemplate,
        has_helper: bool,
    ) {
        match template {
            GeneratorTemplate::BasicMemoAndProps => {
                let obj = env.fresh("cfg");
                let v1 = env.pick_readable(rng);
                let v2 = env.pick_readable(rng);
                let _ = writeln!(
                    out,
                    "  const {obj} = {{ key: {v1}, count: {v2}, active: Boolean({v1}) }};"
                );
                env.add_const(obj.clone());
                env.objects.push(obj);

                let arr = env.fresh("list");
                let src_arr = env.pick_array(rng);
                if has_helper {
                    let _ = writeln!(
                        out,
                        "  const {arr} = {src_arr}.map((el: any) => formatItem(el));"
                    );
                } else {
                    let _ =
                        writeln!(out, "  const {arr} = {src_arr}.map((el: any) => String(el));");
                }
                env.add_const(arr.clone());
                env.arrays.push(arr);
            }
            GeneratorTemplate::StatefulHooksAndEvents => {
                let acc = env.fresh("summary");
                let v = env.pick_readable(rng);
                let _ = writeln!(out, "  let {acc} = String({v});");
                env.add_let(acc.clone());
                let _ = writeln!(out, "  if ({v}) {{");
                let _ = writeln!(out, "    {acc} = {acc} + \"!\";");
                out.push_str("  }\n");
                let btn = env.fresh("action");
                let click_body = if let Some(setter) = env.state_setters.first().cloned() {
                    format!("{setter}((prev: any) => !prev)")
                } else if let Some(cb) = env.pick_callback(rng) {
                    format!("{cb}?.({acc})")
                } else {
                    format!("void {acc}")
                };
                let _ = writeln!(
                    out,
                    "  const {btn} = <button type=\"button\" onClick={{() => {{ {click_body}; }}}}>{{{acc}}}</button>;"
                );
                env.add_const(btn.clone());
                env.jsx_nodes.push(btn);
            }
            GeneratorTemplate::EarlyReturnAndControlFlow => {
                // Allocate a local mutable array mutated inside the early-return branch so
                // the early return falls inside a reactive scope (exercising `propagate_early_returns`
                // and `Symbol.for("react.early_return_sentinel")`).
                let cond = env.pick_readable(rng);
                let bucket = env.fresh("erList");
                let _ = writeln!(out, "  const {bucket}: any[] = [];");
                env.add_const(bucket.clone());
                env.arrays.push(bucket.clone());
                let _ = writeln!(out, "  if (!{cond}) {{");
                let _ = writeln!(out, "    {bucket}.push({cond});");
                let _ = writeln!(out, "    return <div data-empty=\"true\">{{{bucket}}}</div>;");
                out.push_str("  }\n");
                let _ = writeln!(out, "  {bucket}.push(String({cond}));");
                let er_node = env.fresh("erNode");
                let _ = writeln!(
                    out,
                    "  const {er_node} = <em data-er={{{bucket}.length}}>{{{bucket}}}</em>;"
                );
                env.add_const(er_node.clone());
                env.jsx_nodes.push(er_node);

                let tag = env.fresh("tag");
                let _ = writeln!(out, "  let {tag} = \"default\";");
                env.add_let(tag.clone());
                let _ = writeln!(out, "  switch (typeof {cond}) {{");
                out.push_str("    case \"number\":\n");
                let _ = writeln!(out, "      {tag} = \"num\";\n      break;");
                out.push_str("    case \"string\":\n");
                let _ = writeln!(out, "      {tag} = \"str\";\n      break;");
                out.push_str("    default:\n");
                let _ = writeln!(out, "      {tag} = \"other\";\n      break;");
                out.push_str("  }\n");

                if rng.random_bool(0.5) {
                    let _ = writeln!(out, "  if ({tag} === \"num\") {{");
                    let _ = writeln!(
                        out,
                        "    return <section data-tag={{{tag}}}>{{{bucket}}}</section>;"
                    );
                    out.push_str("  }\n");
                }
            }
            GeneratorTemplate::LoopsAndMutations => {
                let total = env.fresh("total");
                let acc = env.fresh("acc");
                let src_arr = env.pick_array(rng);
                let _ = writeln!(out, "  let {total} = 0;");
                let _ = writeln!(out, "  let {acc}: any[] = [];");
                env.add_let(total.clone());
                env.add_let(acc.clone());
                env.arrays.push(acc.clone());

                match rng.random_range(0..3) {
                    0 => {
                        let _ = writeln!(out, "  for (const item of {src_arr}) {{");
                        let _ = writeln!(out, "    {total} += 1;");
                        if self.config.allow_known_hangs && rng.random_bool(0.15) {
                            // Known HEAD Bug 1 trigger (guarded behind `allow_known_hangs`).
                            let _ = writeln!(out, "    {acc} = [item, ...{acc}];");
                        } else if rng.random_bool(0.5) {
                            let _ = writeln!(out, "    {acc}.push(item);");
                        } else {
                            let _ = writeln!(out, "    {acc} = [...{acc}, item];");
                        }
                        out.push_str("  }\n");
                    }
                    1 => {
                        let idx = env.fresh("i");
                        let _ = writeln!(
                            out,
                            "  for (let {idx} = 0; {idx} < {src_arr}.length; {idx} += 1) {{"
                        );
                        let _ = writeln!(out, "    const el = {src_arr}[{idx}];");
                        let _ = writeln!(
                            out,
                            "    if (el != null) {{ {acc}.push(el); {total} += {idx}; }}"
                        );
                        out.push_str("  }\n");
                    }
                    _ => {
                        let step = env.fresh("step");
                        let _ = writeln!(out, "  let {step} = 0;");
                        let _ = writeln!(out, "  while ({step} < 3) {{");
                        let _ = writeln!(out, "    {acc}.push({step});");
                        let _ = writeln!(out, "    {total} += {step};");
                        let _ = writeln!(out, "    {step} += 1;");
                        out.push_str("  }\n");
                    }
                }

                // Mutate a freshly constructed local object before it freezes into JSX.
                let box_var = env.fresh("box");
                let _ = writeln!(out, "  const {box_var}: any = {{ count: {total} }};");
                let _ = writeln!(out, "  {box_var}.items = {acc};");
                env.add_const(box_var.clone());
                env.objects.push(box_var);
            }
            GeneratorTemplate::OptionalChainsAndNullish => {
                let base = env.pick_object(rng).unwrap_or_else(|| env.pick_readable(rng));
                let arr = env.pick_array(rng);
                let opt1 = env.fresh("opt");
                let opt2 = env.fresh("head");
                let _ = writeln!(
                    out,
                    "  const {opt1} = {base}?.user?.name ?? {base}?.label ?? \"anon\";"
                );
                let _ = writeln!(out, "  const {opt2} = {arr}?.[0]?.value ?? {arr}?.[0] ?? null;");
                env.add_const(opt1.clone());
                env.add_const(opt2);

                if let Some(cb) = env.pick_callback(rng) {
                    let res = env.fresh("cbRes");
                    let _ = writeln!(out, "  const {res} = {cb}?.({opt1}) ?? {opt1};");
                    env.add_const(res);
                }
            }
            GeneratorTemplate::TryCatchAndLabeledBlocks => {
                let res = env.fresh("parsed");
                let v = env.pick_readable(rng);
                let _ = writeln!(out, "  let {res}: any = null;");
                env.add_let(res.clone());
                out.push_str("  try {\n");
                let _ = writeln!(out, "    {res} = JSON.stringify({v});");
                out.push_str("  } catch (err) {\n");
                let _ = writeln!(out, "    {res} = String(err);");
                out.push_str("  }\n");

                let lbl = env.fresh("blk");
                let out_v = env.fresh("chosen");
                let _ = writeln!(out, "  let {out_v} = {res};");
                env.add_let(out_v.clone());
                let _ = writeln!(out, "  {lbl}: {{");
                let _ = writeln!(out, "    if (!{v}) {{ break {lbl}; }}");
                let _ = writeln!(out, "    {out_v} = String({v});");
                out.push_str("  }\n");

                // Render both `res` and `out_v` into a JSX badge so the try/catch and labeled
                // block values stay live through DCE and reactive-scope formation.
                let badge = env.fresh("tryBadge");
                let _ = writeln!(
                    out,
                    "  const {badge} = <output data-raw={{{res}}}>{{{out_v}}}</output>;"
                );
                env.add_const(badge.clone());
                env.jsx_nodes.push(badge);
            }
            GeneratorTemplate::OutliningAndNestedClosures => {
                let src_arr = env.pick_array(rng);
                let v = env.pick_readable(rng);
                let rows = env.fresh("rows");
                let _ = writeln!(
                    out,
                    "  const {rows} = {src_arr}.map((item: any, idx: number) => <section key={{idx}}><span>{{String({v})}}</span><em>{{String(item)}}</em></section>);"
                );
                env.add_const(rows.clone());
                env.jsx_nodes.push(rows);

                let helper_fn = env.fresh("formatRow");
                let _ = writeln!(
                    out,
                    "  function {helper_fn}(x: any) {{\n    return <em>{{String(x)}}</em>;\n  }}"
                );
                let badge = env.fresh("badge");
                let _ = writeln!(out, "  const {badge} = {helper_fn}({v});");
                env.add_const(badge.clone());
                env.jsx_nodes.push(badge);

                // In Clean mode, emit a plain object without a method to avoid noisy SSR Bug 6 hits
                // unless adversarial mode is active (adversarial mode exercises object methods directly).
                if self.config.mode == GeneratorMode::Adversarial {
                    let meth_obj = env.fresh("methObj");
                    let _ =
                        writeln!(out, "  const {meth_obj} = {{ compute() {{ return {v}; }} }};");
                    env.add_const(meth_obj.clone());
                    env.objects.push(meth_obj);
                }
            }
            GeneratorTemplate::ComplexExpressionsAndShadowing => {
                let v1 = env.pick_readable(rng);
                let v2 = env.pick_readable(rng);
                let shadow = env.fresh("val");
                let _ = writeln!(out, "  let {shadow}: any = {v1};");
                env.add_let(shadow.clone());

                // Nested block with shadowed binding (tests lexical scoping & SSA renaming).
                let _ = writeln!(out, "  if ({v2}) {{");
                let _ = writeln!(out, "    const {shadow} = {{ inner: {v2} }};");
                let _ = writeln!(out, "    void {shadow}.inner;");
                out.push_str("  }\n");

                let key_var = env.fresh("k");
                let dyn_obj = env.fresh("dynObj");
                let _ = writeln!(out, "  const {key_var} = `k_${{String({v1})}}`;");
                let _ = writeln!(
                    out,
                    "  const {dyn_obj} = {{ [{key_var}]: {shadow}, ...(typeof {v2} === \"object\" && {v2} ? {v2} : {{}}) }};"
                );
                env.add_const(key_var);
                env.add_const(dyn_obj.clone());
                env.objects.push(dyn_obj);
            }
        }
    }
}

fn emit_random_statement(
    out: &mut String,
    rng: &mut StdRng,
    env: &mut ScopeEnv,
    depth: usize,
    has_helper: bool,
) {
    let indent = "  ".repeat(depth + 1);
    let choice = rng.random_range(0..7);
    match choice {
        0 => {
            // Local `const` derived value.
            let name = env.fresh("c");
            let expr = emit_expr(rng, env, 0, has_helper);
            let _ = writeln!(out, "{indent}const {name} = {expr};");
            env.add_const(name);
        }
        1 => {
            // Local `let` + conditional update.
            let name = env.fresh("m");
            let init = emit_expr(rng, env, 0, has_helper);
            let cond = env.pick_readable(rng);
            let next = emit_expr(rng, env, 0, has_helper);
            let _ = writeln!(out, "{indent}let {name} = {init};");
            env.add_let(name.clone());
            let _ = writeln!(out, "{indent}if ({cond}) {{");
            let _ = writeln!(out, "{indent}  {name} = {next};");
            let _ = writeln!(out, "{indent}}}");
        }
        2 if depth < 2 => {
            // Scoped `if / else` block with snapshot/restore.
            let cond = env.pick_readable(rng);
            let _ = writeln!(out, "{indent}if ({cond}) {{");
            let snap = env.snapshot();
            emit_random_statement(out, rng, env, depth + 1, has_helper);
            env.restore(&snap);
            if rng.random_bool(0.5) {
                let _ = writeln!(out, "{indent}}} else {{");
                let snap2 = env.snapshot();
                emit_random_statement(out, rng, env, depth + 1, has_helper);
                env.restore(&snap2);
            }
            let _ = writeln!(out, "{indent}}}");
        }
        3 => {
            // Local array + filter/map closure.
            let arr = env.fresh("arr");
            let src = env.pick_array(rng);
            let v = env.pick_readable(rng);
            let _ = writeln!(out, "{indent}const {arr} = {src}.filter((x: any) => x !== {v});");
            env.add_const(arr.clone());
            env.arrays.push(arr);
        }
        4 => {
            // Local object literal with spread or nested object.
            let obj = env.fresh("obj");
            let v1 = env.pick_readable(rng);
            let v2 = env.pick_readable(rng);
            let _ = writeln!(out, "{indent}const {obj} = {{ first: {v1}, second: {v2} }};");
            env.add_const(obj.clone());
            env.objects.push(obj);
        }
        5 => {
            // Local JSX fragment or element.
            let node = env.fresh("el");
            let v = env.pick_readable(rng);
            let _ = writeln!(
                out,
                "{indent}const {node} = <span data-v={{{v}}}>{{String({v})}}</span>;"
            );
            env.add_const(node.clone());
            env.jsx_nodes.push(node);
        }
        _ => {
            // Reassign an existing `let` binding if one is in scope, else create a closure.
            if let Some(target) = env.pick_mutable(rng) {
                let rhs = emit_expr(rng, env, 0, has_helper);
                let _ = writeln!(out, "{indent}{target} = {rhs};");
            } else {
                let fn_var = env.fresh("fn");
                let cap = env.pick_readable(rng);
                let _ = writeln!(out, "{indent}const {fn_var} = (arg: any) => arg ?? {cap};");
                env.add_const(fn_var.clone());
                env.callbacks.push(fn_var);
            }
        }
    }
}

fn emit_adversarial_snippet(out: &mut String, rng: &mut StdRng, env: &mut ScopeEnv) {
    let v = env.pick_readable(rng);
    match rng.random_range(0..6) {
        0 => {
            // Conditional hook call (Rules-of-Hooks violation -> exercises validator & lint).
            let cond_st = env.fresh("badHook");
            let _ = writeln!(
                out,
                "  if ({v}) {{\n    const [{cond_st}] = useState(0);\n    void {cond_st};\n  }}"
            );
        }
        1 => {
            // Parenthesized hook / method callee + TS cast.
            let joined = env.fresh("joined");
            let arr = env.pick_array(rng);
            let _ = writeln!(out, "  const {joined} = ({arr}.join)(\",\") as string;");
            env.add_const(joined);
        }
        2 => {
            // Impure render call + void useMemo (exercises Purity & VoidUseMemo validators).
            let r = env.fresh("rand");
            let _ = writeln!(out, "  const {r} = Math.random();");
            let _ = writeln!(out, "  useMemo(() => {{ void {r}; }}, [{r}]);");
            env.add_const(r);
        }
        3 => {
            // Object literal with method + computed key.
            let o = env.fresh("advObj");
            let _ =
                writeln!(out, "  const {o} = {{ getValue() {{ return {v}; }}, [\"k\"]: {v} }};");
            env.add_const(o.clone());
            env.objects.push(o);
        }
        4 => {
            // Inline assignment inside sequence expression (uses fresh local `let`).
            let tmp = env.fresh("seq");
            let res = env.fresh("seqRes");
            let _ = writeln!(out, "  let {tmp}: any = 0;");
            let _ = writeln!(out, "  const {res} = ({tmp} = {v}, {tmp});");
            env.add_let(tmp);
            env.add_const(res);
        }
        _ => {
            // Ref read during render or setState in conditional render if available.
            if let Some(r) = env.refs.first().cloned() {
                let rv = env.fresh("refVal");
                let _ = writeln!(out, "  const {rv} = {r}.current;");
                env.add_const(rv);
            } else if let Some(setter) = env.state_setters.first().cloned() {
                let _ = writeln!(out, "  if (!{v}) {{ {setter}({v}); }}");
            }
        }
    }
}

fn emit_plain_helper(out: &mut String, rng: &mut StdRng) {
    match rng.random_range(0..2) {
        0 => {
            out.push_str(
                "function formatItem(x: any) {\n  return x == null ? \"\" : String(x);\n}\n\n",
            );
        }
        _ => {
            out.push_str(
                "function formatItem(x: any) {\n  if (typeof x === \"number\") return x * 2;\n  return String(x ?? \"\");\n}\n\n",
            );
        }
    }
}

fn emit_child_component(out: &mut String, rng: &mut StdRng) {
    if rng.random_bool(0.5) {
        out.push_str(
            "function Child({ value, onAction }: any) {\n  return <span onClick={() => onAction?.(value)}>{String(value)}</span>;\n}\n\n",
        );
    } else {
        out.push_str(
            "function Child(props: any) {\n  const text = props?.value ?? \"none\";\n  return <div data-child={text}>{String(text)}</div>;\n}\n\n",
        );
    }
}

fn emit_expr(rng: &mut StdRng, env: &ScopeEnv, depth: usize, has_helper: bool) -> String {
    if depth >= 2 {
        return env.pick_readable(rng);
    }
    match rng.random_range(0..8) {
        0 => env.pick_readable(rng),
        1 => {
            let a = env.pick_readable(rng);
            let b = env.pick_readable(rng);
            format!("{a} ?? {b}")
        }
        2 => {
            let cond = env.pick_readable(rng);
            let t = emit_expr(rng, env, depth + 1, has_helper);
            let f = emit_expr(rng, env, depth + 1, has_helper);
            format!("({cond} ? {t} : {f})")
        }
        3 => {
            let obj = env.pick_object(rng).unwrap_or_else(|| env.pick_readable(rng));
            format!("{obj}?.value ?? 0")
        }
        4 => {
            let arr = env.pick_array(rng);
            format!("{arr}.length")
        }
        5 => {
            let v = env.pick_readable(rng);
            if has_helper { format!("formatItem({v})") } else { format!("String({v})") }
        }
        6 => {
            let a = env.pick_readable(rng);
            let b = env.pick_readable(rng);
            format!("[{a}, {b}]")
        }
        _ => {
            let a = env.pick_readable(rng);
            format!("Boolean({a})")
        }
    }
}

fn emit_jsx_return(out: &mut String, rng: &mut StdRng, env: &ScopeEnv, has_child: bool) {
    let primary = env.pick_readable(rng);
    let secondary = env.pick_readable(rng);
    let spread = if env.has_rest && rng.random_bool(0.7) { " {...rest}" } else { "" };
    let on_click = if let Some(cb) = env.pick_callback(rng) {
        format!(" onClick={{() => {cb}?.({primary})}}")
    } else {
        String::new()
    };

    let _ = writeln!(out, "  return (");
    let _ = writeln!(out, "    <div data-p={{{primary}}}{on_click}{spread}>");
    if has_child {
        let cb_attr =
            env.callbacks.first().map_or_else(String::new, |cb| format!(" onAction={{{cb}}}"));
        let _ = writeln!(out, "      <Child value={{{secondary}}}{cb_attr} />");
    }
    for node in env.jsx_nodes.iter().take(2) {
        let _ = writeln!(out, "      {{{node}}}");
    }
    let _ = writeln!(out, "      <span>{{String({primary})}}</span>");
    let _ = writeln!(out, "    </div>");
    let _ = writeln!(out, "  );");
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |first| {
        let mut res = first.to_uppercase().to_string();
        res.push_str(chars.as_str());
        res
    })
}
