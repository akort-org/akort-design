use std::collections::HashMap;
use std::collections::hash_map::Entry;

use tiny_skia::{Path, PathBuilder, Rect, Transform};

use crate::ir::{
    AkDesignDocument, DecorationStyle, DerivedTextGlyph, NodeKind, PreservedFigData, ResolvedView,
    TextData, TextDecoration, Transform2D,
};
use crate::layout::ResolvedOccurrence;
use crate::raster::geometry::{DecodedGlyphBlob, decode_glyph_blob_path};

use super::glyphs::{FIGMA_EMOJI_BOUNDS, SavedGlyphs, shown_glyphs, stored_glyphs};
use super::{TextDraw, snap_baseline};

/// Node-space rectangle of the stored glyphs and lines a text draws; on `None` (unknown, which recording the text reports, or blank) callers keep the layout box.
pub(crate) fn text_ink_bounds(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    width: f32,
    height: f32,
) -> Option<Rect> {
    let node = occ.node.as_ref();
    if node.kind != NodeKind::Text || !resolved.stored_geometry.contains(&occ.occ_id) {
        return None;
    }
    let preserved = doc.preserved.as_deref()?;
    let draw = TextDraw {
        occ_id: &occ.occ_id,
        source_id: &occ.source_id,
        node,
        w: width,
        h: height,
        world_ts: Transform2D::identity(),
        first_command: 0,
        uses_stored: true,
        outline: None,
        is_painted: false,
    };
    let SavedGlyphs {
        glyphs,
        truncation_start_index,
        decorations,
        ..
    } = stored_glyphs(doc, resolved, &draw, preserved)?;
    let text = node.text.as_ref();
    if text.is_some_and(|text| is_beyond_boxes(text, decorations.is_some())) {
        return None;
    }

    let snap = !glyphs
        .iter()
        .any(|g| g.rotation.is_finite() && g.rotation.abs() > 1e-5);
    let truncated =
        truncation_start_index.is_some() || text.is_some_and(|t| t.auto_resize.truncates());
    let mut outlines = HashMap::new();
    let mut ink: Option<Rect> = None;
    for glyph in shown_glyphs(glyphs, truncated, truncation_start_index) {
        let outline = match outlines.entry(glyph.commands_blob) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(slot) => slot.insert(stored_outline(preserved, glyph.commands_blob)?),
        };
        ink = union(ink, glyph_ink(glyph, outline.as_ref(), snap));
    }
    for line in decorations.unwrap_or_default() {
        let [x, y, w, h] = line.rect;
        ink = union(ink, Rect::from_xywh(x, y, w, h));
    }
    ink
}

/// True for a line without a stored box, and for a wavy one, which swings out of its box.
fn is_beyond_boxes(text: &TextData, has_boxes: bool) -> bool {
    let mut styles = std::iter::once(&text.default_style).chain(text.runs.iter().map(|r| &r.style));
    styles.any(|style| {
        let is_wavy = style.decoration_look.style == DecorationStyle::Wavy;
        style.decoration != TextDecoration::None && (is_wavy || !has_boxes)
    })
}

/// `Some(None)` for a blank glyph and `None` for a blob that cannot be read.
fn stored_outline(preserved: &PreservedFigData, blob_idx: u32) -> Option<Option<Path>> {
    let store = &preserved.wire_store;
    let slice = *store.blob_slices.get(usize::try_from(blob_idx).ok()?)?;
    let raw = store.render_only.as_ref()?.blob_payload(slice).ok()?;
    match decode_glyph_blob_path(raw) {
        DecodedGlyphBlob::Path(path) => Some(Some(path)),
        DecodedGlyphBlob::Empty => Some(None),
        DecodedGlyphBlob::Invalid => None,
    }
}

/// Places one glyph like `record_preserved_glyphs` does.
fn glyph_ink(glyph: &DerivedTextGlyph, outline: Option<&Path>, snap: bool) -> Option<Rect> {
    let path = match outline {
        Some(path) => path.clone(),
        None if glyph.emoji_code_points.is_empty() => return None,
        None => {
            let [left, top, right, bottom] = FIGMA_EMOJI_BOUNDS;
            PathBuilder::from_rect(Rect::from_ltrb(left, top, right, bottom)?)
        }
    };
    let finite = |value: Option<f32>| value.filter(|v| v.is_finite()).unwrap_or(0.0);
    let (x, y) = (finite(glyph.position_x), finite(glyph.position_y));
    let has_position = glyph.position_x.is_some() || glyph.position_y.is_some();
    let size = glyph.font_size;
    let bounds = path.bounds();
    let is_em_normalized = has_position
        && size.is_finite()
        && size > 0.0
        && [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
            .iter()
            .all(|side| side.abs() <= 4.0);

    let baseline = if is_em_normalized && snap {
        snap_baseline(y)
    } else {
        y
    };
    let mut placed = Transform::from_translate(x, baseline);
    if glyph.rotation.is_finite() && glyph.rotation.abs() > 1e-5 {
        placed = placed.pre_rotate(-glyph.rotation.to_degrees());
    }
    if is_em_normalized {
        placed = placed.pre_scale(size, -size);
    }
    path.transform(placed)?.compute_tight_bounds()
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let (Some(a), Some(b)) = (a, b) else {
        return a.or(b);
    };
    Rect::from_ltrb(
        a.left().min(b.left()),
        a.top().min(b.top()),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
}

#[cfg(test)]
pub(crate) mod fixtures {
    use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
    use crate::ir::{
        AkDesignDocument, DecorationRect, DerivedTextData, DerivedTextGlyph, NodeId, NodeKind,
        NodeRecord, PreservedFigData, RenderFacts, TextData, WireGuid,
    };
    use crate::limits::RequestMemoryBudget;

    const TEXT: WireGuid = WireGuid {
        session_id: 1,
        local_id: 2,
    };
    /// Blob with a triangle over x 0.1..0.5 and y 0..0.7, in em units and Y-up.
    pub(crate) const TRIANGLE: u32 = 0;
    pub(crate) const BLANK: u32 = 1;
    pub(crate) const UNREADABLE: u32 = 2;

    pub(crate) fn glyph(commands_blob: u32, x: f32, first: Option<u32>) -> DerivedTextGlyph {
        DerivedTextGlyph {
            commands_blob,
            position_x: Some(x),
            position_y: Some(11.6),
            font_size: 10.0,
            first_character: first,
            ..DerivedTextGlyph::default()
        }
    }

    /// A render-only document with the text `t1`, which stores `glyphs` and, if known, its decoration boxes.
    pub(crate) fn stored_text_doc(
        glyphs: Vec<DerivedTextGlyph>,
        lines: Option<&[[f32; 4]]>,
    ) -> AkDesignDocument {
        let budget = RequestMemoryBudget::default();
        let mut charge = budget.try_reserve(0).unwrap();
        let mut facts = RenderFacts::default();
        if let Some(lines) = lines {
            let line = |&rect: &[f32; 4]| DecorationRect { style_id: 0, rect };
            let rects: Vec<DecorationRect> = lines.iter().map(line).collect();
            let table = &mut facts.decorations;
            table.push(&[TEXT], &rects, &budget, &mut charge).unwrap();
            table.sort_and_dedup();
        }

        let mut triangle = Vec::new();
        for (cmd, x, y) in [(1_u8, 0.1_f32, 0.0_f32), (2, 0.5, 0.0), (2, 0.5, 0.7)] {
            triangle.push(cmd);
            triangle.extend_from_slice(&x.to_le_bytes());
            triangle.extend_from_slice(&y.to_le_bytes());
        }
        triangle.push(0);
        let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
        builder.push_record(b"record").unwrap();
        for blob in [triangle.as_slice(), &[], &[0xff]] {
            builder.push_blob(blob).unwrap();
        }
        let RetainedMessage {
            mut message,
            blob_slices,
            mut reservation,
        } = builder.finish().unwrap();
        message
            .attach_render_facts(facts, charge, &mut reservation)
            .unwrap();

        let mut preserved = PreservedFigData::default();
        preserved.wire_store.render_only = Some(message);
        preserved.wire_store.blob_slices = blob_slices;
        let derived = DerivedTextData {
            glyphs,
            ..DerivedTextData::default()
        };
        preserved.derived_text.insert(TEXT, derived);
        let mut text_data = TextData {
            content: "abc".to_owned(),
            ..TextData::default()
        };
        text_data.default_style.color = Some(crate::ir::ColorRgba::default());
        let text = NodeRecord {
            id: NodeId::new("t1"),
            kind: NodeKind::Text,
            wire_guid: Some(TEXT),
            text: Some(text_data),
            ..NodeRecord::default()
        };
        AkDesignDocument {
            nodes: [(text.id.clone(), text)].into(),
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::fixtures::{BLANK, TRIANGLE, UNREADABLE, glyph, stored_text_doc};
    use super::*;
    use crate::ir::TextAutoResize;
    use crate::ir::{NodeId, OccurrenceId};
    use crate::limits::{DesignLimits, RequestMemoryBudget};
    use crate::raster::display_list::PaintCmd;
    use crate::raster::display_list::record_ctx::{RecordContext, RecordInputs};
    use crate::raster::display_list::record_text::record_text_node;
    use crate::raster::transforms::transform2d_to_skia;
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

    fn stored_view() -> ResolvedView {
        ResolvedView {
            stored_geometry: [OccurrenceId::new("t1")].into(),
            ..ResolvedView::default()
        }
    }

    fn ink(doc: &AkDesignDocument, view: &ResolvedView) -> Option<[f32; 4]> {
        let id = NodeId::new("t1");
        let occ = ResolvedOccurrence {
            occ_id: OccurrenceId::new("t1"),
            source_id: id.clone(),
            node: Cow::Borrowed(&doc.nodes[&id]),
            children: Vec::new(),
            is_limited: false,
        };
        text_ink_bounds(doc, view, &occ, 80.0, 16.0)
            .map(|r| [r.left(), r.top(), r.right(), r.bottom()])
    }

    /// The union of the paths that recording the text fills.
    fn recorded(doc: &AkDesignDocument, view: &ResolvedView) -> Option<[f32; 4]> {
        let shaper = CosmicTextShaper::new();
        let inputs = RecordInputs {
            doc,
            resolved: view,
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
        let (occ, id) = (OccurrenceId::new("t1"), NodeId::new("t1"));
        let world = Transform2D::identity();
        record_text_node(&mut ctx, &occ, &id, &doc.nodes[&id], 80.0, 16.0, world).unwrap();
        let list = ctx.finish();
        let drawn = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => list
                .path(*path)?
                .to_tiny_skia_path()?
                .transform(transform2d_to_skia(*transform))?
                .compute_tight_bounds(),
            _ => None,
        });
        drawn
            .fold(None, |ink, rect| union(ink, Some(rect)))
            .map(|r| [r.left(), r.top(), r.right(), r.bottom()])
    }

    fn assert_near(got: Option<[f32; 4]>, want: [f32; 4], case: &str) {
        let got = got.unwrap_or_else(|| panic!("{case}: no bounds"));
        let near = got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-3);
        assert!(near, "{case}: {got:?} != {want:?}");
    }

    #[test]
    fn ink_is_what_recording_the_text_draws() {
        let mut rotated = glyph(TRIANGLE, 5.0, Some(0));
        rotated.rotation = 0.5;
        let cases = [
            ("two glyphs", vec![(TRIANGLE, 1.0), (TRIANGLE, 20.0)], None),
            ("a blank first", vec![(BLANK, -30.0), (TRIANGLE, 3.0)], None),
            (
                "a line under them",
                vec![(TRIANGLE, 1.0)],
                Some([-2.0, 14.0, 9.0, 1.0]),
            ),
        ];
        for (case, glyphs, line) in cases {
            let glyphs = glyphs.into_iter().map(|(blob, x)| glyph(blob, x, Some(0)));
            let lines = line.map(|line| [line]);
            let doc = stored_text_doc(glyphs.collect(), lines.as_ref().map(|l| l.as_slice()));
            let want = recorded(&doc, &stored_view()).unwrap();
            assert_near(ink(&doc, &stored_view()), want, case);
        }
        let doc = stored_text_doc(vec![rotated], None);
        let want = recorded(&doc, &stored_view()).unwrap();
        assert_near(ink(&doc, &stored_view()), want, "rotated");
    }

    #[test]
    fn the_left_edge_keeps_its_fraction_and_the_baseline_is_snapped() {
        let doc = stored_text_doc(vec![glyph(TRIANGLE, 0.25, Some(0))], None);
        assert_near(
            ink(&doc, &stored_view()),
            [1.25, 5.0, 5.25, 12.0],
            "one glyph",
        );
    }

    #[test]
    fn glyphs_behind_the_ellipsis_do_not_count() {
        let glyphs = vec![
            glyph(TRIANGLE, 0.0, Some(0)),
            glyph(TRIANGLE, 10.0, None),
            glyph(TRIANGLE, 90.0, Some(1)),
        ];
        let mut doc = stored_text_doc(glyphs, None);
        assert_near(
            ink(&doc, &stored_view()),
            [1.0, 5.0, 95.0, 12.0],
            "all shown",
        );
        let node = doc.nodes.get_mut(&NodeId::new("t1")).unwrap();
        node.text.as_mut().unwrap().auto_resize = TextAutoResize::Truncate;
        assert_near(
            ink(&doc, &stored_view()),
            [1.0, 5.0, 15.0, 12.0],
            "truncated",
        );
    }

    #[test]
    fn an_emoji_covers_its_placeholder_square() {
        let mut emoji = glyph(BLANK, 2.0, Some(0));
        emoji.emoji_code_points = vec![0x1f600];
        let doc = stored_text_doc(vec![emoji], None);
        assert_near(ink(&doc, &stored_view()), [2.0, 2.7, 12.0, 12.7], "emoji");
    }

    #[test]
    fn unknown_ink_leaves_the_layout_box() {
        let stored = stored_text_doc(vec![glyph(TRIANGLE, 1.0, Some(0))], None);
        assert!(ink(&stored, &stored_view()).is_some());
        assert_eq!(
            ink(&stored, &ResolvedView::default()),
            None,
            "computed layout"
        );

        for blob in [BLANK, UNREADABLE, 99] {
            let doc = stored_text_doc(vec![glyph(blob, 1.0, Some(0))], None);
            assert_eq!(ink(&doc, &stored_view()), None, "blob {blob}");
        }

        let mut underlined = stored;
        let node = underlined.nodes.get_mut(&NodeId::new("t1")).unwrap();
        node.text.as_mut().unwrap().default_style.decoration = TextDecoration::Underline;
        assert_eq!(
            ink(&underlined, &stored_view()),
            None,
            "computed decoration"
        );
    }
}
