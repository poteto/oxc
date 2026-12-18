//! Reactive Scope Plan Guidance: optimization-plan fingerprinting and novelty-guided
//! seed scheduling (modeled on SQLancer QPG).
//!
//! Instead of guiding generation solely by raw host-code edge coverage, we
//! fingerprint each compiled output's reactive optimization plan (cache slots,
//! reactive scope guards and nesting depth, outlined helper functions, early-return
//! and memo-cache sentinels, and bailout diagnostic categories) and prioritize
//! templates and seeds that discover unseen compilation plans.

use std::fmt;

use oxc_ast::ast::{
    BindingIdentifier, CallExpression, Expression, Function, IfStatement, Program, Statement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_react_compiler::{
    ErrorCategory, FunctionCompilationOutcome, FunctionCompilationOutcomeKind,
};
use rustc_hash::FxHashMap;

/// Exact metrics extracted from one compiled program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompilationPlanMetrics {
    pub rewritten: bool,
    pub cache_slots: u32,
    pub scope_guards: u32,
    pub max_scope_depth: u32,
    pub outlined_helpers: u32,
    pub has_early_return_sentinel: bool,
    pub has_memo_cache_sentinel: bool,
    pub compiled_fns: u32,
    pub bailed_out_fns: u32,
    pub bailout_mask: u32,
}

impl CompilationPlanMetrics {
    /// Convert exact metrics into a compact, regularized [`CompilationPlanFingerprint`]
    /// suitable for deduplicating equivalent optimization plans.
    pub fn fingerprint(self) -> CompilationPlanFingerprint {
        CompilationPlanFingerprint {
            rewritten: self.rewritten,
            cache_slot_bucket: bucket_count(self.cache_slots),
            scope_guard_bucket: bucket_small(self.scope_guards),
            max_scope_depth: u8::try_from(self.max_scope_depth.min(6)).unwrap_or(6),
            outlined_helper_bucket: u8::try_from(self.outlined_helpers.min(4)).unwrap_or(4),
            has_early_return_sentinel: self.has_early_return_sentinel,
            has_memo_cache_sentinel: self.has_memo_cache_sentinel,
            compiled_fn_count: u8::try_from(self.compiled_fns.min(4)).unwrap_or(4),
            bailout_mask: self.bailout_mask,
        }
    }
}

/// Compact structural fingerprint of a compiled output's reactive optimization plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct CompilationPlanFingerprint {
    pub rewritten: bool,
    pub cache_slot_bucket: u8,
    pub scope_guard_bucket: u8,
    pub max_scope_depth: u8,
    pub outlined_helper_bucket: u8,
    pub has_early_return_sentinel: bool,
    pub has_memo_cache_sentinel: bool,
    pub compiled_fn_count: u8,
    pub bailout_mask: u32,
}

impl fmt::Display for CompilationPlanFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "rw={} fns={} slots_b={} guards_b={} depth={} outlined={} early_ret={} sentinel={} bailout=0x{:06x}",
            u8::from(self.rewritten),
            self.compiled_fn_count,
            self.cache_slot_bucket,
            self.scope_guard_bucket,
            self.max_scope_depth,
            self.outlined_helper_bucket,
            u8::from(self.has_early_return_sentinel),
            u8::from(self.has_memo_cache_sentinel),
            self.bailout_mask,
        )
    }
}

/// Regularize larger slot counts so plans cluster cleanly by optimization regime.
const fn bucket_count(n: u32) -> u8 {
    match n {
        0 => 0,
        1 => 1,
        2 => 2,
        3..=4 => 3,
        5..=8 => 4,
        9..=16 => 5,
        17..=32 => 6,
        _ => 7,
    }
}

const fn bucket_small(n: u32) -> u8 {
    match n {
        0 => 0,
        1 => 1,
        2 => 2,
        3..=4 => 3,
        5..=8 => 4,
        _ => 5,
    }
}

/// Stable bit index for an [`ErrorCategory`] name from `OxcDiagnostic::code.number`.
pub fn error_category_bit(category_name: &str) -> Option<u32> {
    let idx = match category_name {
        "Hooks" => 0,
        "CapitalizedCalls" => 1,
        "StaticComponents" => 2,
        "UseMemo" => 3,
        "VoidUseMemo" => 4,
        "PreserveManualMemo" => 5,
        "MemoDependencies" => 6,
        "IncompatibleLibrary" => 7,
        "Immutability" => 8,
        "Globals" => 9,
        "Refs" => 10,
        "EffectExhaustiveDependencies" => 11,
        "EffectSetState" => 12,
        "EffectDerivationsOfState" => 13,
        "ErrorBoundaries" => 14,
        "Purity" => 15,
        "RenderSetState" => 16,
        "Invariant" => 17,
        "Todo" => 18,
        "Syntax" => 19,
        "UnsupportedSyntax" => 20,
        "Config" => 21,
        "Gating" => 22,
        "Suppression" => 23,
        _ => return None,
    };
    Some(1_u32 << idx)
}

/// Bitmask helper for a typed [`ErrorCategory`].
pub fn error_category_to_bit(category: ErrorCategory) -> u32 {
    error_category_bit(category.as_str()).unwrap_or(0)
}

/// Compute [`CompilationPlanMetrics`] from a compiled [`Program`], per-function
/// outcomes, and bailout category bitmask.
pub fn extract_plan_metrics(
    program: &Program<'_>,
    rewritten: bool,
    outcomes: &[FunctionCompilationOutcome],
    bailout_mask: u32,
) -> CompilationPlanMetrics {
    let mut metrics = CompilationPlanMetrics { rewritten, bailout_mask, ..Default::default() };

    let mut slots_from_outcomes = 0_u32;
    for outcome in outcomes {
        match outcome.kind {
            FunctionCompilationOutcomeKind::Compiled => {
                metrics.compiled_fns = metrics.compiled_fns.saturating_add(1);
                slots_from_outcomes =
                    slots_from_outcomes.saturating_add(outcome.memo_slots.unwrap_or(0));
            }
            FunctionCompilationOutcomeKind::Bailout => {
                metrics.bailed_out_fns = metrics.bailed_out_fns.saturating_add(1);
            }
            FunctionCompilationOutcomeKind::Skipped
            | FunctionCompilationOutcomeKind::OptedOut
            | FunctionCompilationOutcomeKind::Analyzed => {}
        }
    }

    if rewritten {
        let mut visitor = PlanAstVisitor::default();
        visitor.visit_program(program);
        metrics.scope_guards = visitor.scope_guards;
        metrics.max_scope_depth = visitor.max_scope_depth;
        metrics.outlined_helpers = visitor.outlined_helpers;
        metrics.has_early_return_sentinel = visitor.has_early_return_sentinel;
        metrics.has_memo_cache_sentinel = visitor.has_memo_cache_sentinel;
        metrics.cache_slots =
            if slots_from_outcomes > 0 { slots_from_outcomes } else { visitor.ast_cache_slots };
    } else {
        metrics.cache_slots = slots_from_outcomes;
    }

    metrics
}

#[derive(Default)]
struct PlanAstVisitor {
    scope_guards: u32,
    cur_scope_depth: u32,
    max_scope_depth: u32,
    outlined_helpers: u32,
    ast_cache_slots: u32,
    has_early_return_sentinel: bool,
    has_memo_cache_sentinel: bool,
}

impl<'a> Visit<'a> for PlanAstVisitor {
    fn visit_program(&mut self, program: &Program<'a>) {
        // Count top-level outlined helper declarations (`function _temp*` or `const _temp* = ...`).
        for stmt in &program.body {
            match stmt {
                Statement::FunctionDeclaration(func) => {
                    if is_outlined_name(func.id.as_ref()) {
                        self.outlined_helpers = self.outlined_helpers.saturating_add(1);
                    }
                }
                Statement::VariableDeclaration(decl) => {
                    for declarator in &decl.declarations {
                        if let oxc_ast::ast::BindingPattern::BindingIdentifier(id) = &declarator.id
                            && is_outlined_ident_name(id.name.as_str())
                        {
                            self.outlined_helpers = self.outlined_helpers.saturating_add(1);
                        }
                    }
                }
                _ => {}
            }
        }
        walk::walk_program(self, program);
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
        let prev_depth = self.cur_scope_depth;
        self.cur_scope_depth = 0;
        walk::walk_function(self, func, flags);
        self.cur_scope_depth = prev_depth;
    }

    fn visit_if_statement(&mut self, stmt: &IfStatement<'a>) {
        if expr_is_memo_cache_guard(&stmt.test) {
            self.scope_guards = self.scope_guards.saturating_add(1);
            self.cur_scope_depth = self.cur_scope_depth.saturating_add(1);
            if self.cur_scope_depth > self.max_scope_depth {
                self.max_scope_depth = self.cur_scope_depth;
            }
            walk::walk_if_statement(self, stmt);
            self.cur_scope_depth = self.cur_scope_depth.saturating_sub(1);
        } else {
            walk::walk_if_statement(self, stmt);
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Some(slots) = extract_memo_cache_alloc_slots(call) {
            self.ast_cache_slots = self.ast_cache_slots.saturating_add(slots);
        }
        if let Some(sentinel) = extract_symbol_for_arg(call) {
            if sentinel == "react.early_return_sentinel" {
                self.has_early_return_sentinel = true;
            } else if sentinel == "react.memo_cache_sentinel" {
                self.has_memo_cache_sentinel = true;
            }
        }
        walk::walk_call_expression(self, call);
    }
}

fn is_outlined_ident_name(name: &str) -> bool {
    name.starts_with("_temp") || name.starts_with("_Temp")
}

fn is_outlined_name(id: Option<&BindingIdentifier<'_>>) -> bool {
    id.is_some_and(|binding| is_outlined_ident_name(binding.name.as_str()))
}

/// Detect compiler memo-cache allocation calls like `_c(5)` or `c(5)`.
fn extract_memo_cache_alloc_slots(call: &CallExpression<'_>) -> Option<u32> {
    let callee_is_c = match call.callee.without_parentheses() {
        Expression::Identifier(id) => matches!(id.name.as_str(), "_c" | "c"),
        _ => false,
    };
    if !callee_is_c || call.arguments.len() != 1 {
        return None;
    }
    if let Some(Expression::NumericLiteral(lit)) = call.arguments[0].as_expression()
        && lit.value.is_finite()
        && lit.value >= 0.0
    {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Some(lit.value as u32);
    }
    None
}

/// Detect `Symbol.for("...")` or `globalThis.Symbol.for("...")`.
fn extract_symbol_for_arg<'a>(call: &'a CallExpression<'a>) -> Option<&'a str> {
    let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
        return None;
    };
    if member.property.name.as_str() != "for" {
        return None;
    }
    let is_symbol = match member.object.without_parentheses() {
        Expression::Identifier(id) => id.name.as_str() == "Symbol",
        Expression::StaticMemberExpression(outer) => {
            outer.property.name.as_str() == "Symbol"
                && matches!(
                    outer.object.without_parentheses(),
                    Expression::Identifier(id) if id.name.as_str() == "globalThis"
                )
        }
        _ => false,
    };
    if !is_symbol || call.arguments.len() != 1 {
        return None;
    }
    if let Some(Expression::StringLiteral(lit)) = call.arguments[0].as_expression() {
        return lit.value.as_str();
    }
    None
}

/// Check whether an `if` condition tests one or more memo cache slots `$[k]`.
fn expr_is_memo_cache_guard(expr: &Expression<'_>) -> bool {
    match expr.without_parentheses() {
        Expression::BinaryExpression(bin) => {
            expr_is_dollar_slot(&bin.left) || expr_is_dollar_slot(&bin.right)
        }
        Expression::LogicalExpression(log) => {
            expr_is_memo_cache_guard(&log.left) || expr_is_memo_cache_guard(&log.right)
        }
        Expression::UnaryExpression(un) => expr_is_memo_cache_guard(&un.argument),
        _ => false,
    }
}

fn expr_is_dollar_slot(expr: &Expression<'_>) -> bool {
    let Expression::ComputedMemberExpression(member) = expr.without_parentheses() else {
        return false;
    };
    matches!(
        member.object.without_parentheses(),
        Expression::Identifier(id) if id.name.as_str().starts_with('$')
    )
}

/// A seed retained in the [`PlanCorpus`] because it discovered a novel compilation plan.
#[derive(Debug, Clone)]
pub struct PlanSeed {
    pub source: String,
    pub fingerprint: CompilationPlanFingerprint,
    pub template_id: usize,
}

/// Novelty-guided corpus tracking seen compilation plans and adaptive template weights.
#[derive(Debug, Clone)]
pub struct PlanCorpus {
    counts: FxHashMap<CompilationPlanFingerprint, usize>,
    seeds: Vec<PlanSeed>,
    template_weights: Vec<f64>,
    max_seeds: usize,
    total_observations: usize,
}

impl PlanCorpus {
    pub fn new(num_templates: usize, max_seeds: usize) -> Self {
        Self {
            counts: FxHashMap::default(),
            seeds: Vec::new(),
            template_weights: vec![1.0; num_templates.max(1)],
            max_seeds: max_seeds.max(16),
            total_observations: 0,
        }
    }

    /// Record a compiled output's plan. Returns `true` if this plan is novel (first time seen).
    pub fn observe(
        &mut self,
        fingerprint: CompilationPlanFingerprint,
        template_id: usize,
        source: Option<&str>,
    ) -> bool {
        self.total_observations = self.total_observations.saturating_add(1);
        let entry = self.counts.entry(fingerprint).or_insert(0);
        *entry = entry.saturating_add(1);
        let is_novel = *entry == 1;

        if template_id < self.template_weights.len() {
            if is_novel {
                // Boost weight of templates that uncover unseen compilation plans,
                // capped gently so no template family is starved under multi-profile sweeps.
                let bonus = if fingerprint.rewritten { 0.75 } else { 0.35 };
                self.template_weights[template_id] =
                    (self.template_weights[template_id] + bonus).min(8.0);
            } else if *entry > 8 {
                // Gently cool saturated templates while keeping a non-zero exploration floor.
                self.template_weights[template_id] =
                    (self.template_weights[template_id] * 0.985).max(0.5);
            }
        }

        if is_novel
            && let Some(src) = source
            && self.seeds.len() < self.max_seeds
        {
            self.seeds.push(PlanSeed { source: src.to_owned(), fingerprint, template_id });
        }

        is_novel
    }

    /// Merge another corpus's plan counts into this one (for parallel sweeps).
    pub fn merge_counts(&mut self, other: &Self) {
        self.total_observations = self.total_observations.saturating_add(other.total_observations);
        for (&fp, &count) in &other.counts {
            *self.counts.entry(fp).or_insert(0) += count;
        }
    }

    /// Select a template index proportionally to its novelty-adjusted weight.
    pub fn pick_template(&self, unit_sample: f64) -> usize {
        let total: f64 = self.template_weights.iter().sum();
        if total <= 0.0 {
            return 0;
        }
        let mut target = unit_sample.clamp(0.0, 0.999_999_9) * total;
        for (idx, &w) in self.template_weights.iter().enumerate() {
            if target < w {
                return idx;
            }
            target -= w;
        }
        self.template_weights.len().saturating_sub(1)
    }

    /// Pick a seed inversely weighted by how saturated its plan currently is
    /// (rarest plans receive highest mutation priority).
    pub fn pick_rare_seed(&self, unit_sample: f64) -> Option<&PlanSeed> {
        if self.seeds.is_empty() {
            return None;
        }
        let weights: Vec<f64> = self
            .seeds
            .iter()
            .map(|seed| {
                let hits = self.counts.get(&seed.fingerprint).copied().unwrap_or(1);
                let rewrite_mult = if seed.fingerprint.rewritten { 2.0 } else { 0.5 };
                #[expect(clippy::cast_precision_loss)]
                let rarity = 1.0 / (hits as f64).sqrt();
                rarity * rewrite_mult
            })
            .collect();
        let total: f64 = weights.iter().sum();
        let mut target = unit_sample.clamp(0.0, 0.999_999_9) * total;
        for (idx, &w) in weights.iter().enumerate() {
            if target < w {
                return self.seeds.get(idx);
            }
            target -= w;
        }
        self.seeds.last()
    }

    pub fn unique_plans(&self) -> usize {
        self.counts.len()
    }

    pub fn total_observations(&self) -> usize {
        self.total_observations
    }

    pub fn seed_count(&self) -> usize {
        self.seeds.len()
    }

    pub fn rewritten_plans(&self) -> usize {
        self.counts.keys().filter(|fp| fp.rewritten).count()
    }

    pub fn early_return_plans(&self) -> usize {
        self.counts.keys().filter(|fp| fp.has_early_return_sentinel).count()
    }

    pub fn outlined_plans(&self) -> usize {
        self.counts.keys().filter(|fp| fp.outlined_helper_bucket > 0).count()
    }

    pub fn bailout_plans(&self) -> usize {
        self.counts.keys().filter(|fp| fp.bailout_mask != 0).count()
    }

    /// Top `k` most frequent plans, sorted deterministically by `(count desc, fingerprint asc)`.
    pub fn top_plans(&self, k: usize) -> Vec<(CompilationPlanFingerprint, usize)> {
        let mut items: Vec<_> = self.counts.iter().map(|(&fp, &c)| (fp, c)).collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(k);
        items
    }
}
