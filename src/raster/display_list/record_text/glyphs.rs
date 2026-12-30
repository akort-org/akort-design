use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::{Location, LocationRef, Size as SkrifaSize},
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
};
use tiny_skia::{PathBuilder, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, CapabilityDiagnostic, ColorRgba, DecorationRect,
    DerivedSymbolText, DerivedTextData, DerivedTextGlyph, EmojiSource, FontFaceData, NodeKind,
    NodeRecord, OccurrenceId, PreservedFigData, ResolvedView, ShapedGlyphRun, StoredStyleColor,
    TextData, WireGuid,
};
use crate::limits::MemoryReservation;
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_skia};
use crate::raster::{
    estimate_shaped_text_bytes, own_text_style_color, run_own_color, run_style_for_cluster,
    utf16_offset_to_utf8,
};
use crate::text_icons::emoji::{
    EmojiRaster, FIGMA_EMOJI_FAMILY, is_figma_emoji_family, rasterize_emoji,
};

use super::super::record_ctx::{CachedGlyphBlob, RecordContext};
use super::super::{PaintCmd, PathData, PathId};
use super::decorations::{
    DecorationLayers, StyledGlyph, collect_stored_decorations, decoration_rect, decoration_span,
    report_undrawn_line, snap_baseline,
};
use super::{
    NodeTextPaint, TextDraw, content_differs_from_source, preserved_text_matches_baseline,
    push_node_space_path, record_shaped_text, resolve_node_text_paint,
};

/// Em-space bounds of the square Figma stores as the outline of every emoji.
pub(super) const FIGMA_EMOJI_BOUNDS: [f32; 4] = [0.0, -0.07, 1.0, 0.93];

/// What a readable glyph blob draws.
#[derive(Clone, Copy)]
enum StoredOutline {
    Ink(PathId),
    Blank,
}

/// Emoji of one text node by code points and target size in pixels, as float bits.
pub(super) type EmojiCache<'g> = BTreeMap<(&'g [u32], u32), EmojiRaster>;

/// Fills one Y-up glyph path placed in node space by `glyph_ts`.
pub(super) fn push_placed_glyph(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    glyph_ts: Transform,
    run_color: Option<ColorRgba>,
    paint: &NodeTextPaint,
) -> DesignResult<()> {
    if let Some(outline) = draw.outline {
        outline.add(ctx, path, glyph_ts)?;
    }
    if !draw.is_painted {
        return Ok(());
    }
    if let (None, NodeTextPaint::Fills(_, Some(combined))) = (run_color, paint) {
        return combined.add(ctx, path, glyph_ts);
    }
    // Figma adds up a glyph's place in the coordinates of its text, in f32, before anything else moves it.
    let baked = glyph_path_data(ctx, path)?
        .to_tiny_skia_path()
        .and_then(|p| p.transform(glyph_ts));
    let Some(baked) = baked else {
        return Ok(());
    };
    let baked = ctx
        .builder
        .push_path(PathData::from_tiny_skia_path(&baked))?;
    let draw = &TextDraw {
        outline: None,
        ..*draw
    };
    push_node_space_path(ctx, draw, baked, run_color, paint)
}

pub(super) fn record_prepared_glyphs(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
) -> DesignResult<bool> {
    let Some(prepared) = ctx.prepared else {
        return Ok(false);
    };
    let (node, occ_id) = (draw.node, draw.occ_id);
    let direct_occ = OccurrenceId::new(node.id.as_str());
    let source_occ = (crate::ir::split_scoped_id(node.id.as_str()).is_none())
        .then(|| node.source_id.as_ref().map(OccurrenceId::from_source))
        .flatten();
    let lookup = |key: &OccurrenceId| {
        prepared
            .geometries
            .get(key)
            .filter(|g| g.node_id == *occ_id || g.node_id == *key)
    };
    let Some(geom) = lookup(occ_id)
        .or_else(|| lookup(&direct_occ))
        .or_else(|| source_occ.as_ref().and_then(lookup))
    else {
        return Ok(false);
    };
    if node.kind == NodeKind::Text
        && ((geom.layout.width - draw.w).abs() > 1e-2 || (geom.layout.height - draw.h).abs() > 1e-2)
    {
        return Ok(false);
    }
    let Some(shaped) = geom.derived_text.as_ref() else {
        return Ok(false);
    };
    if shaped.runs.iter().all(|r| r.glyphs.is_empty()) {
        return Ok(false);
    }
    if node.kind == NodeKind::Text
        && let Some(text) = &node.text
        && text.runs.is_empty()
        && let Some(first) = shaped.runs.first()
    {
        let style = &text.default_style;
        if (first.font_size - style.font_size).abs() > 1e-3
            || !first.font_family.eq_ignore_ascii_case(&style.font.family)
            || first.font_weight != style.font.weight
            || first.font_italic != style.font.italic
        {
            return Ok(false);
        }
    }
    let _derived_res = if prepared.budget_guard.is_empty() && shaped.budget_guard.is_empty() {
        Some(ctx.budget.try_reserve(estimate_shaped_text_bytes(shaped))?)
    } else {
        None
    };
    let mut diagnostics = shaped.diagnostics.clone();
    if let Some(text) = node.text.as_ref()
        && !super::shaped::shaped_has_non_emoji_missing(shaped, text)
    {
        diagnostics.retain(|diag| diag.code != super::MISSING_GLYPH);
    }
    ctx.extend_diagnostics_dedup(&diagnostics, Some(node.id.as_str()))?;
    record_shaped_text(ctx, draw, node.text.as_ref(), shaped)
}

/// Glyph outlines of one font instance in Y-up em units, the form Figma stores in glyph blobs.
pub(crate) struct EmOutlines<'f> {
    outlines: OutlineGlyphCollection<'f>,
    font: FontRef<'f>,
    location: Location,
    units_per_em: f32,
}

impl<'f> EmOutlines<'f> {
    pub(crate) fn new(font: &FontRef<'f>, weight: u16, font_size: f32) -> Self {
        let metrics = font.metrics(SkrifaSize::unscaled(), LocationRef::default());
        Self {
            outlines: font.outline_glyphs(),
            font: font.clone(),
            location: font.axes().location([
                (Tag::new(b"wght"), f32::from(weight)),
                (Tag::new(b"opsz"), font_size),
            ]),
            units_per_em: f32::from(metrics.units_per_em.max(1)),
        }
    }

    /// How far the font moves on after the glyph, without kerning or letter spacing.
    pub(crate) fn advance(&self, glyph_id: u16) -> Option<f32> {
        let metrics = self
            .font
            .glyph_metrics(SkrifaSize::unscaled(), &self.location);
        let advance = metrics.advance_width(GlyphId::from(glyph_id))?;
        Some(advance / self.units_per_em)
    }

    /// The advance of the space in this font.
    pub(crate) fn space_advance(&self) -> Option<f32> {
        let glyph = self.font.charmap().map(' ')?;
        self.advance(u16::try_from(glyph.to_u32()).ok()?)
    }

    pub(crate) fn draw(&self, glyph_id: u16, pen: &mut impl OutlinePen) -> bool {
        // skrifa rounds points to 1/64 px, so draw at one px per font unit and divide.
        let size = SkrifaSize::new(self.units_per_em);
        let mut pen = EmPen {
            inner: pen,
            units_per_em: self.units_per_em,
        };
        self.outlines
            .get(GlyphId::from(glyph_id))
            .is_some_and(|outline| {
                outline
                    .draw(DrawSettings::unhinted(size, &self.location), &mut pen)
                    .is_ok()
            })
    }
}

pub(super) fn outline_run_glyphs(
    face: &FontFaceData,
    run: &ShapedGlyphRun,
) -> Result<Vec<Option<PathData>>, String> {
    let _span = crate::perf::span(crate::perf::Stage::GlyphOutline);
    let face_index = if face.face_index != 0 {
        face.face_index
    } else {
        run.face_index
    };
    let font_ref = FontRef::from_index(face.bytes.as_slice(), face_index).map_err(|_| {
        format!(
            "failed to parse font face `{}` (index {face_index}) for text rendering",
            run.face_id
        )
    })?;
    let outlines = EmOutlines::new(&font_ref, run.font_weight, run.font_size);
    Ok(run
        .glyphs
        .iter()
        .map(|glyph| {
            let mut pen = SkiaOutlinePen(PathBuilder::new());
            if !outlines.draw(glyph.glyph_id, &mut pen) {
                return None;
            }
            pen.0.finish().map(|p| PathData::from_tiny_skia_path(&p))
        })
        .collect())
}

/// The stored glyphs that show. A truncated text ends at its ellipsis, a glyph that stands for no character: the last one
/// before `cut`, or else the first of all. The mark of a list item stands for no character either.
pub(super) fn shown_glyphs(
    glyphs: &[DerivedTextGlyph],
    truncated: bool,
    cut: Option<u32>,
) -> &[DerivedTextGlyph] {
    let is_sign = |at: &usize| glyphs.get(*at).is_some_and(|g| g.first_character.is_none());
    let stated = cut.and_then(|cut| (cut as usize).checked_sub(1));
    let ellipsis = || {
        let first = || glyphs.iter().position(|g| g.first_character.is_none());
        stated.filter(is_sign).or_else(first)
    };
    match truncated.then(ellipsis).flatten() {
        Some(last) => &glyphs[..=last],
        None => glyphs,
    }
}

/// `None` for a blob that cannot be read, which is reported.
fn decode_glyph_blob(
    ctx: &mut RecordContext<'_>,
    preserved: &PreservedFigData,
    node: &NodeRecord,
    blob_idx: u32,
) -> DesignResult<Option<StoredOutline>> {
    match ctx.decode_and_cache_glyph_blob(preserved, blob_idx)? {
        CachedGlyphBlob::Path(path) => Ok(Some(StoredOutline::Ink(path))),
        CachedGlyphBlob::Empty => Ok(Some(StoredOutline::Blank)),
        CachedGlyphBlob::Invalid => {
            ctx.emit_diag(
                "PreservedGlyphDecodeFallback",
                node.id.as_str(),
                format!("failed to decode preserved glyph path from blob {blob_idx}"),
            )?;
            Ok(None)
        }
    }
}

pub(super) fn glyph_path_data<'c>(
    ctx: &'c RecordContext<'_>,
    path: PathId,
) -> DesignResult<&'c PathData> {
    ctx.builder.path(path).ok_or_else(|| {
        DesignError::Internal(format!("glyph path {} missing from display list", path.0))
    })
}

/// An emoji keeps its own colors and takes only the opacity of the text paint.
pub(super) fn emoji_opacity(run_color: Option<ColorRgba>, paint: &NodeTextPaint) -> f32 {
    let opacity = match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => color.a,
        (None, NodeTextPaint::Fills(fills, _)) => {
            let see_through = fills.iter().map(|fill| {
                let alpha = fill.paint.constant_color().map_or(1.0, |color| color.a);
                1.0 - fill.opacity * alpha
            });
            1.0 - see_through.product::<f32>()
        }
        (None, NodeTextPaint::Hidden) => 0.0,
    };
    opacity.clamp(0.0, 1.0)
}

/// Fits the emoji into `[x, y, w, h]`, which `placed` maps into node space.
pub(super) fn push_emoji<'g>(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    cache: &mut EmojiCache<'g>,
    code_points: &'g [u32],
    [x, y, w, h]: [f32; 4],
    placed: Transform,
    opacity: f32,
) -> DesignResult<()> {
    let world = draw.world_ts;
    let scale = (world.m00 * world.m11 - world.m01 * world.m10).abs().sqrt();
    let target_px = w.max(h) * scale;
    let sequence = || -> String {
        let points = code_points.iter().map(|c| format!("U+{c:04X}"));
        points.collect::<Vec<_>>().join(" ")
    };
    if draw.outline.is_some() {
        let message = format!(
            "emoji `{}` has no outline, so no stroke or Boolean shows it",
            sequence()
        );
        ctx.emit_diag("EmojiOutlineUnavailable", draw.node.id.as_str(), message)?;
    }
    let visible = opacity > 0.0 && scale > 0.0;
    if !visible || !draw.is_painted {
        return Ok(());
    }
    let unavailable = |ctx: &mut RecordContext<'_>, reason: &str| {
        let message = format!("emoji `{}` was not drawn: {reason}", sequence());
        ctx.emit_diag("EmojiGlyphUnavailable", draw.node.id.as_str(), message)
    };
    if w <= 0.0 || h <= 0.0 || !target_px.is_finite() {
        return unavailable(ctx, "its placeholder outline has no usable area");
    }
    let raster = match cache.entry((code_points, target_px.to_bits())) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            ctx.builder.uses_emoji_fonts = true;
            entry.insert(rasterize_emoji(
                code_points,
                target_px,
                &ctx.emoji,
                ctx.font_dirs,
                &ctx.budget,
            )?)
        }
    };
    match raster {
        EmojiRaster::Image { image, family, .. } => {
            if !is_figma_emoji_family(family) {
                let message = match &ctx.emoji {
                    EmojiSource::FontFile(path) => format!(
                        "emoji drawn with '{family}' from `{}` (asked for that font file); Figma draws emoji with '{FIGMA_EMOJI_FAMILY}'",
                        path.display()
                    ),
                    other => format!(
                        "emoji drawn with '{family}' (asked for '{other}'); Figma draws emoji with '{FIGMA_EMOJI_FAMILY}'"
                    ),
                };
                ctx.push_diagnostic_dedup(CapabilityDiagnostic {
                    code: "EmojiFontNotFigma".to_owned(),
                    node_id: None,
                    message,
                })?;
            }
            let [image_w, image_h] = [image.width(), image.height()].map(|side| side as f32);
            let fit = (w / image_w).min(h / image_h);
            let node_size = [image_w * fit, image_h * fit];
            let fitted =
                placed.pre_translate(x + (w - node_size[0]) / 2.0, y + (h - node_size[1]) / 2.0);
            let transform = transform2d_to_skia(world).pre_concat(fitted);
            ctx.builder.push_cmd(PaintCmd::DrawInlineImage {
                image: image.clone(),
                transform: skia_to_transform2d(transform),
                node_size,
                blend_mode: BlendMode::Normal,
                opacity,
            })?;
            Ok(())
        }
        EmojiRaster::Unavailable(reason) => unavailable(ctx, reason),
    }
}

/// Glyphs saved in the file for one text; `decorations` is `None` when they have to be computed.
#[derive(Default)]
pub(super) struct SavedGlyphs<'a> {
    pub(super) glyphs: &'a [DerivedTextGlyph],
    pub(super) glyph_blobs: &'a [u32],
    pub(super) truncation_start_index: Option<u32>,
    pub(super) decorations: Option<&'a [DecorationRect]>,
    pub(super) style_overrides: Option<&'a BTreeMap<u32, StoredStyleColor>>,
    /// Figma laid the text out and drew nothing, so having no glyphs is complete.
    pub(super) is_blank_layout: bool,
}

impl<'a> SavedGlyphs<'a> {
    fn of_symbol(text: &'a DerivedSymbolText) -> Self {
        Self {
            glyphs: &text.glyphs,
            truncation_start_index: text.truncation_start_index,
            is_blank_layout: text.is_blank_layout,
            ..Self::default()
        }
    }

    fn of_record(text: &'a DerivedTextData) -> Self {
        Self {
            glyphs: &text.glyphs,
            glyph_blobs: &text.glyph_blobs,
            truncation_start_index: text.truncation_start_index,
            decorations: None,
            style_overrides: Some(&text.style_overrides),
            is_blank_layout: text.is_blank_layout,
        }
    }

    /// Whether nothing is known about what the text draws.
    fn is_unknown(&self) -> bool {
        self.glyphs.is_empty() && self.glyph_blobs.is_empty() && !self.is_blank_layout
    }
}

fn text_guid(preserved: &PreservedFigData, draw: &TextDraw<'_>) -> Option<WireGuid> {
    draw.node
        .wire_guid
        .or_else(|| preserved.source_to_wire.get(&draw.node.id).copied())
        .or_else(|| preserved.source_to_wire.get(draw.source_id).copied())
}

/// The enclosing instances from the outermost inwards, then `leaf`: the paths stored geometry is keyed by.
pub(in crate::raster::display_list) fn instance_trail(
    resolved: &ResolvedView,
    preserved: &PreservedFigData,
    occ_id: &OccurrenceId,
    leaf: WireGuid,
) -> Vec<WireGuid> {
    let mut trail = vec![leaf];
    let parent_of =
        |occ: &OccurrenceId| resolved.instances.get(occ).and_then(|o| o.parent.as_ref());
    let mut parent = parent_of(occ_id);
    while let Some(occ) = parent {
        if let Some(outer) = resolved.instances.get(occ)
            && outer.effective_node.kind == NodeKind::Instance
        {
            let guid = outer.effective_node.wire_guid;
            let by_id = || preserved.source_to_wire.get(&outer.source_node_id).copied();
            // No stored path can name an instance without a GUID, so nothing further out counts.
            let Some(guid) = guid.or_else(by_id) else {
                break;
            };
            trail.push(guid);
        }
        parent = parent_of(occ);
    }
    trail.reverse();
    trail
}

/// The glyphs that belong to a box from stored geometry, whatever the text looks like by now.
pub(super) fn stored_glyphs<'a>(
    doc: &'a AkDesignDocument,
    resolved: &ResolvedView,
    draw: &TextDraw<'_>,
    preserved: &'a PreservedFigData,
) -> Option<SavedGlyphs<'a>> {
    let leaf = text_guid(preserved, draw)?;
    let trail = instance_trail(resolved, preserved, draw.occ_id, leaf);
    let message = preserved.wire_store.render_only.as_ref();
    let table = message.map(|message| &message.render_facts().decorations);
    let rects_of = |path: &[WireGuid]| table.and_then(|t| Some(t.rects(t.get(path)?)));

    let nothing_invalidated = BTreeSet::new();
    let symbol = preserved.lookup_derived_symbol_text(doc, draw.occ_id, &nothing_invalidated);
    let in_instance = (0..trail.len() - 1).find_map(|start| rects_of(&trail[start..]));
    if symbol.is_some() || in_instance.is_some() {
        // An entry without glyphs means none are stored for this instance, so the master's do not apply.
        return Some(SavedGlyphs {
            decorations: in_instance,
            style_overrides: preserved
                .derived_text
                .get(&leaf)
                .map(|dt| &dt.style_overrides),
            ..symbol.map(SavedGlyphs::of_symbol).unwrap_or_default()
        });
    }
    // The master's glyphs spell the master's text, which an override may have replaced.
    if trail.len() > 1 && content_differs_from_source(doc, draw.source_id, draw.node) {
        return None;
    }
    Some(SavedGlyphs {
        decorations: rects_of(&[leaf]),
        ..SavedGlyphs::of_record(preserved.derived_text.get(&leaf)?)
    })
}

/// Saved glyphs that still fit the size and content of a text whose box was computed.
fn matching_glyphs<'a>(
    ctx: &mut RecordContext<'a>,
    draw: &TextDraw<'_>,
    preserved: &'a PreservedFigData,
) -> Option<SavedGlyphs<'a>> {
    let doc = ctx.doc;
    if !preserved.derived_symbol_text.is_empty() {
        let invalidated = ctx.preserved_invalidated_nodes();
        let symbol = preserved
            .lookup_derived_symbol_text(doc, draw.occ_id, invalidated)
            .filter(|dt| {
                (!dt.glyphs.is_empty() || dt.is_blank_layout)
                    && dt.effective_layout_size().is_none_or(|(ew, eh)| {
                        (ew - draw.w).abs() <= 1.5 && (eh - draw.h).abs() <= 1.5
                    })
            });
        if let Some(symbol) = symbol {
            let style_overrides = text_guid(preserved, draw)
                .and_then(|guid| preserved.derived_text.get(&guid))
                .map(|dt| &dt.style_overrides);
            return Some(SavedGlyphs {
                style_overrides,
                ..SavedGlyphs::of_symbol(symbol)
            });
        }
    }
    let guid = text_guid(preserved, draw)?;
    let saved = SavedGlyphs::of_record(preserved.derived_text.get(&guid)?);
    let resized = preserved.saved_geometry.get(&guid).is_some_and(|size| {
        size.size_x.is_finite()
            && size.size_y.is_finite()
            && size.size_x > 0.0
            && size.size_y > 0.0
            && ((size.size_x - draw.w).abs() > 1.0 || (size.size_y - draw.h).abs() > 1.0)
    });
    let usable = !saved.is_unknown()
        && !resized
        && preserved_text_matches_baseline(doc, draw.source_id, draw.node, saved.glyphs);
    usable.then_some(saved)
}

pub(super) fn record_preserved_glyphs(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
) -> DesignResult<bool> {
    let doc = ctx.doc;
    let node = draw.node;
    let Some(preserved) = doc.preserved.as_deref() else {
        return Ok(false);
    };
    let saved = if draw.uses_stored {
        stored_glyphs(doc, ctx.resolved, draw, preserved)
    } else {
        matching_glyphs(ctx, draw, preserved)
    };
    let Some(saved) = saved else {
        return Ok(false);
    };
    if saved.is_unknown() {
        return Ok(false);
    }
    let SavedGlyphs {
        glyphs,
        glyph_blobs,
        truncation_start_index,
        decorations: stored_decorations,
        style_overrides,
        is_blank_layout: _,
    } = saved;
    let needs_styled_glyphs =
        stored_decorations.is_some_and(|rects| rects.iter().any(|rect| rect.style_id != 0));

    let paint = resolve_node_text_paint(ctx, node)?;
    let text = node.text.as_ref();
    let default_style = text.map(|t| &t.default_style);
    let snap_baselines = !glyphs
        .iter()
        .any(|g| g.rotation.is_finite() && g.rotation.abs() > 1e-5);
    let truncated =
        truncation_start_index.is_some() || text.is_some_and(|t| t.auto_resize.truncates());
    let glyphs = shown_glyphs(glyphs, truncated, truncation_start_index);
    let active_overrides = node.text_style_overrides.as_deref().or(style_overrides);
    let (marker_colors, _marker_colors_res) =
        resolve_marker_colors(ctx, text, glyphs, active_overrides)?;
    let mut missing_marker_styles = MissingMarkerStyles::default();
    enum PreparedGlyph<'g> {
        Emoji(&'g [u32], [f32; 4], Transform, f32),
        Placed(PathId, Transform, Option<ColorRgba>),
        NodePath(PathId),
    }

    let draw_cap = glyphs.len().max(glyph_blobs.len());
    let _draws_res = ctx
        .budget
        .try_reserve(draw_cap.saturating_mul(size_of::<PreparedGlyph<'_>>()))?;
    let mut draws = Vec::with_capacity(draw_cap);
    let mut drawn = 0_usize;
    let mut unreadable = false;
    let mut emoji_cache = EmojiCache::new();
    let mut styled_glyphs = Vec::new();
    let mut layers = DecorationLayers::default();
    let outline_span = (crate::perf::is_active()
        && if glyphs.is_empty() {
            glyph_blobs.iter().any(|&b| !ctx.has_cached_glyph_blob(b))
        } else {
            glyphs
                .iter()
                .any(|g| !ctx.has_cached_glyph_blob(g.commands_blob))
        })
    .then(|| crate::perf::span(crate::perf::Stage::GlyphOutline));

    for (idx, glyph) in glyphs.iter().enumerate() {
        let has_pos = glyph.position_x.is_some() || glyph.position_y.is_some();
        let px = glyph.position_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let py = glyph.position_y.filter(|v| v.is_finite()).unwrap_or(0.0);
        let run_style = text.and_then(|t| {
            let fc = glyph.first_character?;
            let byte_idx = utf16_offset_to_utf8(&t.content, fc as usize);
            run_style_for_cluster(t, byte_idx)
        });
        let run_color = match (glyph.first_character, glyph.style_id) {
            (Some(_), _) => text.and_then(|t| run_own_color(doc, ctx.resolved, t, run_style)),
            (None, Some(id)) if id != 0 => {
                match marker_colors.binary_search_by_key(&id, |&(s, _)| s) {
                    Ok(pos) => marker_colors[pos].1,
                    Err(_) => {
                        missing_marker_styles.record(id);
                        None
                    }
                }
            }
            _ => None,
        };

        if needs_styled_glyphs
            && glyph.first_character.is_some()
            && let Some(style) = run_style
        {
            let look = style.decoration_look;
            styled_glyphs.push(StyledGlyph {
                position: [px, py],
                decoration: style.decoration,
                line: (look.style, look.color.or(run_color)),
            });
        }

        let is_emoji = !glyph.emoji_code_points.is_empty();
        let outline = decode_glyph_blob(ctx, preserved, node, glyph.commands_blob)?;
        unreadable |= outline.is_none();
        let path = match outline {
            Some(StoredOutline::Ink(path)) => Some(path),
            Some(StoredOutline::Blank) | None => None,
        };
        let bounds = match path {
            Some(path) => glyph_path_data(ctx, path)?.bounds,
            None if is_emoji => FIGMA_EMOJI_BOUNDS,
            None => continue,
        };

        let rot_rad = Some(glyph.rotation)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let font_size = glyph.font_size;
        let max_abs = bounds.iter().fold(0.0_f32, |acc, v| acc.max(v.abs()));
        let is_em_normalized =
            has_pos && font_size.is_finite() && font_size > 0.0 && max_abs <= 4.0;
        let glyph_y = if is_em_normalized && snap_baselines {
            snap_baseline(py)
        } else {
            py
        };
        // Figma derived glyph blobs use em-normalized Y-UP font coordinates; negate rotation and flip Y for canvas Y-DOWN.
        let mut placed = Transform::from_translate(px, glyph_y);
        if rot_rad.abs() > 1e-5 {
            placed = placed.pre_rotate(-rot_rad.to_degrees());
        }

        if is_emoji {
            // The blob is only a placeholder square, so its bounds matter and its fill does not.
            let [x0, y0, x1, y1] = bounds;
            let quad = if is_em_normalized {
                [x0, -y1, x1 - x0, y1 - y0].map(|v| v * font_size)
            } else {
                [x0, y0, x1 - x0, y1 - y0]
            };
            let opacity = emoji_opacity(run_color, &paint);
            draws.push(PreparedGlyph::Emoji(
                glyph.emoji_code_points.as_slice(),
                quad,
                placed,
                opacity,
            ));
        } else if let Some(path) = path {
            let glyph_ts = if is_em_normalized {
                placed.pre_scale(font_size, -font_size)
            } else {
                placed
            };
            draws.push(PreparedGlyph::Placed(path, glyph_ts, run_color));
        }

        if stored_decorations.is_none()
            && node.kind == NodeKind::Text
            && (glyph.first_character.is_some() || glyph.style_id.is_none())
            && is_em_normalized
            && snap_baselines
            && (draw.outline.is_some() || !matches!(paint, NodeTextPaint::Hidden))
        {
            let next = glyphs.get(idx + 1).and_then(|ng| {
                let nx = ng.position_x.filter(|v| v.is_finite())?;
                let ny = ng.position_y.filter(|v| v.is_finite())?;
                Some([nx, ny])
            });
            let span = decoration_span([px, py], next, bounds[2] * font_size);
            if let Some(style) = run_style.or(default_style)
                && let Some(rect) = decoration_rect(style, font_size, [px, glyph_y], span)
            {
                report_undrawn_line(ctx, node, style)?;
                let look = style.decoration_look;
                layers.push(
                    style.decoration,
                    (look.style, look.color.or(run_color)),
                    rect,
                );
            }
        }
        drawn += 1;
    }

    // `glyph_blobs` repeats the blobs of `glyphs`, hidden ones included, so it only counts on its own.
    if glyphs.is_empty() {
        for &blob_idx in glyph_blobs {
            match decode_glyph_blob(ctx, preserved, node, blob_idx)? {
                Some(StoredOutline::Ink(path)) => {
                    draws.push(PreparedGlyph::NodePath(path));
                    drawn += 1;
                }
                Some(StoredOutline::Blank) => {}
                None => unreadable = true,
            }
        }
    }
    drop(outline_span);
    // Glyphs that are all blank are complete; only unreadable ones have to be shaped again.
    if drawn == 0 && unreadable {
        return Ok(false);
    }
    missing_marker_styles.emit(ctx, node.id.as_str())?;
    let layers = if let Some(rects) = stored_decorations {
        collect_stored_decorations(ctx, draw, rects, &styled_glyphs)?
    } else {
        if !layers.is_empty() && draw.uses_stored {
            ctx.emit_diag(
                "StoredDecorationsMissing",
                node.id.as_str(),
                "the file stores no decoration boxes for this text; they were computed".to_owned(),
            )?;
        }
        layers
    };
    layers.record_around(ctx, draw, &paint, |ctx| {
        for item in draws {
            match item {
                PreparedGlyph::Emoji(cp, quad, placed, opacity) => {
                    push_emoji(ctx, draw, &mut emoji_cache, cp, quad, placed, opacity)?;
                }
                PreparedGlyph::Placed(path, glyph_ts, run_color) => {
                    push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;
                }
                PreparedGlyph::NodePath(path) => {
                    push_node_space_path(ctx, draw, path, None, &paint)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(true)
}

struct EmPen<'p, P> {
    inner: &'p mut P,
    units_per_em: f32,
}

impl<P: OutlinePen> OutlinePen for EmPen<'_, P> {
    fn move_to(&mut self, x: f32, y: f32) {
        let em = self.units_per_em;
        self.inner.move_to(x / em, y / em);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let em = self.units_per_em;
        self.inner.line_to(x / em, y / em);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let em = self.units_per_em;
        self.inner.quad_to(cx0 / em, cy0 / em, x / em, y / em);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let em = self.units_per_em;
        self.inner
            .curve_to(cx0 / em, cy0 / em, cx1 / em, cy1 / em, x / em, y / em);
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

struct SkiaOutlinePen(PathBuilder);

impl OutlinePen for SkiaOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to(cx0, cy0, x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

type MarkerColors = Vec<(u32, Option<ColorRgba>)>;

#[derive(Default)]
struct MissingMarkerStyles {
    count: usize,
    samples: [u32; 8],
    sample_len: usize,
    more_ids: bool,
}

impl MissingMarkerStyles {
    fn record(&mut self, id: u32) {
        self.count += 1;
        if !self.samples[..self.sample_len].contains(&id) {
            if self.sample_len < self.samples.len() {
                self.samples[self.sample_len] = id;
                self.sample_len += 1;
            } else {
                self.more_ids = true;
            }
        }
    }

    fn emit(&self, ctx: &mut RecordContext<'_>, node_id: &str) -> DesignResult<()> {
        if self.count == 0 {
            return Ok(());
        }
        let message = if self.sample_len == 1 && !self.more_ids {
            let id = self.samples[0];
            if self.count == 1 {
                format!(
                    "text style {id} of a stored list marker is not in the override table; painted like the node"
                )
            } else {
                format!(
                    "text style {id} of {} stored list markers is not in the override table; painted like the node",
                    self.count
                )
            }
        } else {
            let mut ids = String::new();
            for (i, id) in self.samples[..self.sample_len].iter().enumerate() {
                if i > 0 {
                    ids.push_str(", ");
                }
                let _ = std::fmt::Write::write_fmt(&mut ids, format_args!("{id}"));
            }
            if self.more_ids {
                ids.push_str(", ...");
            }
            format!(
                "{} stored list markers reference text styles not in the override table (first: {ids}); painted like the node",
                self.count
            )
        };
        ctx.emit_diag("StoredListMarkerStyleMissing", node_id, message)
    }
}

/// Resolves `styleOverrideTable` paint overrides once per node when a stored marker uses one.
fn resolve_marker_colors(
    ctx: &RecordContext<'_>,
    text: Option<&TextData>,
    glyphs: &[DerivedTextGlyph],
    overrides: Option<&BTreeMap<u32, StoredStyleColor>>,
) -> DesignResult<(MarkerColors, MemoryReservation)> {
    let has_styled_marker = glyphs
        .iter()
        .any(|g| g.first_character.is_none() && g.style_id.is_some_and(|id| id != 0));
    let (Some(overrides), true) = (overrides, has_styled_marker) else {
        return Ok((Vec::new(), ctx.budget.try_reserve(0)?));
    };
    let bytes = overrides
        .len()
        .saturating_mul(size_of::<(u32, Option<ColorRgba>)>());
    let res = ctx.budget.try_reserve(bytes)?;
    let mut resolved = Vec::with_capacity(overrides.len());
    for (&id, style) in overrides {
        let color = text.and_then(|t| {
            own_text_style_color(
                ctx.doc,
                ctx.resolved,
                t,
                style.color,
                style.color_token.as_deref(),
            )
        });
        resolved.push((id, color));
    }
    Ok((resolved, res))
}

#[cfg(test)]
#[path = "glyphs_tests.rs"]
mod tests;
