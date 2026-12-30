//! Style, corner, border, stroke, effect, blend, mask, binding and mode properties an instance states for one of its layers.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::binding::{BindingField, binding_covers_field};
use crate::ir::node::{MaskKind, NodeKind, NodeRecord};
use crate::ir::normalize_f32;
use crate::ir::paint::{
    BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, StrokeAlign, StrokeCap, StrokeWeights,
};
use crate::ir::text::{
    DecorationLook, FontSpec, LetterSpacing, LineHeight, TextCase, TextData, TextDecoration,
    TextRun, TextStyle, set_opentype_feature,
};
use crate::ir::wire_types::StoredStyleColor;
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
    /// Character styles of the text stated just before; they replace those of the layer.
    TextRuns(Box<[TextRunOverride]>),
    /// Style-id paint overrides of an instance's `textData.styleOverrideTable`.
    TextStyleOverrides(Box<[(u32, StoredStyleColor)]>),
    /// Id of the frame whose children fill the slot; only scene expansion acts on it.
    SlotContent(Box<str>),
}

/// A solid text color and the token it is bound to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextRunColor {
    /// The color, or the last known value of the token.
    pub color: ColorRgba,
    /// Name of the bound token.
    pub token: Option<String>,
}

/// One styled range of a text; whatever it leaves unstated comes from the style of the whole text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TextRunOverride {
    /// Byte offset of the first character.
    pub start: usize,
    /// Byte offset after the last character.
    pub end: usize,
    /// Font face.
    pub font: Option<FontSpec>,
    /// Axes of a variable font, stated with the font.
    pub font_axes: BTreeMap<String, f32>,
    /// Font size.
    pub font_size: Option<f32>,
    /// Line height.
    pub line_height: Option<LineHeight>,
    /// Letter spacing.
    pub letter_spacing: Option<LetterSpacing>,
    /// Text color.
    pub color: Option<TextRunColor>,
    /// Text case.
    pub text_case: Option<TextCase>,
    /// Underline or strikethrough.
    pub decoration: Option<TextDecoration>,
    /// How the line looks.
    pub decoration_look: Option<DecorationLook>,
    /// OpenType features to add to those of the whole text.
    pub opentype_features: BTreeMap<String, u32>,
}

impl TextRunOverride {
    fn normalize(&mut self) {
        if let Some(size) = &mut self.font_size {
            *size = normalize_f32(*size);
        }
        for value in self.font_axes.values_mut() {
            *value = normalize_f32(*value);
        }
        if let Some(height) = &mut self.line_height {
            height.normalize();
        }
        if let Some(spacing) = &mut self.letter_spacing {
            spacing.normalize();
        }
        if let Some(color) = &mut self.color {
            color.color.normalize();
        }
        if let Some(look) = &mut self.decoration_look {
            look.normalize();
        }
    }

    fn heap_bytes(&self) -> usize {
        let font = self.font.as_ref();
        let token = self.color.as_ref().and_then(|color| color.token.as_ref());
        let features = self.opentype_features.keys();
        let axes = self.font_axes.keys();
        font.map_or(0, |font| font.family.len() + font.style.len())
            + axes
                .map(|tag| tag.len() + size_of::<(String, f32)>())
                .sum::<usize>()
            + token.map_or(0, String::len)
            + features
                .map(|tag| tag.len() + size_of::<(String, u32)>())
                .sum::<usize>()
    }

    fn float_values(&self) -> Vec<f32> {
        let height = self.line_height.and_then(|height| match height {
            LineHeight::Auto => None,
            LineHeight::Pixels(v) | LineHeight::Percent(v) => Some(v),
        });
        let spacing = self.letter_spacing.map(|spacing| match spacing {
            LetterSpacing::Pixels(v) | LetterSpacing::Percent(v) => v,
        });
        let color = self.color.as_ref().map(|c| c.color);
        let color = color.map(|c| [c.r, c.g, c.b, c.a]);
        let axes = self.font_axes.values().copied();
        let numbers = [self.font_size, height, spacing]
            .into_iter()
            .flatten()
            .chain(axes);
        numbers.chain(color.into_iter().flatten()).collect()
    }

    /// The style of the range in a text whose own style is `base`.
    fn style_over(&self, base: &TextStyle) -> TextStyle {
        let (color, color_token) = match &self.color {
            Some(own) => (Some(own.color), own.token.clone()),
            None => (base.color, base.color_token.clone()),
        };
        let mut opentype_features = base.opentype_features.clone();
        for (tag, value) in &self.opentype_features {
            set_opentype_feature(&mut opentype_features, tag, *value);
        }
        TextStyle {
            font: self.font.clone().unwrap_or_else(|| base.font.clone()),
            font_axes: match &self.font {
                Some(_) => self.font_axes.clone(),
                None => base.font_axes.clone(),
            },
            font_size: self.font_size.unwrap_or(base.font_size),
            line_height: self.line_height.unwrap_or(base.line_height),
            letter_spacing: self.letter_spacing.unwrap_or(base.letter_spacing),
            color,
            color_token,
            text_case: self.text_case.unwrap_or(base.text_case),
            decoration: self.decoration.unwrap_or(base.decoration),
            decoration_look: self.decoration_look.unwrap_or(base.decoration_look),
            leading_trim: base.leading_trim,
            opentype_features,
            link: base.link.clone(),
        }
    }
}

fn replace_runs(text: &mut TextData, runs: &[TextRunOverride]) {
    let base = &text.default_style;
    let runs = runs.iter().map(|run| TextRun {
        start: run.start,
        end: run.end,
        style: run.style_over(base),
    });
    text.runs = runs.collect();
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
            Self::TextRuns(runs) => runs.iter_mut().for_each(TextRunOverride::normalize),
            Self::TextStyleOverrides(entries) => {
                for (_, style) in entries {
                    style.normalize();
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
            | Self::PinnedModes(_)
            | Self::SlotContent(_) => {}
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
            Self::TextRuns(runs) => {
                let nested = runs.iter().map(TextRunOverride::heap_bytes);
                size_of_val(&**runs) + nested.sum::<usize>()
            }
            Self::TextStyleOverrides(entries) => {
                let nested = entries.iter().map(|(_, style)| style.heap_bytes());
                size_of_val(&**entries) + nested.sum::<usize>()
            }
            Self::SlotContent(id) => id.len(),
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
            Self::TextRuns(runs) => runs
                .iter()
                .flat_map(TextRunOverride::float_values)
                .collect(),
            Self::TextStyleOverrides(entries) => entries
                .iter()
                .filter_map(|(_, style)| style.color)
                .flat_map(|c| [c.r, c.g, c.b, c.a])
                .collect(),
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
            | Self::PinnedModes(_)
            | Self::SlotContent(_) => Vec::new(),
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
            | Self::PinnedModes(_)
            | Self::TextRuns(_)
            | Self::TextStyleOverrides(_)
            | Self::SlotContent(_) => false,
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
                node.state_corner_radii(overridden_corners(
                    node.corner_radii,
                    *independent,
                    uniform,
                    unpack(*stated, *corners),
                ));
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
            Self::TextRuns(runs) => {
                if let Some(text) = &mut node.text {
                    replace_runs(text, runs);
                }
            }
            Self::TextStyleOverrides(entries) => {
                node.text_style_overrides = Some(Box::new(entries.iter().cloned().collect()));
            }
            // The content belongs to the children of the layer, not to its record.
            Self::SlotContent(_) => {}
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

    pub(crate) fn effects(&self) -> Option<&[Effect]> {
        self.fields.iter().find_map(|field| match field {
            VisualField::Effects(effects) => Some(&**effects),
            _ => None,
        })
    }

    pub(crate) fn effects_mut(&mut self) -> Option<&mut [Effect]> {
        self.fields.iter_mut().find_map(|field| match field {
            VisualField::Effects(effects) => Some(&mut **effects),
            _ => None,
        })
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
    let token = effect.color_token.as_ref().map_or(0, String::capacity);
    let kind = match &effect.kind {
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
    };
    token + kind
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
mod tests;
