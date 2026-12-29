//! Exact GPU tests for pass-through blurred groups (D8) and turned background blurs (E1).

use akort_design::ir::{BlendMode, FigmaRounding, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, PaintCmd, PathFillRule,
};
use akort_design::raster::gpu::ForcedSlices;

use super::harness::{Canvas, Gpu, MODES, View, fill, list, rect_path, unit};
use super::translucent::assert_whole_and_sliced;

const SIZE: [u32; 2] = [160, 160];

fn rot_around(deg: f32, cx: f32, cy: f32, w: f32, h: f32) -> Transform2D {
    let r = deg.to_radians();
    let (c, s) = (r.cos(), r.sin());
    let (hx, hy) = (w * 0.5, h * 0.5);
    Transform2D {
        m00: c,
        m01: -s,
        m02: cx - (c * hx - s * hy),
        m10: s,
        m11: c,
        m12: cy - (s * hx + c * hy),
    }
}

fn opaque_page(color: [u8; 4]) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    DisplayListBuilder::new([0.0; 4], Some(unit(color)), budget)
        .unwrap()
        .finish()
}

fn whole_pixels(gpu: &mut Gpu, dl: &DisplayList, view: View) -> Vec<[u8; 4]> {
    gpu.force_slices(ForcedSlices::Grid([1, 1]));
    let (pixels, found) = gpu.premultiplied_with_diagnostics(dl, view);
    let other = found.iter().find(|diag| diag.code != "GpuTestSlices");
    assert_eq!(other, None, "{found:?}");
    pixels
}

#[test]
fn blurred_passthrough_group_fades_over_clear_and_sliced_matches_whole() {
    let Some(mut gpu) = Gpu::open("blurred_passthrough_group_fades_over_clear") else {
        return;
    };
    let make = |blend_mode: BlendMode| {
        list(|b| {
            b.push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 0.3,
                blend_mode,
                layer_blur_radius: Some(8.0),
                bg_blurs: Vec::new(),
                bounds_hint: None,
            })
            .unwrap();
            let a = rect_path(b, [30.0, 30.0, 95.0, 95.0]);
            let c = rect_path(b, [65.0, 65.0, 130.0, 130.0]);
            b.push_cmd(fill(a, [220, 60, 40, 255])).unwrap();
            b.push_cmd(fill(c, [40, 140, 220, 255])).unwrap();
            b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        })
    };
    let pass_dl = make(BlendMode::PassThrough);
    let norm_dl = make(BlendMode::Normal);
    for rounding in MODES {
        let view = View {
            size: SIZE,
            canvas: Canvas::Double,
            background: None,
            rounding,
        };
        let pass_px = whole_pixels(&mut gpu, &pass_dl, view);
        let norm_px = whole_pixels(&mut gpu, &norm_dl, view);
        assert_ne!(
            pass_px, norm_px,
            "PassThrough blurred group must use S6p fade_seeded(over), not S7+S2"
        );
        assert_whole_and_sliced(
            &mut gpu,
            "blurred_passthrough_group",
            &pass_dl,
            view,
            &pass_px,
        );
    }
}

#[test]
fn turned_glass_whole_matches_sliced_across_paired_and_oblique_angles() {
    let Some(mut gpu) = Gpu::open("turned_glass_whole_matches_sliced") else {
        return;
    };
    for deg in [0.1_f32, 20.0, 45.0] {
        let dl = list(|b| {
            b.set_underlay(opaque_page([0, 0, 0, 255]));
            let frame = rect_path(b, [0.0, 0.0, 160.0, 160.0]);
            b.push_cmd(fill(frame, [0, 0, 0, 255])).unwrap();
            let line = rect_path(b, [0.0, 0.0, 1.0, 140.0]);
            let line_ts = rot_around(deg, 80.0, 80.0, 1.0, 140.0);
            b.push_cmd(PaintCmd::FillPath {
                path: line,
                fill_rule: PathFillRule::NonZero,
                transform: line_ts,
                node_size: [1.0, 140.0],
                paint: akort_design::raster::display_list::ResolvedPaint::Solid(unit([
                    255, 255, 255, 255,
                ])),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
            let glass_path = rect_path(b, [0.0, 0.0, 90.0, 90.0]);
            let glass_ts = rot_around(deg, 80.0, 80.0, 90.0, 90.0);
            b.push_cmd(PaintCmd::BackgroundBlur {
                spec: BgBlurSpec {
                    path: glass_path,
                    fill_rule: PathFillRule::NonZero,
                    transform: glass_ts,
                    radius: 8.0,
                    is_rect: false,
                    is_in_round_clip: false,
                    clip_shadow: None,
                    cut: None,
                    ink: None,
                },
                opacity: 1.0,
            })
            .unwrap();
        });
        for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
            let view = View {
                size: SIZE,
                canvas: Canvas::Double,
                background: Some(unit([0, 0, 0, 255])),
                rounding,
            };
            let whole = whole_pixels(&mut gpu, &dl, view);
            assert_whole_and_sliced(&mut gpu, &format!("turned_glass_{deg}"), &dl, view, &whole);
        }
    }
}

#[test]
fn multi_tile_turned_glass_30_13_deg_whole_matches_slices() {
    let Some(mut gpu) = Gpu::open("multi_tile_turned_glass_30_13_deg") else {
        return;
    };
    let deg = 30.13_f32;
    let size = [340_u32, 340];
    let dl = list(|b| {
        b.set_underlay(opaque_page([0, 0, 0, 255]));
        let frame = rect_path(b, [0.0, 0.0, 340.0, 340.0]);
        b.push_cmd(fill(frame, [0, 0, 0, 255])).unwrap();
        let line = rect_path(b, [0.0, 0.0, 1.0, 260.0]);
        let line_ts = rot_around(deg, 256.0, 256.0, 1.0, 260.0);
        b.push_cmd(PaintCmd::FillPath {
            path: line,
            fill_rule: PathFillRule::NonZero,
            transform: line_ts,
            node_size: [1.0, 260.0],
            paint: akort_design::raster::display_list::ResolvedPaint::Solid(unit([
                255, 255, 255, 255,
            ])),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        let glass_path = rect_path(b, [0.0, 0.0, 160.0, 160.0]);
        let glass_ts = rot_around(deg, 256.0, 256.0, 160.0, 160.0);
        b.push_cmd(PaintCmd::BackgroundBlur {
            spec: BgBlurSpec {
                path: glass_path,
                fill_rule: PathFillRule::NonZero,
                transform: glass_ts,
                radius: 8.0,
                is_rect: false,
                is_in_round_clip: false,
                clip_shadow: None,
                cut: None,
                ink: None,
            },
            opacity: 1.0,
        })
        .unwrap();
    });
    for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
        let view = View {
            size,
            canvas: Canvas::Double,
            background: Some(unit([0, 0, 0, 255])),
            rounding,
        };
        let whole = whole_pixels(&mut gpu, &dl, view);
        assert_whole_and_sliced(&mut gpu, "multi_tile_turned_glass_30_13", &dl, view, &whole);
    }
}
