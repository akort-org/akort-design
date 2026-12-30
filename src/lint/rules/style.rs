//! Style-consistency findings, always traced back to the node whose author wrote the value.

use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, ExpandedInstance, InstanceOverride, Justify, LayoutBox, LayoutMode, NodeId,
    NodeKind, NodeRecord, OverrideValue, ResolvedView, SizingMode, TextAutoResize, Transform2D,
    VisualField, is_valid_spacing_grid,
};
use crate::layout::build_local_transform2d;

use super::{
    FloatTokenCandidates, LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING,
    RULE_CONSISTENT_TYPOGRAPHY, RULE_PIXEL_PERFECT, collect_radius_tokens, collect_spacing_tokens,
    has_binding, is_fractional, is_on_grid, nearest_grid_value, nearest_scale_value,
    parent_controls_child_position, radius_fields_for, spacing_fields_for,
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
        /// Literal to write where the module of the node cannot name the token.
        otherwise: Option<f32>,
    },
}

/// A style issue of one occurrence, attributed to the node that states the value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StyleFinding {
    pub(crate) rule: &'static str,
    pub(crate) node_id: NodeId,
    pub(crate) message: String,
    pub(crate) hint: String,
    pub(crate) fixes: Vec<StyleFix>,
}

/// The node a value was written on, and whether an override of that instance states it.
struct Author<'a> {
    id: &'a NodeId,
    name: &'a str,
    overridden: bool,
}

/// One fractional number an author wrote.
struct FractionalField {
    label: &'static str,
    property: &'static str,
    value: f32,
    bound: bool,
}

/// Fields of one author that share one flagged value.
struct FlaggedFields<'a> {
    author: Author<'a>,
    value: f32,
    token: Option<(&'a str, f32)>,
    fields: Vec<(&'static str, &'static str)>,
}

pub(crate) struct StyleChecker<'a> {
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    config: &'a LintConfig,
    radius_tokens: FloatTokenCandidates,
    spacing_tokens: FloatTokenCandidates,
}

impl<'a> StyleChecker<'a> {
    pub(crate) fn new(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        config: &'a LintConfig,
    ) -> Self {
        Self {
            doc,
            resolved,
            config,
            radius_tokens: collect_radius_tokens(doc, resolved),
            spacing_tokens: collect_spacing_tokens(doc, resolved),
        }
    }

    /// Findings of the enabled pixel, spacing and radius rules on one occurrence.
    pub(crate) fn check(
        &self,
        inst: &ExpandedInstance,
        layout_box: Option<LayoutBox>,
    ) -> Vec<StyleFinding> {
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

    /// Findings of `rule` on every occurrence, for planning fixes.
    pub(crate) fn check_all(&self) -> Vec<StyleFinding> {
        let instances = self.resolved.instances.iter();
        instances
            .flat_map(|(occ, inst)| self.check(inst, self.resolved.layout.get(occ).copied()))
            .collect()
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

    fn check_pixels(&self, inst: &ExpandedInstance, bx: &LayoutBox, out: &mut Vec<StyleFinding>) {
        let parent = self.parent_of(inst).map(|parent| &parent.effective_node);
        let stored = self.stored_node(inst);
        let mut found: Vec<(Author<'_>, Vec<FractionalField>)> = Vec::new();
        let own = || Author {
            id: &inst.source_node_id,
            name: &stored.name,
            overridden: false,
        };
        // Positions are never inherited, so the stored offset is what the author wrote.
        if !parent_controls_child_position(&inst.effective_node, parent) {
            let offset = |label, property, value| FractionalField {
                label,
                property,
                value,
                bound: false,
            };
            let mut offsets = vec![
                offset("x", "transform.m02", stored.transform.m02),
                offset("y", "transform.m12", stored.transform.m12),
            ];
            offsets.retain(|field| is_fractional(field.value));
            if !offsets.is_empty() {
                found.push((own(), offsets));
            }
        }
        let laid_out = parent
            .and_then(|parent| parent.auto_layout.as_ref())
            .is_some_and(|al| al.mode != LayoutMode::None)
            && !inst.effective_node.layout_positioning_absolute;
        for axis in [Axis::Width, Axis::Height] {
            let Some((author, value)) = self.authored_size(inst, axis, axis.of_box(bx), laid_out)
            else {
                continue;
            };
            let field = FractionalField {
                label: axis.property(),
                property: axis.property(),
                value,
                bound: has_binding(&inst.effective_node, axis.binding()),
            };
            match found
                .iter_mut()
                .find(|(known, _)| known.id == author.id && known.overridden == author.overridden)
            {
                Some((_, fields)) => fields.push(field),
                None => found.push((author, vec![field])),
            }
        }
        for (author, fields) in found {
            let values: Vec<String> = fields
                .iter()
                .map(|field| format!("{}={:.2}", field.label, field.value))
                .collect();
            // A bound size comes from its token, so changing the literal would do nothing.
            let fixes = fields
                .iter()
                .filter(|field| !field.bound && !author.overridden)
                .map(|field| StyleFix::Set {
                    property: field.property,
                    current: field.value,
                    target: field.value.round(),
                });
            out.push(StyleFinding {
                rule: RULE_PIXEL_PERFECT,
                node_id: author.id.clone(),
                message: format!(
                    "Node `{}` has fractional layout values: {}",
                    author.name,
                    values.join(", ")
                ),
                hint: hint(
                    &author,
                    "Snap coordinates and dimensions to whole pixels".to_owned(),
                ),
                fixes: fixes.collect(),
            });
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
            let author = Author {
                id: &inst.source_node_id,
                name: &effective.name,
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

    fn check_spacing(&self, inst: &ExpandedInstance, out: &mut Vec<StyleFinding>) {
        let node = &inst.effective_node;
        let grid = self.config.effective_spacing_grid(None);
        let Some(al) = node.auto_layout.as_ref() else {
            return;
        };
        if al.mode == LayoutMode::None || !is_valid_spacing_grid(grid) {
            return;
        }
        let mut found: Vec<FlaggedFields<'_>> = Vec::new();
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
            let is_padding = |key: &str| key.starts_with("padding.");
            let known = found.iter_mut().find(|known| {
                known.author.id == author.id
                    && same(known.value, value)
                    && is_padding(spec.bind_key)
                    && known.fields.iter().all(|(key, _)| is_padding(key))
            });
            match known {
                Some(known) => known.fields.push((spec.bind_key, spec.field_prop)),
                None => found.push(FlaggedFields {
                    author,
                    value,
                    token: self.spacing_tokens.find(value, GRID_TOLERANCE),
                    fields: vec![(spec.bind_key, spec.field_prop)],
                }),
            }
        }
        for flagged in found {
            let label = labels(&flagged.fields, "padding");
            let value = flagged.value;
            let snapped = nearest_grid_value(value, grid);
            let text = match flagged.token {
                Some((token, _)) => format!("Bind {label} to spacing token `{token}`"),
                None => format!("Snap {label} to {snapped}px (grid step {grid}px)"),
            };
            out.push(StyleFinding {
                rule: RULE_CONSISTENT_SPACING,
                node_id: flagged.author.id.clone(),
                message: format!(
                    "Node `{}` has off-grid {label} value {value:.2}px (expected multiple of {grid}px)",
                    flagged.author.name
                ),
                hint: hint(&flagged.author, text),
                fixes: flagged.fixes(Some(snapped)),
            });
        }
    }

    fn check_radii(
        &self,
        inst: &ExpandedInstance,
        layout_box: Option<LayoutBox>,
        out: &mut Vec<StyleFinding>,
    ) {
        let node = &inst.effective_node;
        let (width, height) =
            layout_box.map_or((node.width, node.height), |bx| (bx.width, bx.height));
        let half = width.min(height) / 2.0;
        let tolerance = self.config.radius_match_tolerance;
        let mut found: Vec<FlaggedFields<'_>> = Vec::new();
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
            let read = |node: &NodeRecord| Some(radius_fields_for(&node.corner_radii)[corner].1);
            let author = self.author(inst, radius, &read, &|ov| states_radius(ov, corner, radius));
            let field = (spec.bind_key, spec.field_prop);
            match found
                .iter_mut()
                .find(|known| known.author.id == author.id && same(known.value, radius))
            {
                Some(known) => known.fields.push(field),
                None => found.push(FlaggedFields {
                    author,
                    value: radius,
                    token,
                    fields: vec![field],
                }),
            }
        }
        for flagged in found {
            let label = labels(&flagged.fields, "corner_radius");
            let (name, radius) = (flagged.author.name, flagged.value);
            let corners = if flagged.fields.len() == 4 {
                String::new()
            } else {
                format!(" at {}", label.replace("corner_radius.", ""))
            };
            let nearest = nearest_scale_value(radius, &self.config.radius_scale)
                .filter(|_| !self.is_on_radius_scale(radius));
            let (message, text) = match (flagged.token, nearest) {
                (Some((token, _)), _) => (
                    format!(
                        "Node `{name}` radius {radius:.1}px{corners} is unbound and matches token `{token}`"
                    ),
                    format!("Bind {label} to token `{token}`"),
                ),
                (None, Some(nearest)) => (
                    format!("Node `{name}` radius {radius:.1}px{corners} is off the radius scale"),
                    format!("Snap {label} to nearest scale value {nearest:.0}px"),
                ),
                (None, None) => (
                    format!("Node `{name}` radius {radius:.1}px{corners} is off the radius scale"),
                    "Add a value to `radius_scale`, which is empty".to_owned(),
                ),
            };
            out.push(StyleFinding {
                rule: RULE_CONSISTENT_RADIUS,
                node_id: flagged.author.id.clone(),
                message,
                hint: hint(&flagged.author, text),
                fixes: flagged.fixes(nearest),
            });
        }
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

impl FlaggedFields<'_> {
    /// Fixes for the authored node; an override has none, since no edit of a node can reach it.
    fn fixes(&self, snapped: Option<f32>) -> Vec<StyleFix> {
        if self.author.overridden {
            return Vec::new();
        }
        let fix = |&(bind_key, property): &(&'static str, &'static str)| match self.token {
            Some((token, token_value)) => Some(StyleFix::Bind {
                bind_key,
                property,
                current: self.value,
                token: token.to_owned(),
                token_value,
                otherwise: snapped,
            }),
            None => snapped.map(|target| StyleFix::Set {
                property,
                current: self.value,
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

/// The keys in backticks, or `all` where the four sides or corners agree.
fn labels(fields: &[(&'static str, &'static str)], all: &str) -> String {
    if fields.len() == 4 {
        return format!("`{all}`");
    }
    let keys: Vec<String> = fields.iter().map(|(key, _)| format!("`{key}`")).collect();
    keys.join(", ")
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
