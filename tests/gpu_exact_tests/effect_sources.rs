use akort_design::ir::{BlendMode, Transform2D};
use akort_design::raster::display_list::{
    DisplayList, EffectSource, PaintCmd, PathFillRule, PathId,
};
use tiny_skia::{Path, PathBuilder, Rect};

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, list, rect_path, unit};

const SIZE: [u32; 2] = [56, 48];
/// Off the pixel grid, in the space of the path.
const RECT: [f32; 4] = [15.25, 12.5, 39.0, 33.75];
const RADII: [f32; 3] = [0.0, 6.0, 10.625];

#[derive(Debug, Clone, Copy)]
struct Shadow {
    inner: bool,
    radius: f32,
    spread: f32,
    blend_mode: BlendMode,
}

impl Shadow {
    fn cast_by(self, source: EffectSource) -> PaintCmd {
        let (color, offset) = (unit([20, 60, 200, 180]), [2.5, -3.0]);
        let Self {
            inner,
            radius,
            spread,
            blend_mode,
        } = self;
        if inner {
            return PaintCmd::InnerShadow {
                source,
                color,
                offset,
                radius,
                spread,
                blend_mode,
            };
        }
        PaintCmd::DropShadow {
            source,
            color,
            offset,
            radius,
            spread,
            show_behind_node: false,
            blend_mode,
            is_layered: false,
        }
    }
}

/// A rectangle with four equal corners.
pub fn outline([x0, y0, x1, y1]: [f32; 4], radius: f32) -> Path {
    if radius == 0.0 {
        return PathBuilder::from_rect(Rect::from_ltrb(x0, y0, x1, y1).unwrap());
    }
    let near = radius * (1.0 - 0.552_284_8);
    let mut path = PathBuilder::new();
    path.move_to(x0 + radius, y0);
    path.line_to(x1 - radius, y0);
    path.cubic_to(x1 - near, y0, x1, y0 + near, x1, y0 + radius);
    path.line_to(x1, y1 - radius);
    path.cubic_to(x1, y1 - near, x1 - near, y1, x1 - radius, y1);
    path.line_to(x0 + radius, y1);
    path.cubic_to(x0 + near, y1, x0, y1 - near, x0, y1 - radius);
    path.line_to(x0, y0 + radius);
    path.cubic_to(x0, y0 + near, x0 + near, y0, x0 + radius, y0);
    path.close();
    path.finish().unwrap()
}

/// A slight skew about the middle of the canvas.
fn skewed() -> Transform2D {
    Transform2D {
        m01: -0.2,
        m02: 0.2 * 24.0,
        ..Transform2D::identity()
    }
}

/// Shadows of one outline inside a layer, whose texture is cut to what they can reach.
fn scene(radius: f32, shadows: &[Shadow], source: impl Fn(PathId) -> EffectSource) -> DisplayList {
    list(|b| {
        let page = rect_path(b, [0.0, 0.0, 56.0, 30.0]);
        let card = b.push_tiny_skia_path(&outline(RECT, radius)).unwrap();
        let mut commands = vec![
            fill(page, [240, 200, 90, 255]),
            PaintCmd::PushIsolatedLayer {
                opacity: 0.8,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: None,
            },
        ];
        commands.extend(shadows.iter().map(|shadow| shadow.cast_by(source(card))));
        commands.push(PaintCmd::PopIsolatedLayer);
        for command in commands {
            b.push_cmd(command).unwrap();
        }
    })
}

/// The recorder never asks for these, but they must still be drawn, and reported.
#[test]
fn a_round_rect_without_a_closed_form_casts_the_shadows_of_its_path() {
    let Some(mut gpu) = Gpu::open("a_round_rect_without_a_closed_form") else {
        return;
    };
    let views = [Canvas::Double, Canvas::Single].map(|canvas| View {
        size: SIZE,
        canvas,
        background: None,
        rounding: MODES[0],
    });
    let mut shadows = Vec::new();
    for inner in [false, true] {
        for radius in [0.0, 5.0] {
            for spread in [0.0, 3.0, -2.0] {
                for blend_mode in [BlendMode::Normal, BlendMode::Multiply] {
                    shadows.push(Shadow {
                        inner,
                        radius,
                        spread,
                        blend_mode,
                    });
                }
            }
        }
    }
    let fill_rule = PathFillRule::NonZero;
    for view in views {
        for (radius, transform) in
            RADII
                .into_iter()
                .zip([Transform2D::identity(), skewed(), Transform2D::identity()])
        {
            let as_path = |path| EffectSource::Path {
                path,
                fill_rule,
                transform,
            };
            let as_rect = |path| EffectSource::RoundRect {
                path,
                rect: RECT,
                radius,
                fill_rule,
                transform,
                is_circle: false,
            };
            let empty = gpu.premultiplied(&scene(radius, &[], as_path), view);
            for shadow in &shadows {
                let is_skewed = transform != Transform2D::identity();
                // A path has no outline for the spread of a blurred shadow.
                let is_left_out = shadow.radius > 0.0 && shadow.spread != 0.0;
                if is_left_out || (shadow.radius > 0.0 && !is_skewed) {
                    continue;
                }
                let what = format!("radius {radius}, {shadow:?}");
                let shadow = std::slice::from_ref(shadow);
                let path = gpu.premultiplied(&scene(radius, shadow, as_path), view);
                let (rect, found) =
                    gpu.premultiplied_with_diagnostics(&scene(radius, shadow, as_rect), view);
                let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
                assert_eq!(codes, ["TentShadowFallback"], "{what}");
                assert_ne!(path, empty, "{what} is invisible");
                assert_exact(&what, view, &rect, &path);
            }
        }
    }
}
