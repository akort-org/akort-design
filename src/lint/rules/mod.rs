mod checks;
mod ignored_input;
mod overlap;
mod style;
#[cfg(test)]
mod tests;
mod token_match;
#[cfg(test)]
mod token_match_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::binding::{BindingField, effective_binding};
use crate::ir::{
    AkDesignDocument, AutoLayout, CornerRadii, LayoutMode, LintIssue, LintSeverity, NodeId,
    NodeKind, NodeRecord, NumberSemantic, OccurrenceId, ProjectManifest, ProjectSourceIndex,
    ResolvedView, SharedStyle, TextRun, TextStyle, VariableValue, is_valid_spacing_grid,
};
use crate::limits::{MAX_OVERLAP_CHECKS, MAX_OVERLAP_REPORTS};

pub(crate) use checks::run_rules;
pub(crate) use ignored_input::ignored_input_issues;
pub(crate) use overlap::overlap_groups;
use overlap::sibling_overlap_issues;
pub use overlap::{
    OverlapAnalysis, OverlapGroup, detect_overlaps, detect_overlaps_scoped,
    detect_overlaps_scoped_with_limits,
};
pub use style::{STYLE_RULE_IDS, is_style_rule};
pub(crate) use style::{StyleChecker, StyleFix};
pub(crate) use token_match::{
    ColorToken, DeclaredTokens, Stability, StabilityCheck, Unstable, collect_color_tokens_with,
    declared_tokens, find_matching_color_token,
};
use token_match::{hardcoded_color_text, kept_hint};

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
pub const RULE_REPEATED_SIBLINGS: &str = "repeated-siblings";
pub const RULE_REPEATED_PAINT: &str = "repeated-paint";
pub const RULE_OVERRIDE_TARGET_NOT_FOUND: &str = "override-target-not-found";
pub const RULE_OVERRIDE_TARGET_NOT_SHOWN: &str = "override-target-not-shown";
pub const RULE_OVERRIDE_PROPERTY_MISSING: &str = "override-property-missing";
pub const RULE_OVERRIDES_NOT_CHECKED: &str = "overrides-not-checked";
pub const RULE_UNKNOWN_BIND_FIELD: &str = "unknown-bind-field";
pub const RULE_TOKEN_TYPE_MISMATCH: &str = "token-type-mismatch";
pub const RULE_GRADIENT_INTERPOLATION_NOT_DRAWN: &str = "gradient-interpolation-not-drawn";
pub const RULE_GLASS_NOT_DRAWN: &str = "glass-not-drawn";
pub const RULE_GLASS_NOT_CHECKED: &str = "glass-not-checked";
pub const RULE_BOOLEAN_NOT_SCALED: &str = "boolean-not-scaled";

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
    RULE_REPEATED_SIBLINGS,
    RULE_REPEATED_PAINT,
    RULE_OVERRIDE_TARGET_NOT_FOUND,
    RULE_OVERRIDE_TARGET_NOT_SHOWN,
    RULE_OVERRIDE_PROPERTY_MISSING,
    RULE_OVERRIDES_NOT_CHECKED,
    RULE_UNKNOWN_BIND_FIELD,
    RULE_TOKEN_TYPE_MISMATCH,
    RULE_GRADIENT_INTERPOLATION_NOT_DRAWN,
    RULE_GLASS_NOT_DRAWN,
    RULE_GLASS_NOT_CHECKED,
    RULE_BOOLEAN_NOT_SCALED,
];

/// Rule-selection and severity preset for [`LintConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LintPreset {
    /// Enables every rule in [`ALL_RULE_IDS`] at its default severity (default).
    #[default]
    All,
    /// Enables all rules except [`RULE_NO_HIDDEN_LAYERS`].
    Recommended,
    /// Enables all rules and escalates [`LintSeverity::Warning`] findings to [`LintSeverity::Error`].
    Strict,
    /// Enables only accessibility rules: `wcag-contrast`, `min-text-size`, `touch-target-size`, and `no-zero-size`.
    Accessibility,
}

/// Grid step used when neither the caller nor the manifest sets one.
pub const DEFAULT_SPACING_GRID: f32 = 4.0;
/// Identical siblings under one parent from which `repeated-siblings` reports them.
pub const DEFAULT_MIN_REPEATED_SIBLINGS: usize = 6;
/// Nodes with the same inline paint from which `repeated-paint` reports them.
pub const DEFAULT_MIN_REPEATED_PAINTS: usize = 4;

/// Configuration controlling active lint rules, thresholds, tolerances, and overlap bounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintConfig {
    /// Active rule and severity preset (default [`LintPreset::All`]).
    pub preset: LintPreset,
    /// Minimum allowed text font size in px for `min-text-size` (default `12.0`).
    pub min_text_size: f32,
    /// Minimum interactive target width/height in px for `touch-target-size` (default `44.0`).
    pub min_touch_target: f32,
    /// Maximum allowed layer nesting depth for `max-nesting-depth` (default `8`).
    pub max_nesting_depth: usize,
    /// Minimum node count for a subtree to trigger `no-duplicate-subtree` (default `4`).
    pub min_duplicate_nodes: usize,
    /// Identical siblings that trigger `repeated-siblings`; `None` inherits the manifest, else `DEFAULT_MIN_REPEATED_SIBLINGS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_repeated_siblings: Option<usize>,
    /// Nodes with the same inline paint that trigger `repeated-paint`; `None` inherits the manifest, else `DEFAULT_MIN_REPEATED_PAINTS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_repeated_paints: Option<usize>,
    /// Maximum pairwise sibling overlap checks before truncating (default [`MAX_OVERLAP_CHECKS`]).
    pub max_overlap_checks: usize,
    /// Maximum overlap reports emitted before truncating (default [`MAX_OVERLAP_REPORTS`]).
    pub max_overlap_reports: usize,
    /// Explicit grid step; `None` inherits the manifest `[rules] spacing_grid`, else `DEFAULT_SPACING_GRID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spacing_grid: Option<f32>,
    /// Maximum per-channel normalized RGBA delta (`0.0..=1.0`) when matching hardcoded colors to tokens (default `0.01`).
    pub color_match_tolerance: f32,
    /// Maximum corner radius delta in px when matching tokens or `radius_scale` (default `0.5`).
    pub radius_match_tolerance: f32,
    /// Minimum intersection overlap in px required to report overlapping siblings (default `0.5`).
    pub overlap_epsilon: f32,
    /// Allowed child overflow past an unclipped parent frame in px before reporting (default `0.5`).
    pub overflow_tolerance: f32,
    /// Opacity below which a visible layer triggers `no-detached-opacity` (default `0.05`).
    pub min_opacity_threshold: f32,
    /// Allowed corner radius scale values in px for `consistent-radius` (default `[0, 2, 4, 6, 8, 12, 16, 20, 24, 32, 9999]`).
    pub radius_scale: Vec<f32>,
    /// Explicit rule IDs disabled regardless of `preset`.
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
            min_repeated_siblings: None,
            min_repeated_paints: None,
            max_overlap_checks: MAX_OVERLAP_CHECKS,
            max_overlap_reports: MAX_OVERLAP_REPORTS,
            spacing_grid: None,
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
    /// Creates a [`LintConfig`] with default thresholds and the chosen `preset`.
    pub fn for_preset(preset: LintPreset) -> Self {
        Self {
            preset,
            ..Self::default()
        }
    }

    /// Grid step to use: explicit caller value, then the manifest value, then `DEFAULT_SPACING_GRID`.
    pub fn effective_spacing_grid(&self, manifest_grid: Option<f32>) -> f32 {
        self.spacing_grid
            .or(manifest_grid)
            .unwrap_or(DEFAULT_SPACING_GRID)
    }

    /// Copy of this config with the effective grid pinned; an invalid grid is an error, not a disabled rule.
    pub fn with_manifest_spacing_grid(&self, manifest_grid: Option<f32>) -> DesignResult<Self> {
        let grid = self.effective_spacing_grid(manifest_grid);
        if !is_valid_spacing_grid(grid) {
            return Err(DesignError::InvalidParams(format!(
                "lint `spacing_grid` must be finite and > 0, got {grid}"
            )));
        }
        Ok(Self {
            spacing_grid: Some(grid),
            ..self.clone()
        })
    }

    /// Copy of this config completed from the manifest: grid, disabled rules, and thresholds the caller left unset.
    pub fn with_manifest(&self, manifest: &ProjectManifest) -> DesignResult<Self> {
        let mut config = self.with_manifest_spacing_grid(manifest.rules.spacing_grid)?;
        let lint = &manifest.lint;
        config.disabled_rules.extend(lint.disabled.iter().cloned());
        config.min_repeated_siblings = config.min_repeated_siblings.or(lint.min_repeated_siblings);
        config.min_repeated_paints = config.min_repeated_paints.or(lint.min_repeated_paints);
        Ok(config)
    }

    /// Returns `true` if `rule_id` is enabled by `preset` and not listed in `disabled_rules`.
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

    /// Maps `base` severity under `preset` (upgrading `Warning` to `Error` under [`LintPreset::Strict`]).
    pub fn effective_severity(&self, base: LintSeverity) -> LintSeverity {
        if self.preset == LintPreset::Strict && base == LintSeverity::Warning {
            LintSeverity::Error
        } else {
            base
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RadiusFieldSpec {
    pub(crate) bind_key: &'static str,
    pub(crate) field_prop: &'static str,
    pub(crate) field: BindingField,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SpacingFieldSpec {
    pub(crate) bind_key: &'static str,
    pub(crate) field_prop: &'static str,
    pub(crate) field: BindingField,
}

pub(crate) const RADIUS_FIELD_SPECS: [RadiusFieldSpec; 4] = [
    RadiusFieldSpec {
        bind_key: "corner_radius.top_left",
        field_prop: "corner_radii.top_left",
        field: BindingField::CornerRadiusTopLeft,
    },
    RadiusFieldSpec {
        bind_key: "corner_radius.top_right",
        field_prop: "corner_radii.top_right",
        field: BindingField::CornerRadiusTopRight,
    },
    RadiusFieldSpec {
        bind_key: "corner_radius.bottom_right",
        field_prop: "corner_radii.bottom_right",
        field: BindingField::CornerRadiusBottomRight,
    },
    RadiusFieldSpec {
        bind_key: "corner_radius.bottom_left",
        field_prop: "corner_radii.bottom_left",
        field: BindingField::CornerRadiusBottomLeft,
    },
];

pub(crate) fn radius_fields_for(radii: &CornerRadii) -> [(RadiusFieldSpec, f32); 4] {
    [
        (RADIUS_FIELD_SPECS[0], radii.top_left),
        (RADIUS_FIELD_SPECS[1], radii.top_right),
        (RADIUS_FIELD_SPECS[2], radii.bottom_right),
        (RADIUS_FIELD_SPECS[3], radii.bottom_left),
    ]
}

const SPACING_GAP_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "gap",
    field_prop: "auto_layout.gap",
    field: BindingField::Gap,
};
const SPACING_PADDING_TOP_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "padding.top",
    field_prop: "auto_layout.padding.top",
    field: BindingField::PaddingTop,
};
const SPACING_PADDING_RIGHT_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "padding.right",
    field_prop: "auto_layout.padding.right",
    field: BindingField::PaddingRight,
};
const SPACING_PADDING_BOTTOM_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "padding.bottom",
    field_prop: "auto_layout.padding.bottom",
    field: BindingField::PaddingBottom,
};
const SPACING_PADDING_LEFT_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "padding.left",
    field_prop: "auto_layout.padding.left",
    field: BindingField::PaddingLeft,
};
const SPACING_COUNTER_AXIS_SPEC: SpacingFieldSpec = SpacingFieldSpec {
    bind_key: "counter_axis_spacing",
    field_prop: "auto_layout.counter_axis_spacing",
    field: BindingField::CounterAxisSpacing,
};

pub(crate) fn spacing_fields_for(al: &AutoLayout) -> Vec<(SpacingFieldSpec, f32)> {
    let mut fields = Vec::with_capacity(6);
    fields.push((SPACING_GAP_SPEC, al.gap));
    fields.push((SPACING_PADDING_TOP_SPEC, al.padding.top));
    fields.push((SPACING_PADDING_RIGHT_SPEC, al.padding.right));
    fields.push((SPACING_PADDING_BOTTOM_SPEC, al.padding.bottom));
    fields.push((SPACING_PADDING_LEFT_SPEC, al.padding.left));
    if let Some(cas) = al.counter_axis_spacing {
        fields.push((SPACING_COUNTER_AXIS_SPEC, cas));
    }
    fields
}

pub(crate) fn node_location(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    source_index: Option<&ProjectSourceIndex>,
) -> (Option<String>, Option<u32>) {
    if let Some(span) = source_index.and_then(|idx| idx.node_to_file.get(source_id)) {
        return (
            Some(span.file.clone()),
            span.position().map(|(line, _)| line),
        );
    }
    if let Some(span) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(source_id))
    {
        return (
            Some(span.file.clone()),
            span.position().map(|(line, _)| line),
        );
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

/// Float tokens usable for one kind of number, split by how strongly they match it.
#[derive(Debug, Default)]
pub(crate) struct FloatTokenCandidates {
    /// Tokens declared with the wanted `NumberSemantic`.
    declared: Vec<(String, f32)>,
    /// Tokens without any declared semantic whose name contains a keyword.
    named: Vec<(String, f32)>,
    /// Tokens whose value a literal may stand for, but that must not be bound (`(name, value, reason, is_declared)`).
    kept: Vec<(String, f32, Unstable, bool)>,
}

impl FloatTokenCandidates {
    /// Closest declared token within `tolerance`, else the closest keyword-named one.
    pub(crate) fn find(&self, value: f32, tolerance: f32) -> Option<(&str, f32)> {
        find_matching_float_token(value, &self.declared, tolerance)
            .or_else(|| find_matching_float_token(value, &self.named, tolerance))
    }

    /// Best token within `tolerance` because of which a literal must stay, though it can't be bound.
    pub(crate) fn find_kept(&self, value: f32, tolerance: f32) -> Option<(&str, Unstable)> {
        self.kept
            .iter()
            .filter_map(|(name, own, reason, is_declared)| {
                let diff = (value - own).abs();
                (diff <= tolerance).then_some((name.as_str(), *reason, *is_declared, diff))
            })
            .min_by(|a, b| {
                (!a.2)
                    .cmp(&(!b.2))
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.3.total_cmp(&b.3))
            })
            .map(|(name, reason, _, _)| (name, reason))
    }
}

pub(crate) fn collect_radius_tokens_with(
    check: &mut StabilityCheck<'_>,
    resolved: &ResolvedView,
) -> FloatTokenCandidates {
    collect_float_tokens(
        check,
        resolved,
        NumberSemantic::Radius,
        &["radius", "radii", "corner"],
    )
}

pub(crate) fn collect_spacing_tokens_with(
    check: &mut StabilityCheck<'_>,
    resolved: &ResolvedView,
) -> FloatTokenCandidates {
    collect_float_tokens(
        check,
        resolved,
        NumberSemantic::Space,
        &["space", "spacing", "gap", "pad"],
    )
}

/// A declared semantic is authoritative: a `radius` token named `space.x` is never a spacing candidate.
fn collect_float_tokens(
    check: &mut StabilityCheck<'_>,
    resolved: &ResolvedView,
    wanted: NumberSemantic,
    keywords: &[&str],
) -> FloatTokenCandidates {
    let mut out = FloatTokenCandidates::default();
    for (name, value) in &resolved.tokens.values {
        let VariableValue::Float(v) = value else {
            continue;
        };
        let semantic = check
            .declared
            .get(name)
            .and_then(|(_, _, var)| var.semantic);
        let is_declared = match semantic {
            Some(semantic) if semantic == wanted => true,
            Some(_) => continue,
            None => {
                let lower = name.to_ascii_lowercase();
                if !keywords.iter().any(|kw| lower.contains(kw)) {
                    continue;
                }
                false
            }
        };
        match check.of(name, value) {
            Stability::Fixed => {
                if is_declared {
                    out.declared.push((name.clone(), *v));
                } else {
                    out.named.push((name.clone(), *v));
                }
            }
            Stability::Unstable(Unstable::ByMode) => {}
            Stability::Unstable(reason) => out.kept.push((name.clone(), *v, reason, is_declared)),
        }
    }
    out
}

fn find_matching_float_token(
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
            && style.decoration_look == candidate.decoration_look
            && style.leading_trim == candidate.leading_trim
        {
            return Some((*key, *shared));
        }
    }
    None
}

pub(super) fn is_placeholder_name(name: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:Frame|Rectangle|Rounded ?Rectangle|Group|Text|Ellipse|Vector|Line|Polygon|Star|Section|Component|Instance|Image|Artboard)\s+\d+$",
        )
        .ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(name.trim()))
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

pub(super) fn is_interactive_node(node: &NodeRecord, doc: &AkDesignDocument) -> bool {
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

pub(super) fn has_visible_fills(node: &NodeRecord) -> bool {
    node.fills.iter().any(|p| p.visible && p.opacity > 0.0)
}

pub(super) fn has_visible_strokes(node: &NodeRecord) -> bool {
    node.strokes
        .iter()
        .any(|s| s.paint.visible && s.paint.opacity > 0.0 && s.weight > 0.0)
}

pub(super) fn has_visible_effects(node: &NodeRecord) -> bool {
    node.effects.iter().any(|e| e.visible)
}

pub(crate) const PIXEL_TOLERANCE: f32 = 1e-3;

pub(crate) fn is_fractional(v: f32) -> bool {
    v.is_finite() && (v - v.round()).abs() > PIXEL_TOLERANCE
}

/// Whether `parent`'s auto-layout, not the authored transform, places `node`.
pub(crate) fn parent_controls_child_position(
    node: &NodeRecord,
    parent: Option<&NodeRecord>,
) -> bool {
    !node.layout_positioning_absolute
        && parent
            .and_then(|parent| parent.auto_layout.as_ref())
            .is_some_and(|al| al.mode != LayoutMode::None)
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

/// Whether a token drives `field`, through its own key, any alias or a shorthand.
pub(crate) fn has_binding(node: &NodeRecord, field: BindingField) -> bool {
    effective_binding(&node.variable_bindings.fields, field).is_some()
}

/// Whether a token drives the text colour; a `Fill(0)` binding paints text over its literal colour.
pub(crate) fn has_text_color_binding(node: &NodeRecord) -> bool {
    has_binding(node, BindingField::TextColor) || has_binding(node, BindingField::Fill(0))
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

pub(crate) fn has_uncovered_text(content: &str, runs: &[TextRun], ignore_whitespace: bool) -> bool {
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

pub(crate) fn run_covers_text(content: &str, run: &TextRun, ignore_whitespace: bool) -> bool {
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

pub(super) fn compute_depths(resolved: &ResolvedView) -> BTreeMap<OccurrenceId, usize> {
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
