use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, LayoutBox, LayoutMode, LintIssue, LintSeverity, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverlapReport, ProjectSourceIndex, ResolvedView,
    SharedStyle, SharedStyleKind, TextRun, TextStyle, VariableValue,
};
use crate::limits::{MAX_OVERLAP_CHECKS, MAX_OVERLAP_REPORTS};
use crate::lint::contrast;

pub const RULE_WCAG_CONTRAST: &str = "wcag-contrast";
pub const RULE_NO_HARDCODED_COLORS: &str = "no-hardcoded-colors";
pub const RULE_PIXEL_PERFECT: &str = "pixel-perfect";
pub const RULE_CONSISTENT_SPACING: &str = "consistent-spacing";
pub const RULE_CONSISTENT_RADIUS: &str = "consistent-radius";
pub const RULE_MIN_TEXT_SIZE: &str = "min-text-size";
pub const RULE_TOUCH_TARGET_SIZE: &str = "touch-target-size";
pub const RULE_NO_PLACEHOLDER_NAMES: &str = "no-placeholder-names";
pub const RULE_NO_EMPTY_FRAMES: &str = "no-empty-frames";
pub const RULE_NO_HIDDEN_LAYERS: &str = "no-hidden-layers";
pub const RULE_MAX_NESTING_DEPTH: &str = "max-nesting-depth";
pub const RULE_NO_REDUNDANT_GROUPS: &str = "no-redundant-groups";
pub const RULE_NO_ZERO_SIZE: &str = "no-zero-size";
pub const RULE_CONSISTENT_TYPOGRAPHY: &str = "consistent-typography";
pub const RULE_NO_DETACHED_OPACITY: &str = "no-detached-opacity";
pub const RULE_NO_OVERLAPPING_SIBLINGS: &str = "no-overlapping-siblings";
pub const RULE_NO_PARENT_OVERFLOW: &str = "no-parent-overflow";
pub const RULE_PREFER_EXISTING_COMPONENT: &str = "prefer-existing-component";
pub const RULE_NO_DUPLICATE_SUBTREE: &str = "no-duplicate-subtree";

pub const OPENPENCIL_RULE_IDS: &[&str] = &[
    RULE_WCAG_CONTRAST,
    RULE_NO_HARDCODED_COLORS,
    RULE_PIXEL_PERFECT,
    RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_RADIUS,
    RULE_MIN_TEXT_SIZE,
    RULE_TOUCH_TARGET_SIZE,
    RULE_NO_PLACEHOLDER_NAMES,
    RULE_NO_EMPTY_FRAMES,
    RULE_NO_HIDDEN_LAYERS,
    RULE_MAX_NESTING_DEPTH,
    RULE_NO_REDUNDANT_GROUPS,
    RULE_NO_ZERO_SIZE,
    RULE_CONSISTENT_TYPOGRAPHY,
    RULE_NO_DETACHED_OPACITY,
    RULE_NO_OVERLAPPING_SIBLINGS,
    RULE_NO_PARENT_OVERFLOW,
];

pub const ALL_RULE_IDS: &[&str] = &[
    RULE_WCAG_CONTRAST,
    RULE_NO_HARDCODED_COLORS,
    RULE_PIXEL_PERFECT,
    RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_RADIUS,
    RULE_MIN_TEXT_SIZE,
    RULE_TOUCH_TARGET_SIZE,
    RULE_NO_PLACEHOLDER_NAMES,
    RULE_NO_EMPTY_FRAMES,
    RULE_NO_HIDDEN_LAYERS,
    RULE_MAX_NESTING_DEPTH,
    RULE_NO_REDUNDANT_GROUPS,
    RULE_NO_ZERO_SIZE,
    RULE_CONSISTENT_TYPOGRAPHY,
    RULE_NO_DETACHED_OPACITY,
    RULE_NO_OVERLAPPING_SIBLINGS,
    RULE_NO_PARENT_OVERFLOW,
    RULE_PREFER_EXISTING_COMPONENT,
    RULE_NO_DUPLICATE_SUBTREE,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LintPreset {
    #[default]
    All,
    Recommended,
    Strict,
    Accessibility,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintConfig {
    pub preset: LintPreset,
    pub min_text_size: f32,
    pub min_touch_target: f32,
    pub max_nesting_depth: usize,
    pub min_duplicate_nodes: usize,
    pub max_overlap_checks: usize,
    pub max_overlap_reports: usize,
    pub spacing_grid: f32,
    pub color_match_tolerance: f32,
    pub radius_match_tolerance: f32,
    pub overlap_epsilon: f32,
    pub overflow_tolerance: f32,
    pub min_opacity_threshold: f32,
    pub radius_scale: Vec<f32>,
    pub disabled_rules: BTreeSet<String>,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            preset: LintPreset::All,
            min_text_size: 12.0,
            min_touch_target: 44.0,
            max_nesting_depth: 8,
            min_duplicate_nodes: 4,
            max_overlap_checks: MAX_OVERLAP_CHECKS,
            max_overlap_reports: MAX_OVERLAP_REPORTS,
            spacing_grid: 4.0,
            color_match_tolerance: 0.01,
            radius_match_tolerance: 0.5,
            overlap_epsilon: 0.5,
            overflow_tolerance: 0.5,
            min_opacity_threshold: 0.05,
            radius_scale: vec![
                0.0, 2.0, 4.0, 6.0, 8.0, 12.0, 16.0, 20.0, 24.0, 32.0, 9999.0,
            ],
            disabled_rules: BTreeSet::new(),
        }
    }
}

impl LintConfig {
    pub fn for_preset(preset: LintPreset) -> Self {
        Self {
            preset,
            ..Self::default()
        }
    }

    pub fn is_rule_enabled(&self, rule_id: &str) -> bool {
        if self.disabled_rules.contains(rule_id) {
            return false;
        }
        match self.preset {
            LintPreset::All | LintPreset::Strict => true,
            LintPreset::Recommended => rule_id != RULE_NO_HIDDEN_LAYERS,
            LintPreset::Accessibility => matches!(
                rule_id,
                RULE_WCAG_CONTRAST
                    | RULE_MIN_TEXT_SIZE
                    | RULE_TOUCH_TARGET_SIZE
                    | RULE_NO_ZERO_SIZE
            ),
        }
    }

    pub fn effective_severity(&self, base: LintSeverity) -> LintSeverity {
        if self.preset == LintPreset::Strict && base == LintSeverity::Warning {
            LintSeverity::Error
        } else {
            base
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct OverlapAnalysis {
    pub reports: Vec<OverlapReport>,
    pub checks_performed: usize,
    pub truncated: bool,
}

#[derive(Clone)]
struct SiblingInterval<'a> {
    occ_id: &'a OccurrenceId,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

fn child_bounds_for_parent(
    parent_bx: LayoutBox,
    child_bx: LayoutBox,
) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
    // Compare child's layout box against parent's own layout frame (never `render_bounds`,
    // which already unions overflowing children when `clips_content == false`).
    (
        parent_bx.x,
        parent_bx.y,
        parent_bx.x + parent_bx.width,
        parent_bx.y + parent_bx.height,
        child_bx.x,
        child_bx.y,
        child_bx.x + child_bx.width,
        child_bx.y + child_bx.height,
    )
}

pub fn detect_overlaps(
    _doc: &AkDesignDocument,
    resolved: &ResolvedView,
    config: &LintConfig,
) -> OverlapAnalysis {
    let mut analysis = OverlapAnalysis::default();
    let eps = config.overlap_epsilon.max(0.0);
    let overflow_tol = config.overflow_tolerance.max(0.0);

    let mut children_by_parent: BTreeMap<&OccurrenceId, Vec<&OccurrenceId>> = BTreeMap::new();
    for (occ_id, inst) in &resolved.instances {
        if let Some(parent_occ) = &inst.parent {
            children_by_parent
                .entry(parent_occ)
                .or_default()
                .push(occ_id);
        }
    }

    for (parent_occ, child_occs) in children_by_parent {
        let Some(parent_inst) = resolved.instances.get(parent_occ) else {
            continue;
        };
        if matches!(
            parent_inst.effective_node.kind,
            NodeKind::Document | NodeKind::Canvas
        ) {
            continue;
        }
        let parent_bx = resolved.layout.get(parent_occ).copied();
        let check_overflow = !parent_inst.effective_node.clips_content;

        let mut intervals: Vec<SiblingInterval<'_>> = Vec::with_capacity(child_occs.len());
        for child_occ in child_occs {
            let Some(child_inst) = resolved.instances.get(child_occ) else {
                continue;
            };
            if !child_inst.effective_node.visible || child_inst.effective_node.is_artboard {
                continue;
            }
            let Some(bx) = resolved.layout.get(child_occ).copied() else {
                continue;
            };
            if !bx.x.is_finite()
                || !bx.y.is_finite()
                || !bx.width.is_finite()
                || !bx.height.is_finite()
                || bx.width <= 0.0
                || bx.height <= 0.0
            {
                continue;
            }

            if check_overflow
                && let Some(pbx) = parent_bx
                && pbx.width > 0.0
                && pbx.height > 0.0
            {
                if analysis.checks_performed >= config.max_overlap_checks {
                    analysis.truncated = true;
                    return analysis;
                }
                analysis.checks_performed += 1;

                let (p_min_x, p_min_y, p_max_x, p_max_y, c_min_x, c_min_y, c_max_x, c_max_y) =
                    child_bounds_for_parent(pbx, bx);
                let overflows = c_min_x < p_min_x - overflow_tol
                    || c_min_y < p_min_y - overflow_tol
                    || c_max_x > p_max_x + overflow_tol
                    || c_max_y > p_max_y + overflow_tol;
                if overflows {
                    if analysis.reports.len() >= config.max_overlap_reports {
                        analysis.truncated = true;
                        return analysis;
                    }
                    let ix = (c_max_x.min(p_max_x) - c_min_x.max(p_min_x)).max(0.0);
                    let iy = (c_max_y.min(p_max_y) - c_min_y.max(p_min_y)).max(0.0);
                    let child_area = (c_max_x - c_min_x).max(0.0) * (c_max_y - c_min_y).max(0.0);
                    let overflow_area = (child_area - ix * iy).max(0.0);
                    let mut report = OverlapReport {
                        a: parent_occ.clone(),
                        b: child_occ.clone(),
                        intersection_area: overflow_area,
                        kind: "parent-overflow".to_owned(),
                    };
                    report.normalize();
                    analysis.reports.push(report);
                }
            }

            intervals.push(SiblingInterval {
                occ_id: child_occ,
                min_x: bx.x,
                min_y: bx.y,
                max_x: bx.x + bx.width,
                max_y: bx.y + bx.height,
            });
        }

        // Sweep siblings sorted by min_x and prune expired intervals to avoid quadratic scans.
        intervals.sort_by(|a, b| {
            a.min_x
                .total_cmp(&b.min_x)
                .then_with(|| a.occ_id.cmp(b.occ_id))
        });

        let mut active: Vec<SiblingInterval<'_>> = Vec::new();
        for cur in intervals {
            active.retain(|item| item.max_x > cur.min_x + eps);
            for prev in &active {
                if analysis.checks_performed >= config.max_overlap_checks {
                    analysis.truncated = true;
                    return analysis;
                }
                analysis.checks_performed += 1;

                let ix = prev.max_x.min(cur.max_x) - prev.min_x.max(cur.min_x);
                let iy = prev.max_y.min(cur.max_y) - prev.min_y.max(cur.min_y);
                if ix > eps && iy > eps {
                    if analysis.reports.len() >= config.max_overlap_reports {
                        analysis.truncated = true;
                        return analysis;
                    }
                    let (a, b) = if prev.occ_id <= cur.occ_id {
                        (prev.occ_id.clone(), cur.occ_id.clone())
                    } else {
                        (cur.occ_id.clone(), prev.occ_id.clone())
                    };
                    let mut report = OverlapReport {
                        a,
                        b,
                        intersection_area: ix * iy,
                        kind: "sibling-overlap".to_owned(),
                    };
                    report.normalize();
                    analysis.reports.push(report);
                }
            }
            active.push(cur);
        }
    }

    analysis
}

pub(crate) fn node_location(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    source_index: Option<&ProjectSourceIndex>,
) -> (Option<String>, Option<u32>) {
    if let Some(span) = source_index.and_then(|idx| idx.node_to_file.get(source_id)) {
        return (Some(span.file.clone()), Some(span.line));
    }
    if let Some(span) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(source_id))
    {
        return (Some(span.file.clone()), Some(span.line));
    }
    (None, None)
}

pub(crate) fn make_issue(
    rule: &str,
    severity: LintSeverity,
    node_id: Option<&NodeId>,
    doc: &AkDesignDocument,
    source_index: Option<&ProjectSourceIndex>,
    message: String,
    fix_hint: Option<String>,
) -> LintIssue {
    let (file, line) = node_id
        .map(|id| node_location(doc, id, source_index))
        .unwrap_or((None, None));
    LintIssue {
        rule: rule.to_owned(),
        severity,
        node_id: node_id.map(|id| id.as_str().to_owned()),
        file,
        line,
        message,
        fix_hint,
    }
}

pub(crate) fn collect_color_tokens(resolved: &ResolvedView) -> Vec<(String, ColorRgba)> {
    let mut tokens = Vec::new();
    for (name, value) in &resolved.tokens.values {
        if let VariableValue::Color(color) = value {
            tokens.push((name.clone(), *color));
        }
    }
    tokens.sort_by(|a, b| a.0.cmp(&b.0));
    tokens
}

pub(crate) fn find_matching_color_token(
    color: ColorRgba,
    tokens: &[(String, ColorRgba)],
    tolerance: f32,
) -> Option<&str> {
    let mut best: Option<(&str, f32)> = None;
    for (name, tok) in tokens {
        let dr = (color.r - tok.r).abs();
        let dg = (color.g - tok.g).abs();
        let db = (color.b - tok.b).abs();
        let da = (color.a - tok.a).abs();
        let max_delta = dr.max(dg).max(db).max(da);
        if max_delta <= tolerance {
            match best {
                Some((_, best_delta)) if max_delta >= best_delta => {}
                _ => best = Some((name.as_str(), max_delta)),
            }
        }
    }
    best.map(|(name, _)| name)
}

pub(crate) fn collect_float_tokens_by_keyword(
    resolved: &ResolvedView,
    keywords: &[&str],
) -> Vec<(String, f32)> {
    let mut out = Vec::new();
    for (name, value) in &resolved.tokens.values {
        if let VariableValue::Float(v) = value {
            let lower = name.to_ascii_lowercase();
            if keywords.iter().any(|kw| lower.contains(kw)) {
                out.push((name.clone(), *v));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub(crate) fn find_matching_float_token(
    value: f32,
    tokens: &[(String, f32)],
    tolerance: f32,
) -> Option<(&str, f32)> {
    let mut best: Option<(&str, f32, f32)> = None;
    for (name, tok_val) in tokens {
        let diff = (value - *tok_val).abs();
        if diff <= tolerance {
            match best {
                Some((_, _, best_diff)) if diff >= best_diff => {}
                _ => best = Some((name.as_str(), *tok_val, diff)),
            }
        }
    }
    best.map(|(name, val, _)| (name, val))
}

pub(crate) fn find_matching_text_style<'a>(
    style: &TextStyle,
    text_styles: &'a [(&'a str, &'a SharedStyle, &'a TextStyle)],
) -> Option<(&'a str, &'a SharedStyle)> {
    for (key, shared, candidate) in text_styles {
        if style
            .font
            .family
            .eq_ignore_ascii_case(&candidate.font.family)
            && style.font.weight == candidate.font.weight
            && style.font.italic == candidate.font.italic
            && (style.font_size - candidate.font_size).abs() < 1e-2
            && style.line_height == candidate.line_height
            && style.letter_spacing == candidate.letter_spacing
            && style.text_case == candidate.text_case
            && style.decoration == candidate.decoration
        {
            return Some((*key, *shared));
        }
    }
    None
}

fn is_placeholder_name(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:Frame|Rectangle|Rounded ?Rectangle|Group|Text|Ellipse|Vector|Line|Polygon|Star|Section|Component|Instance|Image|Artboard)\s+\d+$",
        )
        .expect("valid placeholder regex")
    });
    re.is_match(name.trim())
}

fn split_identifier_tokens(name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_is_lower = false;
    for ch in name.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev_is_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_is_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_lowercase());
        prev_is_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn name_looks_interactive(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "button", "btn", "checkbox", "radio", "switch", "toggle", "input", "select", "tab", "chip",
        "link", "control", "slider", "cta", "fab",
    ];
    split_identifier_tokens(name)
        .iter()
        .any(|tok| KEYWORDS.contains(&tok.as_str()))
}

fn is_interactive_node(node: &NodeRecord, doc: &AkDesignDocument) -> bool {
    if !matches!(
        node.kind,
        NodeKind::Instance
            | NodeKind::Component
            | NodeKind::Frame
            | NodeKind::Group
            | NodeKind::RoundedRectangle
            | NodeKind::Rectangle
    ) {
        return false;
    }
    if name_looks_interactive(&node.name) {
        return true;
    }
    node.component_id
        .as_ref()
        .and_then(|cid| doc.nodes.get(cid))
        .is_some_and(|comp| name_looks_interactive(&comp.name))
}

fn has_visible_fills(node: &NodeRecord) -> bool {
    node.fills.iter().any(|p| p.visible && p.opacity > 0.0)
}

fn has_visible_strokes(node: &NodeRecord) -> bool {
    node.strokes
        .iter()
        .any(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
}

fn has_visible_effects(node: &NodeRecord) -> bool {
    node.effects.iter().any(|e| e.visible)
}

fn is_fractional(v: f32) -> bool {
    v.is_finite() && (v - v.round()).abs() > 1e-3
}

pub(crate) fn is_on_grid(value: f32, step: f32, tol: f32) -> bool {
    if step <= 0.0 {
        return true;
    }
    let nearest = (value / step).round() * step;
    (value - nearest).abs() <= tol
}

pub(crate) fn nearest_grid_value(value: f32, step: f32) -> f32 {
    if step <= 0.0 {
        return value;
    }
    (value / step).round() * step
}

pub(crate) fn nearest_scale_value(value: f32, scale: &[f32]) -> Option<f32> {
    scale
        .iter()
        .copied()
        .min_by(|a, b| (value - *a).abs().total_cmp(&(value - *b).abs()))
}

pub(crate) fn has_binding(node: &NodeRecord, keys: &[&str]) -> bool {
    keys.iter()
        .any(|k| node.variable_bindings.fields.contains_key(*k))
}

fn collect_covered_ranges(content_len: usize, runs: &[TextRun]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = runs
        .iter()
        .filter_map(|run| {
            let start = run.start.min(content_len);
            let end = run.end.min(content_len);
            (start < end).then_some((start, end))
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn has_uncovered_text(content: &str, runs: &[TextRun], ignore_whitespace: bool) -> bool {
    if content.is_empty() {
        return false;
    }
    let covered = collect_covered_ranges(content.len(), runs);
    if covered.is_empty() {
        return !ignore_whitespace || content.chars().any(|ch| !ch.is_whitespace());
    }
    for (idx, ch) in content.char_indices() {
        if ignore_whitespace && ch.is_whitespace() {
            continue;
        }
        let char_end = idx + ch.len_utf8();
        if !covered.iter().any(|&(s, e)| s < char_end && e > idx) {
            return true;
        }
    }
    false
}

fn run_covers_text(content: &str, run: &TextRun, ignore_whitespace: bool) -> bool {
    let content_len = content.len();
    let start = run.start.min(content_len);
    let end = run.end.min(content_len);
    if start >= end {
        return false;
    }
    content.char_indices().any(|(idx, ch)| {
        let char_end = idx + ch.len_utf8();
        start < char_end && end > idx && (!ignore_whitespace || !ch.is_whitespace())
    })
}

fn compute_depths(resolved: &ResolvedView) -> BTreeMap<OccurrenceId, usize> {
    let mut depths: BTreeMap<OccurrenceId, usize> = BTreeMap::new();
    for occ_id in resolved.instances.keys() {
        let mut chain: Vec<OccurrenceId> = Vec::new();
        let mut visited: BTreeSet<OccurrenceId> = BTreeSet::new();
        let mut cur = occ_id.clone();
        let mut base_depth = 0usize;

        while let Some(inst) = resolved.instances.get(&cur) {
            if let Some(&known) = depths.get(&cur) {
                base_depth = known + 1;
                break;
            }
            if !visited.insert(cur.clone()) {
                break;
            }
            if !matches!(
                inst.effective_node.kind,
                NodeKind::Document | NodeKind::Canvas
            ) {
                chain.push(cur.clone());
            }
            match &inst.parent {
                Some(parent) if resolved.instances.contains_key(parent) => {
                    cur = parent.clone();
                }
                _ => break,
            }
        }

        for (depth, id) in (base_depth..).zip(chain.into_iter().rev()) {
            depths.insert(id, depth);
        }
    }
    depths
}

pub(crate) fn run_rules(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> (Vec<LintIssue>, OverlapAnalysis) {
    let mut issues = Vec::new();
    let color_tokens = collect_color_tokens(resolved);
    let radius_tokens = collect_float_tokens_by_keyword(resolved, &["radius", "radii", "corner"]);
    let spacing_tokens =
        collect_float_tokens_by_keyword(resolved, &["space", "spacing", "gap", "pad"]);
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
    let depths = compute_depths(resolved);

    for (occ_id, inst) in &resolved.instances {
        let node = &inst.effective_node;
        let source_id = &inst.source_node_id;
        let is_doc_root = matches!(node.kind, NodeKind::Document | NodeKind::Canvas);
        if is_doc_root {
            continue;
        }

        if config.is_rule_enabled(RULE_NO_HIDDEN_LAYERS) && !node.visible {
            issues.push(make_issue(
                RULE_NO_HIDDEN_LAYERS,
                config.effective_severity(LintSeverity::Info),
                Some(source_id),
                doc,
                source_index,
                format!("Layer `{}` is hidden (`visible = false`)", node.name),
                Some("Remove unused hidden layers or restore visibility".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_NO_PLACEHOLDER_NAMES) && is_placeholder_name(&node.name) {
            issues.push(make_issue(
                RULE_NO_PLACEHOLDER_NAMES,
                LintSeverity::Error,
                Some(source_id),
                doc,
                source_index,
                format!("Node `{}` uses a placeholder name", node.name),
                Some("Rename this layer to a descriptive semantic name".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_MAX_NESTING_DEPTH)
            && let Some(&depth) = depths.get(occ_id)
            && depth > config.max_nesting_depth
        {
            issues.push(make_issue(
                RULE_MAX_NESTING_DEPTH,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Node `{}` nesting depth {depth} exceeds limit {}",
                    node.name, config.max_nesting_depth
                ),
                Some("Flatten unnecessary wrapper frames or extract a sub-component".to_owned()),
            ));
        }

        if !node.visible {
            continue;
        }

        if config.is_rule_enabled(RULE_NO_DETACHED_OPACITY) {
            if !(0.0..=1.0).contains(&node.opacity) {
                issues.push(make_issue(
                    RULE_NO_DETACHED_OPACITY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has out-of-range opacity {}",
                        node.name, node.opacity
                    ),
                    Some("Clamp opacity into [0.0, 1.0]".to_owned()),
                ));
            } else if node.opacity > 0.0 && node.opacity < config.min_opacity_threshold {
                issues.push(make_issue(
                    RULE_NO_DETACHED_OPACITY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has near-invisible opacity {:.3} (< {:.2})",
                        node.name, node.opacity, config.min_opacity_threshold
                    ),
                    Some("Hide the layer explicitly or raise opacity".to_owned()),
                ));
            }
        }

        let layout_box = resolved.layout.get(occ_id).copied();
        let (eff_w, eff_h) = layout_box
            .map(|bx| (bx.width, bx.height))
            .unwrap_or((node.width, node.height));

        if config.is_rule_enabled(RULE_PIXEL_PERFECT)
            && let Some(bx) = layout_box
        {
            let mut frac_fields = Vec::new();
            if is_fractional(bx.x) {
                frac_fields.push(format!("x={:.2}", bx.x));
            }
            if is_fractional(bx.y) {
                frac_fields.push(format!("y={:.2}", bx.y));
            }
            if is_fractional(bx.width) {
                frac_fields.push(format!("width={:.2}", bx.width));
            }
            if is_fractional(bx.height) {
                frac_fields.push(format!("height={:.2}", bx.height));
            }
            if !frac_fields.is_empty() {
                issues.push(make_issue(
                    RULE_PIXEL_PERFECT,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` has fractional layout values: {}",
                        node.name,
                        frac_fields.join(", ")
                    ),
                    Some("Snap coordinates and dimensions to whole pixels".to_owned()),
                ));
            }
        }

        if config.is_rule_enabled(RULE_NO_ZERO_SIZE)
            && node.kind != NodeKind::Line
            && (eff_w <= 0.0 || eff_h <= 0.0)
        {
            issues.push(make_issue(
                RULE_NO_ZERO_SIZE,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Node `{}` has zero or negative dimensions ({eff_w:.2}x{eff_h:.2})",
                    node.name
                ),
                Some("Set explicit positive width and height or hug content".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_TOUCH_TARGET_SIZE)
            && is_interactive_node(node, doc)
            && (eff_w > 0.0 || eff_h > 0.0)
            && (eff_w < config.min_touch_target || eff_h < config.min_touch_target)
        {
            issues.push(make_issue(
                RULE_TOUCH_TARGET_SIZE,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Interactive node `{}` is {eff_w:.1}x{eff_h:.1}px (< {:.1}x{:.1}px minimum)",
                    node.name, config.min_touch_target, config.min_touch_target
                ),
                Some(format!(
                    "Expand hit target to at least {:.0}x{:.0}px",
                    config.min_touch_target, config.min_touch_target
                )),
            ));
        }

        if config.is_rule_enabled(RULE_NO_EMPTY_FRAMES)
            && matches!(
                node.kind,
                NodeKind::Frame | NodeKind::Group | NodeKind::Section
            )
            && inst.children.is_empty()
            && node.children.is_empty()
            && node.slot_name.is_none()
            && !has_visible_fills(node)
            && !has_visible_strokes(node)
            && !has_visible_effects(node)
        {
            issues.push(make_issue(
                RULE_NO_EMPTY_FRAMES,
                config.effective_severity(LintSeverity::Warning),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Container `{}` has no children or visible styling",
                    node.name
                ),
                Some("Remove the empty container or add content/styling".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_NO_REDUNDANT_GROUPS)
            && matches!(node.kind, NodeKind::Group | NodeKind::Frame)
            && !node.is_artboard
            && node.slot_name.is_none()
            && inst.children.len() == 1
            && !has_visible_fills(node)
            && !has_visible_strokes(node)
            && !has_visible_effects(node)
            && !node.clips_content
            && !node.is_mask
            && (node.opacity - 1.0).abs() < 1e-4
            && matches!(node.blend_mode, BlendMode::PassThrough | BlendMode::Normal)
            && node.rotation.abs() < 1e-4
            && !node.flip_x
            && !node.flip_y
            && node.corner_radii.top_left == 0.0
            && node.corner_radii.top_right == 0.0
            && node.corner_radii.bottom_right == 0.0
            && node.corner_radii.bottom_left == 0.0
            && node
                .auto_layout
                .as_ref()
                .is_none_or(|al| al.mode == LayoutMode::None)
            && node.pinned_modes.is_empty()
            && node.variable_bindings.fields.is_empty()
        {
            issues.push(make_issue(
                RULE_NO_REDUNDANT_GROUPS,
                config.effective_severity(LintSeverity::Info),
                Some(source_id),
                doc,
                source_index,
                format!(
                    "Wrapper `{}` has a single child and no visual or layout role",
                    node.name
                ),
                Some("Unwrap the redundant container and promote its child".to_owned()),
            ));
        }

        if config.is_rule_enabled(RULE_CONSISTENT_SPACING)
            && let Some(al) = &node.auto_layout
            && al.mode != LayoutMode::None
            && config.spacing_grid > 0.0
        {
            let mut checks: Vec<(&str, f32, &[&str])> = vec![
                ("gap", al.gap, &["gap", "auto_layout.gap"]),
                (
                    "padding.top",
                    al.padding.top,
                    &["padding", "padding.top", "auto_layout.padding.top"],
                ),
                (
                    "padding.right",
                    al.padding.right,
                    &["padding", "padding.right", "auto_layout.padding.right"],
                ),
                (
                    "padding.bottom",
                    al.padding.bottom,
                    &["padding", "padding.bottom", "auto_layout.padding.bottom"],
                ),
                (
                    "padding.left",
                    al.padding.left,
                    &["padding", "padding.left", "auto_layout.padding.left"],
                ),
            ];
            if let Some(cas) = al.counter_axis_spacing {
                checks.push((
                    "counter_axis_spacing",
                    cas,
                    &["counter_axis_spacing", "auto_layout.counter_axis_spacing"],
                ));
            }
            for (label, val, binding_keys) in checks {
                if val <= 0.0 || has_binding(node, binding_keys) {
                    continue;
                }
                if !is_on_grid(val, config.spacing_grid, 1e-2) {
                    let hint = if let Some((tok_name, _)) =
                        find_matching_float_token(val, &spacing_tokens, 1e-2)
                    {
                        format!("Bind `{label}` to spacing token `{tok_name}`")
                    } else {
                        format!(
                            "Snap `{label}` to {:.0}px (grid step {:.0}px)",
                            nearest_grid_value(val, config.spacing_grid),
                            config.spacing_grid
                        )
                    };
                    issues.push(make_issue(
                        RULE_CONSISTENT_SPACING,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` has off-grid `{label}` value {val:.2}px (expected multiple of {:.0}px)",
                            node.name, config.spacing_grid
                        ),
                        Some(hint),
                    ));
                }
            }
        }

        if config.is_rule_enabled(RULE_CONSISTENT_RADIUS)
            && !has_binding(node, &["corner_radii", "corner_radius", "radius"])
        {
            let corners: [(&str, f32, &[&str]); 4] = [
                (
                    "top_left",
                    node.corner_radii.top_left,
                    &["corner_radii.top_left"],
                ),
                (
                    "top_right",
                    node.corner_radii.top_right,
                    &["corner_radii.top_right"],
                ),
                (
                    "bottom_right",
                    node.corner_radii.bottom_right,
                    &["corner_radii.bottom_right"],
                ),
                (
                    "bottom_left",
                    node.corner_radii.bottom_left,
                    &["corner_radii.bottom_left"],
                ),
            ];
            for (corner, radius, keys) in corners {
                if radius <= 0.0 || has_binding(node, keys) {
                    continue;
                }
                let tok_match = find_matching_float_token(
                    radius,
                    &radius_tokens,
                    config.radius_match_tolerance,
                );
                let on_scale = config
                    .radius_scale
                    .iter()
                    .any(|&s| (radius - s).abs() <= config.radius_match_tolerance);
                if let Some((tok_name, _)) = tok_match {
                    issues.push(make_issue(
                        RULE_CONSISTENT_RADIUS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` corner `{corner}` radius {radius:.1}px is unbound and matches token `{tok_name}`",
                            node.name
                        ),
                        Some(format!("Bind `corner_radii.{corner}` to token `{tok_name}`")),
                    ));
                } else if !on_scale {
                    let hint = nearest_scale_value(radius, &config.radius_scale).map(|s| {
                        format!("Snap `corner_radii.{corner}` to nearest scale value {s:.0}px")
                    });
                    issues.push(make_issue(
                        RULE_CONSISTENT_RADIUS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` corner `{corner}` radius {radius:.1}px is off the radius scale",
                            node.name
                        ),
                        hint,
                    ));
                }
            }
        }

        if config.is_rule_enabled(RULE_NO_HARDCODED_COLORS) && !color_tokens.is_empty() {
            for (idx, fill) in node.fills.iter().enumerate() {
                if !fill.visible {
                    continue;
                }
                let bind_key = format!("fills.{idx}.color");
                if has_binding(node, &["fill", "fills", bind_key.as_str()]) {
                    continue;
                }
                if let crate::ir::PaintKind::Solid { color, token_ref } = &fill.kind
                    && token_ref.is_none()
                    && let Some(tok_name) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` fill[{idx}] uses hardcoded color {} matching token `{tok_name}`",
                            node.name,
                            color.to_hex_string()
                        ),
                        Some(format!("Bind `fills[{idx}]` to color token `{tok_name}`")),
                    ));
                }
            }
            for (idx, stroke) in node.strokes.iter().enumerate() {
                if !stroke.paint.visible {
                    continue;
                }
                let bind_key = format!("strokes.{idx}.paint.color");
                if has_binding(node, &["stroke", "strokes", bind_key.as_str()]) {
                    continue;
                }
                if let crate::ir::PaintKind::Solid { color, token_ref } = &stroke.paint.kind
                    && token_ref.is_none()
                    && let Some(tok_name) = find_matching_color_token(
                        *color,
                        &color_tokens,
                        config.color_match_tolerance,
                    )
                {
                    issues.push(make_issue(
                        RULE_NO_HARDCODED_COLORS,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Node `{}` stroke[{idx}] uses hardcoded color {} matching token `{tok_name}`",
                            node.name,
                            color.to_hex_string()
                        ),
                        Some(format!("Bind `strokes[{idx}]` to color token `{tok_name}`")),
                    ));
                }
            }
            if let Some(text) = &node.text
                && text.default_style.color_token.is_none()
                && !has_binding(node, &["text.color", "color"])
                && let Some(color) = text.default_style.color
                && let Some(tok_name) =
                    find_matching_color_token(color, &color_tokens, config.color_match_tolerance)
            {
                issues.push(make_issue(
                    RULE_NO_HARDCODED_COLORS,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Node `{}` text uses hardcoded color {} matching token `{tok_name}`",
                        node.name,
                        color.to_hex_string()
                    ),
                    Some(format!("Bind text color to token `{tok_name}`")),
                ));
            }
        }

        if node.kind == NodeKind::Text
            && let Some(text) = &node.text
        {
            if config.is_rule_enabled(RULE_MIN_TEXT_SIZE) {
                let smallest = if text.content.is_empty() || text.runs.is_empty() {
                    Some(text.default_style.font_size)
                } else {
                    let ignore_ws = !text.content.trim().is_empty();
                    let mut min_size: Option<f32> =
                        has_uncovered_text(&text.content, &text.runs, ignore_ws)
                            .then_some(text.default_style.font_size);
                    for run in &text.runs {
                        if run_covers_text(&text.content, run, ignore_ws) {
                            let eff_size = if run.style.font_size > 0.0 {
                                run.style.font_size
                            } else {
                                text.default_style.font_size
                            };
                            min_size = Some(match min_size {
                                Some(cur) => cur.min(eff_size),
                                None => eff_size,
                            });
                        }
                    }
                    min_size
                };
                if let Some(smallest) = smallest
                    && smallest < config.min_text_size
                {
                    issues.push(make_issue(
                        RULE_MIN_TEXT_SIZE,
                        config.effective_severity(LintSeverity::Warning),
                        Some(source_id),
                        doc,
                        source_index,
                        format!(
                            "Text node `{}` uses font size {smallest:.1}px (< {:.1}px minimum)",
                            node.name, config.min_text_size
                        ),
                        Some(format!(
                            "Increase font size to at least {:.0}px",
                            config.min_text_size
                        )),
                    ));
                }
            }

            if config.is_rule_enabled(RULE_CONSISTENT_TYPOGRAPHY)
                && !text_styles.is_empty()
                && !node.style_refs.contains_key("text")
                && !node.style_refs.contains_key("text_style")
                && let Some((style_key, shared)) =
                    find_matching_text_style(&text.default_style, &text_styles)
            {
                issues.push(make_issue(
                    RULE_CONSISTENT_TYPOGRAPHY,
                    config.effective_severity(LintSeverity::Warning),
                    Some(source_id),
                    doc,
                    source_index,
                    format!(
                        "Text node `{}` matches shared text style `{}` (`{style_key}`) without referencing it",
                        node.name, shared.name
                    ),
                    Some(format!("Bind `style_refs.text` to `{style_key}`")),
                ));
            }

            if config.is_rule_enabled(RULE_WCAG_CONTRAST)
                && node.opacity > 0.0
                && !text.content.trim().is_empty()
            {
                let bg = contrast::resolve_effective_background(occ_id, doc, resolved);
                let has_uncovered = has_uncovered_text(&text.content, &text.runs, true);
                if has_uncovered
                    && let Some(fg) = contrast::resolve_text_foreground(occ_id, node, resolved)
                {
                    let ratio = contrast::contrast_ratio(fg, bg);
                    let font_size = text.default_style.font_size;
                    let weight = text.default_style.font.weight;
                    let threshold = contrast::required_contrast_ratio(font_size, weight);
                    if ratio < threshold {
                        let size_label = if contrast::is_large_text(font_size, weight) {
                            "large"
                        } else {
                            "normal"
                        };
                        issues.push(make_issue(
                            RULE_WCAG_CONTRAST,
                            LintSeverity::Error,
                            Some(source_id),
                            doc,
                            source_index,
                            format!(
                                "Text node `{}` contrast ratio {ratio:.2}:1 is below WCAG AA {threshold:.1}:1 ({size_label} text, fg {}, bg {})",
                                node.name,
                                fg.to_hex_string(),
                                bg.to_hex_string()
                            ),
                            Some(format!(
                                "Adjust foreground or background color to achieve at least {threshold:.1}:1 contrast"
                            )),
                        ));
                    }
                }

                for (run_idx, run) in text.runs.iter().enumerate() {
                    if !run_covers_text(&text.content, run, true) {
                        continue;
                    }
                    if let Some(run_fg) =
                        contrast::resolve_run_foreground(occ_id, node, run_idx, run, resolved)
                    {
                        let font_size = if run.style.font_size > 0.0 {
                            run.style.font_size
                        } else {
                            text.default_style.font_size
                        };
                        let weight = if run.style.font.weight > 0 {
                            run.style.font.weight
                        } else {
                            text.default_style.font.weight
                        };
                        let ratio = contrast::contrast_ratio(run_fg, bg);
                        let threshold = contrast::required_contrast_ratio(font_size, weight);
                        if ratio < threshold {
                            let size_label = if contrast::is_large_text(font_size, weight) {
                                "large"
                            } else {
                                "normal"
                            };
                            issues.push(make_issue(
                                RULE_WCAG_CONTRAST,
                                LintSeverity::Error,
                                Some(source_id),
                                doc,
                                source_index,
                                format!(
                                    "Text node `{}` span[{run_idx}] ({}..{}) contrast ratio {ratio:.2}:1 is below WCAG AA {threshold:.1}:1 ({size_label} text, fg {}, bg {})",
                                    node.name,
                                    run.start,
                                    run.end,
                                    run_fg.to_hex_string(),
                                    bg.to_hex_string()
                                ),
                                Some(format!(
                                    "Adjust foreground or background color of span[{run_idx}] to achieve at least {threshold:.1}:1 contrast"
                                )),
                            ));
                        }
                    }
                }
            }
        }
    }

    let check_overlaps = config.is_rule_enabled(RULE_NO_OVERLAPPING_SIBLINGS);
    let check_overflow = config.is_rule_enabled(RULE_NO_PARENT_OVERFLOW);
    let overlaps = if check_overlaps || check_overflow {
        detect_overlaps(doc, resolved, config)
    } else {
        OverlapAnalysis::default()
    };

    for report in &overlaps.reports {
        if report.kind == "sibling-overlap" && check_overlaps {
            let source_a = resolved.instances.get(&report.a).map(|i| &i.source_node_id);
            issues.push(make_issue(
                RULE_NO_OVERLAPPING_SIBLINGS,
                config.effective_severity(LintSeverity::Warning),
                source_a,
                doc,
                source_index,
                format!(
                    "Siblings `{}` and `{}` overlap by {:.1}px²",
                    report.a, report.b, report.intersection_area
                ),
                Some(
                    "Adjust positions or enable auto-layout spacing to separate siblings"
                        .to_owned(),
                ),
            ));
        } else if report.kind == "parent-overflow" && check_overflow {
            let source_b = resolved.instances.get(&report.b).map(|i| &i.source_node_id);
            issues.push(make_issue(
                RULE_NO_PARENT_OVERFLOW,
                config.effective_severity(LintSeverity::Warning),
                source_b,
                doc,
                source_index,
                format!(
                    "Child `{}` overflows parent `{}` by {:.1}px²",
                    report.b, report.a, report.intersection_area
                ),
                Some(
                    "Resize/reposition the child or enable `clips_content` on the parent"
                        .to_owned(),
                ),
            ));
        }
    }

    (issues, overlaps)
}
