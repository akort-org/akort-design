mod apply;
mod scope;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, FixReplacement, LintFixOp, LintFixPlan, LintFixSkip, LintIssue, NodeId,
    NodeRecord, PaintKind, ParsedModule, ProjectSourceIndex, ResolvedView, SharedStyle,
    SharedStyleKind, TextStyle, normalize_f32,
};
use crate::linker::LinkedProject;
use crate::lint::rules::{
    ColorToken, LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_NO_DETACHED_OPACITY, RULE_NO_HARDCODED_COLORS,
    RULE_PIXEL_PERFECT, Stability, StabilityCheck, StyleChecker, Unstable,
    collect_color_tokens_with, find_matching_color_token, find_matching_text_style_for_fix,
    has_binding, has_text_color_binding, has_text_style_ref,
};

pub use apply::{apply_fix_plan, apply_fix_plan_to_modules};

use apply::push_style_fix;
use scope::{FixScope, Modules, lookup_graph};

pub(super) fn push_float_op_if_changed(
    ops: &mut Vec<LintFixOp>,
    node_id: &NodeId,
    property: &str,
    current: f32,
    target: f32,
) {
    let target = normalize_f32(target);
    if !target.is_finite() || (current - target).abs() <= 1e-4 {
        return;
    }
    ops.push(LintFixOp {
        node_id: node_id.clone(),
        property: property.to_owned(),
        replacement: FixReplacement::from(target),
    });
}

/// The fixes planned so far, and those left out.
struct Planner<'a> {
    scope: FixScope<'a>,
    ops: Vec<LintFixOp>,
    skipped: Vec<LintFixSkip>,
}

impl Planner<'_> {
    /// Binds `property` to `token` if the file of the node can name it; tells whether it did.
    fn bind_token(&mut self, node_id: &NodeId, property: String, token: &str) -> bool {
        let reference = self.scope.token_ref(node_id, token);
        self.bind(node_id, property, token, reference)
    }

    fn bind_color(&mut self, node_id: &NodeId, property: String, token: &ColorToken) {
        match token.stability {
            Stability::Fixed => {
                self.bind_token(node_id, property, &token.name);
            }
            Stability::Unstable(reason) => {
                self.keep(node_id, property, &token.name, reason);
            }
        }
    }

    /// Leaves `property` as it is, because `token` has its value but must not be bound.
    fn keep(&mut self, node_id: &NodeId, property: String, token: &str, reason: Unstable) {
        let skip = self
            .scope
            .skip(node_id, property, token, reason.objection().to_owned());
        self.skipped.push(skip);
    }

    fn bind_text_style(&mut self, node_id: &NodeId, style: &str) {
        let reference = self.scope.style_ref(node_id, style);
        self.bind(node_id, "style_refs.text".to_owned(), style, reference);
    }

    fn skip_text_style(&mut self, node_id: &NodeId, style: &str, reason: String) {
        let skip = self
            .scope
            .skip(node_id, "style_refs.text".to_owned(), style, reason);
        self.skipped.push(skip);
    }

    fn bind(
        &mut self,
        node_id: &NodeId,
        property: String,
        name: &str,
        reference: Result<String, String>,
    ) -> bool {
        match reference {
            Ok(reference) => {
                self.ops.push(LintFixOp {
                    node_id: node_id.clone(),
                    property,
                    replacement: FixReplacement::String(reference),
                });
                true
            }
            Err(reason) => {
                let skip = self.scope.skip(node_id, property, name, reason);
                self.skipped.push(skip);
                false
            }
        }
    }

    fn plan_color_fixes(
        &mut self,
        node_id: &NodeId,
        node: &NodeRecord,
        color_tokens: &[ColorToken],
        tolerance: f32,
    ) {
        let matching = |kind: &PaintKind| match kind {
            PaintKind::Solid {
                color,
                token_ref: None,
            } => find_matching_color_token(*color, color_tokens, tolerance),
            _ => None,
        };
        for (idx, fill) in node.fills.iter().enumerate() {
            if fill.visible
                && !has_binding(node, BindingField::Fill(idx))
                && let Some(token) = matching(&fill.kind)
            {
                self.bind_color(node_id, format!("fills.{idx}.token_ref"), token);
            }
        }
        for (idx, stroke) in node.strokes.iter().enumerate() {
            if stroke.paint.visible
                && !has_binding(node, BindingField::Stroke(idx))
                && let Some(token) = matching(&stroke.paint.kind)
            {
                self.bind_color(node_id, format!("strokes.{idx}.paint.token_ref"), token);
            }
        }
        if let Some(text) = &node.text
            && text.default_style.color_token.is_none()
            && !has_text_color_binding(node)
            && let Some(color) = text.default_style.color
            && let Some(token) = find_matching_color_token(color, color_tokens, tolerance)
        {
            self.bind_color(node_id, "text.default_style.color_token".to_owned(), token);
        }
    }
}

pub fn generate_fix_plan(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
) -> LintFixPlan {
    generate_fix_plan_with_config(doc, resolved, issues, &LintConfig::default())
}

pub fn generate_fix_plan_with_config(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
) -> LintFixPlan {
    generate_fix_plan_inner(doc, resolved, issues, config, None)
}

pub fn generate_fix_plan_for_modules(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    source_index: Option<&ProjectSourceIndex>,
    modules: &BTreeMap<String, ParsedModule>,
    config: &LintConfig,
) -> LintFixPlan {
    let graph = lookup_graph(modules);
    let modules = Modules::new(&graph, source_index);
    generate_fix_plan_inner(doc, resolved, issues, config, Some(modules))
}

pub fn generate_fix_plan_for_linked_project(
    linked: &LinkedProject,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
) -> LintFixPlan {
    let modules = Modules::new(&linked.graph, Some(&linked.source_index));
    generate_fix_plan_inner(&linked.document, resolved, issues, config, Some(modules))
}

fn generate_fix_plan_inner(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
    modules: Option<Modules<'_>>,
) -> LintFixPlan {
    let mut stability = StabilityCheck::new(doc, resolved);
    let color_tokens = collect_color_tokens_with(&mut stability, resolved);
    let text_styles: Vec<(&str, &SharedStyle, &TextStyle)> = doc
        .styles
        .iter()
        .filter_map(|(k, s)| {
            if s.kind == SharedStyleKind::Text {
                s.text_style.as_ref().map(|ts| (k.as_str(), s, ts))
            } else {
                None
            }
        })
        .collect();

    let mut plan = Planner {
        scope: FixScope::new(doc, modules),
        ops: Vec::new(),
        skipped: Vec::new(),
    };
    let mut style_findings = None;
    let mut occurrences_by_source: Option<BTreeMap<&NodeId, Vec<&NodeRecord>>> = None;
    let mut visited_rule_node: BTreeSet<(String, String)> = BTreeSet::new();

    for issue in issues {
        let Some(raw_node_id) = issue.node_id.as_deref() else {
            continue;
        };
        if !visited_rule_node.insert((issue.rule.clone(), raw_node_id.to_owned())) {
            continue;
        }
        let node_id = NodeId::new(raw_node_id);
        let Some(node) = doc.nodes.get(&node_id) else {
            continue;
        };

        match issue.rule.as_str() {
            RULE_NO_HARDCODED_COLORS => {
                let tolerance = config.color_match_tolerance;
                plan.plan_color_fixes(&node_id, node, &color_tokens, tolerance);
            }
            RULE_PIXEL_PERFECT | RULE_CONSISTENT_RADIUS | RULE_CONSISTENT_SPACING => {
                let findings = style_findings.get_or_insert_with(|| {
                    StyleChecker::new_with(doc, resolved, config, &mut stability).check_all()
                });
                let fixes = findings
                    .iter()
                    .filter(|finding| finding.rule == issue.rule && finding.node_id == node_id)
                    .flat_map(|finding| &finding.fixes);
                for fix in fixes {
                    push_style_fix(&node_id, fix, &mut plan);
                }
            }
            RULE_CONSISTENT_TYPOGRAPHY => {
                if !has_text_style_ref(doc, node)
                    && let Some(text) = &node.text
                {
                    let by_source = occurrences_by_source.get_or_insert_with(|| {
                        let mut map: BTreeMap<&NodeId, Vec<&NodeRecord>> = BTreeMap::new();
                        for inst in resolved.instances.values() {
                            map.entry(&inst.source_node_id)
                                .or_default()
                                .push(&inst.effective_node);
                        }
                        map
                    });
                    let occs = by_source
                        .get(&node_id)
                        .map_or(&[][..], |list| list.as_slice());
                    if let Some(matched) = find_matching_text_style_for_fix(
                        doc,
                        resolved,
                        node,
                        text,
                        occs,
                        &text_styles,
                        &mut stability,
                    ) {
                        match matched.skip_reason {
                            None => plan.bind_text_style(&node_id, matched.key),
                            Some(reason) => plan.skip_text_style(&node_id, matched.key, reason),
                        }
                    }
                }
            }
            RULE_NO_DETACHED_OPACITY => {
                if !node.opacity.is_finite() {
                    plan.ops.push(LintFixOp {
                        node_id,
                        property: "opacity".to_owned(),
                        replacement: FixReplacement::from(1.0_f32),
                    });
                } else if !(0.0..=1.0).contains(&node.opacity) {
                    let clamped = node.opacity.clamp(0.0, 1.0);
                    push_float_op_if_changed(
                        &mut plan.ops,
                        &node_id,
                        "opacity",
                        node.opacity,
                        clamped,
                    );
                }
            }
            _ => {}
        }
    }

    let Planner {
        mut ops,
        mut skipped,
        ..
    } = plan;
    skipped.sort_by(|a, b| (&a.node_id, &a.property).cmp(&(&b.node_id, &b.property)));
    skipped.dedup_by(|a, b| (&a.node_id, &a.property) == (&b.node_id, &b.property));
    ops.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.property.cmp(&b.property))
    });
    let mut seen: BTreeSet<(NodeId, String)> = BTreeSet::new();
    ops.retain(|op| seen.insert((op.node_id.clone(), op.property.clone())));

    let touched_nodes: BTreeSet<&NodeId> = ops.iter().map(|op| &op.node_id).collect();
    let mut summary = format!(
        "{} fix operation(s) across {} node(s)",
        ops.len(),
        touched_nodes.len()
    );
    if !skipped.is_empty() {
        summary.push_str(&format!(", {} skipped", skipped.len()));
    }

    LintFixPlan {
        ops,
        skipped,
        summary,
    }
}
