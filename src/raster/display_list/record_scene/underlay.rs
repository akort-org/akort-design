//! What lies behind an exported node on its page and an export leaves out, for the background blurs in it.

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, EffectKind, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta,
    Paint, PaintKind, Transform2D, UnloadedLayer, is_glass_effect,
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
use crate::variables::resolve::page_background;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::{is_plain, is_visible_paint, record_path_fills};
use super::super::{
    DisplayList, DisplayListBuilder, PaintCmd, PathData, PathFillRule, PathId, PathVerb,
    ResolvedPaint, move_page_bounds,
};
use super::shadows::{has_visible_effect, is_frame, is_unclipped_frame};
use super::{ShapePath, record_children_with_masks};

/// Code of the diagnostic for a blur that does not see all that Figma shows behind it.
const INCOMPLETE: &str = "BlurBackdropIncomplete";

type Outline = (PathId, PathFillRule, Transform2D);
/// Occurrences with their sources, from bottom to top.
type Layers = Vec<(OccurrenceId, NodeId)>;

/// The layers below an export that its background blurs meet.
#[derive(Debug, Default)]
struct LayersBelow {
    on_page: Layers,
    /// By ancestor, from the outermost.
    in_ancestors: Vec<Layers>,
}

/// The pixels one background blur reads.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BlurBox {
    /// `[x0, y0, x1, y1]` on the page.
    bounds: [f32; 4],
    /// Whether the export draws anything before the blur.
    is_over_content: bool,
    /// Whether an opaque fill of a clipping node in the export hides from it all that lies below.
    is_backed: bool,
}

/// The page colour, the fills of the ancestors and the layers below the export, if there are any and a background blur of the export can see them.
///
/// Figma blurs the canvas as it stands. Calibration node `glass-root` shows this for layers on the page; for those in an ancestor no golden does.
pub(in crate::raster::display_list) fn record_underlay(
    ctx: &mut RecordContext<'_>,
    target: &StandaloneTarget<'_>,
    origin: [f32; 2],
    export_scale: Option<f32>,
) -> DesignResult<Option<DisplayList>> {
    let blurs = blur_boxes(ctx, origin, export_scale);
    if blurs.is_empty() {
        return Ok(None);
    }
    let outermost = target.ancestors.first().map_or(&target.occ, |top| &top.occ);
    let page = page_of(ctx, outermost);
    let color = match page {
        Some(page) => page_background(ctx.doc, &ctx.resolved.tokens, page)?,
        None => None,
    };

    let crop_bounds = ctx.builder.crop_bounds;
    let mut below = RecordContext::without_notes(ctx.inputs(), crop_bounds, color)?;
    below.set_scene_origin(origin);
    let layers = layers_below(ctx, target, page, blurs)?;
    let to_scene = Transform2D {
        m02: -origin[0],
        m12: -origin[1],
        ..Transform2D::identity()
    };
    record_children_with_masks(&mut below, &layers.on_page, to_scene, None)?;
    record_ancestors(&mut below, target, &layers.in_ancestors, origin)?;
    move_page_bounds(&mut below.builder.commands, origin);
    let (underlay, diagnostics) = below.finish_with_diagnostics();
    ctx.extend_diagnostics_dedup(&diagnostics, None)?;
    ctx.builder.uses_emoji_fonts |= underlay.uses_emoji_fonts();

    let is_empty = underlay.background.is_none() && underlay.commands.is_empty();
    Ok((!is_empty).then_some(underlay))
}

fn page_of<'a>(ctx: &RecordContext<'a>, top: &ResolvedOccurrence<'_>) -> Option<&'a PageMeta> {
    let (doc, node) = (ctx.doc, top.node.as_ref());
    let holds_top = |id: &NodeId| *id == top.source_id || *id == node.id;
    let mut pages = doc.pages.iter();
    pages.find(|page| page.root_children.iter().any(holds_top))
}

/// An opaque fill whose clips are all still open.
struct Ground {
    path: PathId,
    transform: Transform2D,
    /// Its box if it is an upright rectangle.
    bounds: Option<[f32; 4]>,
    /// How many clips and layers were open around it.
    open: [usize; 2],
}

/// Follows the commands of an export to tell which fills hide all below them from a blur.
#[derive(Default)]
struct Grounds {
    clips: Vec<Option<(PathId, Transform2D)>>,
    layers: usize,
    found: Vec<Ground>,
}

impl Grounds {
    fn follow(&mut self, cmd: &PaintCmd, builder: &DisplayListBuilder) {
        match cmd {
            PaintCmd::PushClip {
                path,
                transform,
                inverted,
                ..
            } => self.clips.push((!inverted).then_some((*path, *transform))),
            PaintCmd::PopClip => {
                self.clips.pop();
            }
            PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. } => self.layers += 1,
            PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup => {
                self.layers = self.layers.saturating_sub(1)
            }
            // The source of a mask lies in no canvas.
            PaintCmd::BeginMaskContent => {
                let layers = self.layers;
                self.found.retain(|ground| ground.open[1] < layers);
            }
            PaintCmd::FillPath {
                path,
                transform,
                paint: ResolvedPaint::Solid(color),
                blend_mode: BlendMode::Normal | BlendMode::PassThrough,
                opacity,
                ..
            } if color.a >= 1.0 && *opacity >= 1.0 => self.found.push(Ground {
                path: *path,
                transform: *transform,
                bounds: builder
                    .path(*path)
                    .and_then(|path| upright_box(path, *transform)),
                open: [self.clips.len(), self.layers],
            }),
            _ => {}
        }
        // What clipped or faded a fill may have left less of it than the blur sees now.
        let open = [self.clips.len(), self.layers];
        self.found
            .retain(|ground| ground.open[0] <= open[0] && ground.open[1] <= open[1]);
    }

    /// Whether a fill covers `bounds`, or all that a clip of the same outline leaves of them.
    fn hide_the_page(&self, bounds: [f32; 4]) -> bool {
        let mut clips = self.clips.iter().flatten();
        let mut found = self.found.iter();
        found.any(|ground| {
            ground
                .bounds
                .is_some_and(|own| common(own, bounds) == bounds)
        }) || clips.any(|(path, transform)| {
            let mut found = self.found.iter();
            found.any(|ground| ground.path == *path && ground.transform == *transform)
        })
    }
}

fn upright_box(path: &PathData, ts: Transform2D) -> Option<[f32; 4]> {
    let [x0, y0, x1, y1] = path.bounds;
    let is_corner = |[x, y]: &[f32; 2]| (*x == x0 || *x == x1) && (*y == y0 || *y == y1);
    let lines = [PathVerb::LineTo; 3];
    let is_rect = path.verbs.first() == Some(&PathVerb::MoveTo)
        && path.verbs.get(1..4) == Some(&lines[..])
        && path.verbs.get(4..) == Some(&[PathVerb::Close][..])
        && path.points.iter().all(is_corner)
        // Each side of the box runs along one line of the path.
        && path.points.windows(2).all(|two| (two[0][0] == two[1][0]) != (two[0][1] == two[1][1]));
    let is_upright = ts.m01 == 0.0 && ts.m10 == 0.0;
    (is_rect && is_upright).then(|| {
        let (x0, y0, x1, y1) = transformed_rect_aabb(ts, x0, y0, x1, y1);
        [x0, y0, x1, y1]
    })
}

fn glass_scene_reach(ts: Transform2D, reach_design: f64) -> f32 {
    let sx = f64::from(ts.m00).hypot(f64::from(ts.m10));
    let sy = f64::from(ts.m01).hypot(f64::from(ts.m11));
    let scale = sx.max(sy).max(1.0);
    let scaled = reach_design * scale;
    if scaled.is_finite() {
        scaled as f32
    } else {
        0.0
    }
}

/// The blurs that may see below the export.
fn blur_boxes(
    ctx: &RecordContext<'_>,
    [x, y]: [f32; 2],
    export_scale: Option<f32>,
) -> Vec<BlurBox> {
    let (mut boxes, mut is_over_content) = (Vec::new(), false);
    let mut grounds = Grounds::default();
    for (cmd_idx, cmd) in ctx.builder.commands.iter().enumerate() {
        let specs = match cmd {
            PaintCmd::BackgroundBlur { spec, .. } => std::slice::from_ref(spec),
            PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs,
            PaintCmd::Glass { spec, .. } => {
                if let Some(path) = ctx.builder.path(spec.path) {
                    let [x0, y0, x1, y1] = path.bounds;
                    let (min_x, min_y, max_x, max_y) =
                        transformed_rect_aabb(spec.transform, x0, y0, x1, y1);
                    let reach = glass_scene_reach(
                        spec.transform,
                        spec.params.backdrop_reach_design(export_scale),
                    );
                    let local = [min_x - reach, min_y - reach, max_x + reach, max_y + reach];
                    boxes.push(BlurBox {
                        bounds: [local[0] + x, local[1] + y, local[2] + x, local[3] + y],
                        is_over_content,
                        is_backed: grounds.hide_the_page(local),
                    });
                }
                grounds.follow(cmd, &ctx.builder);
                continue;
            }
            PaintCmd::BeginSubtree { .. } => continue,
            PaintCmd::PushPassThroughLayer { .. } => {
                grounds.follow(cmd, &ctx.builder);
                continue;
            }
            _ => {
                grounds.follow(cmd, &ctx.builder);
                is_over_content = true;
                continue;
            }
        };
        boxes.extend(specs.iter().enumerate().filter_map(|(slot, spec)| {
            let [x0, y0, x1, y1] = ctx.builder.path(spec.path)?.bounds;
            let (min_x, min_y, max_x, max_y) =
                transformed_rect_aabb(spec.transform, x0, y0, x1, y1);
            let reach = ctx
                .builder
                .progressive_bg_blur(cmd_idx, slot)
                .map_or(0.0, |prog| {
                    let design = crate::raster::exact::progressive_blur::progressive_bg_backdrop_reach_design(
                        prog.max_radius(),
                        prog.s_theta(),
                        export_scale,
                    );
                    glass_scene_reach(spec.transform, design)
                });
            let local = [min_x - reach, min_y - reach, max_x + reach, max_y + reach];
            Some(BlurBox {
                bounds: [local[0] + x, local[1] + y, local[2] + x, local[3] + y],
                is_over_content,
                is_backed: grounds.hide_the_page(local),
            })
        }));
        grounds.follow(cmd, &ctx.builder);
    }
    boxes
}

fn is_shown(node: &NodeRecord) -> bool {
    node.visible && node.opacity > 0.0
}

fn open_clips(ctx: &mut RecordContext<'_>, waiting: &mut Vec<Outline>) -> DesignResult<usize> {
    let count = waiting.len();
    for (path, fill_rule, transform) in waiting.drain(..) {
        ctx.builder.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule,
            transform,
            inverted: false,
        })?;
    }
    Ok(count)
}

/// Fills and `layers` from the outside in; opacity and blend mode of the ancestors themselves do not count.
fn record_ancestors(
    ctx: &mut RecordContext<'_>,
    target: &StandaloneTarget<'_>,
    layers: &[Layers],
    [x, y]: [f32; 2],
) -> DesignResult<()> {
    let (mut waiting, mut open): (Vec<Outline>, usize) = (Vec::new(), 0);
    for (at, ancestor) in target.ancestors.iter().enumerate() {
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
        let outline = shape.recorded(ctx)?;
        if outline.is_none() && node.clips_content {
            break;
        }
        if outline.is_some() {
            ctx.collect_node_paint_diagnostics(node, true, false)?;
        }
        if let Some((path, fill_rule)) = outline.filter(|_| node.fills.iter().any(is_visible_paint))
        {
            open += open_clips(ctx, &mut waiting)?;
            // The fills of an isolated group blend with each other only.
            let isolates = node.blend_mode != BlendMode::PassThrough
                && node
                    .fills
                    .iter()
                    .any(|f| is_visible_paint(f) && !is_plain(f.blend_mode));
            if isolates {
                ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: None,
                    bg_blurs: Vec::new(),
                    bounds_hint: None,
                })?;
            }
            record_path_fills(ctx, node, &[(path, fill_rule)], transform, size)?;
            if isolates {
                ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
            }
        }
        if let Some((path, fill_rule)) = outline.filter(|_| node.clips_content) {
            waiting.push((path, fill_rule, transform));
        }
        if let Some(layers) = layers.get(at).filter(|layers| !layers.is_empty()) {
            open += open_clips(ctx, &mut waiting)?;
            record_children_with_masks(ctx, layers, transform, Some(ancestor.abs_origin))?;
        }
    }
    for _ in 0..open {
        ctx.builder.push_cmd(PaintCmd::PopClip)?;
    }
    Ok(())
}

/// Finds the layers below the export that meet a blur; names those that cannot be drawn, and every ancestor that draws more than its fills there.
fn layers_below<'a>(
    ctx: &mut RecordContext<'a>,
    target: &StandaloneTarget<'_>,
    page: Option<&PageMeta>,
    mut blurs: Vec<BlurBox>,
) -> DesignResult<LayersBelow> {
    let (doc, resolved) = (ctx.doc, ctx.resolved);
    let mut found = LayersBelow {
        in_ancestors: vec![Layers::new(); target.ancestors.len()],
        ..LayersBelow::default()
    };
    let export: [f32; 4] = target.crop_bounds.into();
    let root = target.occ.node.as_ref();
    let (.., w, h) =
        resolve_occurrence_box(resolved, &target.occ.occ_id, root, target.parent_origin);
    blurs.retain(|blur| {
        !blur.is_backed
            && !(blur.is_over_content && backs(root, target.root_world_ts, [w, h], blur.bounds))
    });

    let mut inner = &target.occ;
    for (depth, parent) in target.ancestors.iter().enumerate().rev() {
        if blurs.is_empty() {
            return Ok(found);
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
        let layers = &mut found.in_ancestors[depth];
        for (id, source) in siblings.iter().take(own.unwrap_or(0)) {
            let bounds = shown_page_bounds(doc, resolved, id, source, Some(parent));
            let sibling = resolve_occurrence(doc, resolved, id, source);
            keep_sibling(ctx, layers, sibling, bounds, (window, export), &blurs)?;
        }
        drop_unused_masks(ctx, layers);
        report_more_than_fills(ctx, parent, &blurs)?;
        let size = [parent.width, parent.height];
        blurs.retain(|blur| !backs(node, parent.world_ts, size, blur.bounds));
        inner = &parent.occ;
    }
    let Some(page) = page.filter(|_| !blurs.is_empty()) else {
        return Ok(found);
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
        let layers = &mut found.on_page;
        keep_sibling(ctx, layers, Some(sibling), bounds, (None, export), &blurs)?;
    }
    drop_unused_masks(ctx, &mut found.on_page);
    for layer in unloaded {
        report_unloaded(ctx, layer, &blurs)?;
    }
    Ok(found)
}

/// A mask counts only for a layer that follows it.
fn drop_unused_masks(ctx: &RecordContext<'_>, layers: &mut Layers) {
    let is_mask = |(id, source): &(OccurrenceId, NodeId)| {
        resolve_occurrence(ctx.doc, ctx.resolved, id, source)
            .is_some_and(|occ| is_active_sibling_mask(&occ.node))
    };
    while layers.pop_if(|layer| is_mask(layer)).is_some() {}
}

/// Whether anything that shows in `occ` has an effect that `matches`.
fn holds_effect(
    ctx: &RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    matches: fn(&EffectKind) -> bool,
) -> bool {
    let node = occ.node.as_ref();
    is_shown(node)
        && (has_visible_effect(node, matches)
            || occ.children.iter().any(|(id, source)| {
                resolve_occurrence(ctx.doc, ctx.resolved, id, source)
                    .is_some_and(|child| holds_effect(ctx, &child, matches))
            }))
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

/// Names a layer that was not loaded where a blur meets it; what the import could not tell counts as met.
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

/// Adds a layer that a blur meets to `layers`, and every mask, because it may be one of theirs.
fn keep_sibling(
    ctx: &mut RecordContext<'_>,
    layers: &mut Layers,
    sibling: Option<ResolvedOccurrence<'_>>,
    bounds: Option<[f32; 4]>,
    (window, export): (Option<[f32; 4]>, [f32; 4]),
    blurs: &[BlurBox],
) -> DesignResult<()> {
    let (Some(sibling), Some(bounds)) = (sibling, bounds) else {
        return Ok(());
    };
    let shown = window.map_or(bounds, |window| common(bounds, window));
    let is_met = blurs.iter().any(|blur| overlaps(shown, blur.bounds));
    if !is_met && !is_active_sibling_mask(&sibling.node) {
        return Ok(());
    }
    // The underlay is no larger than the export, so a layer blur would miss what lies beside it.
    let [x0, y0, x1, y1] = common(bounds, export);
    let sticks_out = [x0, y0, x1, y1] != bounds;
    let is_glass = |e: &EffectKind| {
        matches!(e, EffectKind::BackgroundBlur { .. })
            || is_glass_effect(e)
            || crate::ir::ProgressiveBlur::of(e).is_some_and(|pb| pb.is_background)
    };
    let is_blur = |e: &EffectKind| {
        matches!(e, EffectKind::LayerBlur { .. })
            || crate::ir::ProgressiveBlur::of(e).is_some_and(|pb| !pb.is_background)
            || crate::ir::active_texture_output_reach(e) > 0.0
    };
    if holds_effect(ctx, &sibling, is_glass) || (sticks_out && holds_effect(ctx, &sibling, is_blur))
    {
        return emit_left_out(ctx, &sibling.node.id, &sibling.node.name, true);
    }
    layers.push((sibling.occ_id.clone(), sibling.source_id.clone()));
    Ok(())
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
        ) || is_glass_effect(e)
            || crate::ir::ProgressiveBlur::of(e).is_some()
            || crate::ir::active_texture_output_reach(e) > 0.0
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
