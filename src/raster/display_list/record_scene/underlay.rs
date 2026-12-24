//! What lies behind an exported node on its page and an export leaves out, for the background blurs in it.

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, EffectKind, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta,
    Paint, PaintKind, Transform2D, UnloadedLayer,
};
use crate::layout::{
    ResolvedOccurrence, compute_transformed_render_bounds, resolve_occurrence,
    resolve_root_occurrence, transformed_rect_aabb,
};
use crate::raster::is_active_sibling_mask;
use crate::raster::transforms::{
    PlacedOccurrence, StandaloneTarget, resolve_occurrence_box, shown_page_bounds,
    transform2d_to_skia,
};

use super::super::record_ctx::RecordContext;
use super::super::{DisplayList, PaintCmd, PathFillRule, PathId, move_page_bounds};
use super::shadows::{has_visible_effect, is_frame, is_unclipped_frame, is_visible_paint};
use super::{ShapePath, record_path_fill};

/// Code of the diagnostic for a blur that does not see all that Figma shows behind it.
const INCOMPLETE: &str = "BlurBackdropIncomplete";

type Outline = (PathId, PathFillRule, Transform2D);

/// The pixels one background blur reads.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BlurBox {
    /// `[x0, y0, x1, y1]` on the page.
    bounds: [f32; 4],
    /// Whether the export draws anything before the blur.
    is_over_content: bool,
}

/// The page colour and the fills of the ancestors, if there are any and a background blur of the export can see them.
pub(in crate::raster::display_list) fn record_underlay(
    ctx: &mut RecordContext<'_>,
    target: &StandaloneTarget<'_>,
    origin: [f32; 2],
) -> DesignResult<Option<DisplayList>> {
    let blurs = blur_boxes(ctx, origin);
    if blurs.is_empty() {
        return Ok(None);
    }
    let outermost = target.ancestors.first().map_or(&target.occ, |top| &top.occ);
    let page = page_of(ctx, outermost);
    let color = page.and_then(|page| page.background);

    let crop_bounds = ctx.builder.crop_bounds;
    let mut below = RecordContext::new(ctx.inputs(), crop_bounds, color.filter(|c| c.a > 0.0))?;
    below.set_scene_origin(origin);
    record_ancestor_fills(&mut below, &target.ancestors, origin)?;
    move_page_bounds(&mut below.builder.commands, origin);
    let (underlay, diagnostics) = below.finish_with_diagnostics();
    ctx.extend_diagnostics_dedup(&diagnostics, None)?;

    report_left_out(ctx, target, page, blurs)?;
    let is_empty = underlay.background.is_none() && underlay.commands.is_empty();
    Ok((!is_empty).then_some(underlay))
}

fn page_of<'a>(ctx: &RecordContext<'a>, top: &ResolvedOccurrence<'_>) -> Option<&'a PageMeta> {
    let (doc, node) = (ctx.doc, top.node.as_ref());
    let holds_top = |id: &NodeId| *id == top.source_id || *id == node.id;
    let mut pages = doc.pages.iter();
    pages.find(|page| page.root_children.iter().any(holds_top))
}

fn blur_boxes(ctx: &RecordContext<'_>, [x, y]: [f32; 2]) -> Vec<BlurBox> {
    let (mut boxes, mut is_over_content) = (Vec::new(), false);
    for cmd in &ctx.builder.commands {
        let specs = match cmd {
            PaintCmd::BackgroundBlur { spec, .. } => std::slice::from_ref(spec),
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs,
            PaintCmd::BeginSubtree { .. } | PaintCmd::PushPassThroughLayer { .. } => continue,
            _ => {
                is_over_content = true;
                continue;
            }
        };
        boxes.extend(specs.iter().filter_map(|spec| {
            let [x0, y0, x1, y1] = ctx.builder.path(spec.path)?.bounds;
            let (min_x, min_y, max_x, max_y) =
                transformed_rect_aabb(spec.transform, x0, y0, x1, y1);
            Some(BlurBox {
                bounds: [min_x + x, min_y + y, max_x + x, max_y + y],
                is_over_content,
            })
        }));
    }
    boxes
}

fn is_shown(node: &NodeRecord) -> bool {
    node.visible && node.opacity > 0.0
}

/// Fills from the outside in; opacity and blend mode of the ancestors themselves do not count.
fn record_ancestor_fills(
    ctx: &mut RecordContext<'_>,
    ancestors: &[PlacedOccurrence<'_>],
    [x, y]: [f32; 2],
) -> DesignResult<()> {
    let (mut waiting, mut open): (Vec<Outline>, usize) = (Vec::new(), 0);
    for ancestor in ancestors {
        let node = ancestor.occ.node.as_ref();
        // On the page this hides everything further in as well.
        if !is_shown(node) {
            break;
        }
        // The operands of a Boolean take its place, and its own fills lie in them.
        if node.kind == NodeKind::BooleanOperation {
            continue;
        }
        let mut transform = ancestor.world_ts;
        transform.m02 -= x;
        transform.m12 -= y;
        let size = [ancestor.width, ancestor.height];
        let mut shape = ShapePath::build(ctx, node, size[0], size[1])?;
        let Some((path, fill_rule)) = shape.recorded(ctx)? else {
            if node.clips_content {
                break;
            }
            continue;
        };
        ctx.collect_node_paint_diagnostics(node, true, false)?;
        if node.fills.iter().any(is_visible_paint) {
            for (path, fill_rule, transform) in waiting.drain(..) {
                ctx.builder.push_cmd(PaintCmd::PushClip {
                    path,
                    fill_rule,
                    transform,
                    inverted: false,
                })?;
                open += 1;
            }
            let blends = |fill: &Paint| {
                !matches!(fill.blend_mode, BlendMode::Normal | BlendMode::PassThrough)
            };
            // The fills of an isolated group blend with each other only.
            let isolates = node.blend_mode != BlendMode::PassThrough
                && node.fills.iter().any(|f| is_visible_paint(f) && blends(f));
            if isolates {
                ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: None,
                    bg_blurs: Vec::new(),
                    bounds_hint: None,
                })?;
            }
            for fill in &node.fills {
                record_path_fill(ctx, node, fill, &[(path, fill_rule)], transform, size)?;
            }
            if isolates {
                ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
            }
        }
        if node.clips_content {
            waiting.push((path, fill_rule, transform));
        }
    }
    for _ in 0..open {
        ctx.builder.push_cmd(PaintCmd::PopClip)?;
    }
    Ok(())
}

/// Names every node below the export that meets a blur, and every ancestor that draws more than its fills there.
fn report_left_out<'a>(
    ctx: &mut RecordContext<'a>,
    target: &StandaloneTarget<'_>,
    page: Option<&PageMeta>,
    mut blurs: Vec<BlurBox>,
) -> DesignResult<()> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let root = target.occ.node.as_ref();
    let (.., w, h) =
        resolve_occurrence_box(resolved, &target.occ.occ_id, root, target.parent_origin);
    blurs.retain(|blur| {
        !(blur.is_over_content && backs(root, target.root_world_ts, [w, h], blur.bounds))
    });

    let mut inner = &target.occ;
    for (depth, parent) in target.ancestors.iter().enumerate().rev() {
        if blurs.is_empty() {
            return Ok(());
        }
        let node = parent.occ.node.as_ref();
        let mut siblings = parent.occ.children.clone();
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|al| al.reverse_z_index)
        {
            siblings.reverse();
        }
        let window = clip_window(&target.ancestors[..=depth]);
        let own = siblings.iter().position(|(id, _)| *id == inner.occ_id);
        for (id, source) in siblings.iter().take(own.unwrap_or(0)) {
            let bounds = shown_page_bounds(doc, resolved, id, source, Some(parent));
            let sibling = resolve_occurrence(doc, resolved, id, source);
            report_sibling(ctx, sibling, bounds, window, &blurs)?;
        }
        report_more_than_fills(ctx, parent, &blurs)?;
        let size = [parent.width, parent.height];
        blurs.retain(|blur| !backs(node, parent.world_ts, size, blur.bounds));
        inner = &parent.occ;
    }
    let Some(page) = page.filter(|_| !blurs.is_empty()) else {
        return Ok(());
    };
    let is_inner = |id: &NodeId| *id == inner.source_id || *id == inner.node.id;
    let own = page.root_children.iter().position(is_inner);
    let place = |node: &'a NodeRecord| Some((node.order_key.as_str(), node.wire_guid?));
    let own_place = doc.nodes.get(&inner.source_id).and_then(place);
    let mut unloaded = unloaded_layers(doc, page)
        .take_while(|layer| own_place.is_none_or(|own| layer.key() < own))
        .peekable();
    for id in page.root_children.iter().take(own.unwrap_or(0)) {
        let upper = doc.nodes.get(id).and_then(place);
        while let Some(layer) = unloaded.next_if(|layer| upper.is_some_and(|at| layer.key() < at)) {
            report_unloaded(ctx, layer, &blurs)?;
        }
        // It is loaded without its children, for the sake of one of them.
        if let Some(layer) = unloaded.next_if(|layer| Some(layer.key()) == upper) {
            report_unloaded(ctx, layer, &blurs)?;
            continue;
        }
        let Some(sibling) = resolve_root_occurrence(doc, resolved, id) else {
            continue;
        };
        let (occ_id, source): (&OccurrenceId, _) = (&sibling.occ_id, &sibling.source_id);
        let bounds = shown_page_bounds(doc, resolved, occ_id, source, None);
        report_sibling(ctx, Some(sibling), bounds, None, &blurs)?;
    }
    for layer in unloaded {
        report_unloaded(ctx, layer, &blurs)?;
    }
    Ok(())
}

/// The layers of `page` that a scoped import left out, from bottom to top.
fn unloaded_layers<'a>(
    doc: &'a AkDesignDocument,
    page: &'a PageMeta,
) -> impl Iterator<Item = &'a UnloadedLayer> {
    let message = doc.preserved.as_ref();
    let message = message.and_then(|kept| kept.wire_store.render_only.as_ref());
    let facts = message.map(|message| &message.render_facts().unloaded_layers);
    facts
        .into_iter()
        .flat_map(|layers| layers.on_page(&page.id))
}

/// Like [`report_sibling`]; what the import could not tell counts as met.
fn report_unloaded(
    ctx: &mut RecordContext<'_>,
    layer: &UnloadedLayer,
    blurs: &[BlurBox],
) -> DesignResult<()> {
    let is_met = layer.bounds.is_some_and(|bounds| {
        let mut blurs = blurs.iter();
        blurs.any(|blur| overlaps(bounds, blur.bounds))
    });
    if !is_met && layer.bounds.is_some() && !layer.may_reach_further {
        return Ok(());
    }
    emit_left_out(ctx, &layer.id, &layer.name, is_met && !layer.may_be_hidden)
}

fn emit_left_out(
    ctx: &mut RecordContext<'_>,
    id: &NodeId,
    name: &str,
    is_certain: bool,
) -> DesignResult<()> {
    let meets = if is_certain { "meets" } else { "may meet" };
    let message = format!(
        "\"{name}\" lies below the exported node and {meets} a background blur in it, which does not see it"
    );
    ctx.emit_diag(INCOMPLETE, id.as_str(), message)
}

fn report_sibling(
    ctx: &mut RecordContext<'_>,
    sibling: Option<ResolvedOccurrence<'_>>,
    bounds: Option<[f32; 4]>,
    window: Option<[f32; 4]>,
    blurs: &[BlurBox],
) -> DesignResult<()> {
    let (Some(sibling), Some(bounds)) = (sibling, bounds) else {
        return Ok(());
    };
    let shown = window.map_or(bounds, |window| common(bounds, window));
    let is_met = blurs.iter().any(|blur| overlaps(shown, blur.bounds));
    if !is_met || is_active_sibling_mask(&sibling.node) {
        return Ok(());
    }
    emit_left_out(ctx, &sibling.node.id, &sibling.node.name, true)
}

fn report_more_than_fills(
    ctx: &mut RecordContext<'_>,
    ancestor: &PlacedOccurrence<'_>,
    blurs: &[BlurBox],
) -> DesignResult<()> {
    let node = ancestor.occ.node.as_ref();
    let (ts, w, h) = (ancestor.world_ts, ancestor.width, ancestor.height);
    let strokes = node.strokes.iter().filter(|s| is_visible_paint(&s.paint));
    let sides = node.stroke_weights.as_ref();
    let widest = strokes
        .flat_map(|s| sides.map_or([s.weight; 4], |s| [s.top, s.right, s.bottom, s.left]))
        .fold(0.0, f32::max);
    let has = |kind: fn(&EffectKind) -> bool| has_visible_effect(node, kind);
    let blurs_more = has(|e| {
        matches!(
            e,
            EffectKind::BackgroundBlur { .. } | EffectKind::LayerBlur { .. }
        )
    });
    let casts = has(|e| matches!(e, EffectKind::DropShadow { .. }));
    // Those of other nodes lie over the children.
    let strokes_below = is_unclipped_frame(node) && widest > 0.0;
    if !is_shown(node) || !(blurs_more || casts || strokes_below) {
        return Ok(());
    }
    let (x, y, width, height) = compute_transformed_render_bounds(node, ts, w, h, &[]);
    let shown = [x, y, x + width, y + height];
    let inset = if strokes_below { widest } else { 0.0 };
    let is_met = blurs.iter().any(|blur| {
        overlaps(shown, blur.bounds)
            && (blurs_more || !holds(ts, [w, h], widest_corner(node, w, h) + inset, blur.bounds))
    });
    if !is_met {
        return Ok(());
    }
    let message = "a background blur of the export lies over this node and sees only its fills, not its strokes and effects";
    ctx.emit_diag(INCOMPLETE, node.id.as_str(), message.to_owned())
}

/// What the clipping ones of `ancestors` leave visible; `None` when none of them clips.
fn clip_window(ancestors: &[PlacedOccurrence<'_>]) -> Option<[f32; 4]> {
    let clipping = ancestors.iter().filter(|a| a.occ.node.clips_content);
    let boxes = clipping.map(|a| {
        let (x0, y0, x1, y1) = transformed_rect_aabb(a.world_ts, 0.0, 0.0, a.width, a.height);
        [x0, y0, x1, y1]
    });
    boxes.reduce(common)
}

/// Whether an opaque fill of `node` hides from `bounds` all that lies further back.
fn backs(node: &NodeRecord, ts: Transform2D, [w, h]: [f32; 2], bounds: [f32; 4]) -> bool {
    let is_opaque = |fill: &Paint| {
        let hides = matches!(&fill.kind, PaintKind::Solid { color, .. } if color.a >= 1.0);
        let is_plain = matches!(fill.blend_mode, BlendMode::Normal | BlendMode::PassThrough);
        fill.visible && fill.opacity >= 1.0 && hides && is_plain
    };
    let is_box = is_frame(node)
        || matches!(
            node.kind,
            NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Image
        );
    is_shown(node)
        && is_box
        && node.fills.iter().any(is_opaque)
        && holds(ts, [w, h], widest_corner(node, w, h), bounds)
}

fn widest_corner(node: &NodeRecord, w: f32, h: f32) -> f32 {
    let radii = crate::raster::corner_radii::clamp_corner_radii(w, h, node.corner_radii);
    let corners = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    corners.into_iter().fold(0.0, f32::max)
}

/// Whether the box from the origin to `[w, h]` under `ts`, made smaller by `inset`, holds all of `bounds`.
fn holds(ts: Transform2D, [w, h]: [f32; 2], inset: f32, [x0, y0, x1, y1]: [f32; 4]) -> bool {
    /// Units by which `f32` transforms may move an edge that lies on the box.
    const SLACK: f32 = 1e-2;
    let Some(inverse) = transform2d_to_skia(ts).invert() else {
        return false;
    };
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
        .into_iter()
        .all(|(x, y)| {
            let mut point = tiny_skia::Point::from_xy(x, y);
            inverse.map_point(&mut point);
            let low = inset - SLACK;
            point.x >= low && point.y >= low && point.x <= w - low && point.y <= h - low
        })
}

fn common(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    let [x0, y0, x1, y1] = common(a, b);
    x0 < x1 && y0 < y1
}
