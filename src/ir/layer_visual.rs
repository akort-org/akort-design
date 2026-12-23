//! Style, corner, border, stroke, effect, blend, mask, binding and mode properties an instance states for one of its layers.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::binding::{BindingField, binding_covers_field};
use crate::ir::node::{MaskKind, NodeKind, NodeRecord};
use crate::ir::normalize_f32;
use crate::ir::paint::{
    BlendMode, CornerRadii, Effect, EffectKind, StrokeAlign, StrokeCap, StrokeWeights,
};
use crate::ir::text::TextDecoration;
use crate::scene::tree::{is_effect_style_key, is_fill_style_key, is_stroke_style_key};

const _: () = assert!(size_of::<VisualField>() <= 24);

/// Bit of `CornerRadii::stated` that marks `uniform`.
const UNIFORM_BIT: u8 = 1 << 4;

/// Keys with their stated value; `None` takes the value of the key away.
pub type StatedEntries = Box<[(Box<str>, Option<Box<str>>)]>;

/// One stated property; for a style, `None` detaches the one the layer has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VisualField {
    /// Name of the paint style of the fills.
    FillStyle(Option<Box<str>>),
    /// Name of the paint style of the strokes.
    StrokeStyle(Option<Box<str>>),
    /// Name of the text style.
    TextStyle(Option<Box<str>>),
    /// Name of the effect style.
    EffectStyle(Option<Box<str>>),
    /// Every effect of the layer, where none clears them; this also detaches the effect style.
    Effects(Box<[Effect]>),
    /// Built by [`VisualField::corner_radii`]; an unstated number is 0.0.
    CornerRadii {
        /// Whether each corner has its own radius.
        independent: Option<bool>,
        /// Bit `i` stands for `corners[i]`, bit 4 for `uniform`.
        stated: u8,
        /// Radius of all corners.
        uniform: f32,
        /// Top-left, top-right, bottom-right, bottom-left.
        corners: [f32; 4],
    },
    /// Built by [`VisualField::border_weights`]; an unstated number is 0.0.
    BorderWeights {
        /// Whether each side has its own weight.
        independent: Option<bool>,
        /// Bit `i` stands for `sides[i]`.
        stated: u8,
        /// Top, right, bottom, left.
        sides: [f32; 4],
    },
    /// Alignment of every stroke.
    StrokeAlign(StrokeAlign),
    /// Cap of every stroke.
    StrokeCap(StrokeCap),
    /// Dash pattern of every stroke, where an empty one gives solid strokes.
    DashPattern(Box<[f32]>),
    /// Whether the layer clips its children.
    ClipsContent(bool),
    /// Blend mode of the layer.
    BlendMode(BlendMode),
    /// Whether the layer is a mask, and of which kind.
    Mask {
        /// Whether the layer masks its siblings.
        is_mask: Option<bool>,
        /// Kind of the mask, used only while the layer is one.
        kind: Option<MaskKind>,
    },
    /// Decoration of the whole text.
    TextDecoration(TextDecoration),
    /// Binding key and token; `None` unbinds the key.
    Bindings(StatedEntries),
    /// Collection and mode; `None` unpins the collection.
    PinnedModes(StatedEntries),
}

/// The numbers with 0.0 for an unstated one, and a mask with bit `i` set where number `i` is stated.
fn pack(numbers: [Option<f32>; 4]) -> (u8, [f32; 4]) {
    let stated = (0_u8..)
        .zip(&numbers)
        .filter(|(_, number)| number.is_some())
        .fold(0_u8, |mask, (bit, _)| mask | (1 << bit));
    (stated, numbers.map(Option::unwrap_or_default))
}

/// The inverse of [`pack`].
fn unpack(stated: u8, numbers: [f32; 4]) -> [Option<f32>; 4] {
    std::array::from_fn(|i| (stated & (1 << i) != 0).then_some(numbers[i]))
}

impl VisualField {
    /// Corners are top-left, top-right, bottom-right, bottom-left.
    pub fn corner_radii(
        independent: Option<bool>,
        uniform: Option<f32>,
        corners: [Option<f32>; 4],
    ) -> Self {
        let (mask, corners) = pack(corners);
        let uniform_bit = if uniform.is_some() { UNIFORM_BIT } else { 0 };
        Self::CornerRadii {
            independent,
            stated: mask | uniform_bit,
            uniform: uniform.unwrap_or_default(),
            corners,
        }
    }

    /// Sides are top, right, bottom, left.
    pub fn border_weights(independent: Option<bool>, sides: [Option<f32>; 4]) -> Self {
        let (stated, sides) = pack(sides);
        Self::BorderWeights {
            independent,
            stated,
            sides,
        }
    }

    fn normalize(&mut self) {
        match self {
            Self::Effects(effects) => effects.iter_mut().for_each(Effect::normalize),
            Self::CornerRadii {
                uniform, corners, ..
            } => {
                *uniform = normalize_f32(*uniform);
                *corners = corners.map(normalize_f32);
            }
            Self::BorderWeights { sides, .. } => *sides = sides.map(normalize_f32),
            Self::DashPattern(dashes) => {
                for dash in dashes {
                    *dash = normalize_f32(*dash);
                }
            }
            Self::FillStyle(_)
            | Self::StrokeStyle(_)
            | Self::TextStyle(_)
            | Self::EffectStyle(_)
            | Self::StrokeAlign(_)
            | Self::StrokeCap(_)
            | Self::ClipsContent(_)
            | Self::BlendMode(_)
            | Self::Mask { .. }
            | Self::TextDecoration(_)
            | Self::Bindings(_)
            | Self::PinnedModes(_) => {}
        }
    }

    /// Heap bytes owned by the field, without the field itself.
    fn heap_bytes(&self) -> usize {
        match self {
            Self::FillStyle(name)
            | Self::StrokeStyle(name)
            | Self::TextStyle(name)
            | Self::EffectStyle(name) => name.as_deref().map_or(0, str::len),
            Self::Effects(effects) => {
                size_of_val(&**effects) + effects.iter().map(effect_heap_bytes).sum::<usize>()
            }
            Self::DashPattern(dashes) => size_of_val(&**dashes),
            Self::Bindings(entries) | Self::PinnedModes(entries) => {
                let names = entries
                    .iter()
                    .map(|(key, value)| key.len() + value.as_deref().map_or(0, str::len));
                size_of_val(&**entries) + names.sum::<usize>()
            }
            Self::CornerRadii { .. }
            | Self::BorderWeights { .. }
            | Self::StrokeAlign(_)
            | Self::StrokeCap(_)
            | Self::ClipsContent(_)
            | Self::BlendMode(_)
            | Self::Mask { .. }
            | Self::TextDecoration(_) => 0,
        }
    }

    /// The numbers the field states.
    fn float_values(&self) -> Vec<f32> {
        match self {
            Self::Effects(effects) => effects.iter().flat_map(effect_floats).collect(),
            Self::CornerRadii {
                stated,
                uniform,
                corners,
                ..
            } => {
                let uniform = (stated & UNIFORM_BIT != 0).then_some(*uniform);
                let corners = unpack(*stated, *corners).into_iter().flatten();
                uniform.into_iter().chain(corners).collect()
            }
            Self::BorderWeights { stated, sides, .. } => {
                unpack(*stated, *sides).into_iter().flatten().collect()
            }
            Self::DashPattern(dashes) => dashes.to_vec(),
            Self::FillStyle(_)
            | Self::StrokeStyle(_)
            | Self::TextStyle(_)
            | Self::EffectStyle(_)
            | Self::StrokeAlign(_)
            | Self::StrokeCap(_)
            | Self::ClipsContent(_)
            | Self::BlendMode(_)
            | Self::Mask { .. }
            | Self::TextDecoration(_)
            | Self::Bindings(_)
            | Self::PinnedModes(_) => Vec::new(),
        }
    }

    fn replaces_binding(&self, field: BindingField) -> bool {
        match self {
            Self::CornerRadii {
                independent,
                stated,
                ..
            } => corner_bit(field)
                .is_some_and(|bit| independent.is_some() || stated & (bit | UNIFORM_BIT) != 0),
            Self::BorderWeights { stated, .. } => {
                side_bit(field).is_some_and(|bit| stated & bit != 0)
            }
            Self::TextStyle(Some(_)) => matches!(
                field,
                BindingField::FontFamily
                    | BindingField::FontStyle
                    | BindingField::FontSize
                    | BindingField::LineHeight
                    | BindingField::LetterSpacing
            ),
            Self::Bindings(entries) => entries
                .iter()
                .any(|(key, _)| binding_covers_field(key, field)),
            Self::FillStyle(_)
            | Self::StrokeStyle(_)
            | Self::TextStyle(None)
            | Self::EffectStyle(_)
            | Self::Effects(_)
            | Self::StrokeAlign(_)
            | Self::StrokeCap(_)
            | Self::DashPattern(_)
            | Self::ClipsContent(_)
            | Self::BlendMode(_)
            | Self::Mask { .. }
            | Self::TextDecoration(_)
            | Self::PinnedModes(_) => false,
        }
    }

    fn apply_to(&self, node: &mut NodeRecord) {
        match self {
            Self::FillStyle(name) => set_style(node, "fill", is_fill_style_key, name.as_deref()),
            Self::StrokeStyle(name) => {
                set_style(node, "stroke", is_stroke_style_key, name.as_deref());
            }
            Self::TextStyle(name) => set_style(node, "text", is_text_style_key, name.as_deref()),
            Self::EffectStyle(name) => {
                set_style(node, "effect", is_effect_style_key, name.as_deref());
            }
            Self::Effects(effects) => {
                node.effects = effects.to_vec();
                set_style(node, "effect", is_effect_style_key, None);
            }
            Self::CornerRadii {
                independent,
                stated,
                uniform,
                corners,
            } => {
                let uniform = (stated & UNIFORM_BIT != 0).then_some(*uniform);
                node.corner_radii = overridden_corners(
                    node.corner_radii,
                    *independent,
                    uniform,
                    unpack(*stated, *corners),
                );
            }
            Self::BorderWeights {
                independent,
                stated,
                sides,
            } => {
                let current = node.stroke_weights;
                node.stroke_weights = independent.unwrap_or(current.is_some()).then(|| {
                    let old = current.unwrap_or_default();
                    let [top, right, bottom, left] = unpack(*stated, *sides);
                    StrokeWeights {
                        top: top.unwrap_or(old.top),
                        right: right.unwrap_or(old.right),
                        bottom: bottom.unwrap_or(old.bottom),
                        left: left.unwrap_or(old.left),
                    }
                });
            }
            Self::StrokeAlign(align) => {
                for stroke in &mut node.strokes {
                    stroke.align = *align;
                }
            }
            Self::StrokeCap(cap) => {
                for stroke in &mut node.strokes {
                    stroke.cap = *cap;
                }
            }
            Self::DashPattern(dashes) => {
                for stroke in &mut node.strokes {
                    stroke.dash_pattern = dashes.to_vec();
                }
            }
            Self::ClipsContent(clips) => {
                // A group never clips, whatever the wire says about its frame.
                if node.kind != NodeKind::Group {
                    node.clips_content = *clips;
                }
            }
            Self::BlendMode(mode) => node.blend_mode = *mode,
            Self::Mask { is_mask, kind } => {
                node.is_mask = is_mask.unwrap_or(node.is_mask);
                node.mask_kind = node
                    .is_mask
                    .then(|| kind.or(node.mask_kind).unwrap_or_default());
            }
            Self::TextDecoration(decoration) => {
                if let Some(text) = &mut node.text {
                    text.default_style.decoration = *decoration;
                    for run in &mut text.runs {
                        run.style.decoration = *decoration;
                    }
                }
            }
            Self::Bindings(entries) => set_entries(&mut node.variable_bindings.fields, entries),
            Self::PinnedModes(entries) => set_entries(&mut node.pinned_modes, entries),
        }
    }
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
        self.fields.iter_mut().for_each(VisualField::normalize);
    }

    /// Whether no property is stated.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Heap bytes owned by a boxed override: the struct itself, its fields and what they own.
    pub fn heap_bytes(&self) -> usize {
        let nested: usize = self.fields.iter().map(VisualField::heap_bytes).sum();
        size_of::<Self>() + size_of_val(&*self.fields) + nested
    }

    /// Every `f32` that is set, for finiteness checks.
    pub fn float_values(&self) -> impl Iterator<Item = f32> + '_ {
        self.fields.iter().flat_map(VisualField::float_values)
    }

    /// Whether a binding the layer had for `field` no longer drives it.
    pub fn replaces_binding(&self, field: BindingField) -> bool {
        self.fields.iter().any(|own| own.replaces_binding(field))
    }

    /// Sets the stated properties on `node`.
    pub fn apply_to(&self, node: &mut NodeRecord) {
        for field in &self.fields {
            field.apply_to(node);
        }
    }
}

fn corner_bit(field: BindingField) -> Option<u8> {
    Some(match field {
        BindingField::CornerRadiusTopLeft => 1,
        BindingField::CornerRadiusTopRight => 1 << 1,
        BindingField::CornerRadiusBottomRight => 1 << 2,
        BindingField::CornerRadiusBottomLeft => 1 << 3,
        _ => return None,
    })
}

fn side_bit(field: BindingField) -> Option<u8> {
    Some(match field {
        BindingField::BorderTopWeight => 1,
        BindingField::BorderRightWeight => 1 << 1,
        BindingField::BorderBottomWeight => 1 << 2,
        BindingField::BorderLeftWeight => 1 << 3,
        _ => return None,
    })
}

/// The radii of a layer that has `current` and gets the stated numbers.
///
/// Without the independent flag, a layer whose corners differ, or a row that states only corners, is
/// read as independent.
fn overridden_corners(
    current: CornerRadii,
    independent: Option<bool>,
    uniform: Option<f32>,
    corners: [Option<f32>; 4],
) -> CornerRadii {
    let old = [
        current.top_left,
        current.top_right,
        current.bottom_right,
        current.bottom_left,
    ];
    let mixed = old.iter().any(|radius| *radius != old[0]);
    let only_corners = uniform.is_none() && corners.iter().any(Option::is_some);
    let [top_left, top_right, bottom_right, bottom_left] =
        if independent.unwrap_or(mixed || only_corners) {
            std::array::from_fn(|i| corners[i].unwrap_or(old[i]))
        } else if let Some(radius) = uniform {
            [radius; 4]
        } else if !mixed {
            old
        } else {
            let same = corners.iter().all(|corner| *corner == corners[0]);
            [corners[0].filter(|_| same).unwrap_or_default(); 4]
        };
    CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    }
}

fn effect_heap_bytes(effect: &Effect) -> usize {
    match &effect.kind {
        EffectKind::Exotic { kind, raw } => {
            let metadata = raw.metadata.as_ref();
            kind.capacity()
                + raw.kiwi_bytes.capacity()
                + metadata.map_or(0, |value| value.estimated_heap_bytes())
        }
        EffectKind::DropShadow { .. }
        | EffectKind::InnerShadow { .. }
        | EffectKind::LayerBlur { .. }
        | EffectKind::BackgroundBlur { .. } => 0,
    }
}

fn effect_floats(effect: &Effect) -> Vec<f32> {
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            ..
        }
        | EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => vec![
            color.r, color.g, color.b, color.a, *offset_x, *offset_y, *radius, *spread,
        ],
        EffectKind::LayerBlur { radius } | EffectKind::BackgroundBlur { radius } => vec![*radius],
        EffectKind::Exotic { .. } => Vec::new(),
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

/// Merges `entries` into `map`; an entry without a value removes its key.
fn set_entries(map: &mut BTreeMap<String, String>, entries: &[(Box<str>, Option<Box<str>>)]) {
    for (key, value) in entries {
        match value {
            Some(value) => {
                map.insert(key.to_string(), value.to_string());
            }
            None => {
                map.remove(&**key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::paint::{ColorRgba, Stroke};
    use crate::ir::text::{TextData, TextRun, TextStyle};
    use crate::ir::variable::VariableBindings;
    use crate::ir::wire_types::UnknownEffectRaw;

    const CORNERS: [BindingField; 4] = [
        BindingField::CornerRadiusTopLeft,
        BindingField::CornerRadiusTopRight,
        BindingField::CornerRadiusBottomRight,
        BindingField::CornerRadiusBottomLeft,
    ];
    const SIDES: [BindingField; 4] = [
        BindingField::BorderTopWeight,
        BindingField::BorderRightWeight,
        BindingField::BorderBottomWeight,
        BindingField::BorderLeftWeight,
    ];

    fn strings(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn entries(list: &[(&str, Option<&str>)]) -> StatedEntries {
        list.iter()
            .map(|(key, value)| ((*key).into(), value.map(Into::into)))
            .collect()
    }

    fn radii([top_left, top_right, bottom_right, bottom_left]: [f32; 4]) -> CornerRadii {
        CornerRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    fn weights([top, right, bottom, left]: [f32; 4]) -> StrokeWeights {
        StrokeWeights {
            top,
            right,
            bottom,
            left,
        }
    }

    fn effect(kind: EffectKind) -> Effect {
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
        }
    }

    fn blur(radius: f32) -> Effect {
        effect(EffectKind::LayerBlur { radius })
    }

    fn exotic() -> Effect {
        let raw = UnknownEffectRaw::from_kiwi_bytes(vec![1, 2, 3]);
        let kind = "NOISE".to_owned();
        effect(EffectKind::Exotic { kind, raw })
    }

    fn applied(field: VisualField, node: &NodeRecord) -> NodeRecord {
        let mut node = node.clone();
        LayerVisualOverride::new(vec![field]).apply_to(&mut node);
        node
    }

    fn replaced(field: VisualField, among: [BindingField; 4]) -> [bool; 4] {
        let visual = LayerVisualOverride::new(vec![field]);
        among.map(|binding| visual.replaces_binding(binding))
    }

    fn every_field() -> Vec<VisualField> {
        vec![
            VisualField::FillStyle(Some("ink".into())),
            VisualField::StrokeStyle(None),
            VisualField::TextStyle(Some("body".into())),
            VisualField::Effects([blur(9.0), exotic()].into()),
            VisualField::EffectStyle(Some("glow".into())),
            VisualField::corner_radii(Some(true), Some(5.0), [Some(1.0), None, None, Some(4.0)]),
            VisualField::border_weights(None, [None, Some(2.0), None, None]),
            VisualField::StrokeAlign(StrokeAlign::Outside),
            VisualField::StrokeCap(StrokeCap::Round),
            VisualField::DashPattern([6.0, 7.0].into()),
            VisualField::ClipsContent(true),
            VisualField::BlendMode(BlendMode::Multiply),
            VisualField::Mask {
                is_mask: Some(true),
                kind: None,
            },
            VisualField::TextDecoration(TextDecoration::Underline),
            VisualField::Bindings(entries(&[("gap", Some("t/a")), ("opacity", None)])),
            VisualField::PinnedModes(entries(&[("Theme", Some("Dark"))])),
        ]
    }

    #[test]
    fn styles_are_set_and_detached_in_their_own_slot() {
        type Field = fn(Option<Box<str>>) -> VisualField;
        let cases: [(&str, &str, Field); 4] = [
            ("fill", "fillStyle", VisualField::FillStyle),
            ("stroke", "stroke_style", VisualField::StrokeStyle),
            ("text", "textStyle", VisualField::TextStyle),
            ("effect", "effect_style", VisualField::EffectStyle),
        ];
        for (slot, alias, field) in cases {
            for key in [slot, alias] {
                let node = NodeRecord {
                    style_refs: strings(&[(key, "old"), ("grid", "columns")]),
                    ..NodeRecord::default()
                };
                let set = applied(field(Some("new".into())), &node);
                let expected = strings(&[(slot, "new"), ("grid", "columns")]);
                assert_eq!(set.style_refs, expected);
                let detached = applied(field(None), &node);
                assert_eq!(detached.style_refs, strings(&[("grid", "columns")]));
            }
        }
    }

    #[test]
    fn effects_replace_the_old_ones_and_their_style() {
        let node = NodeRecord {
            effects: vec![blur(1.0), blur(2.0)],
            style_refs: strings(&[("effectStyle", "old"), ("fill", "ink")]),
            ..NodeRecord::default()
        };
        for effects in [vec![], vec![blur(3.0)]] {
            let actual = applied(VisualField::Effects(effects.clone().into()), &node);
            assert_eq!(actual.effects, effects);
            assert_eq!(actual.style_refs, strings(&[("fill", "ink")]));
        }
    }

    #[test]
    fn corner_radii_follow_the_independent_flag_and_what_is_stated() {
        const NONE: [Option<f32>; 4] = [None; 4];
        let (even, mixed) = ([3.0; 4], [1.0, 2.0, 3.0, 4.0]);
        let first = [Some(9.0), None, None, None];
        let (yes, no) = (Some(true), Some(false));
        let cases = [
            (even, None, Some(8.0), NONE, [8.0; 4]),
            (even, None, None, first, [9.0, 3.0, 3.0, 3.0]),
            (even, None, Some(8.0), first, [8.0; 4]),
            (even, yes, Some(8.0), first, [9.0, 3.0, 3.0, 3.0]),
            (even, no, None, first, even),
            (even, no, Some(0.0), NONE, [0.0; 4]),
            (mixed, None, None, first, [9.0, 2.0, 3.0, 4.0]),
            (mixed, None, Some(8.0), NONE, mixed),
            (mixed, yes, None, NONE, mixed),
            (mixed, no, Some(8.0), first, [8.0; 4]),
            (mixed, no, None, [Some(7.0); 4], [7.0; 4]),
            (mixed, no, None, first, [0.0; 4]),
            (mixed, no, None, NONE, [0.0; 4]),
        ];
        for (current, independent, uniform, corners, expected) in cases {
            let node = NodeRecord {
                corner_radii: radii(current),
                ..NodeRecord::default()
            };
            let field = VisualField::corner_radii(independent, uniform, corners);
            let actual = applied(field.clone(), &node).corner_radii;
            assert_eq!(actual, radii(expected), "{current:?} {field:?}");
        }
    }

    #[test]
    fn border_weights_follow_the_independent_flag_and_what_is_stated() {
        let own = Some([1.0, 2.0, 3.0, 4.0]);
        let top = [Some(9.0), None, None, None];
        let cases = [
            (None, None, top, None),
            (None, Some(true), top, Some([9.0, 0.0, 0.0, 0.0])),
            (own, None, top, Some([9.0, 2.0, 3.0, 4.0])),
            (own, Some(true), [None; 4], own),
            (own, Some(false), top, None),
        ];
        for (current, independent, sides, expected) in cases {
            let node = NodeRecord {
                stroke_weights: current.map(weights),
                ..NodeRecord::default()
            };
            let field = VisualField::border_weights(independent, sides);
            let actual = applied(field.clone(), &node).stroke_weights;
            assert_eq!(actual, expected.map(weights), "{current:?} {field:?}");
        }
    }

    #[test]
    fn stroke_fields_reach_every_stroke() {
        let dashed = Stroke {
            dash_pattern: vec![1.0],
            ..Stroke::default()
        };
        let node = NodeRecord {
            strokes: vec![Stroke::default(), dashed],
            ..NodeRecord::default()
        };
        let strokes = |field| {
            let strokes = applied(field, &node).strokes;
            assert_eq!(strokes.len(), 2);
            strokes
        };
        let aligned = strokes(VisualField::StrokeAlign(StrokeAlign::Center));
        assert!(aligned.iter().all(|s| s.align == StrokeAlign::Center));
        let capped = strokes(VisualField::StrokeCap(StrokeCap::Square));
        assert!(capped.iter().all(|s| s.cap == StrokeCap::Square));
        for dashes in [vec![], vec![4.0, 2.0]] {
            let set = strokes(VisualField::DashPattern(dashes.clone().into()));
            assert!(set.iter().all(|s| s.dash_pattern == dashes));
        }
    }

    #[test]
    fn blend_mode_and_clipping_apply_but_a_group_never_clips() {
        let node = NodeRecord::default();
        let blended = applied(VisualField::BlendMode(BlendMode::Screen), &node);
        assert_eq!(blended.blend_mode, BlendMode::Screen);
        for (kind, clips) in [(NodeKind::Frame, true), (NodeKind::Group, false)] {
            let node = NodeRecord {
                kind,
                ..NodeRecord::default()
            };
            let clipped = applied(VisualField::ClipsContent(true), &node);
            assert_eq!(clipped.clips_content, clips);
            let open = applied(VisualField::ClipsContent(false), &clipped);
            assert!(!open.clips_content);
        }
    }

    #[test]
    fn a_mask_keeps_its_kind_and_loses_it_with_the_mask() {
        let (alpha, outline) = (Some(MaskKind::Alpha), Some(MaskKind::Vector));
        let (yes, no) = (Some(true), Some(false));
        let cases = [
            ((false, None), (yes, None), (true, alpha)),
            ((false, None), (yes, outline), (true, outline)),
            ((false, None), (None, outline), (false, None)),
            ((true, outline), (yes, None), (true, outline)),
            ((true, outline), (None, alpha), (true, alpha)),
            ((true, outline), (no, outline), (false, None)),
        ];
        for ((had, mask_kind), (is_mask, kind), expected) in cases {
            let node = NodeRecord {
                is_mask: had,
                mask_kind,
                ..NodeRecord::default()
            };
            let actual = applied(VisualField::Mask { is_mask, kind }, &node);
            assert_eq!((actual.is_mask, actual.mask_kind), expected);
        }
    }

    #[test]
    fn text_decoration_reaches_every_run_and_needs_text() {
        let field = VisualField::TextDecoration(TextDecoration::Strikethrough);
        let bare = NodeRecord::default();
        assert_eq!(applied(field.clone(), &bare), bare);
        let run = TextRun {
            start: 0,
            end: 1,
            style: TextStyle::default(),
        };
        let node = NodeRecord {
            text: Some(TextData {
                content: "ab".to_owned(),
                runs: vec![run],
                ..TextData::default()
            }),
            ..NodeRecord::default()
        };
        let text = applied(field, &node).text.expect("text");
        for style in [&text.default_style, &text.runs[0].style] {
            assert_eq!(style.decoration, TextDecoration::Strikethrough);
        }
    }

    #[test]
    fn bindings_and_modes_merge_with_those_of_the_node() {
        let old = strings(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let node = NodeRecord {
            variable_bindings: VariableBindings {
                fields: old.clone(),
            },
            pinned_modes: old.clone(),
            ..NodeRecord::default()
        };
        let list = entries(&[("a", None), ("b", Some("new")), ("d", Some("4"))]);
        let merged = strings(&[("b", "new"), ("c", "3"), ("d", "4")]);
        let bound = applied(VisualField::Bindings(list.clone()), &node);
        assert_eq!(bound.variable_bindings.fields, merged);
        assert_eq!(bound.pinned_modes, old);
        let pinned = applied(VisualField::PinnedModes(list), &node);
        assert_eq!(pinned.pinned_modes, merged);
        assert_eq!(pinned.variable_bindings.fields, old);
    }

    #[test]
    fn stated_radii_and_borders_replace_their_bindings() {
        let first = [Some(0.0), None, None, None];
        let radius = VisualField::corner_radii;
        let only_first = [true, false, false, false];
        assert_eq!(replaced(radius(None, None, first), CORNERS), only_first);
        assert_eq!(
            replaced(radius(None, Some(0.0), [None; 4]), CORNERS),
            [true; 4]
        );
        assert_eq!(
            replaced(radius(Some(true), None, [None; 4]), CORNERS),
            [true; 4]
        );
        assert_eq!(
            replaced(radius(Some(true), Some(0.0), first), SIDES),
            [false; 4]
        );

        let border = VisualField::border_weights;
        assert_eq!(replaced(border(Some(true), first), SIDES), only_first);
        assert_eq!(
            replaced(border(Some(true), [Some(0.0); 4]), CORNERS),
            [false; 4]
        );
    }

    #[test]
    fn a_text_style_and_listed_keys_replace_their_bindings() {
        let font = [
            BindingField::FontFamily,
            BindingField::FontSize,
            BindingField::LineHeight,
            BindingField::LetterSpacing,
        ];
        let style = |name: Option<&str>| VisualField::TextStyle(name.map(Into::into));
        assert_eq!(replaced(style(Some("body")), font), [true; 4]);
        assert_eq!(replaced(style(None), font), [false; 4]);
        assert_eq!(replaced(style(Some("body")), CORNERS), [false; 4]);

        let bindings = |list: &[(&str, Option<&str>)]| VisualField::Bindings(entries(list));
        let shorthand = bindings(&[("corner_radius", Some("t"))]);
        assert_eq!(replaced(shorthand, CORNERS), [true; 4]);
        let unbound = bindings(&[("top_right_radius", None)]);
        assert_eq!(replaced(unbound, CORNERS), [false, true, false, false]);
    }

    #[test]
    fn an_empty_override_changes_nothing() {
        let empty = LayerVisualOverride::default();
        assert!(empty.is_empty());
        assert_eq!(empty.float_values().count(), 0);
        assert!(!empty.replaces_binding(BindingField::FontSize));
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
        let expected = [9.0, 5.0, 1.0, 4.0, 2.0, 6.0, 7.0];
        assert!(visual.float_values().eq(expected));

        let shadow = EffectKind::DropShadow {
            color: ColorRgba {
                r: -0.0,
                g: -0.0,
                b: -0.0,
                a: -0.0,
            },
            offset_x: -0.0,
            offset_y: -0.0,
            radius: -0.0,
            spread: -0.0,
            show_shadow_behind_node: true,
        };
        let mut zeros = LayerVisualOverride::new(vec![
            VisualField::Effects([effect(shadow)].into()),
            VisualField::corner_radii(None, Some(-0.0), [Some(-0.0); 4]),
            VisualField::border_weights(None, [Some(-0.0); 4]),
            VisualField::DashPattern([-0.0].into()),
        ]);
        zeros.normalize();
        assert_eq!(zeros.float_values().count(), 8 + 5 + 4 + 1);
        assert!(zeros.float_values().all(f32::is_sign_positive));
    }

    #[test]
    fn heap_bytes_count_the_struct_the_fields_and_what_they_own() {
        let empty = LayerVisualOverride::default().heap_bytes();
        assert_eq!(empty, size_of::<LayerVisualOverride>());
        let fields = every_field();
        let slots = fields.len() * size_of::<VisualField>();
        let names = "inkbodyglow".len() + "gapt/aopacity".len() + "ThemeDark".len();
        let effects = 2 * size_of::<Effect>() + "NOISE".len() + 3;
        let dashes = 2 * size_of::<f32>();
        let entry_slots = 3 * size_of::<(Box<str>, Option<Box<str>>)>();
        let visual = LayerVisualOverride::new(fields);
        assert_eq!(
            visual.heap_bytes(),
            empty + slots + names + effects + dashes + entry_slots
        );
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
