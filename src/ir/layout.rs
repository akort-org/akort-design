use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LayoutMode {
    #[default]
    None,
    Horizontal,
    Vertical,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SizingMode {
    #[default]
    Fixed,
    Hug,
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
    Baseline,
    SpaceBetween,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Padding {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Padding {
    pub fn uniform(v: f32) -> Self {
        let v = normalize_f32(v);
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    pub fn normalize(&mut self) {
        self.top = normalize_f32(self.top);
        self.right = normalize_f32(self.right);
        self.bottom = normalize_f32(self.bottom);
        self.left = normalize_f32(self.left);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum GridTrack {
    Fixed(f32),
    Fr(f32),
    #[default]
    Auto,
    Hug,
}

impl GridTrack {
    pub fn normalize(&mut self) {
        match self {
            Self::Fixed(v) | Self::Fr(v) => *v = normalize_f32(*v),
            Self::Auto | Self::Hug => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPlacement {
    pub row: Option<u32>,
    pub col: Option<u32>,
    pub row_span: u32,
    pub col_span: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_child_horizontal_align: Option<Align>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_child_vertical_align: Option<Align>,
}

impl Default for GridPlacement {
    fn default() -> Self {
        Self {
            row: None,
            col: None,
            row_span: 1,
            col_span: 1,
            grid_child_horizontal_align: None,
            grid_child_vertical_align: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ExplicitLayoutFields {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mode: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gap: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub padding_top: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub padding_right: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub padding_bottom: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub padding_left: bool,
}

impl ExplicitLayoutFields {
    pub fn is_empty(&self) -> bool {
        !self.mode && !self.has_partial_fields()
    }

    pub fn has_partial_fields(&self) -> bool {
        self.gap
            || self.padding_top
            || self.padding_right
            || self.padding_bottom
            || self.padding_left
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AutoLayout {
    pub mode: LayoutMode,
    pub wrap: bool,
    pub justify: Justify,
    pub align_items: Align,
    pub align_content: Option<Align>,
    pub gap: f32,
    pub counter_axis_spacing: Option<f32>,
    pub padding: Padding,
    pub reverse_z_index: bool,
    pub strokes_included_in_layout: bool,
    pub grid_columns: Vec<GridTrack>,
    pub grid_rows: Vec<GridTrack>,
}

impl AutoLayout {
    pub fn normalize(&mut self) {
        self.gap = normalize_f32(self.gap);
        if let Some(spacing) = self.counter_axis_spacing {
            if spacing.is_nan() {
                self.counter_axis_spacing = None;
            } else {
                self.counter_axis_spacing = Some(normalize_f32(spacing));
            }
        }
        self.padding.normalize();
        for track in &mut self.grid_columns {
            track.normalize();
        }
        for track in &mut self.grid_rows {
            track.normalize();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct LayoutBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub render_x: f32,
    pub render_y: f32,
    pub render_width: f32,
    pub render_height: f32,
}

impl LayoutBox {
    pub fn normalize(&mut self) {
        self.x = normalize_f32(self.x);
        self.y = normalize_f32(self.y);
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
        self.render_x = normalize_f32(self.render_x);
        self.render_y = normalize_f32(self.render_y);
        self.render_width = normalize_f32(self.render_width);
        self.render_height = normalize_f32(self.render_height);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewportSpec {
    pub name: Option<String>,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_viewport_scale")]
    pub scale: f32,
}

fn default_viewport_scale() -> f32 {
    1.0
}

impl Default for ViewportSpec {
    fn default() -> Self {
        Self {
            name: None,
            width: 1440,
            height: 900,
            scale: 1.0,
        }
    }
}

impl ViewportSpec {
    pub fn normalize(&mut self) {
        self.scale = normalize_f32(self.scale);
    }
}
