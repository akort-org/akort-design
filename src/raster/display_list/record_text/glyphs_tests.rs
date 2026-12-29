use base64::Engine as _;

use super::super::record_text_node;
use super::*;
use crate::ir::{NodeId, RawBlobRef, TextData, Transform2D};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::DisplayList;
use crate::raster::display_list::record_ctx::RecordInputs;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const GUID: WireGuid = WireGuid {
    session_id: 1,
    local_id: 2,
};
const INK: u32 = 7;
const BLANK: u32 = 8;
const MISSING: u32 = 9;

fn glyph(commands_blob: u32, x: f32, first_character: Option<u32>) -> DerivedTextGlyph {
    DerivedTextGlyph {
        commands_blob,
        position_x: Some(x),
        position_y: Some(15.0),
        font_size: 14.0,
        first_character,
        ..DerivedTextGlyph::default()
    }
}

fn triangle() -> String {
    let mut blob = Vec::new();
    for (cmd, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 0.5, 0.0), (2, 0.5, 0.7)] {
        blob.push(cmd);
        blob.extend_from_slice(&x.to_le_bytes());
        blob.extend_from_slice(&y.to_le_bytes());
    }
    blob.push(0);
    base64::engine::general_purpose::STANDARD.encode(&blob)
}

/// Records the authored text "..." with these saved glyphs, with or without a box from the file.
fn record(derived: DerivedTextData, uses_stored: bool) -> DisplayList {
    let mut preserved = PreservedFigData::default();
    for (index, bytes_b64) in [(INK, triangle()), (BLANK, String::new())] {
        let blob = RawBlobRef {
            index,
            bytes_b64,
            ..RawBlobRef::default()
        };
        preserved.extra_blobs.insert(index, blob);
    }
    preserved.derived_text.insert(GUID, derived);
    let doc = AkDesignDocument {
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    };
    let mut text = TextData {
        content: "...".to_owned(),
        ..TextData::default()
    };
    text.default_style.font.family = "Inter".to_owned();
    text.default_style.font_size = 14.0;
    let node = NodeRecord {
        id: NodeId::new("t1"),
        kind: NodeKind::Text,
        wire_guid: Some(GUID),
        text: Some(text),
        ..NodeRecord::default()
    };
    let occ = OccurrenceId::new("t1");
    let mut resolved = ResolvedView::default();
    if uses_stored {
        resolved.stored_geometry.insert(occ.clone());
    }
    let shaper = CosmicTextShaper::new();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &LucideIconResolver,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(64 * 1024 * 1024),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let mut ctx = RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap();
    let world = Transform2D::identity();
    record_text_node(&mut ctx, &occ, &node.id, &node, 80.0, 60.0, world).unwrap();
    ctx.finish()
}

fn glyph_xs(list: &DisplayList) -> Vec<f32> {
    let x = |cmd: &PaintCmd| match cmd {
        // The triangle starts at the glyph's origin.
        PaintCmd::FillPath { path, .. } => Some(list.path(*path)?.points[0][0]),
        _ => None,
    };
    list.commands.iter().filter_map(x).collect()
}

fn has_code(list: &DisplayList, code: &str) -> bool {
    list.diagnostics.iter().any(|d| d.code == code)
}

#[test]
fn blank_stored_glyphs_are_complete_and_unreadable_ones_are_shaped_again() {
    for uses_stored in [true, false] {
        let saved = |blobs: [u32; 2]| DerivedTextData {
            glyphs: vec![glyph(blobs[0], 1.0, Some(0)), glyph(blobs[1], 9.0, Some(1))],
            glyph_blobs: blobs.to_vec(),
            ..DerivedTextData::default()
        };
        let blank = record(saved([BLANK, BLANK]), uses_stored);
        assert!(blank.commands.is_empty(), "{:?}", blank.commands);
        assert!(blank.diagnostics.is_empty(), "{:?}", blank.diagnostics);

        let mixed = record(saved([BLANK, INK]), uses_stored);
        assert_eq!(glyph_xs(&mixed), [9.0]);

        let broken = record(saved([BLANK, MISSING]), uses_stored);
        assert!(!glyph_xs(&broken).is_empty(), "the dots are shaped again");
        assert!(has_code(&broken, "PreservedGlyphDecodeFallback"));
        assert_eq!(has_code(&broken, "StoredGlyphsNotUsed"), uses_stored);
    }
}

#[test]
fn a_blank_layout_draws_nothing_and_is_never_shaped_again() {
    let empty = |is_blank_layout| DerivedTextData {
        is_blank_layout,
        ..DerivedTextData::default()
    };
    for uses_stored in [true, false] {
        let blank = record(empty(true), uses_stored);
        assert!(blank.commands.is_empty(), "{:?}", blank.commands);
        assert!(blank.diagnostics.is_empty(), "{:?}", blank.diagnostics);
    }
    let unknown = record(empty(false), true);
    assert!(!glyph_xs(&unknown).is_empty(), "the dots are shaped again");
    assert!(has_code(&unknown, "StoredGlyphsNotUsed"));
}

#[test]
fn a_truncated_text_draws_every_stored_glyph_up_to_its_ellipsis() {
    let glyphs = |ellipsis_blob| {
        vec![
            glyph(INK, 1.0, Some(0)),
            glyph(INK, 9.0, Some(1)),
            glyph(ellipsis_blob, 17.0, None),
            glyph(INK, 25.0, Some(2)),
        ]
    };
    let shown = |glyphs, truncation_start_index| {
        let derived = DerivedTextData {
            glyphs,
            truncation_start_index,
            ..DerivedTextData::default()
        };
        glyph_xs(&record(derived, true))
    };
    assert_eq!(shown(glyphs(INK), Some(1)), [1.0, 9.0, 17.0]);
    assert_eq!(shown(glyphs(BLANK), Some(1)), [1.0, 9.0]);
    assert_eq!(shown(glyphs(INK), None), [1.0, 9.0, 17.0, 25.0]);
}
