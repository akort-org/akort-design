use tiny_skia::{
    FillRule, LineCap, LineJoin, Path, PathBuilder, PathSegment, Rect, Stroke as SkiaStroke,
    StrokeDash, Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CornerRadii, NodeId, NodeKind, NodeRecord, PreservedFigData, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, Transform2D, WireGuid,
};
use crate::kiwi::KiwiValue;
use crate::kiwi::convert::{
    DecodedVectorNetwork, decode_vector_network_blob_with_budget,
    match_preserved_stroke_geometry_with_reader, non_vector_baked_stroke_matches_wire_with_reader,
    resolve_preserved_blob_payload,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::geometry::{
    build_vector_path_checked, scale_vector_path_for_node, vector_scale_transform,
};
use crate::raster::paint::{build_arrow_caps_path_budgeted, dash_and_stroke_budgeted};
use crate::raster::{fill_rule_from_str, resolve_fill_rule};

use super::record_ctx::RecordContext;
use super::{PaintCmd, PathData, PathFillRule, PathId, PathVerb, StrokeSpec};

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
    closed_vector: bool,
}

impl PreparedNodeStrokes {
    pub(crate) fn has_geometry(&self) -> bool {
        self.baked_paths.is_some() || self.vector_stroke_path.is_some()
    }
}

pub(crate) fn prepare_node_strokes(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    source_id: &NodeId,
    w: f32,
    h: f32,
) -> DesignResult<PreparedNodeStrokes> {
    let Some(vd) = node.vector.as_ref() else {
        return Ok(PreparedNodeStrokes::default());
    };
    let fill_rule = resolve_fill_rule(node);
    let is_vec = node.kind == NodeKind::Vector;
    let has_vis = |f: fn(&Stroke) -> bool| {
        node.strokes
            .iter()
            .any(|s| s.paint.visible && s.paint.opacity > 0.0 && f(s))
    };

    // Tier 1: Re-stroke resized vectors from vectorNetworkBlob centerline so stroke.weight stays unscaled.
    if is_vec
        && let Some(ts) = vector_scale_transform(node, w, h)
        && has_vis(|s| s.weight > 0.0)
        && let Some(idx) = vd.network_blob_index
        && let Some(p) = decode_resized_vector_stroke_path(ctx, node, source_id, idx, (w, h), ts)?
    {
        return push_vector_stroke(ctx, &p);
    }

    let doc = ctx.doc;
    let non_vec_baked_ok = if !is_vec
        && !vd.baked_stroke_paths.is_empty()
        && has_vis(|s| !s.dash_pattern.is_empty())
        && (w - node.width).abs() <= 1e-3
        && (h - node.height).abs() <= 1e-3
        && let Some(p) = doc.preserved.as_deref()
        && let Some(g) = resolve_wire_guid(p, node, None)
        && let (budget, limits) = (ctx.budget.clone(), ctx.limits)
        && let Some((r, s)) = ctx.ensure_wire_reader()?
    {
        non_vector_baked_stroke_matches_wire_with_reader(r, s, p, g, node, w, h, &budget, &limits)?
    } else {
        false
    };

    // Tier 2: Pre-baked stroke outlines from vector or verified dashed non-vector wire geometry.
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
    let closed_vector = prepared.closed_vector;
    if let Some(baked) = prepared.baked_paths {
        for stroke in &node.strokes {
            if !stroke.paint.visible || stroke.paint.opacity <= 0.0 {
                continue;
            }
            let Some(res) = ctx.resolve_paint(&stroke.paint, node.id.as_str())? else {
                continue;
            };
            let inverted = match stroke.align {
                StrokeAlign::Inside if closed_vector || node.kind != NodeKind::Vector => {
                    Some(false)
                }
                StrokeAlign::Outside if closed_vector => Some(true),
                _ => None,
            };
            let clip = inverted.zip(shape_path);
            if closed_vector && inverted.is_some() && clip.is_none() {
                let msg = "closed vector has no fill path; aligned stroke drawn unclipped";
                ctx.emit_diag("StrokeAlignClipFallback", node.id.as_str(), msg.to_owned())?;
            }
            if let Some((inverted, (path, fill_rule))) = clip {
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
    let per_side = node
        .stroke_weights
        .filter(|&sw| rect_like && has_distinct_per_side_weights(sw, stroke.weight));
    if stroke.weight <= 0.0 && per_side.is_none() {
        ctx.emit_unsupported_paint_diagnostic(&stroke.paint, node.id.as_str(), false)?;
        return Ok(());
    }
    let Some(res) = ctx.resolve_paint(&stroke.paint, node.id.as_str())? else {
        return Ok(());
    };
    if let Some(sw) = per_side {
        let r = node.corner_radii;
        if let Some((c, rule)) =
            build_per_side_stroke_path(w, h, r, node.corner_smoothing, sw, stroke.align)
        {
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
    let dashed_rrect =
        (rect_like && !stroke.dash_pattern.is_empty() && matches!(align, A::Inside | A::Outside))
            .then_some((node.corner_radii, node.corner_smoothing));
    ctx.builder.push_cmd(PaintCmd::StrokePath {
        path,
        fill_rule,
        transform: world_ts,
        node_size: [w, h],
        stroke: StrokeSpec {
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
        },
        paint: res.paint,
        blend_mode: res.blend_mode,
        opacity: res.opacity,
    })?;
    Ok(())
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
    {
        let (half, raw) = (spec.weight * 0.5, radii_arr(r));
        let offset = match align {
            A::Inside => {
                let ir = raw.map(|v| (v - half).max(0.0));
                build_skia_order_rrect([half, half, w - spec.weight, h - spec.weight], ir, sm)
            }
            A::Outside => {
                let or = raw.map(|v| if v > 1e-4 { v + half } else { 0.0 });
                build_skia_order_rrect([-half, -half, w + spec.weight, h + spec.weight], or, sm)
            }
            A::Center => None,
        };
        if let Some(centerline) = offset {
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
    Ok(Some(ExpandedStroke {
        stroke_path,
        fill_rule: PathFillRule::NonZero,
        align_clip,
        arrow_caps_path,
    }))
}

pub(crate) fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    [sw.top, sw.right, sw.bottom, sw.left]
        .into_iter()
        .any(|v| (v - base).abs() > 1e-4)
}

pub(crate) fn build_per_side_stroke_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(Path, PathFillRule)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let sides = [sw.top, sw.right, sw.bottom, sw.left].map(clean_non_neg);
    if sides.iter().all(|&v| v <= 0.0) {
        return None;
    }
    let raw = radii_arr(radii).map(clean_non_neg);
    let cr = raw.map(|v| v * corner_radii_scale(raw, raw, w, h));
    let half = sides.map(|v| v * 0.5);
    let ([ot, or_, ob, ol], [it, ir, ib, il]) = match align {
        StrokeAlign::Inside => ([0.0; 4], sides),
        StrokeAlign::Center => (half, half),
        StrokeAlign::Outside => (sides, [0.0; 4]),
    };
    let (ow, oh) = (w + ol + or_, h + ot + ob);
    if ow <= 0.0 || oh <= 0.0 {
        return None;
    }
    let add = |off: [f32; 4]| [0, 1, 2, 3].map(|i| if cr[i] > 1e-4 { cr[i] + off[i] } else { 0.0 });
    let mut pb = PathBuilder::new();
    let (ox, oy) = (add([ol, or_, or_, ol]), add([ot, ot, ob, ob]));
    push_elliptical_rounded_rect(&mut pb, [-ol, -ot, ow, oh], ox, oy, smoothing);

    let (iw, ih) = ((w - il - ir).max(0.0), (h - it - ib).max(0.0));
    if iw > 0.0 && ih > 0.0 {
        let sub = |off: [f32; 4]| [0, 1, 2, 3].map(|i| (cr[i] - off[i]).max(0.0));
        let (ix, iy) = (sub([il, ir, ir, il]), sub([it, it, ib, ib]));
        push_elliptical_rounded_rect(&mut pb, [il, it, iw, ih], ix, iy, smoothing);
        pb.finish().map(|p| (p, PathFillRule::EvenOdd))
    } else {
        pb.finish().map(|p| (p, PathFillRule::NonZero))
    }
}

fn clean_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn push_vector_stroke(
    ctx: &mut RecordContext<'_>,
    path: &Path,
) -> DesignResult<PreparedNodeStrokes> {
    let open = !path.segments().any(|s| matches!(s, PathSegment::Close));
    let id = ctx.push_skia_path(path)?;
    Ok(PreparedNodeStrokes {
        baked_paths: None,
        vector_stroke_path: Some((id, open)),
        closed_vector: false,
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
    if paths.is_empty() {
        return Ok(None);
    }
    Ok(Some(PreparedNodeStrokes {
        baked_paths: Some(paths),
        vector_stroke_path: None,
        closed_vector: aligned_vector_is_closed(ctx, node)?,
    }))
}

fn aligned_vector_is_closed(ctx: &mut RecordContext<'_>, node: &NodeRecord) -> DesignResult<bool> {
    let aligned = |s: &Stroke| s.paint.visible && s.weight > 0.0 && s.align != StrokeAlign::Center;
    let Some(vd) = node
        .vector
        .as_ref()
        .filter(|_| node.kind == NodeKind::Vector && node.strokes.iter().any(aligned))
    else {
        return Ok(false);
    };
    let id = node.id.as_str();
    let mut network_cmds = None;
    if let Some(idx) = vd.network_blob_index {
        let reason = match preserved_with_blob(ctx.doc, idx) {
            Ok(preserved) => match decode_preserved_network(ctx, preserved, idx, (1.0, 1.0)) {
                Ok(net) => {
                    network_cmds = net.map(network_centerline);
                    format!("vector network blob {idx} is undecodable")
                }
                Err(e @ DesignError::LimitExceeded { .. }) => return Err(e),
                Err(e) => format!("vector network blob {idx} failed to resolve: {e}"),
            },
            Err(reason) => reason,
        };
        if network_cmds.is_none() {
            let msg = format!("{reason}; stroke alignment uses fill path closure");
            ctx.emit_diag("StrokeAlignClosureFallback", id, msg)?;
        }
    }
    let cmds = network_cmds.as_deref().unwrap_or(&vd.path_commands);
    let path = ctx.build_vector_path_for_node(cmds, id)?;
    Ok(path.is_some_and(|p| all_subpaths_closed(&p)))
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

fn resolve_wire_guid(
    preserved: &PreservedFigData,
    node: &NodeRecord,
    source_id: Option<&NodeId>,
) -> Option<WireGuid> {
    node.wire_guid
        .or_else(|| preserved.source_to_wire.get(&node.id).copied())
        .or_else(|| source_id.and_then(|sid| preserved.source_to_wire.get(sid).copied()))
        .filter(|g| preserved.has_wire_node(*g))
}

fn radii_arr(r: CornerRadii) -> [f32; 4] {
    [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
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

fn is_rect_like_kind(kind: NodeKind) -> bool {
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

fn corner_radii_scale(rx: [f32; 4], ry: [f32; 4], w: f32, h: f32) -> f32 {
    let c = |s: f32, sum: f32, lim: f32| if sum > lim { s.min(lim / sum) } else { s };
    let s = c(c(1.0, rx[0] + rx[1], w), rx[3] + rx[2], w);
    c(c(s, ry[0] + ry[3], h), ry[1] + ry[2], h)
}

fn push_elliptical_rounded_rect(
    pb: &mut PathBuilder,
    [x, y, w, h]: [f32; 4],
    rx: [f32; 4],
    ry: [f32; 4],
    smoothing: f32,
) {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let (mut rx, mut ry) = (rx.map(clean_non_neg), ry.map(clean_non_neg));
    for (a, b) in rx.iter_mut().zip(ry.iter_mut()) {
        if *a <= 1e-4 || *b <= 1e-4 {
            (*a, *b) = (0.0, 0.0);
        }
    }
    if rx.iter().all(|&r| r <= 1e-4) {
        if let Some(r) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(r);
        }
        return;
    }
    let sc = corner_radii_scale(rx, ry, w, h);
    let [rx, ry] = [rx, ry].map(|a| a.map(|v| v * sc));
    let s = clean_non_neg(smoothing).min(1.0);
    let (ext, hr) = (1.0 + s * 0.52, 0.552_284_8_f32 + s * 0.12);
    let ce = |r: f32, o: f32, e: f32| (r * ext).min((e - o).max(r)).min(e * 0.5);
    let (lx, rx1) = (ce(rx[0], rx[1], w), ce(rx[1], rx[0], w));
    let (ty, by) = (ce(ry[1], ry[2], h), ce(ry[2], ry[1], h));
    let (bx, blx) = (ce(rx[2], rx[3], w), ce(rx[3], rx[2], w));
    let (bly, tly) = (ce(ry[3], ry[0], h), ce(ry[0], ry[3], h));
    let (x1, y1) = (x + w, y + h);
    pb.move_to(x + lx, y);
    pb.line_to(x1 - rx1, y);
    if rx[1] > 1e-4 && ry[1] > 1e-4 {
        pb.cubic_to(x1 - rx1 + rx1 * hr, y, x1, y + ty - ty * hr, x1, y + ty);
    }
    pb.line_to(x1, y1 - by);
    if rx[2] > 1e-4 && ry[2] > 1e-4 {
        pb.cubic_to(x1, y1 - by + by * hr, x1 - bx + bx * hr, y1, x1 - bx, y1);
    }
    pb.line_to(x + blx, y1);
    if rx[3] > 1e-4 && ry[3] > 1e-4 {
        pb.cubic_to(x + blx - blx * hr, y1, x, y1 - bly + bly * hr, x, y1 - bly);
    }
    pb.line_to(x, y + tly);
    if rx[0] > 1e-4 && ry[0] > 1e-4 {
        pb.cubic_to(x, y + tly - tly * hr, x + lx - lx * hr, y, x + lx, y);
    }
    pb.close();
}

fn build_skia_order_rrect([x, y, w, h]: [f32; 4], radii: [f32; 4], smoothing: f32) -> Option<Path> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let raw = radii.map(|r| r.max(0.0));
    if raw.iter().all(|&r| r <= 1e-4) {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    let [tl, tr, br, bl] = raw.map(|r| r * corner_radii_scale(raw, raw, w, h));
    let k = 0.552_284_8_f32 + smoothing.clamp(0.0, 1.0) * 0.12;
    let (x1, y1) = (x + w, y + h);
    let mut pb = PathBuilder::new();
    // Start at the top-left arc entry (x, y + tl) clockwise to match Skia RRect dash phase.
    pb.move_to(x, y + tl);
    if tl > 1e-4 {
        pb.cubic_to(x, y + tl - tl * k, x + tl - tl * k, y, x + tl, y);
    }
    pb.line_to(x1 - tr, y);
    if tr > 1e-4 {
        pb.cubic_to(x1 - tr + tr * k, y, x1, y + tr - tr * k, x1, y + tr);
    }
    pb.line_to(x1, y1 - br);
    if br > 1e-4 {
        pb.cubic_to(x1, y1 - br + br * k, x1 - br + br * k, y1, x1 - br, y1);
    }
    pb.line_to(x + bl, y1);
    if bl > 1e-4 {
        pb.cubic_to(x + bl - bl * k, y1, x, y1 - bl + bl * k, x, y1 - bl);
    }
    pb.line_to(x, y + tl);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        CapabilityDiagnostic, FontFaceData, RawBlobRef, ResolvedView, ShapedText,
        SharedPreservedFigData, TextData, TextMetrics, VectorData,
    };
    use crate::limits::DesignLimits;
    use crate::raster::display_list::record_ctx::RecordInputs;
    use crate::traits::{IconResolver, TextShaper};

    type Opt = Option<f32>;
    struct Noop;
    impl IconResolver for Noop {
        fn resolve_svg(&self, _: &str) -> Option<&'static str> {
            None
        }
        fn list_icons(&self) -> Vec<&'static str> {
            Vec::new()
        }
    }
    impl TextShaper for Noop {
        fn measure_text(&self, _: &TextData, _: Opt, _: Opt) -> DesignResult<TextMetrics> {
            Ok(TextMetrics::default())
        }
        fn shape_text(&self, _: &TextData, _: Opt, _: Opt) -> DesignResult<ShapedText> {
            Ok(ShapedText::default())
        }
        fn font_face(&self, _: &str) -> Option<FontFaceData> {
            None
        }
        fn available_fonts(&self) -> Vec<String> {
            Vec::new()
        }
    }

    fn make_ctx<'a>(
        doc: &'a AkDesignDocument,
        resolved: &'a ResolvedView,
        noop: &'a Noop,
    ) -> RecordContext<'a> {
        let inputs = RecordInputs {
            doc,
            resolved,
            shaper: noop,
            icons: noop,
            prepared: None,
            cosmic_shaper: None,
            limits: DesignLimits::default(),
            budget: RequestMemoryBudget::new(4 * 1024 * 1024),
        };
        RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap()
    }

    #[test]
    fn per_side_annular_and_stroke_path_emissions() {
        use PathFillRule::{EvenOdd, NonZero};
        use StrokeAlign::{Center, Inside};
        let (doc, resolved, noop) = (AkDesignDocument::default(), ResolvedView::default(), Noop);
        let mut ctx = make_ctx(&doc, &resolved, &noop);
        let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap());
        let (pid, ts) = (ctx.push_skia_path(&rect).unwrap(), Transform2D::identity());
        let mut emit = |n: &NodeRecord, weight, align, dash: Vec<f32>, [w, h]: [f32; 2]| {
            let mut st = Stroke::default();
            (st.weight, st.align, st.dash_pattern) = (weight, align, dash);
            emit_single_stroke(&mut ctx, n, &st, pid, NonZero, ts, w, h, false).unwrap();
        };
        let sw = StrokeWeights {
            top: 2.0,
            right: 0.0,
            bottom: 4.0,
            left: 0.0,
        };
        let mut n = NodeRecord::default();
        (n.kind, n.corner_radii) = (NodeKind::Rectangle, CornerRadii::uniform(4.0));
        n.stroke_weights = Some(sw);
        emit(&n, 1.0, Inside, vec![], [40.0, 20.0]);
        n.stroke_weights = None;
        (n.corner_radii, n.corner_smoothing) = (CornerRadii::uniform(6.0), 0.5);
        emit(&n, 2.0, Center, vec![], [50.0, 30.0]);
        emit(&n, 2.0, Inside, vec![4.0, 2.0], [50.0, 30.0]);

        let dl = ctx.finish();
        assert_eq!((dl.commands.len(), dl.paths.len()), (3, 2));
        let ok = |c: &PaintCmd, a, dr| matches!(c, PaintCmd::StrokePath { stroke: s, .. } if s.align == a && s.dashed_rrect == dr && !s.open_shape);
        assert!(matches!(
            dl.commands[0],
            PaintCmd::FillPath {
                fill_rule: EvenOdd,
                ..
            }
        ));
        assert!(ok(&dl.commands[1], Center, None));
        assert!(ok(
            &dl.commands[2],
            Inside,
            Some((CornerRadii::uniform(6.0), 0.5))
        ));
    }

    #[test]
    fn baked_vector_strokes_clip_only_when_closed() {
        use StrokeAlign::{Center, Inside, Outside};
        use base64::Engine as _;
        // `net` holds the network segments; an empty slice means the blob index does not resolve.
        let run = |cmd: &str, align, net: Option<&[(u32, u32)]>| {
            let mut doc = AkDesignDocument::default();
            if let Some(segs) = net.filter(|s| !s.is_empty()) {
                let (n, x, y) = (segs.len() as u32, 40_f32.to_bits(), 30_f32.to_bits());
                let mut words = vec![3, n, 1, 0, 0, 0, 0, x, 0, 0, x, y];
                words.extend(segs.iter().flat_map(|&(s, e)| [0, s, 0, 0, e, 0, 0]));
                words.extend([1, 1, n].into_iter().chain(0..n));
                let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                let blob = RawBlobRef {
                    index: 7,
                    sha256: String::new(),
                    bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                };
                let mut preserved = PreservedFigData::default();
                preserved.extra_blobs.insert(7, blob);
                doc.preserved = Some(SharedPreservedFigData::new(preserved));
            }
            let (resolved, noop, mut n) = (ResolvedView::default(), Noop, NodeRecord::default());
            let mut ctx = make_ctx(&doc, &resolved, &noop);
            (n.kind, n.width, n.height) = (NodeKind::Vector, 40.0, 30.0);
            n.strokes.push(Stroke::default());
            n.strokes[0].align = align;
            n.vector = Some(VectorData {
                path_commands: vec![cmd.to_owned()],
                baked_stroke_paths: vec![cmd.to_owned()],
                network_blob_index: net.map(|_| 7),
                ..VectorData::default()
            });
            let prep = prepare_node_strokes(&mut ctx, &n, &n.id, 40.0, 30.0).unwrap();
            let path = ctx.build_node_path_for_ctx(&n, 40.0, 30.0).unwrap();
            let pid = ctx.push_skia_path(&path.unwrap()).unwrap();
            let (ts, shape) = (Transform2D::identity(), Some((pid, PathFillRule::NonZero)));
            emit_node_strokes(&mut ctx, &n, ts, 40.0, 30.0, shape, prep).unwrap();
            let (dl, diags) = ctx.finish_with_diagnostics();
            use PaintCmd::{FillPath, PopClip, PushClip};
            let clip = match dl.commands.as_slice() {
                [FillPath { .. }] => None,
                [PushClip { path, inverted, .. }, FillPath { .. }, PopClip] if *path == pid => {
                    Some(*inverted)
                }
                other => panic!("unexpected commands: {other:?}"),
            };
            let fell_back = |d: &CapabilityDiagnostic| d.code == "StrokeAlignClosureFallback";
            (clip, diags.iter().any(fell_back))
        };
        let (closed, open) = ("M 0 0 L 40 0 L 40 30 Z", "M 0 0 L 40 0 L 40 30");
        assert_eq!(run(closed, Inside, None), (Some(false), false));
        assert_eq!(run(closed, Outside, None), (Some(true), false));
        assert_eq!(run(closed, Center, None), (None, false));
        assert_eq!(run(open, Inside, None), (None, false));
        assert_eq!(run(open, Outside, None), (None, false));
        let (chevron, triangle) = ([(0, 1), (1, 2)], [(0, 1), (1, 2), (2, 0)]);
        assert_eq!(run(closed, Inside, Some(&chevron)), (None, false));
        assert_eq!(run(closed, Outside, Some(&triangle)), (Some(true), false));
        assert_eq!(run(closed, Inside, Some(&[])), (Some(false), true));
    }

    #[test]
    fn expand_stroke_scales_align_clips_dashed_rrect_and_arrows() {
        use StrokeAlign::{Center, Inside, Outside};
        use StrokeAlignClip as Clip;
        let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
        let (r8, sz) = (CornerRadii::uniform(8.0), [40.0, 20.0]);
        let rrect = build_skia_order_rrect([0.0, 0.0, 40.0, 20.0], [8.0; 4], 0.0).unwrap();
        let curved = PathData::from_tiny_skia_path(&rrect);
        let run = |p: &PathData, sp: &StrokeSpec, sc| {
            expand_stroke_path_for_scale(p, sz, sp, sc, &budget)
                .unwrap()
                .unwrap()
        };
        let mut sp = StrokeSpec {
            weight: 2.0,
            align: Center,
            cap: StrokeCap::None,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: vec![],
            dash_offset: 0.0,
            dashed_rrect: None,
            open_shape: false,
            svg_hairline_compat: false,
        };
        let (e1, e2) = (run(&curved, &sp, 1.0), run(&curved, &sp, 2.0));
        assert!(e1.align_clip == Clip::None && e1.arrow_caps_path.is_none());
        assert!(e2.stroke_path.verbs.len() >= e1.stroke_path.verbs.len());
        assert!(e2.estimated_bytes() > 0);
        sp.align = Inside;
        assert_eq!(run(&curved, &sp, 1.0).align_clip, Clip::Inside);
        sp.align = Outside;
        assert_eq!(run(&curved, &sp, 1.0).align_clip, Clip::Outside);

        (sp.align, sp.dash_pattern, sp.dashed_rrect) = (Inside, vec![4.0, 2.0], Some((r8, 0.0)));
        let de = run(&curved, &sp, 1.0);
        assert!(de.align_clip == Clip::None && de.arrow_caps_path.is_none());
        assert!(!de.stroke_path.is_empty());

        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.line_to(40.0, 0.0);
        let line = PathData::from_tiny_skia_path(&pb.finish().unwrap());
        (sp.dash_pattern, sp.dashed_rrect, sp.open_shape) = (vec![], None, true);
        for cap in [StrokeCap::LineArrow, StrokeCap::TriangleArrow] {
            sp.cap = cap;
            let ae = run(&line, &sp, 1.0);
            assert_eq!(ae.align_clip, Clip::None);
            assert!(!ae.arrow_caps_path.as_ref().unwrap().is_empty());
            assert!(ae.estimated_bytes() > ae.stroke_path.estimated_bytes());
        }
    }
}
