use tiny_skia::{
    FillRule, LineCap, LineJoin, Path, PathSegment, Stroke as SkiaStroke, StrokeDash, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CornerRadii, NodeId, NodeKind, NodeRecord, OccurrenceId, PreservedFigData,
    Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, Transform2D, UnpaintedStrokeStyle,
    VectorData, WireGuid,
};
use crate::kiwi::KiwiValue;
use crate::kiwi::convert::{
    DecodedVectorNetwork, decode_vector_network_blob_with_budget,
    match_preserved_stroke_geometry_with_reader, non_vector_baked_stroke_matches_wire_with_reader,
    resolve_preserved_blob_payload,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::corner_radii::radii_arr;
use crate::raster::corner_radii::stays_smooth;
use crate::raster::geometry::{
    DecodedGlyphBlob, build_vector_path_checked, circle_radius, decode_glyph_blob_path,
    is_thin_shape, scale_vector_path_for_node, thin_shape_stroke, vector_scale_transform,
};
use crate::raster::paint::{build_arrow_caps_path_budgeted, dash_and_stroke_budgeted};
use crate::raster::vector_outline::{mixes_caps_or_joins, straddling, stroke_with_vertex_styles};
use crate::raster::{fill_rule_from_str, resolve_fill_rule};

use super::record_ctx::RecordContext;
use super::record_text::glyphs::instance_trail;
use super::{PaintCmd, PathData, PathFillRule, PathId, PathVerb, StrokeSpec};
use rounded_ring::{
    SolidRing, build_per_side_stroke_path, dashed_centerline, has_distinct_per_side_weights,
    is_round,
};

mod arrow_caps;
mod rounded_ring;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrokeAlignClip {
    None,
    Inside,
    Outside,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExpandedStroke {
    pub(crate) stroke_path: PathData,
    pub(crate) fill_rule: PathFillRule,
    pub(crate) align_clip: StrokeAlignClip,
    pub(crate) arrow_caps_path: Option<PathData>,
}

impl ExpandedStroke {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let ap = &self.arrow_caps_path;
        let a = ap.as_ref().map_or(0, PathData::estimated_bytes);
        std::mem::size_of::<Self>()
            .saturating_add(self.stroke_path.estimated_bytes())
            .saturating_add(a)
    }
}

#[derive(Debug, Default)]
pub(crate) struct PreparedNodeStrokes {
    baked_paths: Option<Vec<(PathId, PathFillRule)>>,
    vector_stroke_path: Option<(PathId, bool)>,
    /// A closed vector whose aligned baked stroke has no fill geometry to be clipped to.
    closed_without_fill: bool,
    thin_shape: bool,
}

impl PreparedNodeStrokes {
    pub(crate) fn has_geometry(&self) -> bool {
        self.baked_paths.is_some() || self.vector_stroke_path.is_some() || self.thin_shape
    }
}

pub(crate) fn prepare_node_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    w: f32,
    h: f32,
) -> DesignResult<PreparedNodeStrokes> {
    let derived = prepare_derived_outlines(ctx, node, occ_id, source_id, (w, h))?;
    let mut prepared = match (derived, node.vector.as_ref()) {
        (Some(derived), _) => derived,
        (None, Some(vd)) => prepare_stored_strokes(ctx, node, vd, source_id, w, h)?,
        (None, None) => PreparedNodeStrokes::default(),
    };
    prepared.thin_shape = is_thin_shape(node);
    Ok(prepared)
}

fn has_visible_stroke(node: &NodeRecord, f: impl Fn(&Stroke) -> bool) -> bool {
    node.strokes
        .iter()
        .any(|s| s.paint.visible && s.paint.opacity > 0.0 && f(s))
}

/// Whether the file's own outline draws the strokes of `node`: dashes, and solid strokes around smooth corners.
fn takes_stored_outline(node: &NodeRecord, w: f32, h: f32) -> bool {
    let is_smooth = is_rect_like_kind(node.kind)
        && stays_smooth([w, h], node.corner_radii, node.corner_smoothing);
    has_visible_stroke(node, |s| {
        let is_solid = s.weight > 0.0 && per_side_weights(node, s).is_none();
        !s.dash_pattern.is_empty() || (is_smooth && is_solid)
    })
}

/// The side weights of a stroke that has no single one.
fn per_side_weights(node: &NodeRecord, stroke: &Stroke) -> Option<StrokeWeights> {
    let differ = |sw: &StrokeWeights| has_distinct_per_side_weights(*sw, stroke.weight);
    let weights = node.stroke_weights.filter(|_| is_rect_like_kind(node.kind));
    weights.filter(differ)
}

/// The outlines an instance stores for the stroke of a layer inside it, at the size it has there; `None` computes one.
fn prepare_derived_outlines(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    occ_id: &OccurrenceId,
    source_id: &NodeId,
    (w, h): (f32, f32),
) -> DesignResult<Option<PreparedNodeStrokes>> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    if !takes_stored_outline(node, w, h) || !resolved.stored_geometry.contains(occ_id) {
        return Ok(None);
    }
    let Some(preserved) = doc.preserved.as_deref() else {
        return Ok(None);
    };
    let Some(message) = &preserved.wire_store.render_only else {
        return Ok(None);
    };
    let Some(leaf) = wire_guid_of(preserved, node, Some(source_id)) else {
        return Ok(None);
    };
    let trail = instance_trail(resolved, preserved, occ_id, leaf);
    if trail.len() < 2 {
        return Ok(None);
    }
    let facts = message.render_facts();
    let strokes = &facts.derived_strokes;
    let size_at = |path: &[WireGuid]| facts.boxes.lookup(path).0;
    let row = (0..trail.len() - 1).find_map(|start| {
        let path = &trail[start..];
        strokes.get(path).map(|run| (start, strokes.outlines(run)))
    });
    // An instance further out may resize or scale the layer without storing its outline again.
    let current = row.filter(|&(start, _)| {
        facts.boxes.scale_of(&trail[..start]) == 1.0 && size_at(&trail[start..]) == size_at(&trail)
    });
    let Some((_, outlines)) = current else {
        let resized = !near(w, node.width) || !near(h, node.height);
        let is_dashed = has_visible_stroke(node, |s| !s.dash_pattern.is_empty());
        if resized && is_dashed && node.kind != NodeKind::Vector {
            let msg = "the file stores no stroke outline for this resized dashed layer; its dashes are computed";
            let id = node.id.as_str();
            ctx.emit_diag("DerivedStrokeGeometryMissing", id, msg.to_owned())?;
        }
        return Ok(None);
    };
    let _ = ctx.ensure_wire_reader()?;
    let mut paths = Vec::with_capacity(outlines.len());
    for outline in outlines {
        match decode_outline_blob(ctx, preserved, node, outline.commands_blob)? {
            DecodedGlyphBlob::Path(path) => {
                let rule = if outline.even_odd {
                    PathFillRule::EvenOdd
                } else {
                    PathFillRule::NonZero
                };
                paths.push((ctx.push_skia_path(&path)?, rule));
            }
            DecodedGlyphBlob::Empty => {}
            DecodedGlyphBlob::Invalid => return Ok(None),
        }
    }
    // Without an outline the stroke is known to cover nothing.
    let closed_without_fill = !paths.is_empty() && aligned_vector_is_closed(ctx, node)?;
    Ok(Some(PreparedNodeStrokes {
        baked_paths: Some(paths),
        closed_without_fill,
        ..PreparedNodeStrokes::default()
    }))
}

fn prepare_stored_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    vd: &VectorData,
    source_id: &NodeId,
    w: f32,
    h: f32,
) -> DesignResult<PreparedNodeStrokes> {
    let fill_rule = resolve_fill_rule(node);
    let is_vec = node.kind == NodeKind::Vector;

    // Tier 1: Re-stroke resized vectors from vectorNetworkBlob centerline so stroke.weight stays unscaled.
    if is_vec
        && let Some(ts) = vector_scale_transform(node, w, h)
        && has_visible_stroke(node, |s| s.weight > 0.0)
        && let Some(idx) = vd.network_blob_index
        && let Some(p) = decode_resized_vector_stroke_path(ctx, node, source_id, idx, (w, h), ts)?
    {
        return push_vector_stroke(ctx, &p);
    }

    let doc = ctx.doc;
    let stored_at_own_size =
        !is_vec && takes_stored_outline(node, w, h) && near(w, node.width) && near(h, node.height);

    // Tier 2, render-only: a shape drawn from its stored outline keeps that as blobs, without path strings.
    let blobs_fit = if vd.stroke_geometry_blobs.is_empty() {
        false
    } else if is_vec {
        vd.baked_stroke_paths.is_empty() && has_visible_stroke(node, |_| true)
    } else {
        let stored = doc.nodes.get(source_id);
        stored_at_own_size && stored.is_some_and(|s| stored_outline_is_current(node, s))
    };
    if blobs_fit
        && let Some(p) = doc.preserved.as_deref()
        && p.wire_store.is_render_only()
        && let Some(prep) = decode_stroke_blobs(ctx, p, node, vd, (w, h))?
    {
        return Ok(prep);
    }

    let non_vec_baked_ok = if stored_at_own_size
        && !vd.baked_stroke_paths.is_empty()
        && let Some(p) = doc.preserved.as_deref()
        && let Some(g) = resolve_wire_guid(p, node, None)
        && let (budget, limits) = (ctx.budget.clone(), ctx.limits)
        && let Some((r, s)) = ctx.ensure_wire_reader()?
    {
        non_vector_baked_stroke_matches_wire_with_reader(r, s, p, g, node, w, h, &budget, &limits)?
    } else {
        false
    };

    // Tier 2: Pre-baked stroke outlines from vector or verified non-vector wire geometry.
    if (is_vec || non_vec_baked_ok) && !vd.baked_stroke_paths.is_empty() {
        let items = vd.baked_stroke_paths.iter().enumerate().map(|(i, cmd)| {
            (
                cmd,
                vd.baked_stroke_windings
                    .get(i)
                    .map_or(fill_rule, |s| fill_rule_from_str(s)),
            )
        });
        if let Some(prep) = collect_baked_paths(ctx, node, items, (w, h))? {
            return Ok(prep);
        }
    }

    // Tier 3: Legacy Vector stroke_path_commands matching preserved wire strokeGeometry.
    if is_vec
        && !vd.stroke_path_commands.is_empty()
        && let Some(p) = doc.preserved.as_deref()
        && let Some(g) = resolve_wire_guid(p, node, None)
        && let (budget, limits) = (ctx.budget.clone(), ctx.limits)
        && let Some((r, s)) = ctx.ensure_wire_reader()?
        && let Some((m, m_res)) = match_preserved_stroke_geometry_with_reader(
            r,
            s,
            p,
            g,
            &vd.stroke_path_commands,
            &budget,
            &limits,
        )?
    {
        let items = vd
            .stroke_path_commands
            .iter()
            .zip(m.iter())
            .map(|(cmd, (rule, _))| (cmd, fill_rule_from_str(rule)));
        let prep = collect_baked_paths(ctx, node, items, (w, h))?;
        drop((m, m_res));
        if let Some(prep) = prep {
            return Ok(prep);
        }
    }

    if is_vec
        && vd.baked_stroke_paths.is_empty()
        && vd.stroke_geometry_blobs.is_empty()
        && let Some(stroke) = node.strokes.iter().find(|s| s.weight > 0.0)
        && mixes_caps_or_joins(vd, stroke)
    {
        let centre = ctx.build_vector_path_for_node(&vd.path_commands, node.id.as_str())?;
        let closed = centre.is_some_and(|path| all_subpaths_closed(&path));
        let stroke = straddling(stroke, closed);
        let area = stroke_with_vertex_styles(node, vd, &stroke, &ctx.budget.clone())?;
        let area = area.and_then(|area| scale_vector_path_for_node(node, area, w, h));
        if let Some(area) = area {
            let path = ctx.push_skia_path(&area)?;
            if let Some(prep) = baked_strokes(ctx, node, vec![(path, PathFillRule::NonZero)])? {
                return Ok(prep);
            }
        }
    }

    // Tier 4: Unbaked Vector stroke centerline fallback.
    if is_vec
        && !vd.stroke_path_commands.is_empty()
        && let Some(p) = ctx
            .build_vector_path_for_node(&vd.stroke_path_commands, node.id.as_str())?
            .and_then(|p| scale_vector_path_for_node(node, p, w, h))
    {
        return push_vector_stroke(ctx, &p);
    }

    Ok(PreparedNodeStrokes::default())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_node_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    world_ts: Transform2D,
    w: f32,
    h: f32,
    shape_path: Option<(PathId, PathFillRule)>,
    prepared: PreparedNodeStrokes,
) -> DesignResult<()> {
    let thin_shape = prepared.thin_shape;
    if let Some(baked) = prepared.baked_paths {
        if baked.is_empty() {
            return Ok(());
        }
        let mut clip_path = None;
        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }
            let Some(res) = ctx.resolve_paint(&stroke.paint, node.id.as_str())? else {
                continue;
            };
            // Stored outlines of aligned strokes straddle the edge at double width; a thin shape has no area to clip to.
            let inverted = match stroke.align {
                StrokeAlign::Inside if !thin_shape => Some(false),
                StrokeAlign::Outside if !thin_shape => Some(true),
                _ => None,
            };
            let clip = inverted.zip(shape_path);
            if prepared.closed_without_fill && inverted.is_some() && clip.is_none() {
                let msg = "closed vector has no fill path; aligned stroke drawn unclipped";
                ctx.emit_diag("StrokeAlignClipFallback", node.id.as_str(), msg.to_owned())?;
            }
            if let Some((inverted, (path, fill_rule))) = clip {
                let path = match clip_path {
                    Some(recorded) => recorded,
                    None => *clip_path.insert(ctx.builder.stroke_clip_path(path)?),
                };
                ctx.builder.push_cmd(PaintCmd::PushClip {
                    path,
                    fill_rule,
                    transform: world_ts,
                    inverted,
                })?;
            }
            for &(path, fill_rule) in &baked {
                ctx.builder.push_cmd(PaintCmd::FillPath {
                    path,
                    fill_rule,
                    transform: world_ts,
                    node_size: [w, h],
                    paint: res.paint.clone(),
                    blend_mode: res.blend_mode,
                    opacity: res.opacity,
                })?;
            }
            if clip.is_some() {
                ctx.builder.push_cmd(PaintCmd::PopClip)?;
            }
        }
    } else if thin_shape {
        emit_thin_shape_strokes(ctx, node, world_ts, w, h)?;
    } else if let Some((path, rule, open)) = prepared
        .vector_stroke_path
        .map(|(pid, open)| (pid, PathFillRule::from_skia(resolve_fill_rule(node)), open))
        .or_else(|| shape_path.map(|(pid, rule)| (pid, rule, false)))
    {
        let unclosed = |p: &PathData| !p.verbs.contains(&PathVerb::Close);
        let is_vec = node.kind == NodeKind::Vector;
        let open = open || (is_vec && ctx.builder.path(path).is_some_and(unclosed));
        for stroke in &node.strokes {
            emit_single_stroke(ctx, node, stroke, path, rule, world_ts, w, h, open)?;
        }
    }
    Ok(())
}

fn emit_thin_shape_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    world_ts: Transform2D,
    w: f32,
    h: f32,
) -> DesignResult<()> {
    for stroke in &node.strokes {
        if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
            continue;
        }
        let Some(thin) = thin_shape_stroke(node, w, h, stroke) else {
            ctx.emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false)?;
            continue;
        };
        let path = ctx.push_skia_path(&thin.path)?;
        let stroke = Stroke {
            weight: thin.weight,
            align: StrokeAlign::Center,
            ..stroke.clone()
        };
        let rule = PathFillRule::NonZero;
        emit_single_stroke(ctx, node, &stroke, path, rule, world_ts, w, h, true)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_single_stroke(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    stroke: &Stroke,
    path: PathId,
    fill_rule: PathFillRule,
    world_ts: Transform2D,
    w: f32,
    h: f32,
    force_open_shape: bool,
) -> DesignResult<()> {
    if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
        return Ok(());
    }
    let rect_like = is_rect_like_kind(node.kind);
    let per_side = per_side_weights(node, stroke);
    if stroke.weight <= 0.0 && per_side.is_none() {
        ctx.emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false)?;
        return Ok(());
    }
    let Some(res) = ctx.resolve_paint(&stroke.paint, node.id.as_str())? else {
        return Ok(());
    };
    if let Some(sw) = per_side {
        let (r, smoothing) = (node.corner_radii, node.corner_smoothing);
        if stays_smooth([w, h], r, smoothing) {
            report_approximate_stroke(ctx, node, "its corners are smoothed")?;
        }
        if let Some((c, rule)) = build_per_side_stroke_path(w, h, r, smoothing, sw, stroke.align) {
            let cid = ctx.push_skia_path(&c)?;
            ctx.builder.push_cmd(PaintCmd::FillPath {
                path: cid,
                fill_rule: rule,
                transform: world_ts,
                node_size: [w, h],
                paint: res.paint,
                blend_mode: res.blend_mode,
                opacity: res.opacity,
            })?;
        }
        return Ok(());
    }

    use StrokeAlign as A;
    let open_shape = force_open_shape || node.kind == NodeKind::Line;
    let align = if open_shape { A::Center } else { stroke.align };
    let dashed = !stroke.dash_pattern.is_empty();
    // Despite its name this also marks undashed strokes, which `SolidRing` draws.
    let takes_rrect = if dashed {
        align != A::Center
    } else {
        is_round([w, h], node.corner_radii)
    };
    let circle = circle_radius(node, w, h).filter(|_| !dashed);
    let dashed_rrect = match circle {
        Some(radius) => Some((CornerRadii::uniform(radius), 0.0)),
        None => (rect_like && takes_rrect).then_some((node.corner_radii, node.corner_smoothing)),
    };
    let spec = StrokeSpec {
        weight: stroke.weight,
        align,
        cap: stroke.cap,
        join: stroke.join,
        miter_limit: stroke.miter_limit,
        dash_pattern: stroke.dash_pattern.clone(),
        dash_offset: 0.0,
        dashed_rrect,
        open_shape,
        svg_hairline_compat: false,
    };
    if let Some(reason) = SolidRing::of(&spec, [w, h]).and_then(|ring| ring.obstacle()) {
        report_approximate_stroke(ctx, node, reason)?;
    }
    ctx.builder.push_cmd(PaintCmd::StrokePath {
        path,
        fill_rule,
        transform: world_ts,
        node_size: [w, h],
        stroke: spec,
        paint: res.paint,
        blend_mode: res.blend_mode,
        opacity: res.opacity,
    })?;
    Ok(())
}

fn report_approximate_stroke(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    reason: &str,
) -> DesignResult<()> {
    let msg = format!(
        "the stroke of this rounded shape is approximated: {reason}, and no stored outline was used"
    );
    ctx.emit_diag("RoundedStrokeApproximation", node.id.as_str(), msg)
}

pub(crate) fn expand_stroke_path_for_scale(
    path: &PathData,
    node_size: [f32; 2],
    spec: &StrokeSpec,
    active_res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<ExpandedStroke>> {
    if !spec.weight.is_finite() || spec.weight <= 0.0 {
        return Ok(None);
    }
    use StrokeAlign as A;
    let scale = if active_res_scale.is_finite() {
        active_res_scale.max(1.0)
    } else {
        1.0
    };
    let align = if spec.open_shape {
        A::Center
    } else {
        spec.align
    };
    let [w, h] = node_size;

    if let Some((r, sm)) = spec.dashed_rrect
        && !spec.dash_pattern.is_empty()
        && let Some(centerline) = dashed_centerline(w, h, r, sm, spec.weight, align)
    {
        let mut st = build_skia_stroke_from_spec(spec, spec.weight);
        let out =
            dash_and_stroke_budgeted(&centerline, &spec.dash_pattern, &mut st, scale, budget)?;
        return Ok(out.map(|(p, _)| ExpandedStroke {
            stroke_path: PathData::from_tiny_skia_path(&p),
            fill_rule: PathFillRule::NonZero,
            align_clip: StrokeAlignClip::None,
            arrow_caps_path: None,
        }));
    }

    let ring = SolidRing::of(spec, node_size).and_then(|ring| ring.exact_outline());
    if let Some((ring, fill_rule)) = ring {
        return Ok(Some(ExpandedStroke {
            stroke_path: PathData::from_tiny_skia_path(&ring),
            fill_rule,
            align_clip: StrokeAlignClip::None,
            arrow_caps_path: None,
        }));
    }

    let Some(skia_path) = path.to_tiny_skia_path() else {
        return Ok(None);
    };
    let width = if align == A::Center {
        spec.weight
    } else {
        spec.weight * 2.0
    };
    let mut st = build_skia_stroke_from_spec(spec, width);
    let Some((stroked, res)) =
        dash_and_stroke_budgeted(&skia_path, &spec.dash_pattern, &mut st, scale, budget)?
    else {
        return Ok(None);
    };
    let stroke_path = PathData::from_tiny_skia_path(&stroked);
    drop((stroked, res));

    let align_clip = match align {
        A::Center => StrokeAlignClip::None,
        A::Inside => StrokeAlignClip::Inside,
        A::Outside => StrokeAlignClip::Outside,
    };
    let arrow = Stroke {
        weight: spec.weight,
        align,
        cap: spec.cap,
        join: spec.join,
        miter_limit: spec.miter_limit,
        ..Stroke::default()
    };
    let arrow_caps_path = build_arrow_caps_path_budgeted(&skia_path, &arrow, scale, budget)?
        .map(|(ap, _)| PathData::from_tiny_skia_path(&ap));
    let joined = arrow_caps_path
        .as_ref()
        .filter(|_| align_clip == StrokeAlignClip::None)
        .and_then(|caps| arrow_caps::joined(&stroke_path, caps));
    if let Some(stroke_path) = joined {
        return Ok(Some(ExpandedStroke {
            stroke_path,
            fill_rule: PathFillRule::NonZero,
            align_clip,
            arrow_caps_path: None,
        }));
    }
    Ok(Some(ExpandedStroke {
        stroke_path,
        fill_rule: PathFillRule::NonZero,
        align_clip,
        arrow_caps_path,
    }))
}

fn push_vector_stroke(
    ctx: &mut RecordContext<'_>,
    path: &Path,
) -> DesignResult<PreparedNodeStrokes> {
    let open = !path.segments().any(|s| matches!(s, PathSegment::Close));
    let id = ctx.push_skia_path(path)?;
    Ok(PreparedNodeStrokes {
        vector_stroke_path: Some((id, open)),
        ..PreparedNodeStrokes::default()
    })
}

fn collect_baked_paths<'a>(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    items: impl Iterator<Item = (&'a String, FillRule)>,
    (w, h): (f32, f32),
) -> DesignResult<Option<PreparedNodeStrokes>> {
    let mut paths = Vec::new();
    for (cmd, rule) in items {
        if let Some(p) = ctx
            .build_vector_path_for_node(std::slice::from_ref(cmd), node.id.as_str())?
            .and_then(|p| scale_vector_path_for_node(node, p, w, h))
        {
            paths.push((ctx.push_skia_path(&p)?, PathFillRule::from_skia(rule)));
        }
    }
    baked_strokes(ctx, node, paths)
}

fn baked_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    paths: Vec<(PathId, PathFillRule)>,
) -> DesignResult<Option<PreparedNodeStrokes>> {
    if paths.is_empty() {
        return Ok(None);
    }
    Ok(Some(PreparedNodeStrokes {
        baked_paths: Some(paths),
        closed_without_fill: aligned_vector_is_closed(ctx, node)?,
        ..PreparedNodeStrokes::default()
    }))
}

fn decode_stroke_blobs(
    ctx: &mut RecordContext<'_>,
    preserved: &PreservedFigData,
    node: &NodeRecord,
    vd: &VectorData,
    (w, h): (f32, f32),
) -> DesignResult<Option<PreparedNodeStrokes>> {
    let _ = ctx.ensure_wire_reader()?;
    let rules = &vd.baked_stroke_windings;
    let rule_per_blob = rules.len() == vd.stroke_geometry_blobs.len();
    let (mut paths, mut decoded_count) = (Vec::new(), 0);
    for (i, &blob_idx) in vd.stroke_geometry_blobs.iter().enumerate() {
        let path = match decode_outline_blob(ctx, preserved, node, blob_idx)? {
            DecodedGlyphBlob::Path(path) => path,
            DecodedGlyphBlob::Empty => continue,
            DecodedGlyphBlob::Invalid => return Ok(None),
        };
        // Without one rule per blob, the import stored rules only for the blobs that decoded.
        let rule = rules.get(if rule_per_blob { i } else { decoded_count });
        decoded_count += 1;
        let rule = rule.map_or_else(|| resolve_fill_rule(node), |s| fill_rule_from_str(s));
        if let Some(p) = scale_vector_path_for_node(node, path, w, h) {
            paths.push((ctx.push_skia_path(&p)?, PathFillRule::from_skia(rule)));
        }
    }
    baked_strokes(ctx, node, paths)
}

/// Reads a stored stroke outline; a missing or unreadable one is reported and comes back as `Invalid`.
fn decode_outline_blob(
    ctx: &mut RecordContext<'_>,
    preserved: &PreservedFigData,
    node: &NodeRecord,
    blob_idx: u32,
) -> DesignResult<DecodedGlyphBlob> {
    let reader = ctx.wire_reader().map(|(r, _)| r);
    let decoded = resolve_preserved_blob_payload(reader, preserved, blob_idx, &ctx.budget)?
        .map_or(DecodedGlyphBlob::Invalid, |(raw, _raw_res)| {
            decode_glyph_blob_path(raw.as_ref())
        });
    if matches!(decoded, DecodedGlyphBlob::Invalid) {
        let msg = format!(
            "stroke geometry blob {blob_idx} is missing or invalid; stored stroke outline ignored"
        );
        ctx.emit_diag("StrokeGeometryBlobFallback", node.id.as_str(), msg)?;
    }
    Ok(decoded)
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-3
}

fn all_near(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| near(a, b))
}

/// What shapes a stroke outline, whatever paints it.
type StrokeGeometry<'a> = ((StrokeAlign, StrokeCap, StrokeJoin), [f32; 2], &'a [f32]);

fn stroke_geometry(s: &Stroke) -> StrokeGeometry<'_> {
    let sizes = [s.weight, s.miter_limit];
    ((s.align, s.cap, s.join), sizes, s.dash_pattern.as_slice())
}

fn unpainted_geometry(s: &UnpaintedStrokeStyle) -> StrokeGeometry<'_> {
    let sizes = [s.weight, s.miter_limit];
    ((s.align, s.cap, s.join), sizes, s.dash_pattern.as_slice())
}

/// Whether the outline in the file, made for `stored`, fits `node`; see `raw_nc_matches_non_vector_stroke_geometry`.
fn stored_outline_is_current(node: &NodeRecord, stored: &NodeRecord) -> bool {
    let sides = |n: &NodeRecord| n.stroke_weights.map(|s| [s.top, s.right, s.bottom, s.left]);
    let sides_match = match (sides(node), sides(stored)) {
        (Some(a), Some(b)) => all_near(&a, &b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let star_match = match (node.star_inner_radius, stored.star_inner_radius) {
        (Some(a), Some(b)) => near(a, b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let arc = |n: &NodeRecord| {
        n.ellipse_arc
            .map_or([0.0, std::f32::consts::TAU, 0.0], |a| {
                [a.start_angle, a.end_angle, a.inner_radius]
            })
    };
    let scalars = |n: &NodeRecord| [n.width, n.height, n.corner_smoothing];
    let blobs_match = match (&node.vector, &stored.vector) {
        (Some(a), Some(b)) => a.stroke_geometry_blobs == b.stroke_geometry_blobs,
        _ => false,
    };
    let unpainted = stored.unpainted_stroke_style.as_deref();
    let stored_stroke = stored
        .strokes
        .first()
        .map(stroke_geometry)
        .or_else(|| unpainted.map(unpainted_geometry));
    // The file has one stroke geometry per node, so an override may change the number of paints.
    let strokes_match = stored_stroke.is_some_and(|(kinds, sizes, dashes)| {
        node.strokes
            .iter()
            .map(stroke_geometry)
            .all(|(k, s, d)| k == kinds && all_near(&s, &sizes) && all_near(d, dashes))
    });
    node.kind == stored.kind
        && strokes_match
        && sides_match
        && star_match
        && node.polygon_sides == stored.polygon_sides
        && all_near(&scalars(node), &scalars(stored))
        && all_near(
            &radii_arr(node.corner_radii),
            &radii_arr(stored.corner_radii),
        )
        && all_near(&arc(node), &arc(stored))
        && blobs_match
}

// Only for the diagnostic of a stroke that has no fill geometry to be clipped to.
fn aligned_vector_is_closed(ctx: &mut RecordContext<'_>, node: &NodeRecord) -> DesignResult<bool> {
    let aligned = |s: &Stroke| s.paint.visible && s.weight > 0.0 && s.align != StrokeAlign::Center;
    let without_fill = |vd: &&VectorData| {
        node.kind == NodeKind::Vector
            && vd.path_commands.is_empty()
            && node.strokes.iter().any(aligned)
    };
    let vd = node.vector.as_ref().filter(without_fill);
    let Some(idx) = vd.and_then(|vd| vd.network_blob_index) else {
        return Ok(false);
    };
    let id = node.id.as_str();
    let reason = match preserved_with_blob(ctx.doc, idx) {
        Ok(preserved) => match decode_preserved_network(ctx, preserved, idx, (1.0, 1.0)) {
            Ok(Some(net)) => {
                let path = ctx.build_vector_path_for_node(&network_centerline(net), id)?;
                return Ok(path.is_some_and(|p| all_subpaths_closed(&p)));
            }
            Ok(None) => format!("vector network blob {idx} is undecodable"),
            Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
            Err(e) => format!("vector network blob {idx} failed to resolve: {e}"),
        },
        Err(reason) => reason,
    };
    let msg = format!("{reason}; aligned stroke has no fill path and is drawn unclipped");
    ctx.emit_diag("StrokeAlignClosureFallback", id, msg)?;
    Ok(false)
}

// Uncovered segments land in stroke_paths, which never carry Z, so an open network stays open here.
fn network_centerline(net: DecodedVectorNetwork) -> Vec<String> {
    if net.stroke_paths.is_empty() {
        net.fill_regions.into_iter().map(|(_, p)| p).collect()
    } else {
        net.stroke_paths
    }
}

pub(crate) fn all_subpaths_closed(path: &Path) -> bool {
    let (mut drawing, mut any_closed) = (false, false);
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(_) if drawing => return false,
            PathSegment::MoveTo(_) => {}
            PathSegment::Close => {
                any_closed |= drawing;
                drawing = false;
            }
            _ => drawing = true,
        }
    }
    any_closed && !drawing
}

fn preserved_with_blob(doc: &AkDesignDocument, idx: u32) -> Result<&PreservedFigData, String> {
    let preserved = doc
        .preserved
        .as_deref()
        .ok_or_else(|| format!("preserved data missing for vector network blob {idx}"))?;
    let missing = || format!("vector network blob {idx} missing from preserved blobs");
    preserved
        .has_blob(idx)
        .then_some(preserved)
        .ok_or_else(missing)
}

fn decode_preserved_network(
    ctx: &mut RecordContext<'_>,
    preserved: &PreservedFigData,
    idx: u32,
    (sx, sy): (f32, f32),
) -> DesignResult<Option<DecodedVectorNetwork>> {
    let _ = ctx.ensure_wire_reader()?;
    let reader = ctx.wire_reader().map(|(r, _)| r);
    let Some((raw, _raw_res)) =
        resolve_preserved_blob_payload(reader, preserved, idx, &ctx.budget)?
    else {
        return Ok(None);
    };
    decode_vector_network_blob_with_budget(raw.as_ref(), sx, sy, &ctx.budget)
}

/// The GUID of the record `node` was made from, which a render-only import may have dropped.
fn wire_guid_of(
    preserved: &PreservedFigData,
    node: &NodeRecord,
    source_id: Option<&NodeId>,
) -> Option<WireGuid> {
    node.wire_guid
        .or_else(|| preserved.source_to_wire.get(&node.id).copied())
        .or_else(|| source_id.and_then(|sid| preserved.source_to_wire.get(sid).copied()))
}

fn resolve_wire_guid(
    preserved: &PreservedFigData,
    node: &NodeRecord,
    source_id: Option<&NodeId>,
) -> Option<WireGuid> {
    wire_guid_of(preserved, node, source_id).filter(|g| preserved.has_wire_node(*g))
}

fn decode_resized_vector_stroke_path(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    net_idx: u32,
    (w, h): (f32, f32),
    scale_ts: Transform,
) -> DesignResult<Option<Path>> {
    let id = node.id.as_str();
    let preserved = match preserved_with_blob(ctx.doc, net_idx) {
        Ok(p) => p,
        Err(reason) => {
            let msg = format!("{reason}; falling back to baked stroke paths");
            ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
            return Ok(None);
        }
    };
    let _ = ctx.ensure_wire_reader()?;
    let guid = resolve_wire_guid(preserved, node, Some(source_id));
    let (mut sx, mut sy) = (scale_ts.sx, scale_ts.sy);
    if let (Some(g), Some((r, s))) = (guid, ctx.wire_reader())
        && let Some((nc, _)) =
            r.decode_primary_node_change(s, &preserved.wire_store, g, &ctx.budget, &ctx.limits)?
        && let Some(norm) = nc
            .field("vectorData")
            .and_then(|v| v.field("normalizedSize"))
    {
        let axis = |k, dim, cur| match norm.field(k).and_then(KiwiValue::as_f32) {
            Some(n) if n.is_finite() && n > 0.0 && dim > 0.0 => dim / n,
            _ => cur,
        };
        (sx, sy) = (axis("x", w, sx), axis("y", h, sy));
    }
    let net = decode_preserved_network(ctx, preserved, net_idx, (sx, sy))?;
    let cmds = net.map(network_centerline).unwrap_or_default();
    let (path, truncated) = build_vector_path_checked(&cmds);
    if truncated {
        let msg = "vector path command failed to parse and was truncated".to_owned();
        ctx.emit_diag("InvalidVectorPathTruncated", id, msg)?;
    }
    if path.is_none() {
        let msg = format!(
            "vector network blob {net_idx} yielded no stroke path; falling back to baked stroke paths"
        );
        ctx.emit_diag("ResizedVectorStrokeFallback", id, msg)?;
    }
    Ok(path)
}

pub(super) fn is_rect_like_kind(kind: NodeKind) -> bool {
    use NodeKind as K;
    const RECT_LIKE: [K; 8] = [
        K::Frame,
        K::Rectangle,
        K::RoundedRectangle,
        K::Component,
        K::ComponentSet,
        K::Instance,
        K::Section,
        K::Image,
    ];
    RECT_LIKE.contains(&kind)
}

pub(crate) fn build_skia_stroke_from_spec(spec: &StrokeSpec, width: f32) -> SkiaStroke {
    use StrokeCap as C;
    use StrokeJoin as J;
    let line_cap = match spec.cap {
        C::None | C::LineArrow | C::TriangleArrow => LineCap::Butt,
        C::Round => LineCap::Round,
        C::Square => LineCap::Square,
    };
    let line_join = match spec.join {
        J::Miter => LineJoin::Miter,
        J::Bevel => LineJoin::Bevel,
        J::Round => LineJoin::Round,
    };
    let pat = &spec.dash_pattern;
    let dash = (!pat.is_empty()).then(|| {
        let mut arr: Vec<_> = pat
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            arr.extend_from_within(..);
        }
        let d = spec.dash_offset;
        StrokeDash::new(arr, if d.is_finite() { d } else { 0.0 })
    });
    SkiaStroke {
        width: width.max(0.0),
        miter_limit: spec.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash: dash.flatten(),
    }
}

#[cfg(test)]
mod tests;
