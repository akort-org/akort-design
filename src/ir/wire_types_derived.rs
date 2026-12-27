use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::CapabilityDiagnostic;
use crate::ir::diagnostics::grouped_message;
use crate::ir::paint::ColorRgba;

pub const IMPORT_DIAGNOSTIC_MAX_SAMPLES: usize = 8;

/// Paint stated by one `styleOverrideTable` row; absent fields inherit the text's default paint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StoredStyleColor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorRgba>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_token: Option<String>,
}

impl StoredStyleColor {
    pub fn normalize(&mut self) {
        if let Some(color) = &mut self.color {
            color.normalize();
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.color_token.as_ref().map_or(0, String::capacity)
    }
}

pub(crate) fn style_overrides_heap_bytes(overrides: &BTreeMap<u32, StoredStyleColor>) -> usize {
    if overrides.is_empty() {
        return 0;
    }
    overrides.values().fold(640_usize, |total, style| {
        total.saturating_add(96).saturating_add(style.heap_bytes())
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emoji_code_points: Vec<u32>,
}

/// Heap bytes behind a glyph list: its backing buffer plus every glyph's own allocations.
pub(super) fn glyphs_heap_bytes(glyphs: &Vec<DerivedTextGlyph>) -> usize {
    let backing = glyphs
        .capacity()
        .saturating_mul(std::mem::size_of::<DerivedTextGlyph>());
    glyphs.iter().fold(backing, |total, glyph| {
        total.saturating_add(
            glyph
                .emoji_code_points
                .capacity()
                .saturating_mul(std::mem::size_of::<u32>()),
        )
    })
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
    /// Figma laid this text out and it has no ink, so nothing is drawn or shaped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_blank_layout: bool,
    /// Paint overrides of `textData.styleOverrideTable` by `styleID`, for stored list markers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub style_overrides: BTreeMap<u32, StoredStyleColor>,
}

impl DerivedTextData {
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
            && self.glyph_blobs.is_empty()
            && self.raw_kiwi_bytes.is_empty()
            && self.style_overrides.is_empty()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        glyphs_heap_bytes(&self.glyphs)
            .saturating_add(
                self.glyph_blobs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(self.raw_kiwi_bytes.capacity())
            .saturating_add(style_overrides_heap_bytes(&self.style_overrides))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportDiagnosticSummary {
    pub message: String,
    pub count: u64,
    pub sample_node_ids: Vec<String>,
}

impl ImportDiagnosticSummary {
    fn add_sample(&mut self, node_id: &str) {
        if self.sample_node_ids.len() < IMPORT_DIAGNOSTIC_MAX_SAMPLES
            && !self.sample_node_ids.iter().any(|id| id == node_id)
        {
            self.sample_node_ids.push(node_id.to_owned());
        }
    }
}

/// Import findings aggregated per diagnostic code; in-memory only, never serialized.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportDiagnostics {
    entries: BTreeMap<String, ImportDiagnosticSummary>,
}

impl ImportDiagnostics {
    /// Counts one occurrence of `code`; the first message recorded for a code is kept.
    pub fn record(&mut self, code: &str, message: &str, node_id: Option<&str>) {
        if !self.entries.contains_key(code) {
            self.entries.insert(
                code.to_owned(),
                ImportDiagnosticSummary {
                    message: message.to_owned(),
                    ..ImportDiagnosticSummary::default()
                },
            );
        }
        if let Some(entry) = self.entries.get_mut(code) {
            entry.count = entry.count.saturating_add(1);
            if let Some(id) = node_id {
                entry.add_sample(id);
            }
        }
    }

    pub fn merge(&mut self, other: Self) {
        for (code, incoming) in other.entries {
            let entry = self
                .entries
                .entry(code)
                .or_insert_with(|| ImportDiagnosticSummary {
                    message: incoming.message,
                    ..ImportDiagnosticSummary::default()
                });
            entry.count = entry.count.saturating_add(incoming.count);
            for id in &incoming.sample_node_ids {
                entry.add_sample(id);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &BTreeMap<String, ImportDiagnosticSummary> {
        &self.entries
    }

    pub fn to_capability_diagnostics(&self) -> Vec<CapabilityDiagnostic> {
        self.entries
            .iter()
            .map(|(code, entry)| CapabilityDiagnostic {
                code: code.clone(),
                node_id: entry.sample_node_ids.first().cloned(),
                message: grouped_message(
                    &entry.message,
                    entry.count,
                    &entry.sample_node_ids.join(", "),
                ),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_record_aggregates_into_one_entry() {
        let mut diagnostics = ImportDiagnostics::default();
        assert!(diagnostics.is_empty());
        diagnostics.record("CodeA", "first message", Some("1:1"));
        diagnostics.record("CodeA", "second message", Some("1:2"));
        diagnostics.record("CodeA", "third message", None);

        assert_eq!(diagnostics.entries().len(), 1);
        let entry = &diagnostics.entries()["CodeA"];
        assert_eq!(entry.count, 3);
        assert_eq!(entry.message, "first message");
        assert_eq!(entry.sample_node_ids, ["1:1", "1:2"]);
    }

    #[test]
    fn samples_are_unique_and_capped() {
        let mut diagnostics = ImportDiagnostics::default();
        for i in 0..20 {
            let id = format!("1:{i}");
            diagnostics.record("CodeA", "message", Some(&id));
            diagnostics.record("CodeA", "message", Some(&id));
        }

        let entry = &diagnostics.entries()["CodeA"];
        assert_eq!(entry.count, 40);
        let expected: Vec<String> = (0..8).map(|i| format!("1:{i}")).collect();
        assert_eq!(entry.sample_node_ids, expected);
    }

    #[test]
    fn merge_adds_counts_and_keeps_samples_unique_and_capped() {
        let mut left = ImportDiagnostics::default();
        let mut right = ImportDiagnostics::default();
        for i in 0..6 {
            left.record("CodeA", "left message", Some(&format!("1:{i}")));
            right.record("CodeA", "right message", Some(&format!("1:{}", i + 4)));
        }
        right.record("CodeB", "only right", None);
        left.merge(right);

        let shared = &left.entries()["CodeA"];
        assert_eq!(shared.count, 12);
        assert_eq!(shared.message, "left message");
        let expected: Vec<String> = (0..8).map(|i| format!("1:{i}")).collect();
        assert_eq!(shared.sample_node_ids, expected);
        assert_eq!(left.entries()["CodeB"].count, 1);
        assert_eq!(left.entries()["CodeB"].message, "only right");
    }

    #[test]
    fn capability_diagnostics_yield_one_entry_per_code_with_count() {
        let mut diagnostics = ImportDiagnostics::default();
        diagnostics.record("CodeA", "lost detail", Some("1:1"));
        diagnostics.record("CodeA", "lost detail", Some("1:2"));
        diagnostics.record("CodeB", "other detail", None);

        let out = diagnostics.to_capability_diagnostics();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].code, "CodeA");
        assert_eq!(out[0].node_id.as_deref(), Some("1:1"));
        assert_eq!(
            out[0].message,
            "lost detail (2 occurrences; sample nodes: 1:1, 1:2)"
        );
        assert_eq!(out[1].code, "CodeB");
        assert_eq!(out[1].node_id, None);
        assert_eq!(out[1].message, "other detail (1 occurrence)");
    }

    #[test]
    fn emoji_code_points_count_as_heap_and_are_omitted_when_empty() {
        let base = DerivedTextData {
            glyphs: vec![DerivedTextGlyph::default()],
            ..DerivedTextData::default()
        };
        let json = serde_json::to_string(&base).unwrap();
        assert!(!json.contains("emoji_code_points"));
        assert!(!json.contains("style_id"));
        assert!(!json.contains("style_overrides"));

        let legacy = r#"{"commands_blob":3,"font_size":16.0}"#;
        let parsed: DerivedTextGlyph = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.style_id, None);

        let mut with_emoji = base.clone();
        with_emoji.glyphs[0].emoji_code_points = Vec::with_capacity(16);
        let extra = with_emoji.glyphs[0].emoji_code_points.capacity() * std::mem::size_of::<u32>();
        assert_eq!(
            with_emoji.estimated_heap_bytes(),
            base.estimated_heap_bytes() + extra
        );

        let mut with_override = base.clone();
        with_override.style_overrides.insert(
            1,
            StoredStyleColor {
                color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                color_token: Some("Theme/red".to_owned()),
            },
        );
        let extra_ov = 640 + 96 + with_override.style_overrides[&1].heap_bytes();
        assert_eq!(
            with_override.estimated_heap_bytes(),
            base.estimated_heap_bytes() + extra_ov
        );
    }
}
