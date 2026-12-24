//! A pattern fill as the language says it. It lives in the metadata of the raw paint, with the id of the source node where a `.fig` has a GUID.

use std::collections::BTreeMap;

use crate::ir::{
    PatternAlignment, PatternPaint, PatternTileType, PropertyValue, UnknownPaintRaw, names_of,
};

/// Each way to set the tiles with its name in a `.fig` and in the language.
pub(crate) const PATTERN_TILES: [(PatternTileType, &str, &str); 3] = [
    (PatternTileType::Rectangular, "RECTANGULAR", "grid"),
    (
        PatternTileType::HorizontalHexagonal,
        "HORIZONTAL_HEXAGONAL",
        "horizontal-hexagonal",
    ),
    (
        PatternTileType::VerticalHexagonal,
        "VERTICAL_HEXAGONAL",
        "vertical-hexagonal",
    ),
];

/// Each alignment with its name in a `.fig` and in the language.
pub(crate) const PATTERN_ALIGNMENTS: [(PatternAlignment, &str, &str); 3] = [
    (PatternAlignment::Start, "START", "start"),
    (PatternAlignment::Center, "CENTER", "center"),
    (PatternAlignment::End, "END", "end"),
];

pub(crate) const PATTERN_SOURCE: &str = "sourceNodeId";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PatternWords {
    /// Id of the node that is one tile.
    pub(crate) source: String,
    pub(crate) tile: PatternTileType,
    pub(crate) scale: f32,
    /// Of the size of a tile, for x and y.
    pub(crate) spacing: [f32; 2],
    /// For x and y.
    pub(crate) alignment: [PatternAlignment; 2],
}

impl PatternWords {
    pub(crate) fn new(source: String) -> Self {
        Self {
            source,
            tile: PatternTileType::default(),
            scale: 1.0,
            spacing: [0.0; 2],
            alignment: [PatternAlignment::default(); 2],
        }
    }

    /// The pattern that `paint` is, if its source has this id and nothing else is stated.
    pub(crate) fn of_paint(paint: &PatternPaint, source: String) -> Option<Self> {
        (!paint.has_transform).then_some(Self {
            source,
            tile: paint.tile_type,
            scale: paint.scaling_factor,
            spacing: paint.spacing,
            alignment: [paint.horizontal_alignment, paint.vertical_alignment],
        })
    }

    /// The pattern without its source, which has no GUID here.
    pub(crate) fn paint(&self) -> PatternPaint {
        let [horizontal_alignment, vertical_alignment] = self.alignment;
        PatternPaint {
            source: None,
            tile_type: self.tile,
            scaling_factor: self.scale,
            spacing: self.spacing,
            horizontal_alignment,
            vertical_alignment,
            has_transform: false,
        }
    }

    /// With every field that Figma writes.
    pub(crate) fn into_raw(self) -> UnknownPaintRaw {
        let float = |value: f32| PropertyValue::Float(f64::from(value));
        let word = |word: &str| PropertyValue::String(word.to_owned());
        let [x, y] = self.spacing.map(float);
        let [across, down] = self
            .alignment
            .map(|side| word(names_of(side, &PATTERN_ALIGNMENTS).0));
        let object = |fields: Vec<(&str, PropertyValue)>| {
            let fields = fields.into_iter();
            PropertyValue::Object(
                fields
                    .map(|(name, value)| (name.to_owned(), value))
                    .collect(),
            )
        };
        UnknownPaintRaw::from_metadata(object(vec![
            (PATTERN_SOURCE, PropertyValue::String(self.source)),
            (
                "patternTileType",
                word(names_of(self.tile, &PATTERN_TILES).0),
            ),
            ("scale", float(self.scale)),
            ("spacing", float(0.0)),
            ("patternSpacing", object(vec![("x", x), ("y", y)])),
            ("horizontalAlignment", across),
            ("verticalAlignment", down),
        ]))
    }

    /// What [`Self::into_raw`] made; `None` for any other raw paint.
    pub(crate) fn from_raw(raw: &UnknownPaintRaw) -> Option<Self> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let Some(PropertyValue::Object(fields)) = &raw.metadata else {
            return None;
        };
        let text = |name: &str| match fields.get(name)? {
            PropertyValue::String(text) => Some(text.as_str()),
            _ => None,
        };
        let float = |fields: &BTreeMap<String, PropertyValue>, name: &str| match fields.get(name)? {
            PropertyValue::Float(value) => Some(*value as f32),
            PropertyValue::Int(value) => Some(*value as f32),
            PropertyValue::Uint(value) => Some(*value as f32),
            _ => None,
        };
        let side = |name: &str| {
            let found = text(name)?;
            let mut known = PATTERN_ALIGNMENTS.iter();
            known
                .find(|(_, wire, _)| *wire == found)
                .map(|(side, ..)| *side)
        };
        let PropertyValue::Object(spacing) = fields.get("patternSpacing")? else {
            return None;
        };
        let tile = text("patternTileType")?;
        let tile = PATTERN_TILES.iter().find(|(_, wire, _)| *wire == tile)?;
        let words = Self {
            source: text(PATTERN_SOURCE)?.to_owned(),
            tile: tile.0,
            scale: float(fields, "scale")?,
            spacing: [float(spacing, "x")?, float(spacing, "y")?],
            alignment: [side("horizontalAlignment")?, side("verticalAlignment")?],
        };
        (words.clone().into_raw().metadata.as_ref() == raw.metadata.as_ref()).then_some(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pattern_without_anything_else_has_words() {
        let mut words = PatternWords::new("tile".to_owned());
        words.spacing = [0.25, 4.0];
        words.alignment = [PatternAlignment::End, PatternAlignment::Center];
        let mut raw = words.clone().into_raw();
        assert_eq!(PatternWords::from_raw(&raw), Some(words));
        let Some(PropertyValue::Object(fields)) = &mut raw.metadata else {
            panic!("no fields");
        };
        fields.insert("rotation".to_owned(), PropertyValue::Float(5.0));
        assert_eq!(PatternWords::from_raw(&raw), None);
    }
}
