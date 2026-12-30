use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::layer_visual::LayerVisualOverride;
use crate::ir::layout::{Align, AutoLayout, ExplicitLayoutFields, GridPlacement, SizingMode};
use crate::ir::paint::{
    BlendMode, CornerRadii, Effect, Paint, Stroke, StrokeAlign, StrokeCap, StrokeJoin,
    StrokeWeights,
};
use crate::ir::property::PropertyValue;
use crate::ir::text::{
    LetterSpacing, LineHeight, TextAlign, TextAlignVertical, TextAutoResize, TextData, TextGrowth,
    TextStyle,
};
use crate::ir::text_link::{LinkOverride, TextLink};
use crate::ir::text_list::LineList;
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
    /// A part of the page that is exported on its own; it draws nothing.
    Slice,
}

impl NodeKind {
    /// Whether one path outlines the node; the other kinds need several shapes or have no outline.
    pub(crate) const fn has_single_outline(self) -> bool {
        !matches!(
            self,
            Self::Group
                | Self::BooleanOperation
                | Self::Text
                | Self::TextPath
                | Self::Icon
                | Self::Slice
        )
    }

    /// Whether a glass effect shows on the node; letters and icons give it no outline to refract in.
    pub(crate) const fn draws_glass(self) -> bool {
        !matches!(self, Self::Text | Self::TextPath | Self::Icon | Self::Line)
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
    /// One turn from the same place if the arc has more than that.
    pub(crate) fn cut_to_one_turn(self) -> Option<Self> {
        /// More than a whole turn is rounded.
        const SLACK: f64 = 1e-4;
        let turn = f64::from(std::f32::consts::TAU);
        let start = f64::from(self.start_angle);
        let sweep = f64::from(self.end_angle) - start;
        if sweep.abs() <= turn + SLACK || sweep.is_nan() {
            return None;
        }
        let start = start % std::f64::consts::TAU;
        Some(Self {
            start_angle: start as f32,
            end_angle: (start + turn.copysign(sweep)) as f32,
            ..self
        })
    }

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

/// How a text sits in its box and what happens where it does not fit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LayerTextBoxOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth: Option<TextGrowth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncates: Option<bool>,
    /// 0 takes the limit away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<TextAlign>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align_vertical: Option<TextAlignVertical>,
    /// The list of each line, like [`TextData::list`]; an empty one makes every line plain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Vec<LineList>>,
}

impl LayerTextBoxOverride {
    fn apply_to(&self, text: &mut TextData) {
        let growth = self.growth.unwrap_or(text.auto_resize.growth());
        let truncates = self.truncates.unwrap_or(text.auto_resize.truncates());
        text.auto_resize = TextAutoResize::new(growth, truncates);
        if let Some(lines) = self.max_lines {
            text.max_lines = (lines > 0).then_some(lines);
        }
        set_if_some(&mut text.align, self.align);
        set_if_some(&mut text.align_vertical, self.align_vertical);
        if let Some(list) = &self.list {
            text.list.clone_from(list);
        }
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
    pub name: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proportions: Option<crate::ir::ProportionsOverride>,
    /// Whether the instance takes the layout guides of the layer away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clears_guides: bool,
    /// All presets of the layer; an empty list takes them away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exports: Option<Vec<crate::ir::ExportPreset>>,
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
    pub text_box: Option<LayerTextBoxOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<Box<LayerVisualOverride>>,
}

impl LayerOverride {
    pub fn normalize(&mut self) {
        if let Some(arc) = &mut self.arc_data {
            arc.normalize();
        }
        if let Some(proportions) = &mut self.proportions {
            proportions.normalize();
        }
        let exports = self.exports.iter_mut().flatten();
        exports.for_each(crate::ir::ExportPreset::normalize);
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
        self.name.is_none()
            && self.locked.is_none()
            && unset(&self.proportions)
            && !self.clears_guides
            && self.exports.is_none()
            && self.arc_data.is_none()
            && self.stroke_weight.is_none()
            && unset(&self.padding)
            && unset(&self.spacing)
            && unset(&self.sizing)
            && unset(&self.font)
            && unset(&self.text_box)
            && self.link.is_none()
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
        let list = self
            .text_box
            .as_ref()
            .and_then(|text_box| text_box.list.as_ref());
        let list = list.map_or(0, |list| std::mem::size_of_val(&**list));
        let link = self.link.as_ref().and_then(LinkOverride::link);
        let link = link.map_or(0, TextLink::heap_bytes);
        let name = self.name.as_deref().map_or(0, str::len);
        let exports = self.exports.as_deref().map_or(0, std::mem::size_of_val);
        std::mem::size_of::<Self>() + name + exports + strings + list + link + visual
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
            .chain(self.proportions.iter().flat_map(|own| own.float_values()))
            .chain(padding.into_iter().flatten().flatten())
            .chain(spacing.into_iter().flatten().flatten())
            .chain(font.into_iter().flatten().flatten())
            .chain(self.visual.iter().flat_map(|v| v.float_values()))
    }

    /// Sets the stated properties on `node`; padding and spacing need auto layout, font and text box need text.
    pub fn apply_to(&self, node: &mut NodeRecord) {
        if let Some(name) = &self.name {
            node.name = name.to_string();
        }
        set_if_some(&mut node.locked, self.locked);
        if let Some(proportions) = self.proportions {
            proportions.apply_to(&mut node.proportions);
        }
        if self.clears_guides
            && let Some(guides) = &mut node.guides
        {
            guides.layout.clear();
        }
        if let Some(exports) = &self.exports {
            node.export_presets.clone_from(exports);
        }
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
        if let (Some(text_box), Some(text)) = (&self.text_box, &mut node.text) {
            text_box.apply_to(text);
        }
        if let (Some(link), Some(text)) = (&self.link, &mut node.text) {
            let link = link.link().cloned();
            let old = std::mem::replace(&mut text.default_style.link, link.clone());
            for run in &mut text.runs {
                // A part with a link of its own keeps it.
                if run.style.link == old {
                    run.style.link.clone_from(&link);
                }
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
    /// The whole placement in the parent as the file states it, where the angle and the flips do not give its last digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<Transform2D>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub export_presets: Vec<crate::ir::ExportPreset>,
    /// Boxed to keep the record small, as few nodes have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_look: Option<Box<crate::ir::StrokeLook>>,
    pub auto_layout: Option<AutoLayout>,
    #[serde(default, skip_serializing_if = "ExplicitLayoutFields::is_empty")]
    pub explicit_layout: ExplicitLayoutFields,
    #[serde(default, skip_serializing_if = "crate::ir::StatedLook::is_empty")]
    pub stated_look: crate::ir::StatedLook,
    pub layout_sizing_h: SizingMode,
    pub layout_sizing_v: SizingMode,
    pub layout_grow: f32,
    pub align_self: Option<Align>,
    pub layout_positioning_absolute: bool,
    pub min_width: Option<f32>,
    pub max_width: Option<f32>,
    pub min_height: Option<f32>,
    pub max_height: Option<f32>,
    #[serde(default, skip_serializing_if = "crate::ir::Proportions::is_default")]
    pub proportions: crate::ir::Proportions,
    /// Boxed to keep the record small, as few nodes have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<Box<crate::ir::Documentation>>,
    /// Boxed to keep the record small, as few nodes have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guides: Option<Box<crate::ir::Guides>>,
    pub grid_placement: Option<GridPlacement>,
    pub text: Option<TextData>,
    /// Instance-overridden `styleOverrideTable` paints; absent means inherit the node's stored table.
    #[serde(skip)]
    pub text_style_overrides: Option<Box<BTreeMap<u32, crate::ir::StoredStyleColor>>>,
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
            matrix: None,
            constraints: Constraints::default(),
            corner_radii: CornerRadii::default(),
            corner_smoothing: 0.0,
            fills: Vec::new(),
            strokes: Vec::new(),
            stroke_weights: None,
            unpainted_stroke_style: None,
            effects: Vec::new(),
            export_presets: Vec::new(),
            stroke_look: None,
            auto_layout: None,
            explicit_layout: ExplicitLayoutFields::default(),
            stated_look: crate::ir::StatedLook::default(),
            layout_sizing_h: SizingMode::Fixed,
            layout_sizing_v: SizingMode::Fixed,
            layout_grow: 0.0,
            align_self: None,
            layout_positioning_absolute: false,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            proportions: crate::ir::Proportions::default(),
            documentation: None,
            guides: None,
            grid_placement: None,
            text: None,
            text_style_overrides: None,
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
    /// Figma's records are complete. Akort's exporter writes only what the source states; a document that it has just compiled says so, and in a file the record itself tells who wrote it.
    pub(crate) fn is_complete_wire_record(&self, doc: &AkDesignDocument) -> bool {
        let store = doc
            .preserved
            .as_ref()
            .map(|preserved| &preserved.wire_store);
        let Some((message, guid)) = store
            .and_then(|store| store.render_only.as_ref())
            .zip(self.wire_guid)
        else {
            return false;
        };
        if message.is_compiled_from_akdesign() {
            return self.source_id.is_none();
        }
        let instances = &message.render_facts().instances;
        if self.kind == NodeKind::Instance {
            !instances.is_bare(guid)
        } else {
            !instances.are_all_bare()
        }
    }

    pub fn normalize(&mut self) {
        self.opacity = normalize_f32(self.opacity);
        self.transform.normalize();
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
        self.rotation = normalize_f32(self.rotation);
        self.corner_radii.normalize();
        self.corner_smoothing = normalize_f32(self.corner_smoothing);
        if self.kind != NodeKind::Instance {
            self.stated_look = crate::ir::StatedLook::default();
        }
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
        self.effects.iter_mut().for_each(Effect::normalize);
        if let Some(look) = &mut self.stroke_look {
            look.normalize();
        }
        let presets = self.export_presets.iter_mut();
        presets.for_each(crate::ir::ExportPreset::normalize);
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
        self.proportions.normalize();
        if let Some(guides) = &mut self.guides {
            guides.normalize();
        }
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
mod tests;
