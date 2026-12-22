use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedTextGlyph {
    pub commands_blob: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_y: Option<f32>,
    #[serde(default)]
    pub rotation: f32,
    #[serde(default)]
    pub font_size: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_character: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DerivedTextData {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyphs: Vec<DerivedTextGlyph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyph_blobs: Vec<u32>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "crate::ir::wire_types::bytes_b64"
    )]
    pub raw_kiwi_bytes: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_start_index: Option<u32>,
}

impl DerivedTextData {
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty() && self.glyph_blobs.is_empty() && self.raw_kiwi_bytes.is_empty()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.glyphs
            .capacity()
            .saturating_mul(std::mem::size_of::<DerivedTextGlyph>())
            .saturating_add(
                self.glyph_blobs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(self.raw_kiwi_bytes.capacity())
    }
}
