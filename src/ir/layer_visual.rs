//! Style, corner, stroke and blend properties an instance states for one of its layers.
use serde::{Deserialize, Serialize};

use crate::ir::node::NodeRecord;
use crate::ir::normalize_f32;
use crate::ir::paint::{BlendMode, CornerRadii, StrokeAlign};
use crate::scene::tree::{is_fill_style_key, is_stroke_style_key};

const _: () = assert!(size_of::<VisualField>() <= 24);

/// One stated property; for a style, `None` detaches the one the layer has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VisualField {
    /// Name of the paint style of the fills.
    FillStyle(Option<Box<str>>),
    /// Name of the paint style of the strokes.
    StrokeStyle(Option<Box<str>>),
    /// Name of the text style.
    TextStyle(Option<Box<str>>),
    /// Top-left, top-right, bottom-right, bottom-left.
    CornerRadii([f32; 4]),
    /// Alignment of every stroke.
    StrokeAlign(StrokeAlign),
    /// Blend mode of the layer.
    BlendMode(BlendMode),
}

/// The stated properties, applied in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct LayerVisualOverride {
    fields: Box<[VisualField]>,
}

impl LayerVisualOverride {
    /// An override that states `fields`.
    pub fn new(fields: Vec<VisualField>) -> Self {
        Self {
            fields: fields.into_boxed_slice(),
        }
    }

    /// The stated properties.
    pub fn fields(&self) -> &[VisualField] {
        &self.fields
    }

    /// Turns `-0.0` into `0.0`.
    pub fn normalize(&mut self) {
        for field in &mut self.fields {
            if let VisualField::CornerRadii(radii) = field {
                *radii = radii.map(normalize_f32);
            }
        }
    }

    /// Whether no property is stated.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Heap bytes owned by a boxed override: the struct itself, its fields and their names.
    pub fn heap_bytes(&self) -> usize {
        let names: usize = self
            .fields
            .iter()
            .map(|field| match field {
                VisualField::FillStyle(name)
                | VisualField::StrokeStyle(name)
                | VisualField::TextStyle(name) => name.as_deref().map_or(0, str::len),
                VisualField::CornerRadii(_)
                | VisualField::StrokeAlign(_)
                | VisualField::BlendMode(_) => 0,
            })
            .sum();
        size_of::<Self>() + size_of_val(&*self.fields) + names
    }

    /// Every `f32` that is set, for finiteness checks.
    pub fn float_values(&self) -> impl Iterator<Item = f32> + '_ {
        self.fields
            .iter()
            .filter_map(|field| match field {
                VisualField::CornerRadii(radii) => Some(*radii),
                _ => None,
            })
            .flatten()
    }

    /// Sets the stated properties on `node`.
    pub fn apply_to(&self, node: &mut NodeRecord) {
        for field in &self.fields {
            match field {
                VisualField::FillStyle(name) => {
                    set_style(node, "fill", is_fill_style_key, name.as_deref());
                }
                VisualField::StrokeStyle(name) => {
                    set_style(node, "stroke", is_stroke_style_key, name.as_deref());
                }
                VisualField::TextStyle(name) => {
                    set_style(node, "text", is_text_style_key, name.as_deref());
                }
                VisualField::CornerRadii([top_left, top_right, bottom_right, bottom_left]) => {
                    node.corner_radii = CornerRadii {
                        top_left: *top_left,
                        top_right: *top_right,
                        bottom_right: *bottom_right,
                        bottom_left: *bottom_left,
                    };
                }
                VisualField::StrokeAlign(align) => {
                    for stroke in &mut node.strokes {
                        stroke.align = *align;
                    }
                }
                VisualField::BlendMode(mode) => node.blend_mode = *mode,
            }
        }
    }
}

/// The generic `style` key is left out, because it can also name a paint style.
fn is_text_style_key(key: &str) -> bool {
    matches!(key, "text" | "text_style" | "textStyle")
}

/// Replaces every spelling of a style slot with `slot`, the one an import writes.
fn set_style(node: &mut NodeRecord, slot: &str, is_slot: fn(&str) -> bool, name: Option<&str>) {
    node.style_refs.retain(|key, _| !is_slot(key));
    if let Some(name) = name {
        node.style_refs.insert(slot.to_owned(), name.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::ir::paint::Stroke;

    fn styles(refs: &[(&str, &str)]) -> BTreeMap<String, String> {
        refs.iter()
            .map(|(slot, name)| ((*slot).to_owned(), (*name).to_owned()))
            .collect()
    }

    fn applied(field: VisualField, node: &NodeRecord) -> NodeRecord {
        let mut node = node.clone();
        LayerVisualOverride::new(vec![field]).apply_to(&mut node);
        node
    }

    fn every_field() -> Vec<VisualField> {
        vec![
            VisualField::FillStyle(Some("ink".into())),
            VisualField::StrokeStyle(None),
            VisualField::TextStyle(Some("body".into())),
            VisualField::CornerRadii([1.0, 2.0, 3.0, 4.0]),
            VisualField::StrokeAlign(StrokeAlign::Outside),
            VisualField::BlendMode(BlendMode::Multiply),
        ]
    }

    #[test]
    fn styles_are_set_and_detached_in_their_own_slot() {
        type Field = fn(Option<Box<str>>) -> VisualField;
        let cases: [(&str, &str, Field); 3] = [
            ("fill", "fillStyle", VisualField::FillStyle),
            ("stroke", "stroke_style", VisualField::StrokeStyle),
            ("text", "textStyle", VisualField::TextStyle),
        ];
        for (slot, alias, field) in cases {
            for key in [slot, alias] {
                let node = NodeRecord {
                    style_refs: styles(&[(key, "old"), ("effect", "glow")]),
                    ..NodeRecord::default()
                };
                let set = applied(field(Some("new".into())), &node);
                let expected = styles(&[(slot, "new"), ("effect", "glow")]);
                assert_eq!(set.style_refs, expected);
                let detached = applied(field(None), &node);
                assert_eq!(detached.style_refs, styles(&[("effect", "glow")]));
            }
        }
    }

    #[test]
    fn corners_strokes_and_blend_mode_apply() {
        let node = NodeRecord {
            strokes: vec![Stroke::default(), Stroke::default()],
            ..NodeRecord::default()
        };
        let corners = applied(VisualField::CornerRadii([1.0, 2.0, 3.0, 4.0]), &node);
        let expected = CornerRadii {
            top_left: 1.0,
            top_right: 2.0,
            bottom_right: 3.0,
            bottom_left: 4.0,
        };
        assert_eq!(corners.corner_radii, expected);
        let strokes = applied(VisualField::StrokeAlign(StrokeAlign::Center), &node).strokes;
        assert_eq!(strokes.len(), 2);
        assert!(strokes.iter().all(|s| s.align == StrokeAlign::Center));
        let blended = applied(VisualField::BlendMode(BlendMode::Screen), &node);
        assert_eq!(blended.blend_mode, BlendMode::Screen);
    }

    #[test]
    fn an_empty_override_changes_nothing() {
        let empty = LayerVisualOverride::default();
        assert!(empty.is_empty());
        assert_eq!(empty.float_values().count(), 0);
        let mut node = NodeRecord::default();
        empty.apply_to(&mut node);
        assert_eq!(node, NodeRecord::default());
        let stated = LayerVisualOverride::new(vec![VisualField::FillStyle(None)]);
        assert!(!stated.is_empty());
    }

    #[test]
    fn fields_keep_their_order() {
        let visual = LayerVisualOverride::new(every_field());
        assert_eq!(visual.fields(), every_field());
    }

    #[test]
    fn floats_are_listed_and_normalized() {
        let visual = LayerVisualOverride::new(every_field());
        assert!(visual.float_values().eq([1.0, 2.0, 3.0, 4.0]));
        let mut zeros = LayerVisualOverride::new(vec![VisualField::CornerRadii([-0.0; 4])]);
        zeros.normalize();
        assert_eq!(zeros.float_values().count(), 4);
        assert!(zeros.float_values().all(f32::is_sign_positive));
    }

    #[test]
    fn heap_bytes_count_the_struct_the_fields_and_the_names() {
        let empty = LayerVisualOverride::default().heap_bytes();
        assert_eq!(empty, size_of::<LayerVisualOverride>());
        let fields = every_field();
        let slots = fields.len() * size_of::<VisualField>();
        let visual = LayerVisualOverride::new(fields);
        assert_eq!(visual.heap_bytes(), empty + slots + "inkbody".len());
    }

    #[test]
    fn serde_writes_a_plain_list() {
        let visual = LayerVisualOverride::new(every_field());
        let text = serde_json::to_string(&visual).expect("serialize");
        assert!(text.starts_with(r#"[{"FillStyle":"ink"},{"StrokeStyle":null}"#));
        let back: LayerVisualOverride = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, visual);
    }
}
