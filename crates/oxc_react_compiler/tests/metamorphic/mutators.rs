//! Semantics-preserving source-level AST mutators for metamorphic relations.
//!
//! All mutators apply span-accurate patches to the pristine fixture source so
//! pragma headers, inline `eslint-disable` comments, and original formatting
//! are preserved without passing through `oxc_codegen`.

use std::cmp::Reverse;

use oxc_ast::ast::{
    ArrayExpressionElement, ArrowFunctionBody, ArrowFunctionExpression,
    AssignmentTargetPropertyIdentifier, BindingIdentifier, BindingPattern, BindingProperty,
    BlockStatement, CallExpression, ChainExpression, ComputedMemberExpression, Expression,
    FormalParameter, Function, FunctionBody, IdentifierReference, ImportDeclarationSpecifier,
    JSXElement, JSXElementName, JSXExpressionContainer, NewExpression, ObjectProperty, Program,
    Statement, StaticMemberExpression, SwitchCase, TSAsExpression, TSCallSignatureDeclaration,
    TSConditionalType, TSConstructSignatureDeclaration, TSConstructorType, TSEnumDeclaration,
    TSFunctionType, TSIndexSignature, TSInferType, TSInterfaceDeclaration, TSMappedType,
    TSMethodSignature, TSNamespaceDeclaration, TSNonNullExpression, TSSatisfiesExpression,
    TSTypeAliasDeclaration, TSTypeAssertion, TaggedTemplateExpression, UnaryExpression,
    UnaryOperator, VariableDeclarator, WithStatement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_react_compiler::PluginOptions;
use oxc_semantic::{ScopeFlags, ScopeId, Semantic, SymbolFlags, SymbolId};
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::keyword::is_reserved_keyword;
use rustc_hash::{FxHashMap, FxHashSet};

/// Disjoint span replacement (`start..end` replaced with `text`).
#[derive(Debug, Clone)]
struct SpanEdit {
    start: usize,
    end: usize,
    text: String,
}

fn apply_disjoint_edits(source: &str, mut edits: Vec<SpanEdit>) -> String {
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(source.len() + 128);
    let mut cursor = 0;
    for edit in edits {
        debug_assert!(edit.start >= cursor, "overlapping edits at {} < {}", edit.start, cursor);
        out.push_str(&source[cursor..edit.start]);
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&source[cursor..]);
    out
}

/// Properly nested or disjoint span wraps `(span, prefix, suffix)` plus
/// optional point insertions (such as explicit ASI semicolons).
fn apply_wraps_and_inserts(
    source: &str,
    wraps: &[(Span, &'static str, &'static str)],
    point_inserts: &[(usize, &'static str)],
) -> String {
    // Event ordering at the same byte offset:
    // 1. Point inserts (e.g. `;` terminating a prior statement)
    // 2. Close suffixes (`)` / ` as any)` / `!`), inner span first (larger start first)
    // 3. Open prefixes (`(`), outer span first (larger end first)
    #[derive(Eq, PartialEq, Ord, PartialOrd)]
    struct Event {
        offset: usize,
        kind: u8, // 0 = point insert, 1 = close, 2 = open
        tie_break: Reverse<usize>,
        text: &'static str,
    }

    let mut seen_spans = FxHashSet::default();
    let mut events = Vec::with_capacity(wraps.len() * 2 + point_inserts.len());

    let mut seen_points = FxHashSet::default();
    for &(offset, text) in point_inserts {
        if seen_points.insert((offset, text)) {
            events.push(Event { offset, kind: 0, tie_break: Reverse(0), text });
        }
    }

    for &(span, prefix, suffix) in wraps {
        if !seen_spans.insert(span) {
            continue;
        }
        let start = span.start as usize;
        let end = span.end as usize;
        if !prefix.is_empty() {
            events.push(Event { offset: start, kind: 2, tie_break: Reverse(end), text: prefix });
        }
        if !suffix.is_empty() {
            events.push(Event { offset: end, kind: 1, tie_break: Reverse(start), text: suffix });
        }
    }

    events.sort();

    let mut out = String::with_capacity(source.len() + events.len() * 8);
    let mut cursor = 0;
    for ev in events {
        out.push_str(&source[cursor..ev.offset]);
        out.push_str(ev.text);
        cursor = ev.offset;
    }
    out.push_str(&source[cursor..]);
    out
}

// =========================================================================
// MR1a & MR1b: Alpha-renaming and synthetic-name collision hygiene
// =========================================================================

#[derive(Debug, Clone)]
enum RenameSiteKind {
    Plain,
    ShorthandProp(String),
}

#[derive(Debug, Clone)]
struct RenameSite {
    span: Span,
    kind: RenameSiteKind,
}

struct AlphaRenameAnalysis {
    has_eval_or_with: bool,
    all_names: FxHashSet<String>,
    disallowed_symbols: FxHashSet<SymbolId>,
    sites_by_symbol: FxHashMap<SymbolId, Vec<RenameSite>>,
}

struct AlphaRenameVisitor<'a, 's> {
    source: &'s str,
    semantic: &'s Semantic<'a>,
    has_eval_or_with: bool,
    all_names: FxHashSet<String>,
    disallowed_symbols: FxHashSet<SymbolId>,
    sites_by_symbol: FxHashMap<SymbolId, Vec<RenameSite>>,
    type_only_depth: usize,
    /// Span of the current `BindingProperty` shorthand identifier, if any.
    shorthand_binding_key: Option<(Span, String)>,
    /// Span of the current `ObjectProperty` shorthand value identifier, if any.
    shorthand_object_key: Option<(Span, String)>,
    /// Span of the current `AssignmentTargetPropertyIdentifier` binding, if any.
    shorthand_assign_key: Option<(Span, String)>,
}

impl<'a> AlphaRenameVisitor<'a, '_> {
    fn record_site(&mut self, sym_id: SymbolId, span: Span, kind: RenameSiteKind) {
        if self.type_only_depth > 0 {
            self.disallowed_symbols.insert(sym_id);
            return;
        }
        self.sites_by_symbol.entry(sym_id).or_default().push(RenameSite { span, kind });
    }
}

impl<'a> Visit<'a> for AlphaRenameVisitor<'a, '_> {
    fn visit_with_statement(&mut self, stmt: &WithStatement<'a>) {
        self.has_eval_or_with = true;
        walk::walk_with_statement(self, stmt);
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        if func.is_typescript_syntax() || func.declare {
            self.type_only_depth += 1;
            walk::walk_function(self, func, flags);
            self.type_only_depth -= 1;
            return;
        }
        walk::walk_function(self, func, flags);
    }

    fn visit_formal_parameter(&mut self, param: &FormalParameter<'a>) {
        if param.accessibility.is_some() || param.readonly || param.r#override {
            self.type_only_depth += 1;
            walk::walk_formal_parameter(self, param);
            self.type_only_depth -= 1;
            return;
        }
        walk::walk_formal_parameter(self, param);
    }

    fn visit_binding_property(&mut self, prop: &BindingProperty<'a>) {
        let prev = self.shorthand_binding_key.take();
        if prop.shorthand {
            let key_span = prop.key.span();
            let key_text = self.source[key_span.start as usize..key_span.end as usize].to_string();
            self.shorthand_binding_key = Some((key_span, key_text));
        }
        walk::walk_binding_property(self, prop);
        self.shorthand_binding_key = prev;
    }

    fn visit_object_property(&mut self, prop: &ObjectProperty<'a>) {
        let prev = self.shorthand_object_key.take();
        if prop.shorthand {
            let key_span = prop.key.span();
            let key_text = self.source[key_span.start as usize..key_span.end as usize].to_string();
            self.shorthand_object_key = Some((key_span, key_text));
        }
        walk::walk_object_property(self, prop);
        self.shorthand_object_key = prev;
    }

    fn visit_assignment_target_property_identifier(
        &mut self,
        prop: &AssignmentTargetPropertyIdentifier<'a>,
    ) {
        let prev = self.shorthand_assign_key.take();
        let key_span = prop.binding.span;
        let key_text = self.source[key_span.start as usize..key_span.end as usize].to_string();
        self.shorthand_assign_key = Some((key_span, key_text));
        walk::walk_assignment_target_property_identifier(self, prop);
        self.shorthand_assign_key = prev;
    }

    fn visit_binding_identifier(&mut self, ident: &BindingIdentifier<'a>) {
        self.all_names.insert(ident.name.to_string());
        if let Some(sym_id) = ident.symbol_id.get() {
            let kind = match &self.shorthand_binding_key {
                Some((kspan, ktext)) if *kspan == ident.span => {
                    RenameSiteKind::ShorthandProp(ktext.clone())
                }
                _ => RenameSiteKind::Plain,
            };
            self.record_site(sym_id, ident.span, kind);
        }
    }

    fn visit_jsx_element_name(&mut self, name: &JSXElementName<'a>) {
        // A binding used directly as a JSX tag (e.g. `<_Component />`) cannot be
        // renamed to a lowercase identifier (`<mrvar_0 />`), which JSX parses as
        // an HTML intrinsic string instead of a variable reference.
        if let JSXElementName::IdentifierReference(ident) = name
            && let Some(ref_id) = ident.reference_id.get()
            && let Some(sym_id) = self.semantic.scoping().get_reference(ref_id).symbol_id()
        {
            self.disallowed_symbols.insert(sym_id);
        }
        walk::walk_jsx_element_name(self, name);
    }

    fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'a>) {
        self.all_names.insert(ident.name.to_string());
        if ident.name == "eval" {
            self.has_eval_or_with = true;
        }
        if let Some(ref_id) = ident.reference_id.get()
            && let Some(sym_id) = self.semantic.scoping().get_reference(ref_id).symbol_id()
        {
            let kind = match (&self.shorthand_object_key, &self.shorthand_assign_key) {
                (Some((kspan, ktext)), _) | (_, Some((kspan, ktext))) if *kspan == ident.span => {
                    RenameSiteKind::ShorthandProp(ktext.clone())
                }
                _ => RenameSiteKind::Plain,
            };
            self.record_site(sym_id, ident.span, kind);
        }
    }

    // Track TypeScript type-only declarations so parameters inside type signatures
    // are never renamed.
    fn visit_ts_interface_declaration(&mut self, it: &TSInterfaceDeclaration<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_interface_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_type_alias_declaration(&mut self, it: &TSTypeAliasDeclaration<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_type_alias_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_enum_declaration(&mut self, it: &TSEnumDeclaration<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_enum_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_namespace_declaration(&mut self, it: &TSNamespaceDeclaration<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_namespace_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_function_type(&mut self, it: &TSFunctionType<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_function_type(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_constructor_type(&mut self, it: &TSConstructorType<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_constructor_type(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_method_signature(&mut self, it: &TSMethodSignature<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_method_signature(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_call_signature_declaration(&mut self, it: &TSCallSignatureDeclaration<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_call_signature_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_construct_signature_declaration(
        &mut self,
        it: &TSConstructSignatureDeclaration<'a>,
    ) {
        self.type_only_depth += 1;
        walk::walk_ts_construct_signature_declaration(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_index_signature(&mut self, it: &TSIndexSignature<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_index_signature(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_mapped_type(&mut self, it: &TSMappedType<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_mapped_type(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_infer_type(&mut self, it: &TSInferType<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_infer_type(self, it);
        self.type_only_depth -= 1;
    }
    fn visit_ts_conditional_type(&mut self, it: &TSConditionalType<'a>) {
        self.type_only_depth += 1;
        walk::walk_ts_conditional_type(self, it);
        self.type_only_depth -= 1;
    }
}

fn analyze_alpha_rename<'a>(
    source: &str,
    program: &Program<'a>,
    semantic: &Semantic<'a>,
) -> AlphaRenameAnalysis {
    let mut visitor = AlphaRenameVisitor {
        source,
        semantic,
        has_eval_or_with: false,
        all_names: FxHashSet::default(),
        disallowed_symbols: FxHashSet::default(),
        sites_by_symbol: FxHashMap::default(),
        type_only_depth: 0,
        shorthand_binding_key: None,
        shorthand_object_key: None,
        shorthand_assign_key: None,
    };
    visitor.visit_program(program);

    // Direct eval in any scope makes local renaming unsafe.
    let scoping = semantic.scoping();
    for scope_id in scoping.scope_descendants_from_root() {
        if scoping.scope_flags(scope_id).contains(ScopeFlags::DirectEval) {
            visitor.has_eval_or_with = true;
            break;
        }
    }

    AlphaRenameAnalysis {
        has_eval_or_with: visitor.has_eval_or_with,
        all_names: visitor.all_names,
        disallowed_symbols: visitor.disallowed_symbols,
        sites_by_symbol: visitor.sites_by_symbol,
    }
}

fn is_name_safe_to_rename(name: &str, options: &PluginOptions) -> bool {
    if name.is_empty() {
        return false;
    }
    // Preserve React component / PascalCase namespace / JSX tag heuristics:
    // JSX treats tags starting with `[A-Z]`, `_`, or `$` as component references
    // while `[a-z]` tags are HTML intrinsics, so only rename lowercase-leading names.
    if !name.as_bytes()[0].is_ascii_lowercase() {
        return false;
    }
    // Preserve React hook naming heuristics (`use*`), state setter heuristics (`set*`),
    // ref-like identifier heuristics (`ref` / `*Ref`), and FBT / custom macros.
    if name.starts_with("use")
        || name.starts_with("set")
        || name == "ref"
        || name.ends_with("Ref")
        || name == "fbt"
        || name == "fbs"
    {
        return false;
    }
    if let Some(macros) = &options.environment.custom_macros
        && macros.iter().any(|m| m == name)
    {
        return false;
    }
    !(is_reserved_keyword(name)
        || matches!(
            name,
            "arguments"
                | "eval"
                | "this"
                | "super"
                | "let"
                | "static"
                | "yield"
                | "await"
                | "undefined"
                | "NaN"
                | "Infinity"
                | "Symbol"
                | "globalThis"
                | "default"
                | "async"
                | "of"
                | "as"
                | "from"
                | "get"
                | "set"
                | "type"
                | "declare"
        ))
}

fn collect_eligible_local_symbols<'a>(
    source: &str,
    semantic: &Semantic<'a>,
    options: &PluginOptions,
    analysis: &AlphaRenameAnalysis,
) -> Vec<SymbolId> {
    if analysis.has_eval_or_with {
        return Vec::new();
    }

    let scoping = semantic.scoping();
    let root_scope = scoping.root_scope_id();
    let mut eligible = Vec::new();

    for sym_id in scoping.symbol_ids() {
        if analysis.disallowed_symbols.contains(&sym_id) {
            continue;
        }
        let scope_id = scoping.symbol_scope_id(sym_id);
        if scope_id == root_scope {
            continue;
        }
        if scoping
            .scope_ancestors(scope_id)
            .any(|s| scoping.scope_flags(s).contains(ScopeFlags::TsModuleBlock))
        {
            continue;
        }

        let flags = scoping.symbol_flags(sym_id);
        if flags.intersects(
            SymbolFlags::Type
                | SymbolFlags::Import
                | SymbolFlags::Class
                | SymbolFlags::Enum
                | SymbolFlags::EnumMember
                | SymbolFlags::Namespace
                | SymbolFlags::Ambient
                | SymbolFlags::TypeImport,
        ) {
            continue;
        }
        if !flags.intersects(
            SymbolFlags::FunctionScopedVariable
                | SymbolFlags::BlockScopedVariable
                | SymbolFlags::CatchVariable
                | SymbolFlags::Function,
        ) {
            continue;
        }

        let name = scoping.symbol_name(sym_id);
        if !is_name_safe_to_rename(name, options) {
            continue;
        }

        let Some(sites) = analysis.sites_by_symbol.get(&sym_id) else {
            continue;
        };
        let expected_count = 1
            + scoping.symbol_redeclarations(sym_id).len()
            + scoping.get_resolved_references(sym_id).count();
        if sites.len() != expected_count {
            continue;
        }

        // Verify every site's exact source slice matches `name` and has unique spans
        // (skips unicode-escaped identifiers or exotic constructs).
        let mut seen = FxHashSet::default();
        let all_match = sites.iter().all(|site| {
            let start = site.span.start as usize;
            let end = site.span.end as usize;
            end <= source.len() && &source[start..end] == name && seen.insert(site.span)
        });
        if !all_match {
            continue;
        }

        eligible.push(sym_id);
    }

    eligible
}

fn push_symbol_edits(edits: &mut Vec<SpanEdit>, sites: &[RenameSite], new_name: &str) {
    for site in sites {
        let text = match &site.kind {
            RenameSiteKind::Plain => new_name.to_string(),
            RenameSiteKind::ShorthandProp(key_text) => format!("{key_text}: {new_name}"),
        };
        edits.push(SpanEdit { start: site.span.start as usize, end: site.span.end as usize, text });
    }
}

pub struct AlphaRenameContext {
    analysis: AlphaRenameAnalysis,
    eligible: Vec<SymbolId>,
}

impl AlphaRenameContext {
    pub fn build<'a>(
        source: &str,
        program: &Program<'a>,
        semantic: &Semantic<'a>,
        options: &PluginOptions,
    ) -> Self {
        let analysis = analyze_alpha_rename(source, program, semantic);
        let eligible = collect_eligible_local_symbols(source, semantic, options, &analysis);
        Self { analysis, eligible }
    }

    /// MR1a: Consistently rename all eligible local bindings to fresh `mrvar_N` names.
    pub fn mutate_alpha_rename(&self, source: &str) -> Option<String> {
        if self.eligible.is_empty() {
            return None;
        }

        let mut edits = Vec::new();
        let mut counter = 0usize;
        for &sym_id in &self.eligible {
            let new_name = loop {
                let candidate = format!("mrvar_{counter}");
                counter += 1;
                if !self.analysis.all_names.contains(&candidate) {
                    break candidate;
                }
            };
            if let Some(sites) = self.analysis.sites_by_symbol.get(&sym_id) {
                push_symbol_edits(&mut edits, sites, &new_name);
            }
        }

        if edits.is_empty() { None } else { Some(apply_disjoint_edits(source, edits)) }
    }

    /// MR1b: Rename eligible non-nested local bindings to a compiler-synthesized name
    /// (`$`, `_c`, or `t0`) when that identifier does not already appear in the file.
    pub fn mutate_synthetic_name<'a>(
        &self,
        source: &str,
        semantic: &Semantic<'a>,
        outcome_spans: &[Span],
        target_name: &str,
    ) -> Option<String> {
        if self.eligible.is_empty()
            || self.analysis.all_names.contains(target_name)
            || source.contains(target_name)
        {
            return None;
        }

        let scoping = semantic.scoping();
        let mut candidates = self.eligible.clone();
        // Prioritize locals inside candidate component/hook functions.
        candidates.sort_by_key(|&sym_id| {
            let decl_span = scoping.symbol_span(sym_id);
            let in_outcome =
                outcome_spans.iter().any(|s| decl_span.start >= s.start && decl_span.end <= s.end);
            (!in_outcome, decl_span.start)
        });

        // Pick at most one local per non-nested scope chain so renamed symbols
        // never shadow each other.
        let mut selected_scopes: Vec<ScopeId> = Vec::new();
        let mut edits = Vec::new();
        for sym_id in candidates {
            let scope_id = scoping.symbol_scope_id(sym_id);
            let overlaps = selected_scopes.iter().any(|&other| {
                scope_id == other
                    || scoping.scope_is_descendant_of(scope_id, other)
                    || scoping.scope_is_descendant_of(other, scope_id)
            });
            if overlaps {
                continue;
            }
            selected_scopes.push(scope_id);
            if let Some(sites) = self.analysis.sites_by_symbol.get(&sym_id) {
                push_symbol_edits(&mut edits, sites, target_name);
            }
        }

        if edits.is_empty() { None } else { Some(apply_disjoint_edits(source, edits)) }
    }
}

// =========================================================================
// MR2a: EMI dead-branch insertion (`if (false) { ... }`)
// =========================================================================

const DEAD_BRANCH_SNIPPET: &str =
    "\nif (false) { const __mr_dead = { __k: 1 }; __mr_dead.__k = 2; }\n";

struct DeadBranchCollector<'s> {
    source: &'s str,
    outcome_spans: FxHashSet<Span>,
    custom_opt_out: Vec<String>,
    edits: Vec<SpanEdit>,
}

impl DeadBranchCollector<'_> {
    fn maybe_insert_in_body(&mut self, fn_span: Span, body: &FunctionBody<'_>) {
        if !self.outcome_spans.contains(&fn_span) {
            return;
        }
        // Skip functions with explicit opt-out directives.
        for dir in &body.directives {
            let val = dir.directive.as_str();
            if val == "use no memo"
                || val == "use no forget"
                || self.custom_opt_out.iter().any(|d| d == val)
            {
                return;
            }
        }

        let mut pos = if let Some(last_dir) = body.directives.last() {
            let mut end = last_dir.span.end as usize;
            if self.source.as_bytes().get(end) == Some(&b';') {
                end += 1;
            }
            end
        } else {
            // Right after `{`
            body.span.start as usize + 1
        };

        let body_close = body.span.end as usize - 1;
        if pos > body_close {
            return;
        }

        // Preserve any single-line `//` comment on the same line as `{` or the last directive.
        let rest = &self.source[pos..body_close];
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if trimmed.starts_with("//") {
            if let Some(nl) = rest.find('\n') {
                pos += nl + 1;
            } else {
                return;
            }
        }

        self.edits.push(SpanEdit { start: pos, end: pos, text: DEAD_BRANCH_SNIPPET.to_string() });
    }
}

impl<'a> Visit<'a> for DeadBranchCollector<'_> {
    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        if let Some(body) = &func.body {
            self.maybe_insert_in_body(func.span, body);
        }
        walk::walk_function(self, func, flags);
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        if let ArrowFunctionBody::FunctionBody(body) = &arrow.body {
            self.maybe_insert_in_body(arrow.span, body);
        }
        walk::walk_arrow_function_expression(self, arrow);
    }
}

/// MR2a: Insert an unexecuted `if (false) { ... }` dead branch at the top of
/// each candidate component/hook block body.
pub fn mutate_dead_branch<'a>(
    source: &str,
    program: &Program<'a>,
    options: &PluginOptions,
    outcome_spans: &[Span],
) -> Option<String> {
    if outcome_spans.is_empty() || source.contains("__mr_dead") {
        return None;
    }

    let mut collector = DeadBranchCollector {
        source,
        outcome_spans: outcome_spans.iter().copied().collect(),
        custom_opt_out: options.custom_opt_out_directives.clone().unwrap_or_default(),
        edits: Vec::new(),
    };
    collector.visit_program(program);

    if collector.edits.is_empty() {
        None
    } else {
        Some(apply_disjoint_edits(source, collector.edits))
    }
}

// =========================================================================
// Shared helpers for expression/callee wrapping (MR3b & MR7b)
// =========================================================================

fn expr_contains_optional(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::ChainExpression(_) => true,
        Expression::CallExpression(c) => c.optional || expr_contains_optional(&c.callee),
        Expression::StaticMemberExpression(m) => m.optional || expr_contains_optional(&m.object),
        Expression::ComputedMemberExpression(m) => m.optional || expr_contains_optional(&m.object),
        Expression::PrivateFieldExpression(p) => p.optional || expr_contains_optional(&p.object),
        Expression::ParenthesizedExpression(p) => expr_contains_optional(&p.expression),
        Expression::TSNonNullExpression(t) => expr_contains_optional(&t.expression),
        _ => false,
    }
}

fn is_fixture_entrypoint_decl(decl: &VariableDeclarator<'_>) -> bool {
    matches!(
        &decl.id,
        BindingPattern::BindingIdentifier(id) if id.name == "FIXTURE_ENTRYPOINT"
    )
}

/// Record `(stmt_start, prev_stmt_end)` for every `ExpressionStatement` in a
/// statement list where `prev_stmt` did not end with an explicit `;`, so
/// inserting `(` at `stmt_start` never triggers an ASI call continuation.
fn collect_asi_guards(source: &str, stmts: &[Statement<'_>], guards: &mut FxHashMap<u32, usize>) {
    let mut prev_end: Option<usize> = None;
    for stmt in stmts {
        if let Statement::ExpressionStatement(_) = stmt
            && let Some(pe) = prev_end
        {
            let start = stmt.span().start as usize;
            if pe <= start && !source[pe..start].contains(';') && !source[..pe].ends_with(';') {
                guards.insert(stmt.span().start, pe);
            }
        }
        prev_end =
            if stmt_may_need_semicolon(stmt) { Some(stmt.span().end as usize) } else { None };
    }
}

fn stmt_may_need_semicolon(stmt: &Statement<'_>) -> bool {
    matches!(
        stmt,
        Statement::ExpressionStatement(_)
            | Statement::VariableDeclaration(_)
            | Statement::ReturnStatement(_)
            | Statement::ThrowStatement(_)
            | Statement::BreakStatement(_)
            | Statement::ContinueStatement(_)
            | Statement::DebuggerStatement(_)
            | Statement::DoWhileStatement(_)
            | Statement::ImportDeclaration(_)
            | Statement::ExportDefaultDeclaration(_)
            | Statement::ExportNamedDeclaration(_)
            | Statement::ExportAllDeclaration(_)
            | Statement::TSTypeAliasDeclaration(_)
    )
}

// =========================================================================
// MR3b-expr: Redundant parentheses on value & non-callee member expressions
// =========================================================================

struct ParenExprCollector<'s> {
    source: &'s str,
    fn_depth: usize,
    in_entrypoint: bool,
    in_chain: usize,
    in_delete: usize,
    in_fbt: usize,
    asi_guards: FxHashMap<u32, usize>,
    wraps: Vec<(Span, &'static str, &'static str)>,
    semicolon_inserts: Vec<(usize, &'static str)>,
}

impl<'a> ParenExprCollector<'_> {
    fn maybe_wrap(&mut self, expr: &Expression<'a>) {
        if self.fn_depth == 0
            || self.in_entrypoint
            || self.in_chain > 0
            || self.in_delete > 0
            || self.in_fbt > 0
        {
            return;
        }
        if matches!(expr, Expression::ParenthesizedExpression(_) | Expression::Super(_)) {
            return;
        }
        if expr_contains_optional(expr) {
            return;
        }
        let span = expr.span();
        if let Some(&prev_end) = self.asi_guards.get(&span.start) {
            self.semicolon_inserts.push((prev_end, ";"));
        }
        self.wraps.push((span, "(", ")"));
    }

    fn is_fbt_jsx(el: &JSXElement<'a>) -> bool {
        let name = el.opening_element.name.to_string();
        name == "fbt" || name == "fbs" || name.starts_with("fbt:") || name.starts_with("fbs:")
    }
}

impl<'a> Visit<'a> for ParenExprCollector<'_> {
    fn visit_program(&mut self, it: &Program<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_program(self, it);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_block_statement(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        collect_asi_guards(self.source, &it.statements, &mut self.asi_guards);
        walk::walk_function_body(self, it);
    }

    fn visit_switch_case(&mut self, case: &SwitchCase<'a>) {
        collect_asi_guards(self.source, &case.consequent, &mut self.asi_guards);
        if let Some(test) = &case.test {
            self.maybe_wrap(test);
        }
        walk::walk_switch_case(self, case);
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        let was = self.in_entrypoint;
        if is_fixture_entrypoint_decl(decl) {
            self.in_entrypoint = true;
        }
        if let Some(init) = &decl.init {
            self.maybe_wrap(init);
        }
        walk::walk_variable_declarator(self, decl);
        self.in_entrypoint = was;
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        self.fn_depth += 1;
        walk::walk_function(self, func, flags);
        self.fn_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.fn_depth += 1;
        walk::walk_arrow_function_expression(self, arrow);
        self.fn_depth -= 1;
    }

    fn visit_chain_expression(&mut self, expr: &ChainExpression<'a>) {
        self.in_chain += 1;
        walk::walk_chain_expression(self, expr);
        self.in_chain -= 1;
    }

    fn visit_unary_expression(&mut self, expr: &UnaryExpression<'a>) {
        if expr.operator == UnaryOperator::Delete {
            self.in_delete += 1;
            walk::walk_unary_expression(self, expr);
            self.in_delete -= 1;
            return;
        }
        walk::walk_unary_expression(self, expr);
    }

    fn visit_jsx_element(&mut self, el: &JSXElement<'a>) {
        let fbt = Self::is_fbt_jsx(el);
        if fbt {
            self.in_fbt += 1;
        }
        walk::walk_jsx_element(self, el);
        if fbt {
            self.in_fbt -= 1;
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        // Do NOT wrap `call.callee` itself (that is MR3b-callee's domain),
        // nor its immediate `member.object` (which would hide `React.useHook`).
        // Still descend into non-callee subexpressions and arguments.
        let is_fbt_call = matches!(
            &call.callee,
            Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs"
        ) || matches!(
            &call.callee,
            Expression::StaticMemberExpression(m)
                if matches!(&m.object, Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs")
        );
        if is_fbt_call {
            self.in_fbt += 1;
        }

        // Visit inside callee's arguments/computed properties without wrapping callee or its receiver.
        match &call.callee {
            Expression::StaticMemberExpression(m) => {
                // Only walk inside non-identifier objects (e.g. `foo(a).bar(b)` -> walk `foo(a)`).
                if !matches!(m.object, Expression::Identifier(_)) {
                    self.visit_expression(&m.object);
                }
            }
            Expression::ComputedMemberExpression(m) => {
                if !matches!(m.object, Expression::Identifier(_)) {
                    self.visit_expression(&m.object);
                }
                self.maybe_wrap(&m.expression);
                self.visit_expression(&m.expression);
            }
            _ => {
                self.visit_expression(&call.callee);
            }
        }
        for arg in &call.arguments {
            if let Some(expr) = arg.as_expression() {
                self.maybe_wrap(expr);
            }
            self.visit_argument(arg);
        }

        if is_fbt_call {
            self.in_fbt -= 1;
        }
    }

    fn visit_new_expression(&mut self, expr: &NewExpression<'a>) {
        // Skip wrapping `new` callee; visit its arguments.
        for arg in &expr.arguments {
            if let Some(e) = arg.as_expression() {
                self.maybe_wrap(e);
            }
            self.visit_argument(arg);
        }
    }

    fn visit_tagged_template_expression(&mut self, expr: &TaggedTemplateExpression<'a>) {
        // Skip wrapping template tag; visit interpolated expressions.
        self.visit_template_literal(&expr.quasi);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'a>) {
        if !member.optional && !member.object.is_member_expression() {
            self.maybe_wrap(&member.object);
        }
        walk::walk_static_member_expression(self, member);
    }

    fn visit_computed_member_expression(&mut self, member: &ComputedMemberExpression<'a>) {
        if !member.optional && !member.object.is_member_expression() {
            self.maybe_wrap(&member.object);
        }
        self.maybe_wrap(&member.expression);
        walk::walk_computed_member_expression(self, member);
    }

    fn visit_return_statement(&mut self, stmt: &oxc_ast::ast::ReturnStatement<'a>) {
        if let Some(arg) = &stmt.argument {
            self.maybe_wrap(arg);
        }
        walk::walk_return_statement(self, stmt);
    }

    fn visit_object_property(&mut self, prop: &ObjectProperty<'a>) {
        if !prop.shorthand {
            self.maybe_wrap(&prop.value);
        }
        walk::walk_object_property(self, prop);
    }

    fn visit_array_expression(&mut self, arr: &oxc_ast::ast::ArrayExpression<'a>) {
        for elem in &arr.elements {
            if let Some(expr) = elem.as_expression() {
                self.maybe_wrap(expr);
            }
        }
        walk::walk_array_expression(self, arr);
    }

    fn visit_jsx_expression_container(&mut self, cont: &JSXExpressionContainer<'a>) {
        if let Some(expr) = cont.expression.as_expression() {
            self.maybe_wrap(expr);
        }
        walk::walk_jsx_expression_container(self, cont);
    }
}

/// MR3b-expr: Wrap value and non-callee member-object expressions in redundant
/// parentheses `(expr)`.
pub fn mutate_paren_expr<'a>(source: &str, program: &Program<'a>) -> Option<String> {
    let mut collector = ParenExprCollector {
        source,
        fn_depth: 0,
        in_entrypoint: false,
        in_chain: 0,
        in_delete: 0,
        in_fbt: 0,
        asi_guards: FxHashMap::default(),
        wraps: Vec::new(),
        semicolon_inserts: Vec::new(),
    };
    collector.visit_program(program);
    if collector.wraps.is_empty() {
        None
    } else {
        Some(apply_wraps_and_inserts(source, &collector.wraps, &collector.semicolon_inserts))
    }
}

// =========================================================================
// MR3b-callee: Redundant parentheses on call/method callees `(fn)(x)`
// =========================================================================

struct ParenCalleeCollector<'s> {
    source: &'s str,
    fn_depth: usize,
    in_entrypoint: bool,
    in_fbt: usize,
    asi_guards: FxHashMap<u32, usize>,
    wraps: Vec<(Span, &'static str, &'static str)>,
    semicolon_inserts: Vec<(usize, &'static str)>,
}

impl<'a> Visit<'a> for ParenCalleeCollector<'_> {
    fn visit_program(&mut self, it: &Program<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_program(self, it);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_block_statement(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        collect_asi_guards(self.source, &it.statements, &mut self.asi_guards);
        walk::walk_function_body(self, it);
    }

    fn visit_switch_case(&mut self, it: &SwitchCase<'a>) {
        collect_asi_guards(self.source, &it.consequent, &mut self.asi_guards);
        walk::walk_switch_case(self, it);
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        let was = self.in_entrypoint;
        if is_fixture_entrypoint_decl(decl) {
            self.in_entrypoint = true;
        }
        walk::walk_variable_declarator(self, decl);
        self.in_entrypoint = was;
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        self.fn_depth += 1;
        walk::walk_function(self, func, flags);
        self.fn_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.fn_depth += 1;
        walk::walk_arrow_function_expression(self, arrow);
        self.fn_depth -= 1;
    }

    fn visit_jsx_element(&mut self, el: &JSXElement<'a>) {
        let name = el.opening_element.name.to_string();
        let fbt =
            name == "fbt" || name == "fbs" || name.starts_with("fbt:") || name.starts_with("fbs:");
        if fbt {
            self.in_fbt += 1;
        }
        walk::walk_jsx_element(self, el);
        if fbt {
            self.in_fbt -= 1;
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        let is_fbt_call = matches!(
            &call.callee,
            Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs"
        ) || matches!(
            &call.callee,
            Expression::StaticMemberExpression(m)
                if matches!(&m.object, Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs")
        );

        if self.fn_depth > 0
            && !self.in_entrypoint
            && self.in_fbt == 0
            && !is_fbt_call
            && call.type_arguments.is_none()
            && !matches!(call.callee, Expression::Super(_) | Expression::ParenthesizedExpression(_))
            && !matches!(&call.callee, Expression::Identifier(id) if id.name == "eval")
            && !expr_contains_optional(&call.callee)
        {
            let span = call.callee.span();
            if let Some(&prev_end) = self.asi_guards.get(&call.span.start) {
                self.semicolon_inserts.push((prev_end, ";"));
            }
            self.wraps.push((span, "(", ")"));
        }

        if is_fbt_call {
            self.in_fbt += 1;
        }
        walk::walk_call_expression(self, call);
        if is_fbt_call {
            self.in_fbt -= 1;
        }
    }
}

/// MR3b-callee: Wrap call and method callees in redundant parentheses
/// (`(obj.m)(x)`, `(useState)(0)`).
pub fn mutate_paren_callee<'a>(source: &str, program: &Program<'a>) -> Option<String> {
    let mut collector = ParenCalleeCollector {
        source,
        fn_depth: 0,
        in_entrypoint: false,
        in_fbt: 0,
        asi_guards: FxHashMap::default(),
        wraps: Vec::new(),
        semicolon_inserts: Vec::new(),
    };
    collector.visit_program(program);
    if collector.wraps.is_empty() {
        None
    } else {
        Some(apply_wraps_and_inserts(source, &collector.wraps, &collector.semicolon_inserts))
    }
}

// =========================================================================
// MR7b-nonnull-callee: TypeScript non-null assertion on method callees
// =========================================================================

struct NonNullCalleeCollector {
    fn_depth: usize,
    in_entrypoint: bool,
    in_fbt: usize,
    wraps: Vec<(Span, &'static str, &'static str)>,
}

impl<'a> Visit<'a> for NonNullCalleeCollector {
    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        let was = self.in_entrypoint;
        if is_fixture_entrypoint_decl(decl) {
            self.in_entrypoint = true;
        }
        walk::walk_variable_declarator(self, decl);
        self.in_entrypoint = was;
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        self.fn_depth += 1;
        walk::walk_function(self, func, flags);
        self.fn_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        self.fn_depth += 1;
        walk::walk_arrow_function_expression(self, arrow);
        self.fn_depth -= 1;
    }

    fn visit_jsx_element(&mut self, el: &JSXElement<'a>) {
        let name = el.opening_element.name.to_string();
        let fbt =
            name == "fbt" || name == "fbs" || name.starts_with("fbt:") || name.starts_with("fbs:");
        if fbt {
            self.in_fbt += 1;
        }
        walk::walk_jsx_element(self, el);
        if fbt {
            self.in_fbt -= 1;
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        let is_fbt_call = matches!(
            &call.callee,
            Expression::StaticMemberExpression(m)
                if matches!(&m.object, Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs")
        );

        if self.fn_depth > 0
            && !self.in_entrypoint
            && self.in_fbt == 0
            && !is_fbt_call
            && !call.optional
            && call.type_arguments.is_none()
            && !expr_contains_optional(&call.callee)
            && let Some(member) = call.callee.as_member_expression()
            && !matches!(member.object(), Expression::Super(_))
        {
            self.wraps.push((member.span(), "", "!"));
        }

        if is_fbt_call {
            self.in_fbt += 1;
        }
        walk::walk_call_expression(self, call);
        if is_fbt_call {
            self.in_fbt -= 1;
        }
    }
}

/// MR7b-nonnull-callee: Wrap non-optional method callees in a TypeScript
/// non-null assertion (`obj.m!(x)`).
pub fn mutate_nonnull_callee<'a>(
    source: &str,
    source_type: SourceType,
    program: &Program<'a>,
) -> Option<String> {
    if !source_type.is_typescript() {
        return None;
    }
    let mut collector =
        NonNullCalleeCollector { fn_depth: 0, in_entrypoint: false, in_fbt: 0, wraps: Vec::new() };
    collector.visit_program(program);
    if collector.wraps.is_empty() {
        None
    } else {
        Some(apply_wraps_and_inserts(source, &collector.wraps, &[]))
    }
}

// =========================================================================
// MR7b-as-any: Refined TypeScript `as any` cast on pure subexpressions
// =========================================================================

const DEP_ARRAY_HOOKS: &[&str] = &[
    "useMemo",
    "useCallback",
    "useEffect",
    "useLayoutEffect",
    "useInsertionEffect",
    "useImperativeHandle",
];

fn collect_dep_array_hook_names(program: &Program<'_>) -> FxHashSet<String> {
    let mut names: FxHashSet<String> = DEP_ARRAY_HOOKS.iter().map(|s| (*s).to_string()).collect();
    for stmt in &program.body {
        if let Statement::ImportDeclaration(import) = stmt
            && let Some(specifiers) = &import.specifiers
        {
            for spec in specifiers {
                if let ImportDeclarationSpecifier::ImportSpecifier(data) = spec
                    && DEP_ARRAY_HOOKS.contains(&data.imported.name().as_str())
                {
                    names.insert(data.local.name.to_string());
                }
            }
        }
    }
    names
}

fn is_dep_array_hook_call(call: &CallExpression<'_>, hook_names: &FxHashSet<String>) -> bool {
    match call.callee.without_parentheses() {
        Expression::Identifier(id) => {
            hook_names.contains(id.name.as_str()) || is_hook_like_name(id.name.as_str())
        }
        Expression::StaticMemberExpression(m) => {
            hook_names.contains(m.property.name.as_str())
                || is_hook_like_name(m.property.name.as_str())
        }
        _ => false,
    }
}

fn is_hook_like_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 4
        && bytes[0] == b'u'
        && bytes[1] == b's'
        && bytes[2] == b'e'
        && (bytes[3].is_ascii_uppercase() || bytes[3].is_ascii_digit())
}

/// Returns true if `expr` is a pure side-effect-free subexpression suitable for
/// `(expr as any)` wrapping (array/object literals or binary arithmetic/bitwise
/// expressions containing no calls, assignments, closures, or JSX).
fn is_pure_cast_candidate(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::ArrayExpression(arr) => arr.elements.iter().all(|el| match el {
            ArrayExpressionElement::Elision(_) => true,
            ArrayExpressionElement::SpreadElement(s) => is_pure_atom(&s.argument),
            _ => el.as_expression().is_some_and(is_pure_atom),
        }),
        Expression::ObjectExpression(obj) => obj.properties.iter().all(|prop| match prop {
            oxc_ast::ast::ObjectPropertyKind::ObjectProperty(p) => {
                (!p.key.is_computed() || p.key.as_expression().is_some_and(is_pure_atom))
                    && is_pure_atom(&p.value)
            }
            oxc_ast::ast::ObjectPropertyKind::MethodProperty(_) => false,
            oxc_ast::ast::ObjectPropertyKind::SpreadProperty(s) => is_pure_atom(&s.argument),
        }),
        Expression::BinaryExpression(bin) => is_pure_atom(&bin.left) && is_pure_atom(&bin.right),
        _ => false,
    }
}

fn is_pure_atom(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::Identifier(_)
        | Expression::NumericLiteral(_)
        | Expression::StringLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::BigIntLiteral(_) => true,
        Expression::UnaryExpression(u) => {
            u.operator != UnaryOperator::Delete && is_pure_atom(&u.argument)
        }
        Expression::BinaryExpression(b) => is_pure_atom(&b.left) && is_pure_atom(&b.right),
        Expression::ParenthesizedExpression(p) => is_pure_atom(&p.expression),
        Expression::StaticMemberExpression(m) => !m.optional && is_pure_atom(&m.object),
        Expression::ComputedMemberExpression(m) => {
            !m.optional && is_pure_atom(&m.object) && is_pure_atom(&m.expression)
        }
        Expression::ArrayExpression(_) | Expression::ObjectExpression(_) => {
            is_pure_cast_candidate(expr)
        }
        _ => false,
    }
}

struct AsAnyCollector<'s> {
    source: &'s str,
    hook_names: FxHashSet<String>,
    outcome_spans: FxHashSet<Span>,
    fn_stack_wrapped: Vec<bool>,
    in_entrypoint: bool,
    in_type_cast: usize,
    in_fbt: usize,
    skip_expr_spans: FxHashSet<Span>,
    asi_guards: FxHashMap<u32, usize>,
    wraps: Vec<(Span, &'static str, &'static str)>,
    semicolon_inserts: Vec<(usize, &'static str)>,
}

impl<'a> AsAnyCollector<'_> {
    fn try_wrap_first(&mut self, expr: &Expression<'a>) -> bool {
        let Some(already_wrapped) = self.fn_stack_wrapped.last_mut() else {
            return false;
        };
        if *already_wrapped
            || self.in_entrypoint
            || self.in_type_cast > 0
            || self.in_fbt > 0
            || self.skip_expr_spans.contains(&expr.span())
        {
            return false;
        }
        if !is_pure_cast_candidate(expr) {
            return false;
        }
        let span = expr.span();
        if let Some(&prev_end) = self.asi_guards.get(&span.start) {
            self.semicolon_inserts.push((prev_end, ";"));
        }
        self.wraps.push((span, "(", " as any)"));
        *already_wrapped = true;
        true
    }
}

impl<'a> Visit<'a> for AsAnyCollector<'_> {
    fn visit_program(&mut self, it: &Program<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_program(self, it);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        collect_asi_guards(self.source, &it.body, &mut self.asi_guards);
        walk::walk_block_statement(self, it);
    }

    fn visit_function_body(&mut self, it: &FunctionBody<'a>) {
        collect_asi_guards(self.source, &it.statements, &mut self.asi_guards);
        walk::walk_function_body(self, it);
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        let was = self.in_entrypoint;
        if is_fixture_entrypoint_decl(decl) {
            self.in_entrypoint = true;
        }
        walk::walk_variable_declarator(self, decl);
        self.in_entrypoint = was;
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: ScopeFlags) {
        let is_candidate = self.outcome_spans.contains(&func.span);
        if is_candidate {
            self.fn_stack_wrapped.push(false);
        }
        walk::walk_function(self, func, flags);
        if is_candidate {
            self.fn_stack_wrapped.pop();
        }
    }

    fn visit_arrow_function_expression(&mut self, arrow: &ArrowFunctionExpression<'a>) {
        let is_candidate = self.outcome_spans.contains(&arrow.span);
        if is_candidate {
            self.fn_stack_wrapped.push(false);
        }
        walk::walk_arrow_function_expression(self, arrow);
        if is_candidate {
            self.fn_stack_wrapped.pop();
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        // Exclude hook dependency array arguments (including aliased React hooks).
        if is_dep_array_hook_call(call, &self.hook_names) {
            for arg in &call.arguments {
                if let Some(expr @ Expression::ArrayExpression(_)) = arg.as_expression() {
                    self.skip_expr_spans.insert(expr.span());
                }
            }
        }
        let is_fbt_call = matches!(
            &call.callee,
            Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs"
        ) || matches!(
            &call.callee,
            Expression::StaticMemberExpression(m)
                if matches!(&m.object, Expression::Identifier(id) if id.name == "fbt" || id.name == "fbs")
        );
        if is_fbt_call {
            self.in_fbt += 1;
        }
        walk::walk_call_expression(self, call);
        if is_fbt_call {
            self.in_fbt -= 1;
        }
    }

    fn visit_jsx_element(&mut self, el: &JSXElement<'a>) {
        let name = el.opening_element.name.to_string();
        let fbt =
            name == "fbt" || name == "fbs" || name.starts_with("fbt:") || name.starts_with("fbs:");
        if fbt {
            self.in_fbt += 1;
        }
        walk::walk_jsx_element(self, el);
        if fbt {
            self.in_fbt -= 1;
        }
    }

    fn visit_ts_as_expression(&mut self, it: &TSAsExpression<'a>) {
        self.in_type_cast += 1;
        walk::walk_ts_as_expression(self, it);
        self.in_type_cast -= 1;
    }

    fn visit_ts_satisfies_expression(&mut self, it: &TSSatisfiesExpression<'a>) {
        self.in_type_cast += 1;
        walk::walk_ts_satisfies_expression(self, it);
        self.in_type_cast -= 1;
    }

    fn visit_ts_type_assertion(&mut self, it: &TSTypeAssertion<'a>) {
        self.in_type_cast += 1;
        walk::walk_ts_type_assertion(self, it);
        self.in_type_cast -= 1;
    }

    fn visit_ts_non_null_expression(&mut self, it: &TSNonNullExpression<'a>) {
        self.in_type_cast += 1;
        walk::walk_ts_non_null_expression(self, it);
        self.in_type_cast -= 1;
    }

    fn visit_expression(&mut self, expr: &Expression<'a>) {
        if self.try_wrap_first(expr) {
            return;
        }
        walk::walk_expression(self, expr);
    }
}

/// MR7b-as-any: Wrap the first pure allocating/binary subexpression per candidate
/// component/hook function in `(expr as any)`, skipping hook dependency arrays
/// (including aliased React hook imports) and existing type casts.
pub fn mutate_as_any<'a>(
    source: &str,
    source_type: SourceType,
    program: &Program<'a>,
    outcome_spans: &[Span],
) -> Option<String> {
    if !source_type.is_typescript() || outcome_spans.is_empty() {
        return None;
    }
    let mut collector = AsAnyCollector {
        source,
        hook_names: collect_dep_array_hook_names(program),
        outcome_spans: outcome_spans.iter().copied().collect(),
        fn_stack_wrapped: Vec::new(),
        in_entrypoint: false,
        in_type_cast: 0,
        in_fbt: 0,
        skip_expr_spans: FxHashSet::default(),
        asi_guards: FxHashMap::default(),
        wraps: Vec::new(),
        semicolon_inserts: Vec::new(),
    };
    collector.visit_program(program);
    if collector.wraps.is_empty() {
        None
    } else {
        Some(apply_wraps_and_inserts(source, &collector.wraps, &collector.semicolon_inserts))
    }
}
