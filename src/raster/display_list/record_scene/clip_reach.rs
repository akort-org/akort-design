//! Whether a clip cuts anything of what was recorded under it.

use crate::ir::{ColorRgba, Transform2D};

use super::super::record_silhouette::{Convex, SceneBox, expr_bounds, to_scene};
use super::super::{
    DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint,
};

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
    match source {
        EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        }
        | EffectSource::SpreadPath {
            path, transform, ..
        } => path_box(builder, *path, transform),
        EffectSource::Boolean(id) => {
            let expr = builder.booleans.get(usize::try_from(id.0).ok()?)?;
            expr_bounds(builder, expr)
        }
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
            stroke,
            paint,
            opacity,
            ..
        } if shows(paint, *opacity) => {
            let reach = 1.5 * stroke.weight * stretch(transform);
            path_box(builder, *path, transform).map(|found| grown(found, reach))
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
            offset: [dx, dy],
            radius,
            spread,
            ..
        } if color.a > 0.0 => source_box(builder, source).map(|found| {
            let [x0, y0, x1, y1] = grown(found, radius.max(0.0) + spread.max(0.0));
            [x0 + dx, y0 + dy, x1 + dx, y1 + dy]
        }),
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

/// Whether the clip `(path, rule, transform)` may cut something of the commands from `start` on, which are balanced.
pub(super) fn cuts_content(
    builder: &DisplayListBuilder,
    (path, rule, transform): (PathId, PathFillRule, Transform2D),
    start: usize,
) -> bool {
    let outline = builder.path(path);
    let Some(outline) = outline.and_then(|data| Convex::of(data, rule, &transform)) else {
        return true;
    };
    let everything = [f32::MIN, f32::MIN, f32::MAX, f32::MAX];
    // What the clips opened since `start` leave; `None` where they leave nothing.
    let mut open: Vec<Option<SceneBox>> = vec![Some(everything)];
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
            }
            | PaintCmd::PushPassThroughLayer {
                layer_blur_radius: Some(_),
                ..
            } => return true,
            _ => {
                let shown = around
                    .zip(drawn_box(builder, cmd))
                    .and_then(|(a, b)| common(a, b));
                if shown.is_some_and(|shown| !outline.holds(shown)) {
                    return true;
                }
            }
        }
    }
    false
}
