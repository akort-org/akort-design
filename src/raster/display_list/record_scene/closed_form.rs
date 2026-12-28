//! Which shadows and blurs have a closed form, because Figma casts them from a rounded rect.

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, ColorRgba, Effect, EffectKind, NodeKind, NodeRecord, Paint, PaintKind, Stroke,
    StrokeAlign, Transform2D,
};
use crate::layout::ResolvedOccurrence;
use crate::raster::corner_radii::{clamp_corner_radii, radii_arr, stays_smooth};
use crate::raster::geometry::circle_radius;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::{is_plain, is_visible_paint};
use super::super::{
    DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint,
};
use super::child_boxes::{is_rect, lone_child};
use super::shadows::{is_frame, is_unclipped_frame, painted_spread};
use super::{NodeFrame, ShapePath};

/// Radii below this draw a square corner, as in `build_rounded_rect_path`.
const SQUARE_RADIUS: f32 = 1e-4;
/// Units by which four equal radii may differ.
const RADIUS_SLACK: f32 = 1e-3;
/// Units by which a child may come closer to a side than the radius.
pub(super) const GAP_SLACK: f32 = 1e-2;
/// Skew that rounding leaves in the transform of an upright node.
const SKEW_SLACK: f32 = 1e-6;
/// The same for a turned node, relative to its scale.
const TURN_SLACK: f32 = 5e-6;

/// What the children of a node show, as far as the node does not clip them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Content {
    NoneShown,
    /// With the least distance of a child's box from a side, and whether shown children all clip alongside a hidden sibling.
    WithinOutline(f32, bool),
    /// Shown children reach beyond the outline, but all are clipping frames within the node's box alongside a hidden sibling.
    ClippedWithHidden,
    BeyondOutline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShadowSide {
    Drop,
    Inner,
}

impl ShadowSide {
    /// By how much a spread grows the outline that casts the shadow.
    pub(super) fn outset(self, spread: f32) -> f32 {
        match self {
            Self::Drop => spread,
            Self::Inner => -spread,
        }
    }
}

/// The part of a shadow effect that decides how it is cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ShadowShape {
    pub(super) side: ShadowSide,
    pub(super) radius: f32,
    pub(super) spread: f32,
    pub(super) blend_mode: BlendMode,
}

impl ShadowShape {
    pub(super) fn of(effect: &Effect) -> Option<Self> {
        let (side, radius, spread) = match effect.kind {
            EffectKind::DropShadow { radius, spread, .. } => (ShadowSide::Drop, radius, spread),
            EffectKind::InnerShadow { radius, spread, .. } => (ShadowSide::Inner, radius, spread),
            EffectKind::LayerBlur { .. }
            | EffectKind::BackgroundBlur { .. }
            | EffectKind::Exotic { .. } => return None,
        };
        Some(Self {
            side,
            radius,
            spread,
            blend_mode: effect.blend_mode,
        })
    }

    pub(super) fn is_blurred(&self) -> bool {
        self.radius.is_finite() && self.radius > 0.0
    }
}

/// The rounded rect that casts a shadow, in the space of the node's outline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ClosedForm {
    /// `[x0, y0, x1, y1]` with `spread` applied, without area if that leaves nothing.
    pub(super) rect: [f32; 4],
    pub(super) radius: f32,
    /// What Figma takes of the effect's spread for this node.
    pub(super) spread: f32,
    pub(super) is_circle: bool,
}

/// The only place that decides whether a shadow of `node` takes the closed form.
pub(super) fn closed_form_rect(
    node: &NodeRecord,
    [w, h]: [f32; 2],
    transform: Transform2D,
    content: Content,
    shadow: ShadowShape,
) -> Option<ClosedForm> {
    let is_rect = matches!(
        node.kind,
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Image
    );
    let is_drop = shadow.side == ShadowSide::Drop;
    let circle = circle_radius(node, w, h);
    let is_placed = is_upright(transform) || is_turned(transform);
    let has_area = w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0;
    if !(is_rect || circle.is_some() || is_frame(node))
        || !has_area
        || !shadow.is_blurred()
        || !is_placed
        || (is_drop && fades_without_spread(node, shadow.spread))
        || !paints_its_outline(node)
    {
        return None;
    }
    // Open: no golden shows the shadow of a smooth corner, and the formula knows only arcs.
    if stays_smooth([w, h], node.corner_radii, node.corner_smoothing) {
        return None;
    }
    // Open: no golden shows a shadow under a stroke that leaves the fill (sds 9762:1184 has one, but is never drawn).
    if visible_strokes(node).any(|stroke| stroke.align != StrokeAlign::Inside) {
        return None;
    }
    let radius = match circle {
        Some(radius) => radius,
        None => equal_radius(node, w, h)?,
    };
    if is_unclipped_frame(node) {
        let has_stroke = visible_strokes(node).next().is_some();
        let is_closed = match content {
            // Open: no golden shows an inner shadow under the stroke of such a frame.
            Content::NoneShown => !(has_stroke && is_drop),
            // Open: gaps between a quarter of the radius, which is raster, and all of it.
            Content::WithinOutline(gap, clipped_with_hidden) if is_drop => {
                !has_stroke && (gap + GAP_SLACK >= radius || clipped_with_hidden)
            }
            Content::WithinOutline(_, _) => !has_stroke && radius == 0.0,
            // Open: D4-chips proves hidden sibling + clipping child(ren), not whether hidden bounds/stroke/order matter.
            Content::ClippedWithHidden => !has_stroke && is_drop,
            Content::BeyondOutline => false,
        };
        if !is_closed {
            return None;
        }
    }
    let spread = painted_spread(node, shadow.spread);
    let spread = if spread.is_finite() { spread } else { 0.0 };
    let outset = shadow.side.outset(spread);
    let ([x0, x1], [y0, y1]) = (grown(w, outset), grown(h, outset));
    // Open: no golden shows a spread of square corners, which stay square here as in today's outlines.
    let radius = if radius > 0.0 {
        (radius + outset).max(0.0)
    } else {
        0.0
    };
    Some(ClosedForm {
        rect: [x0, y0, x1, y1],
        radius,
        spread,
        is_circle: circle.is_some(),
    })
}

/// A side of length `len`, moved out at both ends; its middle if nothing is left.
fn grown(len: f32, outset: f32) -> [f32; 2] {
    let (low, high) = (-outset, len + outset);
    if low < high {
        [low, high]
    } else {
        [len / 2.0; 2]
    }
}

/// Does the transform only move, mirror and scale, by the same factor along both axes?
fn is_upright(ts: Transform2D) -> bool {
    let (x, y) = (ts.m00.abs(), ts.m11.abs());
    let has_scale = x.is_finite() && x > 0.0 && (x - y).abs() <= SKEW_SLACK * x;
    has_scale && ts.m01.abs() <= SKEW_SLACK * x && ts.m10.abs() <= SKEW_SLACK * x
}

/// Does the transform turn as well, but neither skew nor stretch?
fn is_turned(ts: Transform2D) -> bool {
    let size = ts.m00.hypot(ts.m10);
    let keeps = (ts.m00 - ts.m11).abs().max((ts.m01 + ts.m10).abs());
    let mirrors = (ts.m00 + ts.m11).abs().max((ts.m01 - ts.m10).abs());
    size.is_finite() && size > 0.0 && keeps.min(mirrors) <= TURN_SLACK * size
}

/// Figma blurs the picture of a shape whose gradient has a translucent stop, unless the shadow is spread.
pub(super) fn fades_without_spread(node: &NodeRecord, spread: f32) -> bool {
    let fades = |fill: &Paint| {
        let (PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. }) = &fill.kind
        else {
            return false;
        };
        stops.iter().any(|stop| stop.color.a < 1.0)
    };
    let mut fills = node.fills.iter().filter(|fill| is_visible_paint(fill));
    painted_spread(node, spread) == 0.0 && fills.next().is_some_and(fades) && fills.all(fades)
}

/// The rounded rect or circle that a recorded path is, and its radius; `None` for other shapes.
pub(super) fn rounded_rect_of(
    builder: &DisplayListBuilder,
    path: PathId,
) -> Option<([f32; 4], f32)> {
    if let Some(outline) = builder.rounded_rect(path) {
        let [radius, ..] = outline.radii;
        let mut radii = outline.radii.iter().chain(&outline.radii_down);
        let are_equal = radii.all(|r| (r - radius).abs() <= RADIUS_SLACK);
        let is_whole = builder.path(path)?.bounds == outline.rect;
        return (are_equal && is_whole).then_some((outline.rect, radius));
    }
    let data = builder.path(path)?;
    let [x0, y0, x1, y1] = data.bounds;
    is_rect(data).then_some(([x0, y0, x1, y1], 0.0))
}

/// The one plain shape that casts for a node without a fill, if the closed form is right for it.
pub(super) fn lone_shape(
    builder: &DisplayListBuilder,
    source: EffectSource,
    content: std::ops::Range<usize>,
) -> Option<EffectSource> {
    let EffectSource::Path {
        path,
        fill_rule,
        transform,
    } = source
    else {
        return None;
    };
    let mut fills = 0;
    for cmd in builder.commands.get(content)? {
        match cmd {
            PaintCmd::FillPath {
                path: drawn, paint, ..
            } if *drawn == path && matches!(paint, ResolvedPaint::Solid(_)) => fills += 1,
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip => {}
            // The shadows of the node itself, which have no source yet.
            PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. }
                if matches!(source, EffectSource::Path { path, .. }
                    if builder.path(*path).is_some_and(PathData::is_empty)) => {}
            // Open: no golden shows a second fill, a stroke, an effect or a layer.
            _ => return None,
        }
    }
    let (rect, radius) = rounded_rect_of(builder, path).filter(|_| fills == 1)?;
    (is_upright(transform) || is_turned(transform)).then_some(EffectSource::RoundRect {
        path,
        rect,
        radius,
        fill_rule,
        transform,
        is_circle: false,
    })
}

/// The closed form of a frame that shows nothing but one plain rect or circle, whose inside strokes and further fills do not change what it casts.
pub(super) fn lone_child_shape(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
) -> DesignResult<Option<EffectSource>> {
    let Some((child, size, transform)) = lone_child(ctx, occ, frame) else {
        return Ok(None);
    };
    let node = child.node.as_ref();
    let is_solid =
        |paint: &Paint| matches!(paint.kind, PaintKind::Solid { .. }) && is_plain(paint.blend_mode);
    // Read from Figma's cells `child-image*` in `P1-images-2`, where the frame clips nothing.
    let is_known = |paint: &Paint| {
        let is_picture = matches!(paint.kind, PaintKind::Image { .. });
        is_solid(paint) || (is_picture && is_plain(paint.blend_mode))
    };
    let mut paints = node.fills.iter().filter(|fill| is_visible_paint(fill));
    // Open: no golden shows other paints, effects or modes of such a child, nor one within another frame.
    let is_plain_shape = matches!(
        node.kind,
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Ellipse
    ) && paints.all(is_known)
        && visible_strokes(node).all(|stroke| is_solid(&stroke.paint))
        && is_plain(node.blend_mode)
        && !node.is_mask
        && !node.effects.iter().any(|effect| effect.visible)
        && visible_strokes(occ.node.as_ref()).next().is_none();
    if !is_plain_shape {
        return Ok(None);
    }
    let any_blur = ShadowShape {
        side: ShadowSide::Drop,
        radius: 1.0,
        spread: 0.0,
        blend_mode: BlendMode::Normal,
    };
    let form = closed_form_rect(node, size, transform, Content::NoneShown, any_blur);
    let Some(form) = form else {
        return Ok(None);
    };
    let Some((path, fill_rule)) = ShapePath::build(ctx, node, size[0], size[1])?.recorded(ctx)?
    else {
        return Ok(None);
    };
    super::fading::note_fading_image(ctx, node, path, (size, transform))?;
    Ok(Some(EffectSource::RoundRect {
        path,
        rect: form.rect,
        radius: form.radius,
        fill_rule,
        transform,
        is_circle: form.is_circle,
    }))
}

/// The radius of four equal corners as they are drawn; `None` if they differ.
fn equal_radius(node: &NodeRecord, w: f32, h: f32) -> Option<f32> {
    let radii = radii_arr(clamp_corner_radii(w, h, node.corner_radii));
    // Two corners never exceed the side they share, so only the smallest surely fits in half of it.
    let least = radii.into_iter().fold(f32::INFINITY, f32::min);
    let are_equal = radii.iter().all(|r| r - least <= RADIUS_SLACK);
    let radius = if least > SQUARE_RADIUS { least } else { 0.0 };
    are_equal.then_some(radius)
}

/// Is there a fill that the recorder draws over the whole outline?
fn paints_its_outline(node: &NodeRecord) -> bool {
    if node.kind == NodeKind::Image && node.fills.is_empty() {
        return node.image_asset.is_some();
    }
    let is_drawn = |fill: &Paint| match &fill.kind {
        PaintKind::Solid { .. } | PaintKind::Image { .. } => true,
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => !stops.is_empty(),
        PaintKind::Video { poster_hash, .. } => poster_hash.is_some(),
        PaintKind::Pattern { .. } | PaintKind::Custom { .. } => false,
    };
    let mut fills = node.fills.iter();
    fills.any(|fill| is_visible_paint(fill) && is_drawn(fill))
}

pub(super) fn visible_strokes(node: &NodeRecord) -> impl Iterator<Item = &Stroke> {
    let sides = node.stroke_weights.as_ref();
    let sides = sides.map(|s| [s.top, s.right, s.bottom, s.left]);
    node.strokes.iter().filter(move |stroke| {
        let weights = sides.unwrap_or([stroke.weight; 4]);
        is_visible_paint(&stroke.paint) && weights.iter().any(|w| *w > 0.0)
    })
}

/// A layer blur of `radius` on nothing but one solid rect or circle, as the shadow that shows the same.
pub(super) fn blurred_rect(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    shape: &mut ShapePath,
    content: Content,
    radius: f32,
) -> DesignResult<Option<PaintCmd>> {
    let mut fills = node.fills.iter().filter(|fill| is_visible_paint(fill));
    let (Some(fill), None) = (fills.next(), fills.next()) else {
        return Ok(None);
    };
    let PaintKind::Solid { color, .. } = &fill.kind else {
        return Ok(None);
    };
    // The lowest fill of a pass-through node blends with what lies below the node, which a plain shadow cannot.
    if node.blend_mode == BlendMode::PassThrough && !is_plain(fill.blend_mode) {
        return Ok(None);
    }
    let has_one_effect = node.effects.iter().filter(|e| e.visible).count() == 1;
    let has_stroke = visible_strokes(node).next().is_some();
    if !has_one_effect || has_stroke || content != Content::NoneShown {
        return Ok(None);
    }
    let blur = ShadowShape {
        side: ShadowSide::Drop,
        radius,
        spread: 0.0,
        blend_mode: BlendMode::Normal,
    };
    let (size, transform) = ([frame.w, frame.h], frame.world_ts);
    let form = closed_form_rect(node, size, transform, content, blur);
    let Some(form) = form else {
        return Ok(None);
    };
    let Some((path, fill_rule)) = shape.recorded(ctx)? else {
        return Ok(None);
    };
    let source = EffectSource::RoundRect {
        path,
        rect: form.rect,
        radius: form.radius,
        fill_rule,
        transform,
        is_circle: form.is_circle,
    };
    Ok(Some(as_shadow(source, *color, fill.opacity, radius)))
}

/// The same for a frame without a fill that shows nothing but one such child.
pub(super) fn blurred_child(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
    radius: f32,
) -> DesignResult<Option<PaintCmd>> {
    let node = occ.node.as_ref();
    let is_bare = is_unclipped_frame(node)
        && !node.fills.iter().any(is_visible_paint)
        && node.effects.iter().filter(|e| e.visible).count() == 1;
    let lone = lone_child(ctx, occ, frame).filter(|_| is_bare);
    let Some((child, ..)) = lone else {
        return Ok(None);
    };
    let child = child.node.as_ref();
    let mut fills = child.fills.iter().filter(|fill| is_visible_paint(fill));
    let (Some(fill), None) = (fills.next(), fills.next()) else {
        return Ok(None);
    };
    let PaintKind::Solid { color, .. } = fill.kind else {
        return Ok(None);
    };
    // Open: no golden shows a child that is faded or has a stroke.
    if child.opacity < 1.0 || visible_strokes(child).next().is_some() {
        return Ok(None);
    }
    let opacity = fill.opacity;
    let source = lone_child_shape(ctx, occ, frame)?;
    Ok(source.map(|source| as_shadow(source, color, opacity, radius)))
}

fn as_shadow(source: EffectSource, color: ColorRgba, opacity: f32, radius: f32) -> PaintCmd {
    PaintCmd::DropShadow {
        source,
        color: ColorRgba {
            a: color.a * opacity.min(1.0),
            ..color
        },
        offset: [0.0; 2],
        radius,
        spread: 0.0,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    }
}

/// The outline that [`blurred_rect`] recorded at `at`; a real shadow is never alone in its layer, as its node records a fill.
pub(in crate::raster::display_list) fn blurred_rect_outline(
    commands: &[PaintCmd],
    at: usize,
) -> Option<(PathId, PathFillRule, Transform2D)> {
    let PaintCmd::DropShadow {
        source:
            EffectSource::RoundRect {
                path,
                fill_rule,
                transform,
                ..
            },
        color,
        offset: [0.0, 0.0],
        spread: 0.0,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        ..
    } = commands.get(at)?
    else {
        return None;
    };
    let opens = commands.get(at.checked_sub(1)?)?;
    let is_alone = matches!(
        (opens, commands.get(at + 1)?),
        (
            PaintCmd::PushIsolatedLayer { .. },
            PaintCmd::PopIsolatedLayer
        ) | (
            PaintCmd::PushPassThroughLayer { .. },
            PaintCmd::PopPassThroughLayer
        )
    );
    (is_alone && color.a > 0.0).then_some((*path, *fill_rule, *transform))
}
