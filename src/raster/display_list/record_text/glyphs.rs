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
    BlendMode, ColorRgba, DecorationRect, DerivedSymbolText, DerivedTextData, DerivedTextGlyph,
    FontFaceData, NodeKind, NodeRecord, OccurrenceId, PreservedFigData, ResolvedView,
    ShapedGlyphRun, TextAutoResize, TextDecoration, WireGuid,
};
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_skia};
use crate::raster::{
    estimate_shaped_text_bytes, run_own_color, run_style_for_cluster, utf16_offset_to_utf8,
};
use crate::text_icons::emoji::{EmojiRaster, rasterize_emoji};

use super::super::record_ctx::{CachedGlyphBlob, RecordContext};
use super::super::{PaintCmd, PathData, PathId, ResolvedPaint};
use super::decorations::{
    StyledGlyph, decoration_rect, decoration_span, record_stored_decorations, snap_baseline,
};
use super::{
    NodeTextPaint, TextDraw, content_differs_from_source, preserved_text_matches_baseline,
    push_node_space_path, push_rect_path, push_solid_fill, record_shaped_text,
    resolve_node_text_paint,
};

/// Em-space bounds of the square Figma stores as the outline of every emoji.
const FIGMA_EMOJI_BOUNDS: [f32; 4] = [0.0, -0.07, 1.0, 0.93];

/// Emoji of one text node by code points and target size in pixels, as float bits.
type EmojiCache<'g> = BTreeMap<(&'g [u32], u32), EmojiRaster>;

/// Fills one Y-up glyph path placed in node space by `glyph_ts`.
pub(super) fn push_placed_glyph(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    glyph_ts: Transform,
    run_color: Option<ColorRgba>,
    paint: &NodeTextPaint,
) -> DesignResult<()> {
    match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => {
            let world = transform2d_to_skia(draw.world_ts).pre_concat(glyph_ts);
            push_solid_fill(ctx, draw, path, skia_to_transform2d(world), color)
        }
        // Multi-fill and gradient paints sample node space, so the glyph is baked into it.
        (None, NodeTextPaint::Fills(_)) => {
            let baked = glyph_path_data(ctx, path)?
                .to_tiny_skia_path()
                .and_then(|p| p.transform(glyph_ts));
            if let Some(baked) = baked {
                let baked = ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&baked))?;
                push_node_space_path(ctx, draw, baked, None, paint)?;
            }
            Ok(())
        }
        (None, NodeTextPaint::Hidden) => Ok(()),
    }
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
    let source_occ = node.source_id.as_ref().map(OccurrenceId::from_source);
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
    ctx.extend_diagnostics_dedup(&shaped.diagnostics, Some(node.id.as_str()))?;
    record_shaped_text(ctx, draw, node.text.as_ref(), shaped)
}

/// Glyph outlines of one font instance in Y-up em units, the form Figma stores in glyph blobs.
pub(crate) struct EmOutlines<'f> {
    outlines: OutlineGlyphCollection<'f>,
    location: Location,
    units_per_em: f32,
}

impl<'f> EmOutlines<'f> {
    pub(crate) fn new(font: &FontRef<'f>, weight: u16, font_size: f32) -> Self {
        let metrics = font.metrics(SkrifaSize::unscaled(), LocationRef::default());
        Self {
            outlines: font.outline_glyphs(),
            location: font.axes().location([
                (Tag::new(b"wght"), f32::from(weight)),
                (Tag::new(b"opsz"), font_size),
            ]),
            units_per_em: f32::from(metrics.units_per_em.max(1)),
        }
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

fn decode_glyph_blob(
    ctx: &mut RecordContext<'_>,
    preserved: &PreservedFigData,
    node: &NodeRecord,
    blob_idx: u32,
) -> DesignResult<Option<PathId>> {
    match ctx.decode_and_cache_glyph_blob(preserved, blob_idx)? {
        CachedGlyphBlob::Path(path) => Ok(Some(path)),
        CachedGlyphBlob::Empty => Ok(None),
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
fn emoji_opacity(run_color: Option<ColorRgba>, paint: &NodeTextPaint) -> f32 {
    let opacity = match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => color.a,
        (None, NodeTextPaint::Fills(fills)) => {
            let see_through = fills.iter().map(|fill| match fill.paint {
                ResolvedPaint::Solid(color) => 1.0 - fill.opacity * color.a,
                _ => 1.0 - fill.opacity,
            });
            1.0 - see_through.product::<f32>()
        }
        (None, NodeTextPaint::Hidden) => 0.0,
    };
    opacity.clamp(0.0, 1.0)
}

/// Fits the emoji into `[x, y, w, h]`, which `placed` maps into node space.
fn push_emoji<'g>(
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
    let visible = opacity > 0.0 && scale > 0.0;
    if !visible {
        return Ok(());
    }
    let unavailable = |ctx: &mut RecordContext<'_>, reason: &str| {
        let sequence: Vec<String> = code_points.iter().map(|c| format!("U+{c:04X}")).collect();
        let message = format!("emoji `{}` was not drawn: {reason}", sequence.join(" "));
        ctx.emit_diag("EmojiGlyphUnavailable", draw.node.id.as_str(), message)
    };
    if w <= 0.0 || h <= 0.0 || !target_px.is_finite() {
        return unavailable(ctx, "its placeholder outline has no usable area");
    }
    let raster = match cache.entry((code_points, target_px.to_bits())) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(rasterize_emoji(code_points, target_px, &ctx.budget)?),
    };
    match raster {
        EmojiRaster::Image { image, .. } => {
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
struct SavedGlyphs<'a> {
    glyphs: &'a [DerivedTextGlyph],
    glyph_blobs: &'a [u32],
    truncation_start_index: Option<u32>,
    decorations: Option<&'a [DecorationRect]>,
}

impl<'a> SavedGlyphs<'a> {
    fn of_symbol(text: &'a DerivedSymbolText) -> Self {
        Self {
            glyphs: &text.glyphs,
            truncation_start_index: text.truncation_start_index,
            ..Self::default()
        }
    }

    fn of_record(text: &'a DerivedTextData) -> Self {
        Self {
            glyphs: &text.glyphs,
            glyph_blobs: &text.glyph_blobs,
            truncation_start_index: text.truncation_start_index,
            decorations: None,
        }
    }

    fn is_empty(&self) -> bool {
        self.glyphs.is_empty() && self.glyph_blobs.is_empty()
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
fn stored_glyphs<'a>(
    ctx: &RecordContext<'a>,
    draw: &TextDraw<'_>,
    preserved: &'a PreservedFigData,
) -> Option<SavedGlyphs<'a>> {
    let leaf = text_guid(preserved, draw)?;
    let trail = instance_trail(ctx.resolved, preserved, draw.occ_id, leaf);
    let message = preserved.wire_store.render_only.as_ref();
    let table = message.map(|message| &message.render_facts().decorations);
    let rects_of = |path: &[WireGuid]| table.and_then(|t| Some(t.rects(t.get(path)?)));

    let nothing_invalidated = BTreeSet::new();
    let symbol = preserved.lookup_derived_symbol_text(ctx.doc, draw.occ_id, &nothing_invalidated);
    let in_instance = (0..trail.len() - 1).find_map(|start| rects_of(&trail[start..]));
    if symbol.is_some() || in_instance.is_some() {
        // An entry without glyphs means none are stored for this instance, so the master's do not apply.
        return Some(SavedGlyphs {
            decorations: in_instance,
            ..symbol.map(SavedGlyphs::of_symbol).unwrap_or_default()
        });
    }
    // The master's glyphs spell the master's text, which an override may have replaced.
    if trail.len() > 1 && content_differs_from_source(ctx.doc, draw.source_id, draw.node) {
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
                !dt.glyphs.is_empty()
                    && dt.effective_layout_size().is_none_or(|(ew, eh)| {
                        (ew - draw.w).abs() <= 1.5 && (eh - draw.h).abs() <= 1.5
                    })
            });
        if let Some(symbol) = symbol {
            return Some(SavedGlyphs::of_symbol(symbol));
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
    let usable = !saved.is_empty()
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
        stored_glyphs(ctx, draw, preserved)
    } else {
        matching_glyphs(ctx, draw, preserved)
    };
    let Some(saved) = saved else {
        return Ok(false);
    };
    if saved.is_empty() {
        return Ok(false);
    }
    let SavedGlyphs {
        glyphs,
        glyph_blobs,
        truncation_start_index,
        decorations: stored_decorations,
    } = saved;
    let needs_styled_glyphs =
        stored_decorations.is_some_and(|rects| rects.iter().any(|rect| rect.style_id != 0));

    let paint = resolve_node_text_paint(ctx, node)?;
    let text = node.text.as_ref();
    let default_style = text.map(|t| &t.default_style);
    let snap_baselines = !glyphs
        .iter()
        .any(|g| g.rotation.is_finite() && g.rotation.abs() > 1e-5);
    let stop_on_ellipsis = truncation_start_index.is_some()
        || text.is_some_and(|t| t.auto_resize == TextAutoResize::Truncate);
    let mut drawn = 0_usize;
    let mut emoji_cache = EmojiCache::new();
    let mut styled_glyphs = Vec::new();
    let mut computed_decoration = false;

    for (idx, glyph) in glyphs.iter().enumerate() {
        if let Some(trunc_idx) = truncation_start_index
            && matches!(glyph.first_character, Some(fc) if fc >= trunc_idx)
        {
            continue;
        }
        let has_pos = glyph.position_x.is_some() || glyph.position_y.is_some();
        let px = glyph.position_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let py = glyph.position_y.filter(|v| v.is_finite()).unwrap_or(0.0);
        let run_style = text.and_then(|t| {
            let byte_idx = utf16_offset_to_utf8(&t.content, glyph.first_character? as usize);
            run_style_for_cluster(t, byte_idx)
        });
        let run_color = text.and_then(|t| run_own_color(doc, ctx.resolved, t, run_style));

        if needs_styled_glyphs && run_style.is_some() {
            styled_glyphs.push(StyledGlyph {
                position: [px, py],
                color: run_color,
            });
        }

        let is_emoji = !glyph.emoji_code_points.is_empty();
        let path = decode_glyph_blob(ctx, preserved, node, glyph.commands_blob)?;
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
            let code_points = glyph.emoji_code_points.as_slice();
            push_emoji(
                ctx,
                draw,
                &mut emoji_cache,
                code_points,
                quad,
                placed,
                opacity,
            )?;
        } else if let Some(path) = path {
            let glyph_ts = if is_em_normalized {
                placed.pre_scale(font_size, -font_size)
            } else {
                placed
            };
            push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;
        }

        if stored_decorations.is_none()
            && node.kind == NodeKind::Text
            && is_em_normalized
            && snap_baselines
            && !matches!(paint, NodeTextPaint::Hidden)
        {
            let deco = run_style
                .or(default_style)
                .map_or(TextDecoration::None, |s| s.decoration);
            let next = glyphs.get(idx + 1).and_then(|ng| {
                let nx = ng.position_x.filter(|v| v.is_finite())?;
                let ny = ng.position_y.filter(|v| v.is_finite())?;
                Some([nx, ny])
            });
            let span = decoration_span([px, py], next, bounds[2] * font_size);
            if let Some(rect) = decoration_rect(deco, font_size, [px, glyph_y], span) {
                let deco_path = push_rect_path(ctx, rect)?;
                push_node_space_path(ctx, draw, deco_path, run_color, &paint)?;
                computed_decoration = true;
            }
        }
        drawn += 1;
        if stop_on_ellipsis && glyph.first_character.is_none() {
            break;
        }
    }

    if drawn == 0 {
        let is_placeholder = |blob_idx: u32| {
            let mut emoji = glyphs.iter().filter(|g| !g.emoji_code_points.is_empty());
            emoji.any(|g| g.commands_blob == blob_idx)
        };
        for &blob_idx in glyph_blobs.iter().filter(|idx| !is_placeholder(**idx)) {
            if let Some(path) = decode_glyph_blob(ctx, preserved, node, blob_idx)? {
                push_node_space_path(ctx, draw, path, None, &paint)?;
                drawn += 1;
            }
        }
    }
    if drawn == 0 {
        return Ok(false);
    }
    if let Some(rects) = stored_decorations {
        record_stored_decorations(ctx, draw, rects, &styled_glyphs, &paint)?;
    } else if draw.uses_stored && computed_decoration {
        ctx.emit_diag(
            "StoredDecorationsMissing",
            node.id.as_str(),
            "the file stores no decoration boxes for this text; they were computed".to_owned(),
        )?;
    }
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
