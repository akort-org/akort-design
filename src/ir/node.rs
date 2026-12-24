use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::layer_visual::LayerVisualOverride;
use crate::ir::layout::{Align, AutoLayout, ExplicitLayoutFields, GridPlacement, SizingMode};
use crate::ir::paint::{
    BlendMode, CornerRadii, Effect, Paint, Stroke, StrokeAlign, StrokeCap, StrokeJoin,
    StrokeWeights,
};
use crate::ir::property::PropertyValue;
use crate::ir::text::{LetterSpacing, LineHeight, TextData, TextStyle};
use crate::ir::variable::VariableBindings;
use crate::ir::{AkDesignDocument, NodeId, SourceId, WireGuid, normalize_f32};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum NodeKind {
    Document,
    Canvas,
    Section,
    #[default]
    Frame,
    Group,
    Rectangle,
    RoundedRectangle,
    Ellipse,
    Line,
    Polygon,
    Star,
    Vector,
    BooleanOperation,
    Text,
    Component,
    ComponentSet,
    Instance,
    Icon,
    Image,
    TextPath,
}

impl NodeKind {
    /// Whether one path outlines the node; the other kinds need several shapes or have no outline.
    pub(crate) const fn has_single_outline(self) -> bool {
        !matches!(
            self,
            Self::Group | Self::BooleanOperation | Self::Text | Self::TextPath | Self::Icon
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform2D {
    pub m00: f32,
    pub m01: f32,
    pub m02: f32,
    pub m10: f32,
    pub m11: f32,
    pub m12: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self {
            m00: 1.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 1.0,
            m12: 0.0,
        }
    }
}

impl Transform2D {
    pub fn identity() -> Self {
        Self::default()
    }

    pub fn normalize(&mut self) {
        self.m00 = normalize_f32(self.m00);
        self.m01 = normalize_f32(self.m01);
        self.m02 = normalize_f32(self.m02);
        self.m10 = normalize_f32(self.m10);
        self.m11 = normalize_f32(self.m11);
        self.m12 = normalize_f32(self.m12);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ConstraintAxis {
    #[default]
    Min,
    Center,
    Max,
    Stretch,
    Scale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Constraints {
    pub horizontal: ConstraintAxis,
    pub vertical: ConstraintAxis,
}

/// What one vertex of a vector has instead of what its node says.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct VertexStyle {
    /// Counts the vertices of `VectorData::outline`, or of `path_commands` without one, as they are drawn.
    pub vertex: u32,
    pub cap: Option<StrokeCap>,
    pub join: Option<StrokeJoin>,
    pub radius: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct VectorData {
    pub winding_rule: Option<String>,
    /// What is drawn; corners are round already where `outline` states their vertices.
    pub path_commands: Vec<String>,
    /// The vertices and their curves before any corner is rounded, one string per path; empty if `path_commands` say it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outline: Vec<String>,
    /// In the order of their vertices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vertex_styles: Vec<VertexStyle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_winding_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stroke_path_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baked_stroke_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baked_stroke_windings: Vec<String>,
    pub network_blob_index: Option<u32>,
    pub fill_geometry_blobs: Vec<u32>,
    pub stroke_geometry_blobs: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BooleanOp {
    #[default]
    Union,
    Subtract,
    Intersect,
    Exclude,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct EllipseArc {
    pub start_angle: f32,
    pub end_angle: f32,
    pub inner_radius: f32,
}

impl EllipseArc {
    pub fn normalize(&mut self) {
        self.start_angle = normalize_f32(self.start_angle);
        self.end_angle = normalize_f32(self.end_angle);
        self.inner_radius = normalize_f32(self.inner_radius);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MaskKind {
    #[default]
    Alpha,
    Vector,
    Luminance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ComponentPropType {
    #[default]
    Boolean,
    Text,
    InstanceSwap,
    Variant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ComponentPropDef {
    pub name: String,
    pub prop_type: ComponentPropType,
    pub default_value: PropertyValue,
    pub variant_options: Vec<String>,
}

impl ComponentPropDef {
    pub fn normalize(&mut self) {
        self.default_value.normalize();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerPaddingOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottom: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerSpacingOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter_axis: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerSizingOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizontal: Option<SizingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical: Option<SizingMode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerFontOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<LineHeight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter_spacing: Option<LetterSpacing>,
}

impl LayerFontOverride {
    fn apply_to(&self, style: &mut TextStyle) {
        if let Some(family) = &self.family {
            style.font.family.clone_from(family);
        }
        if let Some(name) = &self.style {
            style.font.style.clone_from(name);
        }
        set_if_some(&mut style.font.weight, self.weight);
        set_if_some(&mut style.font.italic, self.italic);
        set_if_some(&mut style.font_size, self.size);
        set_if_some(&mut style.line_height, self.line_height);
        set_if_some(&mut style.letter_spacing, self.letter_spacing);
    }
}

fn set_if_some<T: Copy>(target: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *target = value;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arc_data: Option<EllipseArc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_weight: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<LayerPaddingOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spacing: Option<LayerSpacingOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizing: Option<LayerSizingOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<LayerFontOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<Box<LayerVisualOverride>>,
}

impl LayerOverride {
    pub fn normalize(&mut self) {
        if let Some(arc) = &mut self.arc_data {
            arc.normalize();
        }
        let mut floats = vec![&mut self.stroke_weight];
        if let Some(p) = &mut self.padding {
            floats.extend([&mut p.top, &mut p.right, &mut p.bottom, &mut p.left]);
        }
        if let Some(s) = &mut self.spacing {
            floats.extend([&mut s.gap, &mut s.counter_axis]);
        }
        if let Some(font) = &mut self.font {
            floats.push(&mut font.size);
            if let Some(line_height) = &mut font.line_height {
                line_height.normalize();
            }
            if let Some(letter_spacing) = &mut font.letter_spacing {
                letter_spacing.normalize();
            }
        }
        for value in floats.into_iter().flatten() {
            *value = normalize_f32(*value);
        }
        if let Some(visual) = &mut self.visual {
            visual.normalize();
        }
    }

    /// Whether no property is set, including inside the nested groups.
    pub fn is_empty(&self) -> bool {
        fn unset<T: Default + PartialEq>(group: &Option<T>) -> bool {
            group.as_ref().is_none_or(|g| *g == T::default())
        }
        self.arc_data.is_none()
            && self.stroke_weight.is_none()
            && unset(&self.padding)
            && unset(&self.spacing)
            && unset(&self.sizing)
            && unset(&self.font)
            && self.visual.as_ref().is_none_or(|v| v.is_empty())
    }

    /// Heap bytes owned by a boxed override: the struct itself, its font strings and its visual part.
    pub fn heap_bytes(&self) -> usize {
        let strings = self.font.as_ref().map_or(0, |font| {
            [&font.family, &font.style]
                .into_iter()
                .flatten()
                .map(String::capacity)
                .sum()
        });
        let visual = self.visual.as_ref().map_or(0, |v| v.heap_bytes());
        std::mem::size_of::<Self>() + strings + visual
    }

    /// Every `f32` that is set, for finiteness checks.
    pub fn float_values(&self) -> impl Iterator<Item = f32> + '_ {
        let arc = self
            .arc_data
            .map(|arc| [arc.start_angle, arc.end_angle, arc.inner_radius]);
        let padding = self
            .padding
            .as_ref()
            .map(|p| [p.top, p.right, p.bottom, p.left]);
        let spacing = self.spacing.as_ref().map(|s| [s.gap, s.counter_axis]);
        let font = self.font.as_ref().map(|font| {
            let line_height = font.line_height.and_then(|value| match value {
                LineHeight::Auto => None,
                LineHeight::Pixels(v) | LineHeight::Percent(v) => Some(v),
            });
            let letter_spacing = font.letter_spacing.map(|value| match value {
                LetterSpacing::Pixels(v) | LetterSpacing::Percent(v) => v,
            });
            [font.size, line_height, letter_spacing]
        });
        arc.into_iter()
            .flatten()
            .chain(self.stroke_weight)
            .chain(padding.into_iter().flatten().flatten())
            .chain(spacing.into_iter().flatten().flatten())
            .chain(font.into_iter().flatten().flatten())
            .chain(self.visual.iter().flat_map(|v| v.float_values()))
    }

    /// Sets the stated properties on `node`; padding and spacing need auto layout, font needs text.
    pub fn apply_to(&self, node: &mut NodeRecord) {
        if let Some(arc) = self.arc_data {
            node.ellipse_arc = Some(arc);
        }
        if let Some(weight) = self.stroke_weight {
            for stroke in &mut node.strokes {
                stroke.weight = weight;
            }
            node.stroke_weights = None;
        }
        if let Some(layout) = &mut node.auto_layout {
            if let Some(padding) = &self.padding {
                set_if_some(&mut layout.padding.top, padding.top);
                set_if_some(&mut layout.padding.right, padding.right);
                set_if_some(&mut layout.padding.bottom, padding.bottom);
                set_if_some(&mut layout.padding.left, padding.left);
            }
            if let Some(spacing) = &self.spacing {
                set_if_some(&mut layout.gap, spacing.gap);
                if spacing.counter_axis.is_some() {
                    layout.counter_axis_spacing = spacing.counter_axis;
                }
            }
        }
        if let Some(sizing) = &self.sizing {
            set_if_some(&mut node.layout_sizing_h, sizing.horizontal);
            set_if_some(&mut node.layout_sizing_v, sizing.vertical);
        }
        if let (Some(font), Some(text)) = (&self.font, &mut node.text) {
            font.apply_to(&mut text.default_style);
            for run in &mut text.runs {
                font.apply_to(&mut run.style);
            }
        }
        if let Some(visual) = &self.visual {
            visual.apply_to(node);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverrideValue {
    Text(String),
    Icon(String),
    ImageAsset(String),
    Visible(bool),
    Fills(Vec<Paint>),
    Property(PropertyValue),
    ComponentSwap(NodeId),
    StrokePaints(Vec<Paint>),
    Opacity(f32),
    Size { width: f32, height: f32 },
    Layer(Box<LayerOverride>),
}

impl OverrideValue {
    pub fn normalize(&mut self) {
        match self {
            Self::Fills(paints) | Self::StrokePaints(paints) => {
                for p in paints {
                    p.normalize();
                }
            }
            Self::Property(val) => val.normalize(),
            Self::Opacity(o) => *o = normalize_f32(*o),
            Self::Size { width, height } => {
                *width = normalize_f32(*width);
                *height = normalize_f32(*height);
            }
            Self::Layer(layer) => layer.normalize(),
            Self::Text(_)
            | Self::Icon(_)
            | Self::ImageAsset(_)
            | Self::Visible(_)
            | Self::ComponentSwap(_) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceOverride {
    pub target_path: String,
    pub value: OverrideValue,
}

impl InstanceOverride {
    pub fn normalize(&mut self) {
        self.value.normalize();
    }
}

/// The stroke geometry a record states while it has no stroke paint; a later stroke-paint override uses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnpaintedStrokeStyle {
    pub weight: f32,
    pub align: StrokeAlign,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub miter_limit: f32,
    pub dash_pattern: Vec<f32>,
}

impl UnpaintedStrokeStyle {
    /// The geometry of `stroke`, or `None` when a layer that states none would be drawn the same.
    pub(crate) fn unless_default(stroke: &Stroke) -> Option<Box<Self>> {
        let unstated = Stroke {
            paint: stroke.paint.clone(),
            ..Stroke::default()
        };
        (*stroke != unstated).then(|| {
            Box::new(Self {
                weight: stroke.weight,
                align: stroke.align,
                cap: stroke.cap,
                join: stroke.join,
                miter_limit: stroke.miter_limit,
                dash_pattern: stroke.dash_pattern.clone(),
            })
        })
    }

    /// A stroke of `paint` with this geometry.
    pub(crate) fn to_stroke(&self, paint: Paint) -> Stroke {
        Stroke {
            paint,
            weight: self.weight,
            align: self.align,
            cap: self.cap,
            join: self.join,
            miter_limit: self.miter_limit,
            dash_pattern: self.dash_pattern.clone(),
        }
    }

    pub fn normalize(&mut self) {
        self.weight = normalize_f32(self.weight);
        self.miter_limit = normalize_f32(self.miter_limit);
        for d in &mut self.dash_pattern {
            *d = normalize_f32(*d);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub id: NodeId,
    pub source_id: Option<SourceId>,
    pub wire_guid: Option<WireGuid>,
    pub parent: Option<NodeId>,
    pub order_key: String,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
    /// Discriminates top-level authored `artboard` frames (e.g. in `screens/`) from ordinary nested `frame` nodes (`pages/` or inside artboards) while keeping `NodeKind::Frame` aligned with Figma's wire `FRAME` kind.
    #[serde(default)]
    pub is_artboard: bool,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub clips_content: bool,
    pub is_mask: bool,
    pub mask_kind: Option<MaskKind>,
    pub transform: Transform2D,
    pub width: f32,
    pub height: f32,
    pub rotation: f32,
    pub flip_x: bool,
    pub flip_y: bool,
    pub constraints: Constraints,
    pub corner_radii: CornerRadii,
    pub corner_smoothing: f32,
    pub fills: Vec<Paint>,
    pub strokes: Vec<Stroke>,
    pub stroke_weights: Option<StrokeWeights>,
    /// Boxed to keep the record small, as few nodes have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpainted_stroke_style: Option<Box<UnpaintedStrokeStyle>>,
    pub effects: Vec<Effect>,
    pub auto_layout: Option<AutoLayout>,
    #[serde(default, skip_serializing_if = "ExplicitLayoutFields::is_empty")]
    pub explicit_layout: ExplicitLayoutFields,
    pub layout_sizing_h: SizingMode,
    pub layout_sizing_v: SizingMode,
    pub layout_grow: f32,
    pub align_self: Option<Align>,
    pub layout_positioning_absolute: bool,
    pub min_width: Option<f32>,
    pub max_width: Option<f32>,
    pub min_height: Option<f32>,
    pub max_height: Option<f32>,
    pub grid_placement: Option<GridPlacement>,
    pub text: Option<TextData>,
    pub vector: Option<VectorData>,
    pub boolean_op: Option<BooleanOp>,
    pub ellipse_arc: Option<EllipseArc>,
    pub polygon_sides: Option<u32>,
    pub star_inner_radius: Option<f32>,
    pub icon_name: Option<String>,
    pub image_asset: Option<String>,
    pub component_id: Option<NodeId>,
    pub component_props: BTreeMap<String, ComponentPropDef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub component_prop_refs: BTreeMap<String, String>,
    pub instance_overrides: Vec<InstanceOverride>,
    pub slot_name: Option<String>,
    pub variable_bindings: VariableBindings,
    pub pinned_modes: BTreeMap<String, String>,
    pub style_refs: BTreeMap<String, String>,
}

impl Default for NodeRecord {
    fn default() -> Self {
        Self {
            id: NodeId::default(),
            source_id: None,
            wire_guid: None,
            parent: None,
            order_key: String::new(),
            children: Vec::new(),
            kind: NodeKind::Frame,
            is_artboard: false,
            name: String::new(),
            visible: true,
            locked: false,
            opacity: 1.0,
            blend_mode: BlendMode::PassThrough,
            clips_content: false,
            is_mask: false,
            mask_kind: None,
            transform: Transform2D::identity(),
            width: 0.0,
            height: 0.0,
            rotation: 0.0,
            flip_x: false,
            flip_y: false,
            constraints: Constraints::default(),
            corner_radii: CornerRadii::default(),
            corner_smoothing: 0.0,
            fills: Vec::new(),
            strokes: Vec::new(),
            stroke_weights: None,
            unpainted_stroke_style: None,
            effects: Vec::new(),
            auto_layout: None,
            explicit_layout: ExplicitLayoutFields::default(),
            layout_sizing_h: SizingMode::Fixed,
            layout_sizing_v: SizingMode::Fixed,
            layout_grow: 0.0,
            align_self: None,
            layout_positioning_absolute: false,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            grid_placement: None,
            text: None,
            vector: None,
            boolean_op: None,
            ellipse_arc: None,
            polygon_sides: None,
            star_inner_radius: None,
            icon_name: None,
            image_asset: None,
            component_id: None,
            component_props: BTreeMap::new(),
            component_prop_refs: BTreeMap::new(),
            instance_overrides: Vec::new(),
            slot_name: None,
            variable_bindings: VariableBindings::default(),
            pinned_modes: BTreeMap::new(),
            style_refs: BTreeMap::new(),
        }
    }
}

impl NodeRecord {
    /// Whether this record of `doc` states everything, so that a value it leaves out is Figma's default.
    ///
    /// Figma's records are complete; Akort's exporter writes only what the source states, always with a `source_id`.
    pub(crate) fn is_complete_wire_record(&self, doc: &AkDesignDocument) -> bool {
        let preserved = doc.preserved.as_ref();
        preserved.is_some_and(|p| p.wire_store.is_render_only())
            && self.wire_guid.is_some()
            && self.source_id.is_none()
    }

    pub fn normalize(&mut self) {
        self.opacity = normalize_f32(self.opacity);
        self.transform.normalize();
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
        self.rotation = normalize_f32(self.rotation);
        self.corner_radii.normalize();
        self.corner_smoothing = normalize_f32(self.corner_smoothing);
        for fill in &mut self.fills {
            fill.normalize();
        }
        for stroke in &mut self.strokes {
            stroke.normalize();
        }
        if let Some(w) = &mut self.stroke_weights {
            w.normalize();
        }
        if let Some(style) = &mut self.unpainted_stroke_style {
            style.normalize();
        }
        for effect in &mut self.effects {
            effect.normalize();
        }
        if let Some(al) = &mut self.auto_layout {
            al.normalize();
            if self.kind != NodeKind::Instance || al.mode != crate::ir::LayoutMode::None {
                self.explicit_layout = ExplicitLayoutFields::default();
            } else if self.explicit_layout.mode {
                // Legacy formatted partial overrides (e.g. `layout=none pr=8` or `layout=none padding=[0, 8, 0, 0]`)
                // carry non-default layout fields and must stay partial overrides rather than layout opt-outs.
                self.explicit_layout = if *al == AutoLayout::default() {
                    ExplicitLayoutFields {
                        mode: true,
                        ..ExplicitLayoutFields::default()
                    }
                } else {
                    ExplicitLayoutFields::default()
                };
            }
        } else {
            self.explicit_layout = ExplicitLayoutFields::default();
        }
        self.layout_grow = normalize_f32(self.layout_grow);
        if let Some(v) = &mut self.min_width {
            *v = normalize_f32(*v);
        }
        if let Some(v) = &mut self.max_width {
            *v = normalize_f32(*v);
        }
        if let Some(v) = &mut self.min_height {
            *v = normalize_f32(*v);
        }
        if let Some(v) = &mut self.max_height {
            *v = normalize_f32(*v);
        }
        if let Some(text) = &mut self.text {
            text.normalize();
        }
        if let Some(arc) = &mut self.ellipse_arc {
            arc.normalize();
        }
        if let Some(r) = &mut self.star_inner_radius {
            *r = normalize_f32(*r);
        }
        for prop in self.component_props.values_mut() {
            prop.normalize();
        }
        for ov in &mut self.instance_overrides {
            ov.normalize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::layer_visual::VisualField;
    use crate::ir::layout::Padding;
    use crate::ir::text::TextRun;

    const ARC: EllipseArc = EllipseArc {
        start_angle: 0.5,
        end_angle: 2.0,
        inner_radius: 0.25,
    };

    fn node() -> NodeRecord {
        NodeRecord {
            strokes: vec![Stroke::default(), Stroke::default()],
            stroke_weights: Some(StrokeWeights {
                top: 1.0,
                right: 2.0,
                bottom: 3.0,
                left: 4.0,
            }),
            auto_layout: Some(AutoLayout {
                gap: 5.0,
                counter_axis_spacing: Some(6.0),
                padding: Padding::uniform(7.0),
                ..AutoLayout::default()
            }),
            text: Some(TextData {
                content: "ab".to_owned(),
                runs: vec![TextRun {
                    start: 0,
                    end: 1,
                    style: TextStyle::default(),
                }],
                ..TextData::default()
            }),
            ..NodeRecord::default()
        }
    }

    fn visual(fields: Vec<VisualField>) -> Box<LayerVisualOverride> {
        Box::new(LayerVisualOverride::new(fields))
    }

    fn full_layer(v: f32) -> LayerOverride {
        LayerOverride {
            arc_data: Some(EllipseArc {
                start_angle: v,
                end_angle: v,
                inner_radius: v,
            }),
            stroke_weight: Some(v),
            padding: Some(LayerPaddingOverride {
                top: Some(v),
                right: Some(v),
                bottom: Some(v),
                left: Some(v),
            }),
            spacing: Some(LayerSpacingOverride {
                gap: Some(v),
                counter_axis: Some(v),
            }),
            sizing: Some(LayerSizingOverride {
                horizontal: Some(SizingMode::Hug),
                vertical: Some(SizingMode::Fill),
            }),
            font: Some(LayerFontOverride {
                family: Some("Roboto".to_owned()),
                style: Some("Bold Italic".to_owned()),
                weight: Some(700),
                italic: Some(true),
                size: Some(v),
                line_height: Some(LineHeight::Pixels(v)),
                letter_spacing: Some(LetterSpacing::Percent(v)),
            }),
            visual: Some(visual(vec![VisualField::corner_radii(
                Some(true),
                None,
                [Some(v); 4],
            )])),
        }
    }

    #[test]
    fn layer_arc_applies() {
        let mut actual = node();
        LayerOverride {
            arc_data: Some(ARC),
            ..LayerOverride::default()
        }
        .apply_to(&mut actual);
        let expected = NodeRecord {
            ellipse_arc: Some(ARC),
            ..node()
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn layer_stroke_weight_replaces_every_weight() {
        let mut actual = node();
        LayerOverride {
            stroke_weight: Some(9.0),
            ..LayerOverride::default()
        }
        .apply_to(&mut actual);
        assert!(actual.strokes.iter().all(|s| s.weight == 9.0));
        assert_eq!(actual.strokes.len(), 2);
        assert_eq!(actual.stroke_weights, None);
    }

    #[test]
    fn layer_padding_and_spacing_change_only_stated_fields() {
        let mut actual = node();
        LayerOverride {
            padding: Some(LayerPaddingOverride {
                left: Some(0.0),
                ..LayerPaddingOverride::default()
            }),
            spacing: Some(LayerSpacingOverride {
                counter_axis: Some(11.0),
                ..LayerSpacingOverride::default()
            }),
            ..LayerOverride::default()
        }
        .apply_to(&mut actual);
        let mut expected = node();
        let layout = expected.auto_layout.as_mut().expect("auto layout");
        layout.padding.left = 0.0;
        layout.counter_axis_spacing = Some(11.0);
        assert_eq!(actual, expected);
    }

    #[test]
    fn layer_padding_and_spacing_without_auto_layout_do_nothing() {
        let mut actual = NodeRecord::default();
        let full = full_layer(3.0);
        LayerOverride {
            padding: full.padding,
            spacing: full.spacing,
            ..LayerOverride::default()
        }
        .apply_to(&mut actual);
        assert_eq!(actual, NodeRecord::default());
    }

    #[test]
    fn layer_sizing_applies_per_axis() {
        let mut actual = node();
        LayerOverride {
            sizing: Some(LayerSizingOverride {
                horizontal: None,
                vertical: Some(SizingMode::Hug),
            }),
            ..LayerOverride::default()
        }
        .apply_to(&mut actual);
        let expected = NodeRecord {
            layout_sizing_v: SizingMode::Hug,
            ..node()
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn layer_font_applies_to_default_style_and_runs() {
        let mut actual = node();
        full_layer(20.0).apply_to(&mut actual);
        let text = actual.text.expect("text");
        for style in [&text.default_style, &text.runs[0].style] {
            assert_eq!(style.font.family, "Roboto");
            assert_eq!(style.font.style, "Bold Italic");
            assert_eq!(style.font.weight, 700);
            assert!(style.font.italic);
            assert_eq!(style.font_size, 20.0);
            assert_eq!(style.line_height, LineHeight::Pixels(20.0));
            assert_eq!(style.letter_spacing, LetterSpacing::Percent(20.0));
        }
    }

    #[test]
    fn layer_visual_applies_and_counts() {
        let layer = LayerOverride {
            visual: Some(visual(vec![VisualField::BlendMode(BlendMode::Multiply)])),
            ..LayerOverride::default()
        };
        assert!(!layer.is_empty());
        let own = layer.visual.as_ref().map_or(0, |v| v.heap_bytes());
        assert_eq!(
            layer.heap_bytes(),
            LayerOverride::default().heap_bytes() + own
        );
        let mut actual = node();
        layer.apply_to(&mut actual);
        let expected = NodeRecord {
            blend_mode: BlendMode::Multiply,
            ..node()
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn unset_layer_is_empty_and_leaves_the_node_untouched() {
        let nested = LayerOverride {
            padding: Some(LayerPaddingOverride::default()),
            spacing: Some(LayerSpacingOverride::default()),
            sizing: Some(LayerSizingOverride::default()),
            font: Some(LayerFontOverride::default()),
            visual: Some(Box::default()),
            ..LayerOverride::default()
        };
        for layer in [LayerOverride::default(), nested] {
            assert!(layer.is_empty());
            assert_eq!(layer.float_values().count(), 0);
            let mut actual = node();
            layer.apply_to(&mut actual);
            assert_eq!(actual, node());
        }
        let stated = LayerOverride {
            padding: Some(LayerPaddingOverride {
                top: Some(0.0),
                ..LayerPaddingOverride::default()
            }),
            ..LayerOverride::default()
        };
        assert!(!stated.is_empty());
    }

    #[test]
    fn layer_normalize_and_float_values_reach_nested_floats() {
        let floats = full_layer(1.5).float_values().collect::<Vec<_>>();
        assert_eq!(floats, [1.5; 17]);
        let mut value = OverrideValue::Layer(Box::new(full_layer(-0.0)));
        value.normalize();
        let OverrideValue::Layer(layer) = value else {
            panic!("normalize changed the variant");
        };
        assert!(layer.float_values().all(f32::is_sign_positive));
    }

    #[test]
    fn layer_serde_skips_unset_fields() {
        let empty = serde_json::to_string(&LayerOverride::default()).expect("serialize");
        assert_eq!(empty, "{}");
        let full = full_layer(2.0);
        let text = serde_json::to_string(&full).expect("serialize");
        let back: LayerOverride = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, full);
    }

    #[test]
    fn unpainted_stroke_style_normalizes_and_serializes_only_when_set() {
        let mut record = NodeRecord::default();
        let plain = serde_json::to_string(&record).expect("serialize");
        assert!(!plain.contains("unpainted_stroke_style"));
        record.unpainted_stroke_style = Some(Box::new(UnpaintedStrokeStyle {
            weight: -0.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Bevel,
            miter_limit: -0.0,
            dash_pattern: vec![-0.0, 2.0],
        }));
        record.normalize();
        let style = record.unpainted_stroke_style.as_ref().expect("style");
        let floats = [style.weight, style.miter_limit, style.dash_pattern[0]];
        assert!(floats.iter().all(|v| v.is_sign_positive()));
        let text = serde_json::to_string(&record).expect("serialize");
        let back: NodeRecord = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, record);
        assert_eq!(
            size_of_val(&record.unpainted_stroke_style),
            size_of::<usize>()
        );
    }

    #[test]
    fn layer_heap_bytes_count_font_strings() {
        let base = LayerOverride::default().heap_bytes();
        assert_eq!(base, std::mem::size_of::<LayerOverride>());
        assert!(full_layer(1.0).heap_bytes() >= base + "RobotoBold Italic".len());
    }
}
