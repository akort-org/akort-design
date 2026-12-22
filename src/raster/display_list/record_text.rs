use cosmic_text::skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    instance::{Location, LocationRef, Size as SkrifaSize},
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
};
use tiny_skia::{PathBuilder, Rect, Transform};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, DerivedTextGlyph, FontFaceData, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PositionedGlyph, PreservedFigData, ResolvedView, ShapedGlyphRun,
    ShapedText, TextAutoResize, TextData, TextDecoration, TextStyle, Transform2D, VariableValue,
};
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_skia};
use crate::raster::{
    TextPaintPlan, estimate_shaped_text_bytes, plan_text_paint, run_own_color,
    run_style_for_cluster, text_paint_diagnostics, utf16_offset_to_utf8,
};

use super::record_ctx::{CachedGlyphBlob, RecordContext, ResolvedPaintCmd};
use super::{PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint};

struct TextDraw<'n> {
    occ_id: &'n OccurrenceId,
    source_id: &'n NodeId,
    node: &'n NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
}

enum NodeTextPaint {
    Hidden,
    Solid(ColorRgba),
    Fills(Vec<ResolvedPaintCmd>),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_text_node(
    ctx: &mut RecordContext<'_>,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
) -> DesignResult<()> {
    let draw = TextDraw {
        occ_id,
        source_id,
        node,
        w,
        h,
        world_ts,
    };
    if saved_text_glyphs_valid(ctx, &draw)
        && (record_preserved_glyphs(ctx, &draw)? || record_prepared_glyphs(ctx, &draw)?)
    {
        return Ok(());
    }
    if node.kind == NodeKind::TextPath {
        ctx.emit_diag(
            "TextPathFallback",
            node.id.as_str(),
            "TextPath rendered using linear text fallback".to_owned(),
        )?;
    }
    if let Some(text) = &node.text {
        record_live_text(ctx, &draw, text)?;
    }
    Ok(())
}

fn saved_text_glyphs_valid(ctx: &RecordContext<'_>, draw: &TextDraw<'_>) -> bool {
    let node = draw.node;
    if let Some(prepared) = ctx.prepared {
        let invalidated = &prepared.invalidated_nodes;
        if invalidated.contains(&node.id)
            || invalidated.contains(draw.source_id)
            || invalidated.contains(&NodeId::new(draw.occ_id.as_str()))
            || node
                .source_id
                .as_ref()
                .is_some_and(|src| invalidated.contains(&NodeId::new(src.as_str())))
        {
            return false;
        }
    }
    !has_text_altering_binding(ctx.doc, ctx.resolved, draw.occ_id, draw.source_id, node)
}

fn push_fill(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    transform: Transform2D,
    fill: ResolvedPaintCmd,
) -> DesignResult<()> {
    ctx.builder.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform,
        node_size: [draw.w, draw.h],
        paint: fill.paint,
        blend_mode: fill.blend_mode,
        opacity: fill.opacity,
    })?;
    Ok(())
}

fn push_solid_fill(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    transform: Transform2D,
    color: ColorRgba,
) -> DesignResult<()> {
    if color.a > 0.0 {
        let solid = ResolvedPaintCmd {
            paint: ResolvedPaint::Solid(color),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        push_fill(ctx, draw, path, transform, solid)?;
    }
    Ok(())
}

fn push_node_space_path(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    path: PathId,
    run_color: Option<ColorRgba>,
    paint: &NodeTextPaint,
) -> DesignResult<()> {
    match (run_color, paint) {
        (Some(color), _) | (None, &NodeTextPaint::Solid(color)) => {
            push_solid_fill(ctx, draw, path, draw.world_ts, color)
        }
        (None, NodeTextPaint::Fills(fills)) => {
            for fill in fills {
                push_fill(ctx, draw, path, draw.world_ts, fill.clone())?;
            }
            Ok(())
        }
        (None, NodeTextPaint::Hidden) => Ok(()),
    }
}

fn push_rect_path(ctx: &mut RecordContext<'_>, rect: Rect) -> DesignResult<PathId> {
    ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&PathBuilder::from_rect(rect)))
}

/// Rounds an unrotated glyph baseline to a whole node-space pixel, as Figma does.
pub(crate) fn snap_baseline(y: f32) -> f32 {
    (y + 0.5).floor()
}

/// Fills one Y-up glyph path placed in node space by `glyph_ts`.
fn push_placed_glyph(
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

/// Reaches the first neighbour to the right on the same line, else the glyph's own right ink edge.
fn decoration_span(
    [x, y]: [f32; 2],
    neighbours: impl IntoIterator<Item = [f32; 2]>,
    ink_right: f32,
) -> f32 {
    neighbours
        .into_iter()
        .find(|[nx, ny]| (ny - y).abs() <= 1e-2 && *nx > x)
        .map_or(ink_right.max(0.0), |[nx, _]| nx - x)
}

fn decoration_rect(
    decoration: TextDecoration,
    font_size: f32,
    [x, baseline]: [f32; 2],
    span: f32,
) -> Option<Rect> {
    let y = match decoration {
        TextDecoration::Underline => baseline + font_size * 0.198_87,
        TextDecoration::Strikethrough => baseline - font_size * 0.327_42,
        TextDecoration::None => return None,
    };
    if span <= 0.0 {
        return None;
    }
    Rect::from_xywh(x, y, span, (font_size * 0.068_18).max(1.0))
}

fn record_live_text(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    text: &TextData,
) -> DesignResult<()> {
    let max_w = (draw.w > 0.0).then_some(draw.w);
    let max_h = (draw.h > 0.0).then_some(draw.h);
    let shaped = match ctx.cosmic_shaper {
        Some(cs) => cs.shape_text_with_budget(text, max_w, max_h, &ctx.budget)?,
        None => ctx.shaper.shape_text(text, max_w, max_h)?,
    };
    ctx.extend_diagnostics_dedup(&shaped.diagnostics, Some(draw.node.id.as_str()))?;
    let _shaped_res = if shaped.budget_guard.is_empty() {
        Some(
            ctx.budget
                .try_reserve(estimate_shaped_text_bytes(&shaped))?,
        )
    } else {
        None
    };
    let _ = record_shaped_text(ctx, draw, Some(text), &shaped)?;
    Ok(())
}

fn record_prepared_glyphs(ctx: &mut RecordContext<'_>, draw: &TextDraw<'_>) -> DesignResult<bool> {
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

fn record_shaped_text(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    text: Option<&TextData>,
    shaped: &ShapedText,
) -> DesignResult<bool> {
    let node = draw.node;
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let paint = resolve_node_text_paint(ctx, node)?;
    let mut glyphs: Vec<(&PositionedGlyph, f32, PathId)> = Vec::new();

    for run in &shaped.runs {
        if run.glyphs.is_empty() || run.font_size <= 0.0 {
            continue;
        }
        let outlined = match ctx.get_or_retain_font_face(&run.face_id)? {
            Some(face) => outline_run_glyphs(face, run),
            None => Err(format!(
                "font face `{}` unavailable for text rendering",
                run.face_id
            )),
        };
        let outlines = match outlined {
            Ok(outlines) => outlines,
            Err(message) => {
                ctx.emit_diag("TextFontUnavailable", node.id.as_str(), message)?;
                continue;
            }
        };
        for (glyph, outline) in run.glyphs.iter().zip(outlines) {
            if let Some(outline) = outline {
                let path = ctx.dedup_or_push_glyph_path(outline)?;
                glyphs.push((glyph, run.font_size, path));
            }
        }
    }

    for (idx, &(glyph, font_size, path)) in glyphs.iter().enumerate() {
        let run_style = text.and_then(|t| run_style_for_cluster(t, glyph.cluster as usize));
        let run_color = text.and_then(|t| run_own_color(doc, resolved, t, run_style));
        let baseline = snap_baseline(glyph.y);
        let glyph_ts =
            Transform::from_translate(glyph.x, baseline).pre_scale(font_size, -font_size);
        push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;

        let decoration = run_style
            .or_else(|| text.map(|t| &t.default_style))
            .map_or(TextDecoration::None, |s| s.decoration);
        // On a right-to-left line the glyph to the right is the previous one.
        let neighbours = [Some(idx + 1), idx.checked_sub(1)]
            .into_iter()
            .filter_map(|i| glyphs.get(i?).map(|(g, ..)| [g.x, g.y]));
        let ink_right = glyph_path_data(ctx, path)?.bounds[2] * font_size;
        let span = decoration_span([glyph.x, glyph.y], neighbours, ink_right);
        if let Some(rect) = decoration_rect(decoration, font_size, [glyph.x, baseline], span) {
            let path = push_rect_path(ctx, rect)?;
            push_node_space_path(ctx, draw, path, run_color, &paint)?;
        }
    }
    Ok(!glyphs.is_empty())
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

fn outline_run_glyphs(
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

fn resolve_node_text_paint(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
) -> DesignResult<NodeTextPaint> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    ctx.extend_diagnostics_dedup(&text_paint_diagnostics(doc, resolved, node), None)?;
    let layers = match plan_text_paint(doc, resolved, node) {
        TextPaintPlan::Hidden => return Ok(NodeTextPaint::Hidden),
        TextPaintPlan::Solid(color) => return Ok(NodeTextPaint::Solid(color)),
        TextPaintPlan::Layers(layers) => layers,
    };
    let mut fills = Vec::with_capacity(layers.len());
    for fill in layers {
        if let Some(resolved) = ctx.resolve_paint(fill, node.id.as_str())? {
            fills.push(resolved);
        }
    }
    Ok(NodeTextPaint::Fills(fills))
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

fn glyph_path_data<'c>(ctx: &'c RecordContext<'_>, path: PathId) -> DesignResult<&'c PathData> {
    ctx.builder.path(path).ok_or_else(|| {
        DesignError::Internal(format!("glyph path {} missing from display list", path.0))
    })
}

fn record_preserved_glyphs(ctx: &mut RecordContext<'_>, draw: &TextDraw<'_>) -> DesignResult<bool> {
    let doc = ctx.doc;
    let node = draw.node;
    let Some(preserved) = doc.preserved.as_deref() else {
        return Ok(false);
    };
    let sym_dt = if preserved.derived_symbol_text.is_empty() {
        None
    } else {
        let invalidated = ctx.preserved_invalidated_nodes();
        preserved
            .lookup_derived_symbol_text(doc, draw.occ_id, invalidated)
            .filter(|dt| {
                !dt.glyphs.is_empty()
                    && dt.effective_layout_size().is_none_or(|(ew, eh)| {
                        (ew - draw.w).abs() <= 1.5 && (eh - draw.h).abs() <= 1.5
                    })
            })
    };
    let (glyphs, glyph_blobs, truncation_start_index): (&[DerivedTextGlyph], &[u32], Option<u32>) =
        if let Some(sym_dt) = sym_dt {
            (sym_dt.glyphs.as_slice(), &[], sym_dt.truncation_start_index)
        } else {
            let Some(guid) = node
                .wire_guid
                .or_else(|| preserved.source_to_wire.get(&node.id).copied())
                .or_else(|| preserved.source_to_wire.get(draw.source_id).copied())
            else {
                return Ok(false);
            };
            let Some(snap) = preserved.derived_text.get(&guid) else {
                return Ok(false);
            };
            if snap.glyphs.is_empty() && snap.glyph_blobs.is_empty() {
                return Ok(false);
            }
            if let Some(saved) = preserved.saved_geometry.get(&guid)
                && saved.size_x.is_finite()
                && saved.size_y.is_finite()
                && saved.size_x > 0.0
                && saved.size_y > 0.0
                && ((saved.size_x - draw.w).abs() > 1.0 || (saved.size_y - draw.h).abs() > 1.0)
            {
                return Ok(false);
            }
            if !preserved_text_matches_baseline(doc, draw.source_id, node, &snap.glyphs) {
                return Ok(false);
            }
            (
                snap.glyphs.as_slice(),
                snap.glyph_blobs.as_slice(),
                snap.truncation_start_index,
            )
        };

    let paint = resolve_node_text_paint(ctx, node)?;
    let text = node.text.as_ref();
    let default_style = text.map(|t| &t.default_style);
    let snap_baselines = !glyphs
        .iter()
        .any(|g| g.rotation.is_finite() && g.rotation.abs() > 1e-5);
    let stop_on_ellipsis = truncation_start_index.is_some()
        || text.is_some_and(|t| t.auto_resize == TextAutoResize::Truncate);
    let mut drawn = 0_usize;

    for (idx, glyph) in glyphs.iter().enumerate() {
        if let Some(trunc_idx) = truncation_start_index
            && matches!(glyph.first_character, Some(fc) if fc >= trunc_idx)
        {
            continue;
        }
        let Some(path) = decode_glyph_blob(ctx, preserved, node, glyph.commands_blob)? else {
            continue;
        };
        let bounds = glyph_path_data(ctx, path)?.bounds;

        let has_pos = glyph.position_x.is_some() || glyph.position_y.is_some();
        let px = glyph.position_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let py = glyph.position_y.filter(|v| v.is_finite()).unwrap_or(0.0);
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
        let mut glyph_ts = Transform::from_translate(px, glyph_y);
        if rot_rad.abs() > 1e-5 {
            glyph_ts = glyph_ts.pre_rotate(-rot_rad.to_degrees());
        }
        if is_em_normalized {
            glyph_ts = glyph_ts.pre_scale(font_size, -font_size);
        }

        let run_style = text.and_then(|t| {
            let byte_idx = utf16_offset_to_utf8(&t.content, glyph.first_character? as usize);
            run_style_for_cluster(t, byte_idx)
        });
        let run_color = text.and_then(|t| run_own_color(doc, ctx.resolved, t, run_style));

        push_placed_glyph(ctx, draw, path, glyph_ts, run_color, &paint)?;

        if node.kind == NodeKind::Text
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
            }
        }
        drawn += 1;
        if stop_on_ellipsis && glyph.first_character.is_none() {
            break;
        }
    }

    if drawn == 0 {
        for &blob_idx in glyph_blobs {
            if let Some(path) = decode_glyph_blob(ctx, preserved, node, blob_idx)? {
                push_node_space_path(ctx, draw, path, None, &paint)?;
                drawn += 1;
            }
        }
    }
    Ok(drawn > 0)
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

fn lookup_raw_text_node<'a>(
    doc: &'a AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
) -> Option<&'a NodeRecord> {
    doc.nodes
        .get(source_id)
        .or_else(|| doc.nodes.get(&node.id))
        .or_else(|| {
            node.source_id.as_ref().and_then(|src| {
                doc.nodes
                    .values()
                    .find(|n| n.source_id.as_ref() == Some(src))
            })
        })
}

fn baseline_text_style_from_doc<'a>(
    doc: &'a AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<&'a TextStyle> {
    let find_in_doc = |style_ref: &str| -> Option<&'a TextStyle> {
        let style = doc
            .styles
            .get(style_ref)
            .or_else(|| doc.styles.values().find(|s| s.name == style_ref))?;
        style.text_style.as_ref()
    };
    ["text", "text_style", "textStyle", "style"]
        .into_iter()
        .find_map(|k| raw_node.style_refs.get(k).and_then(|r| find_in_doc(r)))
        .or_else(|| raw_node.style_refs.values().find_map(|r| find_in_doc(r)))
}

fn apply_text_style_overlay(base: &TextStyle, ts: &TextStyle) -> TextStyle {
    let mut out = base.clone();
    if !ts.font.family.is_empty() {
        out.font = ts.font.clone();
    }
    if ts.font_size.is_finite() && ts.font_size > 0.0 {
        out.font_size = ts.font_size;
    }
    out.line_height = ts.line_height;
    out.letter_spacing = ts.letter_spacing;
    out.text_case = ts.text_case;
    out.decoration = ts.decoration;
    if !ts.opentype_features.is_empty() {
        out.opentype_features = ts.opentype_features.clone();
    }
    out
}

fn expected_baseline_text_style(
    doc: &AkDesignDocument,
    raw_node: &NodeRecord,
) -> Option<TextStyle> {
    let raw_text = raw_node.text.as_ref()?;
    Some(match baseline_text_style_from_doc(doc, raw_node) {
        Some(doc_ts) => apply_text_style_overlay(&raw_text.default_style, doc_ts),
        None => raw_text.default_style.clone(),
    })
}

fn text_shaping_style_matches(a: &TextStyle, b: &TextStyle) -> bool {
    a.font.family.eq_ignore_ascii_case(&b.font.family)
        && a.font.style.eq_ignore_ascii_case(&b.font.style)
        && a.font.weight == b.font.weight
        && a.font.italic == b.font.italic
        && (a.font_size - b.font_size).abs() <= 1e-3
        && a.line_height == b.line_height
        && a.letter_spacing == b.letter_spacing
        && a.text_case == b.text_case
        && a.decoration == b.decoration
        && a.opentype_features == b.opentype_features
}

fn preserved_text_matches_baseline(
    doc: &AkDesignDocument,
    source_id: &NodeId,
    node: &NodeRecord,
    glyphs: &[DerivedTextGlyph],
) -> bool {
    let baseline_differs = lookup_raw_text_node(doc, source_id, node).is_some_and(|raw| {
        match (node.text.as_ref(), raw.text.as_ref()) {
            (Some(cur), Some(orig)) => text_layout_inputs_differ(doc, raw, cur, orig),
            (cur, orig) => cur.is_some() != orig.is_some(),
        }
    });
    let font_size_differs = node.kind == NodeKind::Text
        && node.text.as_ref().is_some_and(|cur| {
            cur.runs.is_empty()
                && glyphs.first().is_some_and(|g| {
                    g.font_size.is_finite()
                        && g.font_size > 0.0
                        && (g.font_size - cur.default_style.font_size).abs() > 1e-2
                })
        });
    !baseline_differs && !font_size_differs
}

fn text_layout_inputs_differ(
    doc: &AkDesignDocument,
    raw: &NodeRecord,
    cur: &TextData,
    orig: &TextData,
) -> bool {
    cur.content != orig.content
        || cur.align != orig.align
        || cur.align_vertical != orig.align_vertical
        || cur.auto_resize != orig.auto_resize
        || (cur.paragraph_spacing - orig.paragraph_spacing).abs() > 1e-3
        || (cur.paragraph_indent - orig.paragraph_indent).abs() > 1e-3
        || cur.list_style != orig.list_style
        || cur.max_lines != orig.max_lines
        || (!text_shaping_style_matches(&cur.default_style, &orig.default_style)
            && !expected_baseline_text_style(doc, raw)
                .is_some_and(|exp| text_shaping_style_matches(&cur.default_style, &exp)))
        || cur.runs.len() != orig.runs.len()
        || cur.runs.iter().zip(orig.runs.iter()).any(|(cr, or)| {
            cr.start != or.start
                || cr.end != or.end
                || !text_shaping_style_matches(&cr.style, &or.style)
        })
}

fn has_text_altering_binding_for_key(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_node: Option<&NodeRecord>,
    key: &OccurrenceId,
) -> bool {
    let raw_text = raw_node.and_then(|n| n.text.as_ref());
    let expected = || raw_node.and_then(|n| expected_baseline_text_style(doc, n));
    let value_alters = |prop: &str, val: &VariableValue| match prop {
        "text" | "text.content" | "characters" => {
            !matches!(val, VariableValue::String(s) if raw_text.is_some_and(|t| t.content == *s))
        }
        "text.font_size" | "font_size" | "fontSize" => {
            !matches!(val, VariableValue::Float(v) if v.is_finite()
                && expected().is_some_and(|s| (s.font_size - *v).abs() <= 1e-3))
        }
        _ => false,
    };
    let style_alters = |style: &TextStyle| match (raw_text, expected()) {
        (Some(text), Some(expected)) => {
            let materialized = apply_text_style_overlay(&text.default_style, style);
            !text_shaping_style_matches(&materialized, &expected)
        }
        _ => true,
    };
    let bindings = &resolved.bindings;
    bindings.node_values.get(key).is_some_and(|props| {
        props
            .iter()
            .any(|(prop, val)| value_alters(prop.as_str(), val))
    }) || bindings.resolved_styles.get(key).is_some_and(|styles| {
        styles
            .values()
            .any(|snap| snap.text_style.as_ref().is_some_and(style_alters))
    })
}

fn has_text_altering_binding(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    node: &NodeRecord,
) -> bool {
    if resolved.bindings.node_values.is_empty() && resolved.bindings.resolved_styles.is_empty() {
        return false;
    }
    let raw_node = lookup_raw_text_node(doc, source_id, node);
    let check = |k: &OccurrenceId| has_text_altering_binding_for_key(doc, resolved, raw_node, k);
    let prefix = occ_id.as_str().rsplit_once('/').map(|(prefix, _)| prefix);
    let own_ids = [
        Some(node.id.as_str()),
        Some(source_id.as_str()),
        node.source_id.as_ref().map(|src| src.as_str()),
    ];
    check(occ_id)
        || own_ids.into_iter().flatten().any(|id| {
            check(&OccurrenceId::new(id))
                || prefix.is_some_and(|p| check(&OccurrenceId::new(format!("{p}/{id}"))))
        })
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::super::record_ctx::RecordInputs;
    use super::*;
    use crate::ir::{DerivedTextData, RawBlobRef, WireGuid};
    use crate::limits::{DesignLimits, RequestMemoryBudget};
    use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
    use crate::traits::TextShaper;

    const GUID: WireGuid = WireGuid {
        session_id: 1,
        local_id: 2,
    };

    fn triangle_blob() -> RawBlobRef {
        let mut blob = Vec::new();
        for (cmd, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 0.5, 0.0), (2, 0.5, 0.7)] {
            blob.push(cmd);
            blob.extend_from_slice(&x.to_le_bytes());
            blob.extend_from_slice(&y.to_le_bytes());
        }
        blob.push(0);
        RawBlobRef {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
            ..RawBlobRef::default()
        }
    }

    fn glyph(x: f32, y: f32, font_size: f32, first: u32) -> DerivedTextGlyph {
        DerivedTextGlyph {
            commands_blob: 7,
            position_x: Some(x),
            position_y: Some(y),
            rotation: 0.0,
            font_size,
            first_character: Some(first),
        }
    }

    /// Records `text` at (10, 20) from saved `glyphs`, or by shaping it when there are none.
    fn record(text: &TextData, glyphs: Vec<DerivedTextGlyph>) -> Vec<(PathId, Transform2D)> {
        let mut preserved = PreservedFigData::default();
        preserved.extra_blobs.insert(7, triangle_blob());
        let derived = DerivedTextData {
            glyphs,
            ..DerivedTextData::default()
        };
        preserved.derived_text.insert(GUID, derived);
        let doc = AkDesignDocument {
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        };
        let node = NodeRecord {
            id: NodeId::new("t1"),
            kind: NodeKind::Text,
            wire_guid: Some(GUID),
            text: Some(text.clone()),
            ..NodeRecord::default()
        };
        let (shaper, resolved) = (CosmicTextShaper::new(), ResolvedView::default());
        let inputs = RecordInputs {
            doc: &doc,
            resolved: &resolved,
            shaper: &shaper,
            icons: &LucideIconResolver,
            prepared: None,
            cosmic_shaper: Some(&shaper),
            limits: DesignLimits::default(),
            budget: RequestMemoryBudget::new(64 * 1024 * 1024),
        };
        let mut ctx = RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap();
        let world_ts = Transform2D {
            m02: 10.0,
            m12: 20.0,
            ..Transform2D::identity()
        };
        let occ = OccurrenceId::new("t1");
        record_text_node(&mut ctx, &occ, &node.id, &node, 80.0, 60.0, world_ts).unwrap();
        let fill = |cmd: &PaintCmd| match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => Some((*path, *transform)),
            _ => None,
        };
        ctx.finish().commands.iter().filter_map(fill).collect()
    }

    #[test]
    fn preserved_glyphs_flip_y_snap_baseline_and_share_path_ids() {
        let text = TextData {
            content: "ll".to_owned(),
            ..TextData::default()
        };
        let recorded = record(
            &text,
            vec![glyph(1.0, 15.4, 14.0, 0), glyph(9.0, 15.4, 14.0, 1)],
        );
        let expected = |m02: f32| Transform2D {
            m00: 14.0,
            m02,
            m11: -14.0,
            m12: 35.0,
            ..Transform2D::identity()
        };
        assert_eq!(
            recorded,
            vec![(PathId(0), expected(11.0)), (PathId(0), expected(19.0))]
        );
    }

    #[test]
    fn shaped_glyphs_snap_baselines_and_match_their_saved_recording() {
        let mut text = TextData {
            content: "Ab\ncd".to_owned(),
            ..TextData::default()
        };
        text.default_style.font.family = "Inter".to_owned();
        text.default_style.font_size = 15.0;
        text.default_style.decoration = TextDecoration::Underline;

        let shaped = CosmicTextShaper::new()
            .shape_text(&text, Some(80.0), Some(60.0))
            .unwrap();
        let glyphs: Vec<&PositionedGlyph> = shaped.runs.iter().flat_map(|r| &r.glyphs).collect();
        assert!(glyphs.iter().any(|g| g.y.fract() != 0.0), "nothing to snap");
        let saved = glyphs.iter().map(|g| glyph(g.x, g.y, 15.0, g.cluster));

        // Decoration rects carry the plain node transform, glyphs the em scale.
        let glyph_ts = |fills: Vec<(PathId, Transform2D)>| -> Vec<Transform2D> {
            let ts = fills.into_iter().map(|(_, ts)| ts);
            ts.filter(|ts| ts.m11 < 0.0).collect()
        };
        let direct = record(&text, Vec::new());
        assert_eq!(direct.len(), 8, "four glyphs, each with its underline");
        let direct = glyph_ts(direct);
        assert!(direct.iter().all(|ts| ts.m12.fract() == 0.0), "{direct:?}");
        assert_eq!(direct, glyph_ts(record(&text, saved.collect())));
    }
}
