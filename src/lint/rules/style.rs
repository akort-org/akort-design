//! Style-consistency findings, always traced back to the node whose author wrote the value.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, ExpandedInstance, InstanceOverride, Justify, LayoutBox, LayoutMode, NodeId,
    NodeKind, NodeRecord, OverrideValue, ResolvedView, SizingMode, TextAutoResize, Transform2D,
    VisualField, is_valid_spacing_grid,
};
use crate::layout::build_local_transform2d;

use super::{
    FloatTokenCandidates, LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_PIXEL_PERFECT, StabilityCheck, Unstable,
    collect_radius_tokens_with, collect_spacing_tokens_with, has_binding, is_fractional,
    is_on_grid, kept_hint, nearest_grid_value, nearest_scale_value, parent_controls_child_position,
    radius_fields_for, spacing_fields_for,
};

/// Rules about consistent style; every other rule, known or new, counts as correctness.
pub const STYLE_RULE_IDS: &[&str] = &[
    RULE_PIXEL_PERFECT,
    RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_RADIUS,
    RULE_CONSISTENT_TYPOGRAPHY,
];

/// Whether `rule_id` only hints at inconsistent style, so reports may summarize it.
pub fn is_style_rule(rule_id: &str) -> bool {
    STYLE_RULE_IDS.contains(&rule_id)
}

const GRID_TOLERANCE: f32 = 1e-2;
const SAME_VALUE: f32 = 1e-3;
const MAX_RADIUS_SNAP_DISTANCE: f32 = 2.0;

/// One automatic change to the authored node of a [`StyleFinding`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StyleFix {
    Set {
        property: &'static str,
        current: f32,
        target: f32,
    },
    Bind {
        bind_key: &'static str,
        property: &'static str,
        current: f32,
        token: String,
        token_value: f32,
    },
    /// The value is that of a token which must not be bound, so it stays.
    Keep {
        bind_key: &'static str,
        token: String,
        reason: Unstable,
    },
}

/// A style issue of the node that states the values, with the occurrences that show one of them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StyleFinding {
    pub(crate) rule: &'static str,
    pub(crate) node_id: NodeId,
    pub(crate) message: String,
    pub(crate) hint: String,
    pub(crate) fixes: Vec<StyleFix>,
    pub(crate) occurrences: usize,
}

/// The node a value was written on, and whether an override of that instance states it.
#[derive(Clone, Copy)]
struct Author<'a> {
    id: &'a NodeId,
    name: &'a str,
    overridden: bool,
}

/// Fields that one finding may name together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FieldGroup {
    Pixels,
    Gap,
    CounterGap,
    Padding,
    Radius,
}

/// One flagged field of one occurrence.
pub(crate) struct StyleValue<'a> {
    author: Author<'a>,
    group: FieldGroup,
    /// Place of the field among those of its node.
    order: usize,
    key: &'static str,
    property: &'static str,
    value: f32,
    token: Option<(&'a str, f32)>,
    /// Without a `token`: one because of which the value must stay.
    kept: Option<(&'a str, Unstable)>,
    bound: bool,
}

impl StyleValue<'_> {
    /// The node that states the value.
    pub(crate) fn node_id(&self) -> &NodeId {
        self.author.id
    }
}

/// Fields of one author and group; outside [`FieldGroup::Pixels`] they share their value.
struct FlaggedFields<'a> {
    author: Author<'a>,
    fields: Vec<StyleValue<'a>>,
}

pub(crate) struct StyleChecker<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    config: &'a LintConfig,
    radius_tokens: FloatTokenCandidates,
    spacing_tokens: FloatTokenCandidates,
}

impl<'a> StyleChecker<'a> {
    pub(crate) fn new_with(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        config: &'a LintConfig,
        check: &mut StabilityCheck<'_>,
    ) -> Self {
        Self {
            doc,
            resolved,
            config,
            radius_tokens: collect_radius_tokens_with(check, resolved),
            spacing_tokens: collect_spacing_tokens_with(check, resolved),
        }
    }

    /// Values of one occurrence that the enabled pixel, spacing and radius rules flag.
    pub(crate) fn check<'n>(
        &'n self,
        inst: &'n ExpandedInstance,
        layout_box: Option<LayoutBox>,
    ) -> Vec<StyleValue<'n>> {
        let mut out = Vec::new();
        if matches!(
            inst.effective_node.kind,
            NodeKind::Document | NodeKind::Canvas
        ) || !inst.effective_node.visible
        {
            return out;
        }
        if self.config.is_rule_enabled(RULE_PIXEL_PERFECT)
            && let Some(bx) = layout_box
        {
            self.check_pixels(inst, &bx, &mut out);
        }
        if self.config.is_rule_enabled(RULE_CONSISTENT_SPACING) {
            self.check_spacing(inst, &mut out);
        }
        if self.config.is_rule_enabled(RULE_CONSISTENT_RADIUS) {
            self.check_radii(inst, layout_box, &mut out);
        }
        out
    }

    /// Findings on every occurrence, for planning fixes.
    pub(crate) fn check_all(&self) -> Vec<StyleFinding> {
        let instances = self.resolved.instances.iter().enumerate();
        let values = instances.flat_map(|(at, (occ, inst))| {
            let values = self.check(inst, self.resolved.layout.get(occ).copied());
            values.into_iter().map(move |value| (at, value))
        });
        self.findings(values)
    }

    /// Joins the values of all occurrences, so that each field of an author is in one finding only.
    pub(crate) fn findings<'n>(
        &self,
        values: impl IntoIterator<Item = (usize, StyleValue<'n>)>,
    ) -> Vec<StyleFinding> {
        type Key<'n> = (FieldGroup, &'n NodeId, bool, &'n str, i64);
        type Fields<'n> = BTreeMap<(usize, i64), StyleValue<'n>>;
        let mut groups: BTreeMap<Key<'n>, (Fields<'n>, BTreeSet<usize>)> = BTreeMap::new();
        for (occurrence, value) in values {
            let author = value.author;
            let number = (value.value / SAME_VALUE).round() as i64;
            let shared = if value.group == FieldGroup::Pixels {
                0
            } else {
                number
            };
            let key = (
                value.group,
                author.id,
                author.overridden,
                author.name,
                shared,
            );
            let (fields, occurrences) = groups.entry(key).or_default();
            fields.entry((value.order, number)).or_insert(value);
            occurrences.insert(occurrence);
        }
        let findings = groups
            .into_iter()
            .filter_map(|(key, (fields, occurrences))| {
                let fields: Vec<StyleValue<'n>> = fields.into_values().collect();
                let author = fields.first()?.author;
                let flagged = FlaggedFields { author, fields };
                let (rule, message, text, fixes) = match key.0 {
                    FieldGroup::Pixels => flagged.pixel_finding(),
                    FieldGroup::Radius => self.radius_finding(&flagged),
                    FieldGroup::Gap | FieldGroup::CounterGap | FieldGroup::Padding => {
                        self.spacing_finding(&flagged)
                    }
                };
                let kept = flagged.fields.iter().find_map(|field| field.kept);
                let kept = kept.map(|(token, stability)| kept_hint(token, stability));
                Some(StyleFinding {
                    rule,
                    node_id: author.id.clone(),
                    message,
                    hint: hint(&author, kept.unwrap_or(text)),
                    fixes,
                    occurrences: occurrences.len(),
                })
            });
        findings.collect()
    }

    fn parent_of(&self, inst: &ExpandedInstance) -> Option<&'a ExpandedInstance> {
        self.resolved.instances.get(inst.parent.as_ref()?)
    }

    fn stored_node<'n>(&self, inst: &'n ExpandedInstance) -> &'n NodeRecord
    where
        'a: 'n,
    {
        let stored = self.doc.nodes.get(&inst.source_node_id);
        stored.unwrap_or(&inst.effective_node)
    }

    /// The stored nodes an occurrence takes its values from: its own, then its components.
    fn sources(&self, inst: &ExpandedInstance) -> Vec<&'a NodeRecord> {
        let mut out: Vec<&'a NodeRecord> = Vec::new();
        let own = self.doc.nodes.get(&inst.source_node_id);
        let mut next = own;
        while let Some(node) = next {
            if out.iter().any(|seen| seen.id == node.id) {
                break;
            }
            out.push(node);
            let component = if out.len() == 1 {
                // A swap changes the component of the occurrence only.
                let effective = inst.effective_node.component_id.as_ref();
                effective.or(node.component_id.as_ref())
            } else {
                node.component_id.as_ref()
            };
            next = component
                .filter(|_| node.kind == NodeKind::Instance)
                .and_then(|id| self.doc.nodes.get(id));
        }
        out
    }

    fn overriding_instance(
        &self,
        inst: &ExpandedInstance,
        states: &dyn Fn(&InstanceOverride) -> bool,
    ) -> Option<&'a NodeId> {
        let mut source = &inst.source_node_id;
        let mut parent = inst.parent.as_ref();
        loop {
            if let Some((id, node)) = self.doc.nodes.get_key_value(source)
                && node.instance_overrides.iter().any(states)
            {
                return Some(id);
            }
            let above = self.resolved.instances.get(parent?)?;
            source = &above.source_node_id;
            parent = above.parent.as_ref();
        }
    }

    /// Who wrote the effective `value` of `inst`; the node itself where no statement can be found.
    fn author<'n>(
        &self,
        inst: &'n ExpandedInstance,
        value: f32,
        read: &dyn Fn(&NodeRecord) -> Option<f32>,
        states: &dyn Fn(&InstanceOverride) -> bool,
    ) -> Author<'n>
    where
        'a: 'n,
    {
        let sources = self.sources(inst);
        if let Some(node) = sources
            .into_iter()
            .find(|node| read(node).is_some_and(|own| same(own, value)))
        {
            return Author {
                id: &node.id,
                name: &node.name,
                overridden: false,
            };
        }
        let by_override = self.overriding_instance(inst, states);
        Author {
            id: by_override.unwrap_or(&inst.source_node_id),
            name: &inst.effective_node.name,
            overridden: by_override.is_some(),
        }
    }

    fn check_pixels<'n>(
        &'n self,
        inst: &'n ExpandedInstance,
        bx: &LayoutBox,
        out: &mut Vec<StyleValue<'n>>,
    ) {
        let parent = self.parent_of(inst).map(|parent| &parent.effective_node);
        let stored = self.stored_node(inst);
        let mut push = |author, order, key, property, value, bound| {
            out.push(StyleValue {
                author,
                group: FieldGroup::Pixels,
                order,
                key,
                property,
                value,
                token: None,
                kept: None,
                bound,
            });
        };
        // Positions are never inherited, so the stored offset is what the author wrote.
        if !parent_controls_child_position(&inst.effective_node, parent) {
            let author = Author {
                id: &inst.source_node_id,
                name: &stored.name,
                overridden: false,
            };
            let offsets = [
                ("x", "transform.m02", stored.transform.m02),
                ("y", "transform.m12", stored.transform.m12),
            ];
            for (order, (key, property, value)) in offsets.into_iter().enumerate() {
                if is_fractional(value) {
                    push(author, order, key, property, value, false);
                }
            }
        }
        let laid_out = parent
            .and_then(|parent| parent.auto_layout.as_ref())
            .is_some_and(|al| al.mode != LayoutMode::None)
            && !inst.effective_node.layout_positioning_absolute;
        for (order, axis) in [(2, Axis::Width), (3, Axis::Height)] {
            if let Some((author, value)) = self.authored_size(inst, axis, axis.of_box(bx), laid_out)
            {
                let bound = has_binding(&inst.effective_node, axis.binding());
                push(
                    author,
                    order,
                    axis.property(),
                    axis.property(),
                    value,
                    bound,
                );
            }
        }
    }

    /// The fractional size someone wrote for `axis`; hugged, filled and stretched sizes have no author.
    fn authored_size<'n>(
        &self,
        inst: &'n ExpandedInstance,
        axis: Axis,
        drawn: f32,
        laid_out: bool,
    ) -> Option<(Author<'n>, f32)>
    where
        'a: 'n,
    {
        let effective = &inst.effective_node;
        if axis.is_computed(effective) {
            return None;
        }
        if has_binding(effective, axis.binding()) {
            let mut sources = self.sources(inst).into_iter();
            let source = sources.find(|node| has_binding(node, axis.binding()));
            let author = Author {
                id: source.map_or(&inst.source_node_id, |node| &node.id),
                name: source.map_or(&effective.name, |node| &node.name),
                overridden: false,
            };
            return is_fractional(drawn).then_some((author, drawn));
        }
        if is_fractional(drawn)
            && let Some(id) = self.overriding_instance(inst, &|ov| {
                matches!(ov.value, OverrideValue::Size { width, height }
                    if same(axis.pick(width, height), drawn))
            })
            && !same(axis.of_node(self.stored_node(inst)), drawn)
        {
            let author = Author {
                id,
                name: &effective.name,
                overridden: true,
            };
            return Some((author, drawn));
        }
        let sources = self.sources(inst);
        let node = sources
            .into_iter()
            .find(|node| axis.of_node(node) > 0.0)
            .or_else(|| {
                (!self.doc.nodes.contains_key(&inst.source_node_id)).then_some(effective)
            })?;
        let value = axis.of_node(node);
        // Inside auto-layout, a box of another size means that growing or stretching computed it.
        let replaced = laid_out && !same(value, drawn);
        let author = Author {
            id: &node.id,
            name: &node.name,
            overridden: false,
        };
        (is_fractional(value) && !axis.is_computed(node) && !replaced).then_some((author, value))
    }

    fn check_spacing<'n>(&'n self, inst: &'n ExpandedInstance, out: &mut Vec<StyleValue<'n>>) {
        let node = &inst.effective_node;
        let grid = self.config.effective_spacing_grid(None);
        let Some(al) = node.auto_layout.as_ref() else {
            return;
        };
        if al.mode == LayoutMode::None || !is_valid_spacing_grid(grid) {
            return;
        }
        for (index, (spec, value)) in spacing_fields_for(al).into_iter().enumerate() {
            // The layout computes the gap of `justify=between` and ignores the stored one.
            let computed = spec.field == BindingField::Gap && al.justify == Justify::SpaceBetween;
            if computed
                || value <= 0.0
                || has_binding(node, spec.field)
                || is_on_grid(value, grid, GRID_TOLERANCE)
            {
                continue;
            }
            let read = |node: &NodeRecord| {
                let own = spacing_fields_for(node.auto_layout.as_ref()?);
                own.get(index).map(|(_, own)| *own)
            };
            let author = self.author(inst, value, &read, &|ov| {
                states_spacing(ov, spec.field, value)
            });
            let token = self.spacing_tokens.find(value, GRID_TOLERANCE);
            let kept = || self.spacing_tokens.find_kept(value, GRID_TOLERANCE);
            out.push(StyleValue {
                author,
                group: match spec.field {
                    BindingField::Gap => FieldGroup::Gap,
                    BindingField::CounterAxisSpacing => FieldGroup::CounterGap,
                    _ => FieldGroup::Padding,
                },
                order: index,
                key: spec.bind_key,
                property: spec.field_prop,
                value,
                token,
                kept: if token.is_none() { kept() } else { None },
                bound: false,
            });
        }
    }

    fn spacing_finding(&self, flagged: &FlaggedFields<'_>) -> FindingParts {
        let grid = self.config.effective_spacing_grid(None);
        let label = flagged.labels("padding");
        let (value, token) = flagged.shared();
        let snapped = nearest_grid_value(value, grid);
        let text = match token {
            Some((token, _)) => format!("Bind {label} to spacing token `{token}`"),
            None => format!("Snap {label} to {snapped}px (grid step {grid}px)"),
        };
        let message = format!(
            "Node `{}` has off-grid {label} value {value:.2}px (expected multiple of {grid}px)",
            flagged.author.name
        );
        let fixes = flagged.fixes(Some(snapped));
        (RULE_CONSISTENT_SPACING, message, text, fixes)
    }

    fn check_radii<'n>(
        &'n self,
        inst: &'n ExpandedInstance,
        layout_box: Option<LayoutBox>,
        out: &mut Vec<StyleValue<'n>>,
    ) {
        let node = &inst.effective_node;
        let (width, height) =
            layout_box.map_or((node.width, node.height), |bx| (bx.width, bx.height));
        let half = width.min(height) / 2.0;
        let tolerance = self.config.radius_match_tolerance;
        for (corner, (spec, radius)) in radius_fields_for(&node.corner_radii)
            .into_iter()
            .enumerate()
        {
            if radius <= 0.0 || has_binding(node, spec.field) {
                continue;
            }
            // Half the shorter side is the shape itself; more than that is a chosen "full" value.
            let is_round = (half > 0.0 && radius >= half - GRID_TOLERANCE)
                || self.is_written_round(inst, corner, radius);
            let is_exact_half = is_round && radius <= half + GRID_TOLERANCE;
            let token = self.radius_tokens.find(radius, tolerance);
            let token = token.filter(|_| !is_exact_half);
            if token.is_none()
                && (is_round
                    || self.is_on_radius_scale(radius)
                    || self.is_concentric(inst, layout_box, radius))
            {
                continue;
            }
            let read = |node: &NodeRecord| {
                let radius = radius_fields_for(&node.corner_radii)[corner].1;
                node.states(spec.field).then_some(radius)
            };
            let kept = || self.radius_tokens.find_kept(radius, tolerance);
            let author = self.author(inst, radius, &read, &|ov| states_radius(ov, corner, radius));
            out.push(StyleValue {
                author,
                group: FieldGroup::Radius,
                order: corner,
                key: spec.bind_key,
                property: spec.field_prop,
                value: radius,
                token,
                kept: if token.is_none() { kept() } else { None },
                bound: false,
            });
        }
    }

    fn radius_finding(&self, flagged: &FlaggedFields<'_>) -> FindingParts {
        let label = flagged.labels("corner_radius");
        let (radius, token) = flagged.shared();
        let name = flagged.author.name;
        let corners = if flagged.fields.len() == 4 {
            String::new()
        } else {
            format!(" at {}", label.replace("corner_radius.", ""))
        };
        let nearest = nearest_scale_value(radius, &self.config.radius_scale)
            .filter(|_| !self.is_on_radius_scale(radius));
        let snapped = nearest.filter(|&target| (radius - target).abs() <= MAX_RADIUS_SNAP_DISTANCE);
        let (message, text) = match (token, snapped) {
            (Some((token, _)), _) => (
                format!(
                    "Node `{name}` radius {radius:.1}px{corners} is unbound and matches token `{token}`"
                ),
                format!("Bind {label} to token `{token}`"),
            ),
            (None, Some(target)) => (
                format!("Node `{name}` radius {radius:.1}px{corners} is off the radius scale"),
                format!("Snap {label} to nearest scale value {target:.0}px"),
            ),
            (None, None) if self.config.radius_scale.is_empty() => (
                format!("Node `{name}` radius {radius:.1}px{corners} is off the radius scale"),
                "Add a value to `radius_scale`, which is empty".to_owned(),
            ),
            (None, None) => (
                format!("Node `{name}` radius {radius:.1}px{corners} is off the radius scale"),
                format!("Bind {label} to a radius token, or keep it if this size is intended"),
            ),
        };
        (
            RULE_CONSISTENT_RADIUS,
            message,
            text,
            flagged.fixes(snapped),
        )
    }

    /// Whether `radius` rounds its node fully at the size written next to it, whatever this occurrence is scaled to.
    fn is_written_round(&self, inst: &ExpandedInstance, corner: usize, radius: f32) -> bool {
        self.sources(inst).into_iter().any(|node| {
            let half = node.width.min(node.height) / 2.0;
            half > 0.0
                && radius >= half - GRID_TOLERANCE
                && same(radius_fields_for(&node.corner_radii)[corner].1, radius)
        })
    }

    fn is_on_radius_scale(&self, radius: f32) -> bool {
        let tolerance = self.config.radius_match_tolerance;
        let mut scale = self.config.radius_scale.iter();
        scale.any(|step| (radius - step).abs() <= tolerance)
    }

    /// Whether `radius` is, at a corner that uses it, the parent's radius minus the inset from the parent.
    fn is_concentric(
        &self,
        inst: &ExpandedInstance,
        layout_box: Option<LayoutBox>,
        radius: f32,
    ) -> bool {
        let (Some(bx), Some(parent)) = (layout_box, self.parent_of(inst)) else {
            return false;
        };
        let parent_box = inst
            .parent
            .as_ref()
            .and_then(|occ| self.resolved.layout.get(occ));
        let Some(parent_box) = parent_box.filter(|_| inst.effective_node.rotation == 0.0) else {
            return false;
        };
        let Some((x, y)) = parent_relative_offset(inst, parent, &bx, self.resolved) else {
            return false;
        };
        let right = parent_box.width - x - bx.width;
        let bottom = parent_box.height - y - bx.height;
        let insets = [(x, y), (right, y), (right, bottom), (x, bottom)];
        let half = parent_box.width.min(parent_box.height) / 2.0;
        let inner = radius_fields_for(&inst.effective_node.corner_radii);
        let outer = radius_fields_for(&parent.effective_node.corner_radii);
        let mut corners = inner.iter().zip(&outer).zip(insets);
        corners.any(|(((_, inner), (_, outer)), (dx, dy))| {
            same(*inner, radius)
                && dx > 0.0
                && (dx - dy).abs() <= GRID_TOLERANCE
                && (outer.min(half) - dx - radius).abs() <= GRID_TOLERANCE
        })
    }
}

/// Rule, message, hint and fixes of a finding.
type FindingParts = (&'static str, String, String, Vec<StyleFix>);

impl<'a> FlaggedFields<'a> {
    /// The value and the token that every field has.
    fn shared(&self) -> (f32, Option<(&'a str, f32)>) {
        (self.fields[0].value, self.fields[0].token)
    }

    /// The keys in backticks, or `all` where the four sides or corners agree.
    fn labels(&self, all: &str) -> String {
        if self.fields.len() == 4 {
            return format!("`{all}`");
        }
        let keys = self.fields.iter().map(|field| format!("`{}`", field.key));
        keys.collect::<Vec<_>>().join(", ")
    }

    fn pixel_finding(&self) -> FindingParts {
        let values = self.fields.iter();
        let values = values.map(|field| format!("{}={:.2}", field.key, field.value));
        let message = format!(
            "Node `{}` has fractional layout values: {}",
            self.author.name,
            values.collect::<Vec<_>>().join(", ")
        );
        // A bound size comes from its token, so changing the literal would do nothing.
        let literals = self.fields.iter().filter(|field| !field.bound);
        let fixes = literals
            .filter(|_| !self.author.overridden)
            .map(|field| StyleFix::Set {
                property: field.property,
                current: field.value,
                target: field.value.round(),
            });
        (
            RULE_PIXEL_PERFECT,
            message,
            "Snap coordinates and dimensions to whole pixels".to_owned(),
            fixes.collect(),
        )
    }

    /// Fixes for the authored node; an override has none, since no edit of a node can reach it.
    fn fixes(&self, snapped: Option<f32>) -> Vec<StyleFix> {
        if self.author.overridden {
            return Vec::new();
        }
        let fix = |field: &StyleValue<'a>| match field.token {
            Some((token, token_value)) => Some(StyleFix::Bind {
                bind_key: field.key,
                property: field.property,
                current: field.value,
                token: token.to_owned(),
                token_value,
            }),
            None if let Some((token, reason)) = field.kept => Some(StyleFix::Keep {
                bind_key: field.key,
                token: token.to_owned(),
                reason,
            }),
            None => snapped.map(|target| StyleFix::Set {
                property: field.property,
                current: field.value,
                target,
            }),
        };
        self.fields.iter().filter_map(fix).collect()
    }
}

#[derive(Debug, Clone, Copy)]
enum Axis {
    Width,
    Height,
}

impl Axis {
    fn pick<T>(self, width: T, height: T) -> T {
        match self {
            Self::Width => width,
            Self::Height => height,
        }
    }

    fn of_node(self, node: &NodeRecord) -> f32 {
        self.pick(node.width, node.height)
    }

    fn of_box(self, bx: &LayoutBox) -> f32 {
        self.pick(bx.width, bx.height)
    }

    fn property(self) -> &'static str {
        self.pick("width", "height")
    }

    fn binding(self) -> BindingField {
        self.pick(BindingField::Width, BindingField::Height)
    }

    /// Whether the content or the parent sizes `node`, so that a stored number is only a result.
    fn is_computed(self, node: &NodeRecord) -> bool {
        let resize = node.text.as_ref().map(|text| text.auto_resize);
        let hugs_text = match resize {
            None | Some(TextAutoResize::None | TextAutoResize::Truncate) => false,
            Some(TextAutoResize::Height | TextAutoResize::TruncateHeight) => self.pick(false, true),
            Some(TextAutoResize::WidthAndHeight | TextAutoResize::TruncateWidthAndHeight) => true,
        };
        hugs_text || self.pick(node.layout_sizing_h, node.layout_sizing_v) != SizingMode::Fixed
    }
}

fn same(a: f32, b: f32) -> bool {
    (a - b).abs() <= SAME_VALUE
}

fn hint(author: &Author<'_>, text: String) -> String {
    if author.overridden {
        format!("{text}, in the override on instance `{}`", author.id)
    } else {
        text
    }
}

fn states_radius(ov: &InstanceOverride, corner: usize, radius: f32) -> bool {
    let OverrideValue::Layer(layer) = &ov.value else {
        return false;
    };
    let mut fields = layer.visual.iter().flat_map(|visual| visual.fields());
    fields.any(|field| {
        matches!(field, VisualField::CornerRadii { uniform, corners, .. }
            if same(*uniform, radius) || same(corners[corner], radius))
    })
}

fn states_spacing(ov: &InstanceOverride, field: BindingField, value: f32) -> bool {
    let OverrideValue::Layer(layer) = &ov.value else {
        return false;
    };
    let (padding, spacing) = (layer.padding.as_ref(), layer.spacing.as_ref());
    let stated = match field {
        BindingField::Gap => spacing.and_then(|s| s.gap),
        BindingField::CounterAxisSpacing => spacing.and_then(|s| s.counter_axis),
        BindingField::PaddingTop => padding.and_then(|p| p.top),
        BindingField::PaddingRight => padding.and_then(|p| p.right),
        BindingField::PaddingBottom => padding.and_then(|p| p.bottom),
        BindingField::PaddingLeft => padding.and_then(|p| p.left),
        _ => None,
    };
    stated.is_some_and(|stated| same(stated, value))
}

/// Maps the world-space origin of `bx` into the space of its parent; `None` for a collapsed parent.
fn parent_relative_offset(
    inst: &ExpandedInstance,
    parent: &ExpandedInstance,
    bx: &LayoutBox,
    resolved: &ResolvedView,
) -> Option<(f32, f32)> {
    let occ = inst.parent.as_ref()?;
    let world: Transform2D = match resolved.world_transforms.get(occ) {
        Some(world) => *world,
        // Views built without world transforms still carry the parent's world-space box.
        None => {
            let bx = resolved.layout.get(occ)?;
            build_local_transform2d(bx.x, bx.y, bx.width, bx.height, &parent.effective_node)
        }
    };
    let [m00, m01, m10, m11] = [world.m00, world.m01, world.m10, world.m11].map(f64::from);
    let det = m00 * m11 - m01 * m10;
    if !det.is_finite() || det.abs() <= 1e-6 {
        return None;
    }
    let dx = f64::from(bx.x) - f64::from(world.m02);
    let dy = f64::from(bx.y) - f64::from(world.m12);
    let x = (m11 * dx - m01 * dy) / det;
    let y = (m00 * dy - m10 * dx) / det;
    Some((x as f32, y as f32))
}
