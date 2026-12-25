use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;
use crate::ir::paint::{ColorRgba, Effect, Paint};
use crate::ir::text::TextStyle;

/// Page id reserved for transient layout/export of components not placed on any page.
pub const INTERNAL_COMPONENTS_PAGE_ID: &str = "__akort_internal_components__";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum VariableType {
    #[default]
    Color,
    Float,
    String,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VariableValue {
    Color(ColorRgba),
    Float(f32),
    String(String),
    Boolean(bool),
    Alias { collection: String, name: String },
}

impl VariableValue {
    pub fn normalize(&mut self) {
        match self {
            Self::Color(c) => c.normalize(),
            Self::Float(v) => *v = normalize_f32(*v),
            Self::String(_) | Self::Boolean(_) | Self::Alias { .. } => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct VariableMode {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NumberSemantic {
    Space,
    Radius,
    Size,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct VariableDef {
    pub name: String,
    pub var_type: VariableType,
    pub values_by_mode: BTreeMap<String, VariableValue>,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<NumberSemantic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Box<crate::ir::VariableUsage>>,
}

impl VariableDef {
    pub fn normalize(&mut self) {
        for val in self.values_by_mode.values_mut() {
            val.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct VariableCollection {
    pub name: String,
    pub default_mode: String,
    pub modes: Vec<VariableMode>,
    pub variables: BTreeMap<String, VariableDef>,
}

impl VariableCollection {
    pub fn normalize(&mut self) {
        for var in self.variables.values_mut() {
            var.normalize();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SharedStyleKind {
    #[default]
    Paint,
    Text,
    Effect,
    Grid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SharedStyle {
    pub name: String,
    pub kind: SharedStyleKind,
    pub paints: Vec<Paint>,
    pub text_style: Option<TextStyle>,
    pub effects: Vec<Effect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<Box<crate::ir::Documentation>>,
    /// Of a grid style.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guides: Vec<crate::ir::LayoutGuide>,
}

impl SharedStyle {
    pub fn normalize(&mut self) {
        for paint in &mut self.paints {
            paint.normalize();
        }
        if let Some(style) = &mut self.text_style {
            style.normalize();
        }
        for effect in &mut self.effects {
            effect.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VariableBindings {
    pub fields: BTreeMap<String, String>,
}
