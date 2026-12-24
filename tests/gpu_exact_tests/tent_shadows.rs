//! Closed-form shadows (S10) against the Rust functions.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::display_list::{DisplayList, PaintCmd, PathFillRule};

use super::harness::{
    Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path, unit,
};
use super::tent_reference::{Outline, Shadow, ShadowSamples, push_outline, texel_and_pass};

const SIZE: [u32; 2] = [72, 60];
/// No component is a multiple of 1/255, and no channel equals another.
const INK: ColorRgba = ColorRgba {
    r: 0.137,
    g: 0.711,
    b: 0.918,
    a: 0.6431,
};
const BLACK: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.25,
};
const PAPER: [u8; 4] = [240, 200, 90, 255];

fn views(size: [u32; 2]) -> [View; 2] {
    [
        (Canvas::Double, MODES[0]),
        // Effects are three times as large there, on a canvas half as fine.
        (Canvas::Single, MODES[1]),
    ]
    .map(|(canvas, rounding)| View {
        size,
        canvas,
        background: None,
        rounding,
    })
}

fn scene(shadows: &[Shadow]) -> DisplayList {
    list(|b| {
        for shadow in shadows {
            let command = shadow.command(b);
            b.push_cmd(command).unwrap();
        }
    })
}

fn inner(shadow: Shadow) -> Shadow {
    Shadow {
        inner: true,
        ..shadow
    }
}

/// Every shadow alone on transparent pixels.
fn assert_sources(gpu: &mut Gpu, size: [u32; 2], shadows: &[Shadow]) {
    for view in views(size) {
        for shadow in shadows {
            let samples = ShadowSamples::new(view, shadow);
            let expected = four_passes(view, |at| {
                let (texel, pass) = texel_and_pass(view, at);
                samples.source(texel, pass)
            });
            let what = format!("{shadow:?}, {:?}", view.canvas);
            assert!(expected.iter().any(|p| p[3] > 0), "{what} is invisible");
            let actual = gpu.premultiplied(&scene(&[*shadow]), view);
            assert_exact(&what, view, &actual, &expected);
        }
    }
}

#[test]
fn only_a_full_alpha_escapes_the_dither_at_full_coverage() {
    let Some(mut gpu) = Gpu::open("only_a_full_alpha_escapes_the_dither_at_full_coverage") else {
        return;
    };
    let [opaque, half] = [1.0, 0.5].map(|a| Shadow {
        behind_node: true,
        ..Shadow::drop(([10.0, 8.0, 60.0, 50.0], 5.0), 6.0, ColorRgba { a, ..INK })
    });
    assert_sources(&mut gpu, SIZE, &[opaque, half]);
    // At the other scale the blur is too large for these rects to reach full coverage.
    let [view, _] = views(SIZE);
    let mut alphas = |shadow| {
        let pixels = gpu.premultiplied(&scene(&[shadow]), view);
        let rows = pixels.chunks(SIZE[0] as usize).skip(24).take(8);
        let middle = rows.flat_map(|row| row[30..44].iter().map(|px| px[3]));
        middle.collect::<std::collections::BTreeSet<_>>()
    };
    assert!(alphas(opaque).into_iter().eq([255]));
    assert!(alphas(half).len() > 1);
}

#[test]
fn a_shadow_stores_the_bytes_of_the_rust_rule() {
    let Some(mut gpu) = Gpu::open("a_shadow_stores_the_bytes_of_the_rust_rule") else {
        return;
    };
    // On the pixel grid, off it, and in fractions that no raster grid holds.
    let rects: [[f32; 4]; 3] = [
        [20.0, 16.0, 52.0, 40.0],
        [17.25, 14.5, 50.0, 41.75],
        [18.1, 12.7, 41.3, 48.9],
    ];
    let mut shadows = Vec::new();
    for (index, rect) in rects.into_iter().enumerate() {
        let half = (rect[2] - rect[0]).min(rect[3] - rect[1]) / 2.0;
        for radius in [0.0, 5.3, half] {
            for blur in [0.4, 6.0, 21.7, 70.0] {
                let color = [INK, BLACK, INK][index];
                let shadow = Shadow::drop((rect, radius), blur, color);
                shadows.extend([shadow, inner(shadow)]);
            }
        }
    }
    let shown = Shadow {
        behind_node: true,
        ..shadows[4]
    };
    // A mirrored node, and one whose square corners allow two scales.
    let mirrored = Shadow {
        scale: [-1.0, 1.0],
        shift: [70.0, 1.5],
        ..Shadow::drop((rects[1], 5.3), 9.0, INK)
    };
    let stretched = Shadow {
        scale: [1.25, 0.75],
        shift: [-9.5, 6.25],
        ..Shadow::drop((rects[1], 0.0), 9.0, INK)
    };
    shadows.extend([shown, mirrored, inner(mirrored), stretched]);
    assert_sources(&mut gpu, SIZE, &shadows);
}

#[test]
fn spread_moves_the_caster_but_not_the_outline_of_the_node() {
    let Some(mut gpu) = Gpu::open("spread_moves_the_caster_but_not_the_outline") else {
        return;
    };
    let mut shadows = Vec::new();
    for radius in [0.0, 7.5] {
        let node = ([18.25, 15.5, 49.0, 42.75], radius);
        for spread in [4.5, -3.25] {
            for blur in [5.0, 26.0] {
                let shadow = Shadow::drop(node, blur, INK);
                shadows.push(shadow.spread_by(spread));
                shadows.push(inner(shadow).spread_by(spread));
            }
        }
    }
    assert_sources(&mut gpu, SIZE, &shadows);
}

#[test]
fn an_empty_caster_drops_no_shadow_and_fills_the_shape_with_an_inner_one() {
    let Some(mut gpu) = Gpu::open("an_empty_caster_drops_no_shadow") else {
        return;
    };
    let node = ([18.25, 15.5, 49.0, 42.75], 7.5);
    // Nothing is left of the last one along either axis.
    for spread in [15.375, 13.625, 40.0] {
        let filled = inner(Shadow::drop(node, 8.0, INK)).spread_by(spread);
        let nothing = Shadow::drop(node, 8.0, INK).spread_by(-spread);
        assert_sources(&mut gpu, SIZE, &[filled]);
        for view in views(SIZE) {
            let pixels = gpu.premultiplied(&scene(&[nothing]), view);
            assert!(pixels.iter().all(|pixel| *pixel == [0; 4]), "{spread}");
        }
    }
}

#[test]
fn a_clip_cuts_a_shadow_per_sample() {
    let Some(mut gpu) = Gpu::open("a_clip_cuts_a_shadow_per_sample") else {
        return;
    };
    let node = ([18.25, 15.5, 49.0, 42.75], 7.5);
    let (sin, cos) = 0.3_f32.sin_cos();
    let transform = Transform2D {
        m00: cos,
        m01: -sin,
        m02: 14.0,
        m10: sin,
        m11: cos,
        m12: -6.0,
    };
    let window = ([10.0, 12.0, 52.0, 38.0], 9.0);
    let drop = Shadow::drop(node, 14.0, INK);
    for (view, shadow) in views(SIZE)
        .into_iter()
        .flat_map(|view| [drop, inner(drop)].map(|shadow| (view, shadow)))
    {
        let dl = list(|b| {
            let path = push_outline(b, window);
            let clip = PaintCmd::PushClip {
                path,
                fill_rule: PathFillRule::NonZero,
                transform,
                inverted: false,
            };
            let shadow = shadow.command(b);
            for command in [clip, shadow, PaintCmd::PopClip] {
                b.push_cmd(command).unwrap();
            }
        });
        let (samples, clip) = (
            ShadowSamples::new(view, &shadow),
            Outline::new(view, window, transform),
        );
        let expected = four_passes(view, |at| {
            let (texel, pass) = texel_and_pass(view, at);
            if clip.contains(texel, pass) {
                samples.source(texel, pass)
            } else {
                [0; 4]
            }
        });
        let what = format!("clipped {shadow:?}, {:?}", view.canvas);
        let actual = gpu.premultiplied(&dl, view);
        assert_exact(&what, view, &actual, &expected);
    }
}

#[test]
fn stacked_shadows_blend_one_after_the_other() {
    let Some(mut gpu) = Gpu::open("stacked_shadows_blend_one_after_the_other") else {
        return;
    };
    let node = ([18.25, 15.5, 49.0, 42.75], 7.5);
    let first = Shadow::drop(node, 14.0, INK);
    let second = Shadow {
        offset: [-4.0, 5.5],
        ..Shadow::drop(node, 6.0, BLACK).spread_by(2.0)
    };
    for (stack, on_paper) in [
        [first, second],
        [second, first],
        [inner(first), inner(second)],
    ]
    .into_iter()
    .flat_map(|stack| [false, true].map(|on_paper| (stack, on_paper)))
    {
        for view in views(SIZE) {
            let dl = list(|b| {
                if on_paper {
                    let page = rect_path(b, [0.0, 0.0, 72.0, 60.0]);
                    b.push_cmd(fill(page, PAPER)).unwrap();
                }
                for shadow in &stack {
                    let command = shadow.command(b);
                    b.push_cmd(command).unwrap();
                }
            });
            let samples = stack.map(|shadow| ShadowSamples::new(view, &shadow));
            let expected = four_passes(view, |at| {
                let (texel, pass) = texel_and_pass(view, at);
                let below = if on_paper { PAPER } else { [0; 4] };
                let blend = |below, samples: &ShadowSamples| samples.over(below, texel, pass);
                samples.iter().fold(below, blend)
            });
            let what = format!("{stack:?} on paper {on_paper}, {:?}", view.canvas);
            let actual = gpu.premultiplied(&dl, view);
            assert_exact(&what, view, &actual, &expected);
        }
    }
}

/// The shadow in a layer over `bounds`, or over the bounds that the renderer derives.
fn layered(shadow: &Shadow, bounds: Option<[f32; 4]>) -> DisplayList {
    list(|b| {
        let layer = PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: bounds,
        };
        let shadow = shadow.command(b);
        for command in [layer, shadow, PaintCmd::PopIsolatedLayer] {
            b.push_cmd(command).unwrap();
        }
    })
}

/// What a layer leaves of the shadow inside `kept`, in output pixels.
fn layer_reference(view: View, shadow: &Shadow, kept: [i32; 4]) -> Vec<[u8; 4]> {
    let samples = ShadowSamples::new(view, shadow);
    let per_px = if view.canvas == Canvas::Double { 2 } else { 1 };
    let [left, top, right, bottom] = kept.map(|v| v * per_px);
    four_passes(view, |at| {
        let (texel, pass) = texel_and_pass(view, at);
        let inside = (left..right).contains(&texel[0]) && (top..bottom).contains(&texel[1]);
        if !inside {
            return [0; 4];
        }
        samples.source(texel, pass)
    })
}

#[test]
fn a_frame_that_starts_elsewhere_gives_the_same_bytes() {
    let Some(mut gpu) = Gpu::open("a_frame_that_starts_elsewhere") else {
        return;
    };
    let node = ([18.25, 15.5, 49.0, 42.75], 7.5);
    let drop = Shadow::drop(node, 14.0, INK);
    let view = views(SIZE)[0];
    for shadow in [drop, inner(drop)] {
        // Layers keep two texels, that is one pixel, around their bounds.
        for (bounds, kept) in [
            ([0.0, 0.0, 72.0, 60.0], [0, 0, 72, 60]),
            ([14.0, 11.0, 61.0, 50.0], [13, 10, 62, 51]),
            ([31.0, 24.0, 72.0, 60.0], [30, 23, 72, 60]),
        ] {
            let actual = gpu.premultiplied(&layered(&shadow, Some(bounds)), view);
            let expected = layer_reference(view, &shadow, kept);
            assert_exact(
                &format!("{shadow:?} in {bounds:?}"),
                view,
                &actual,
                &expected,
            );
        }
    }
}

#[test]
fn a_layer_keeps_all_that_a_shadow_reaches() {
    let Some(mut gpu) = Gpu::open("a_layer_keeps_all_that_a_shadow_reaches") else {
        return;
    };
    const WIDE: [u32; 2] = [420, 60];
    let ink = ColorRgba { a: 1.0, ..INK };
    let node = ([380.25, 12.5, 400.0, 45.75], 6.0);
    let far = |blur| Shadow::drop(node, blur, ink).spread_by(30.0);
    // A tile of a pattern scales the caster and its spread, but not the spread that the command states.
    let tile = Shadow {
        scale: [1.5; 2],
        shift: [-250.0, -20.0],
        ..far(4.0)
    };
    let view = views(WIDE)[0];
    // Reaches of 280 and 696 texels lie beyond the 256 at which Gaussian kernels are cut.
    for (shadow, seen_from) in [(far(140.0), 246), (far(348.0), 246), (tile, 280)] {
        let expected = layer_reference(view, &shadow, [0, 0, WIDE[0] as i32, WIDE[1] as i32]);
        let rows = expected.chunks(WIDE[0] as usize);
        let what = format!("{shadow:?}");
        assert!(rows.map(|r| r[seen_from][3]).max().unwrap() > 0, "{what}");
        let actual = gpu.premultiplied(&layered(&shadow, None), view);
        assert_exact(&what, view, &actual, &expected);
    }
}

#[test]
fn an_opaque_shadow_is_exact_over_any_backdrop() {
    let Some(mut gpu) = Gpu::open("an_opaque_shadow_is_exact_over_any_backdrop") else {
        return;
    };
    // The shape is far from every edge of the hole, so that each sample has the full strength.
    let node = ([18.25, 15.5, 49.0, 42.75], 7.5);
    let mut shadow = inner(Shadow::drop(node, 5.0, ColorRgba { a: 1.0, ..INK }));
    shadow.offset = [80.0, 0.0];
    for view in views(SIZE) {
        let view = View {
            background: Some(unit(PAPER)),
            ..view
        };
        let samples = ShadowSamples::new(view, &shadow);
        let expected = four_passes(view, |at| {
            let (texel, pass) = texel_and_pass(view, at);
            samples.over(PAPER, texel, pass)
        });
        let actual = gpu.premultiplied(&scene(&[shadow]), view);
        assert_exact("an opaque shadow", view, &actual, &expected);
    }
}

/// The canvas crosses the end of the noise tile, and most of it lies in the shadow's faint tail.
#[test]
fn dither_repeats_on_the_canvas_and_leaves_colour_above_alpha() {
    let Some(mut gpu) = Gpu::open("dither_repeats_on_the_canvas") else {
        return;
    };
    const WIDE: [u32; 2] = [560, 48];
    let node = ([250.0, 10.0, 262.0, 30.0], 4.0);
    let shadow = Shadow::drop(node, 240.0, BLACK);
    assert_sources(&mut gpu, WIDE, &[shadow]);
    let pixels = gpu.premultiplied(&scene(&[shadow]), views(WIDE)[0]);
    let above = pixels.iter().filter(|p| p[0] > 0 && p[3] == 0).count();
    assert!(above > 100, "{above}");
}
