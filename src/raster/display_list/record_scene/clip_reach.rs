//! Whether a clip cuts anything of what was recorded under it.

use crate::error::DesignResult;
use crate::ir::{BlurKernel, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::layer_bounds::stroke_box;
use crate::raster::shadow_box::{self, Extent, Throw};

use super::super::record_silhouette::{Convex, STROKE_OUTLINE_SCALE, SceneBox, join, to_scene};
use super::super::{
    DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint,
    StrokeAlignClip, expand_stroke_path_for_scale,
};

const EVERYTHING: SceneBox = [f32::MIN, f32::MIN, f32::MAX, f32::MAX];

fn mapped(ts: &Transform2D, [x0, y0, x1, y1]: SceneBox) -> SceneBox {
    let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    PathData::compute_bounds(&corners.map(|corner| to_scene(ts, corner)))
}

fn grown([x0, y0, x1, y1]: SceneBox, by: f32) -> SceneBox {
    [x0 - by, y0 - by, x1 + by, y1 + by]
}

/// The common part of two boxes; `None` if they do not overlap.
fn common(a: SceneBox, b: SceneBox) -> Option<SceneBox> {
    let [x0, y0] = [a[0].max(b[0]), a[1].max(b[1])];
    let [x1, y1] = [a[2].min(b[2]), a[3].min(b[3])];
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

fn path_box(builder: &DisplayListBuilder, path: PathId, ts: &Transform2D) -> Option<SceneBox> {
    let data = builder.path(path).filter(|data| !data.is_empty())?;
    Some(mapped(ts, data.bounds))
}

fn source_box(builder: &DisplayListBuilder, source: &EffectSource) -> Option<SceneBox> {
    known(shadow_box::source_box(builder, source))
}

/// `None` for a box that holds nothing.
fn known(extent: Extent) -> Option<SceneBox> {
    match extent {
        Extent::Empty => None,
        Extent::Known(bounds) => Some(bounds.map(|v| v as f32)),
        Extent::Unknown => Some(EVERYTHING),
    }
}

/// The largest factor by which a transform stretches a length.
fn stretch(ts: &Transform2D) -> f32 {
    ts.m00.hypot(ts.m10) + ts.m01.hypot(ts.m11)
}

fn shows(paint: &ResolvedPaint, opacity: f32) -> bool {
    let is_clear = |color: ColorRgba| color.a <= 0.0;
    opacity > 0.0 && !paint.constant_color().is_some_and(is_clear)
}

/// A box around everything that a command draws; `None` if it draws nothing itself.
fn drawn_box(builder: &DisplayListBuilder, cmd: &PaintCmd) -> Option<SceneBox> {
    match cmd {
        PaintCmd::FillPath {
            path,
            transform,
            paint,
            opacity,
            ..
        } if shows(paint, *opacity) => path_box(builder, *path, transform),
        PaintCmd::StrokePath {
            path,
            transform,
            node_size,
            stroke,
            paint,
            opacity,
            ..
        } if shows(paint, *opacity) => {
            known(stroke_box(builder, *path, transform, *node_size, stroke))
        }
        PaintCmd::FillBoolean {
            bool_id,
            paint,
            opacity,
            ..
        } if shows(paint, *opacity) => source_box(builder, &EffectSource::Boolean(*bool_id)),
        PaintCmd::StrokeBoolean {
            bool_id,
            transform,
            weight,
            paint,
            opacity,
            ..
        } if shows(paint, *opacity) => {
            let found = source_box(builder, &EffectSource::Boolean(*bool_id));
            found.map(|found| grown(found, weight * stretch(transform)))
        }
        PaintCmd::DropShadow {
            source,
            color,
            offset,
            radius,
            spread,
            ..
        } if color.a > 0.0 => {
            let throw = Throw {
                offset: offset.map(f64::from),
                // What the clip does to a layer is a rule of Figma, which blurs with this kernel.
                blur: f64::from(BlurKernel::Tent.reach(radius.max(0.0))),
                spread: f64::from(*spread),
            };
            known(shadow_box::shadow_box(builder, source, throw))
        }
        PaintCmd::DrawSvgIcon {
            transform,
            node_size: [w, h],
            ..
        }
        | PaintCmd::DrawInlineImage {
            transform,
            node_size: [w, h],
            ..
        } => Some(mapped(transform, [0.0, 0.0, *w, *h])),
        _ => None,
    }
}

/// The box of what a stroke draws, for one whose joins and heads may reach beyond the clip but need not.
fn outlined_box(
    builder: &DisplayListBuilder,
    cmd: &PaintCmd,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<SceneBox>> {
    let PaintCmd::StrokePath {
        path,
        transform,
        node_size,
        stroke,
        ..
    } = cmd
    else {
        return Ok(drawn_box(builder, cmd));
    };
    let Some(data) = builder.path(*path) else {
        return Ok(None);
    };
    let scale = STROKE_OUTLINE_SCALE;
    let Some(drawn) = expand_stroke_path_for_scale(data, *node_size, stroke, scale, budget)? else {
        return Ok(None);
    };
    let line = match drawn.align_clip {
        StrokeAlignClip::Inside => data,
        StrokeAlignClip::None | StrokeAlignClip::Outside => &drawn.stroke_path,
    };
    let boxes = [Some(line), drawn.arrow_caps_path.as_ref()].into_iter();
    let boxes = boxes.flatten().filter(|path| !path.is_empty());
    let boxes = boxes.map(|path| mapped(transform, path.bounds));
    Ok(boxes.reduce(join))
}

/// Whether the clip `(path, rule, transform)` may cut something of the commands from `start` on, which are balanced.
pub(super) fn cuts_content(
    builder: &DisplayListBuilder,
    (path, rule, transform): (PathId, PathFillRule, Transform2D),
    start: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<bool> {
    let outline = builder.path(path);
    let Some(outline) = outline.and_then(|data| Convex::of(data, rule, &transform)) else {
        return Ok(true);
    };
    // What the clips opened since `start` leave; `None` where they leave nothing.
    let mut open: Vec<Option<SceneBox>> = vec![Some(EVERYTHING)];
    for cmd in builder.commands.iter().skip(start) {
        let around = open.last().copied().flatten();
        match cmd {
            PaintCmd::PushClip {
                path,
                transform,
                inverted,
                ..
            } => open.push(if *inverted {
                around
            } else {
                let clip = path_box(builder, *path, transform);
                around.zip(clip).and_then(|(a, b)| common(a, b))
            }),
            PaintCmd::PopClip => {
                open.pop();
            }
            PaintCmd::PushIsolatedLayer {
                layer_blur_radius: Some(_),
                ..
            } => return Ok(true),
            _ => {
                let is_cut = |drawn: Option<SceneBox>| {
                    let shown = around.zip(drawn).and_then(|(a, b)| common(a, b));
                    shown.is_some_and(|shown| !outline.holds(shown))
                };
                if is_cut(drawn_box(builder, cmd)) && is_cut(outlined_box(builder, cmd, budget)?) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
