use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::layout::{Align, AutoLayout, ExplicitLayoutFields, GridPlacement, SizingMode};
use crate::ir::paint::{BlendMode, CornerRadii, Effect, Paint, Stroke, StrokeWeights};
use crate::ir::property::PropertyValue;
use crate::ir::text::TextData;
use crate::ir::variable::VariableBindings;
use crate::ir::{NodeId, SourceId, WireGuid, normalize_f32};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VectorData {
    pub winding_rule: Option<String>,
    pub path_commands: Vec<String>,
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
