//! Blend modes, gradients and image fills: the GPU against the CPU or the W3C formulas.

use std::array::from_fn;
use std::collections::BTreeSet;
use std::f64::consts::TAU;
use std::iter::successors;

use akort_design::ir::BlendMode::{Color, Hue, Luminosity, Saturation};
use akort_design::ir::{
    BlendMode, ColorRgba, GradientStop, ImageFilters, ImageScaleMode, NodeKind, NodeRecord, Paint,
    PaintKind, RgbaImage, Transform2D,
};
use akort_design::raster::exact::gradient::{
    GradientShape, GradientSpace, GradientTable, dithered_texel,
};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::{
    FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS, blend_passes, over, pass_store,
};
use akort_design::raster::{RasterOutput, RenderBackend, encode_rgba_png_deterministic};
use kurbo::Affine;
use sha2::{Digest, Sha256};

use crate::{
    ALIGNED, ANTIALIASED, Scene, assert_parity, filled, node, pixel_at, pixel_diff,
    require_gpu_or_skip,
};

type Rgb8 = [u8; 3];
type Rgb = [f64; 3];

/// Exhaustive, so a new variant does not compile until it has a place in the chain.
fn next_mode(mode: BlendMode) -> Option<BlendMode> {
    Some(match mode {
        BlendMode::PassThrough => BlendMode::Normal,
        BlendMode::Normal => BlendMode::Darken,
        BlendMode::Darken => BlendMode::Multiply,
        BlendMode::Multiply => BlendMode::LinearBurn,
        BlendMode::LinearBurn => BlendMode::ColorBurn,
        BlendMode::ColorBurn => BlendMode::Lighten,
        BlendMode::Lighten => BlendMode::Screen,
        BlendMode::Screen => BlendMode::LinearDodge,
        BlendMode::LinearDodge => BlendMode::ColorDodge,
        BlendMode::ColorDodge => BlendMode::Overlay,
        BlendMode::Overlay => BlendMode::SoftLight,
        BlendMode::SoftLight => BlendMode::HardLight,
        BlendMode::HardLight => BlendMode::Difference,
        BlendMode::Difference => BlendMode::Exclusion,
        BlendMode::Exclusion => BlendMode::Hue,
        BlendMode::Hue => BlendMode::Saturation,
        BlendMode::Saturation => BlendMode::Color,
        BlendMode::Color => BlendMode::Luminosity,
        BlendMode::Luminosity => return None,
    })
}

fn all_modes() -> Vec<BlendMode> {
    let modes: Vec<_> = successors(Some(BlendMode::PassThrough), |mode| next_mode(*mode)).collect();
    assert_eq!(modes.len(), 19);
    modes
}

const HSL_MODES: [BlendMode; 4] = [Hue, Saturation, Color, Luminosity];

/// Fills blend straight into the target; a node blends as an isolated layer.
#[derive(Debug, Clone, Copy)]
enum Route {
    Fill,
    Layer,
}

const ROUTES: [Route; 2] = [Route::Fill, Route::Layer];

fn blended(mut source: NodeRecord, route: Route, mode: BlendMode) -> NodeRecord {
    match route {
        // A Normal node is isolated, so only a pass-through node lets its fill see the backdrop.
        Route::Fill => {
            source.blend_mode = BlendMode::PassThrough;
            source.fills[0].blend_mode = mode;
        }
        Route::Layer => source.blend_mode = mode,
    }
    source
}

fn rgba([r, g, b]: Rgb8, alpha: f32) -> [f32; 4] {
    let unit = |byte: u8| f32::from(byte) / 255.0;
    [unit(r), unit(g), unit(b), alpha]
}

/// Side of one colour patch in pixels.
const PATCH: u32 = 4;

/// Columns of backdrops under rows of sources, on a transparent board.
fn patches(backdrops: &[[f32; 4]], sources: &[[f32; 4]], route: Route, mode: BlendMode) -> Scene {
    let side = PATCH as f32;
    let (width, height) = (side * backdrops.len() as f32, side * sources.len() as f32);
    let mut nodes = Vec::new();
    for (i, &color) in backdrops.iter().enumerate() {
        let xywh = [i as f32 * side, 0.0, side, height];
        let id = format!("backdrop{i}");
        nodes.push(filled(&id, NodeKind::Rectangle, xywh, color));
    }
    for (i, &color) in sources.iter().enumerate() {
        let xywh = [0.0, i as f32 * side, width, side];
        let source = filled(&format!("source{i}"), NodeKind::Rectangle, xywh, color);
        nodes.push(blended(source, route, mode));
    }
    let mut scene = Scene::board(width, height, nodes);
    scene.background = None;
    scene
}

#[test]
fn separable_modes_match_the_cpu_on_flat_patches() {
    if !require_gpu_or_skip("separable_modes_match_the_cpu_on_flat_patches") {
        return;
    }
    // Black, white and pure channels hit the zero divisors of dodge and burn.
    let sources: [Rgb8; 6] = [
        [0, 255, 140],
        [200, 64, 110],
        [96, 180, 226],
        [150, 100, 30],
        [255, 255, 255],
        [0, 0, 0],
    ];
    let backdrops: [Rgb8; 6] = [
        [40, 130, 220],
        [255, 0, 90],
        [180, 200, 64],
        [128, 110, 150],
        [0, 0, 0],
        [255, 255, 255],
    ];
    let tinted = |colors: [Rgb8; 6], alpha: f32| -> Vec<[f32; 4]> {
        let both = |color| [rgba(color, 1.0), rgba(color, alpha)];
        colors.into_iter().flat_map(both).collect()
    };
    let (sources, backdrops) = (tinted(sources, 0.5), tinted(backdrops, 0.6));

    let mut modes = all_modes();
    modes.retain(|mode| !HSL_MODES.contains(mode));
    assert_eq!(modes.len(), 15);
    for route in ROUTES {
        let mut painted: Vec<(BlendMode, RgbaImage)> = Vec::new();
        for &mode in &modes {
            let scene = patches(&backdrops, &sources, route, mode);
            let (_, cpu) = assert_parity(&format!("{mode:?} {route:?} patches"), &scene, ALIGNED);
            if mode == BlendMode::PassThrough {
                continue;
            }
            for (other, image) in &painted {
                let delta = pixel_diff(&cpu.image, image).max_delta;
                let clear = delta > 2 * ALIGNED.edge;
                assert!(clear, "{route:?}: {mode:?} and {other:?} differ by {delta}");
            }
            painted.push((mode, cpu.image));
        }
    }
}

fn lum([r, g, b]: Rgb) -> f64 {
    0.3 * r + 0.59 * g + 0.11 * b
}

fn min_max(color: Rgb) -> (f64, f64) {
    let min = color.into_iter().fold(f64::INFINITY, f64::min);
    let max = color.into_iter().fold(f64::NEG_INFINITY, f64::max);
    (min, max)
}

fn sat(color: Rgb) -> f64 {
    let (min, max) = min_max(color);
    max - min
}

fn set_sat(color: Rgb, saturation: f64) -> Rgb {
    let (min, max) = min_max(color);
    if max <= min {
        return [0.0; 3];
    }
    color.map(|c| (c - min) * saturation / (max - min))
}

fn clip_color(mut color: Rgb) -> Rgb {
    let (l, (min, max)) = (lum(color), min_max(color));
    if min < 0.0 {
        color = color.map(|c| l + (c - l) * l / (l - min));
    }
    if max > 1.0 {
        color = color.map(|c| l + (c - l) * (1.0 - l) / (max - l));
    }
    color
}

/// The W3C blend function without the `ClipColor` that ends its `SetLum`.
fn unclipped_hsl(mode: BlendMode, source: Rgb, backdrop: Rgb) -> Rgb {
    let (color, l) = match mode {
        Hue => (set_sat(source, sat(backdrop)), lum(backdrop)),
        Saturation => (set_sat(backdrop, sat(source)), lum(backdrop)),
        Color => (source, lum(backdrop)),
        Luminosity => (backdrop, lum(source)),
        separable => panic!("{separable:?} is not an HSL mode"),
    };
    let shift = l - lum(color);
    color.map(|c| c + shift)
}

fn unit(color: Rgb8) -> Rgb {
    color.map(|byte| f64::from(byte) / 255.0)
}

/// Smallest and largest channel before clipping.
fn hsl_range(mode: BlendMode, source: Rgb8, backdrop: Rgb8) -> (f64, f64) {
    min_max(unclipped_hsl(mode, unit(source), unit(backdrop)))
}

/// `(1 - as) cb + as B(cb, cs)` in bytes: the W3C compositing equation over an opaque backdrop.
fn w3c_hsl(mode: BlendMode, source: Rgb8, backdrop: Rgb8, alpha: f64) -> Rgb {
    let below = unit(backdrop);
    let blend = clip_color(unclipped_hsl(mode, unit(source), below));
    from_fn(|i| 255.0 * ((1.0 - alpha) * below[i] + alpha * blend[i]))
}

const HSL_ALPHAS: [f32; 2] = [1.0, 0.5];

fn hsl_scene(mode: BlendMode, source: Rgb8, backdrop: Rgb8, route: Route) -> Scene {
    let sources = HSL_ALPHAS.map(|alpha| rgba(source, alpha));
    patches(&[rgba(backdrop, 1.0)], &sources, route, mode)
}

/// Checks a render of [`hsl_scene`] against the formulas.
fn assert_matches_w3c(
    name: &str,
    gpu: &RasterOutput,
    mode: BlendMode,
    source: Rgb8,
    backdrop: Rgb8,
) {
    for (row, alpha) in (0_u32..).zip(HSL_ALPHAS) {
        let got = pixel_at(&gpu.image, 1, row * PATCH + 1);
        let want = w3c_hsl(mode, source, backdrop, f64::from(alpha));
        assert_eq!(got[3], 255, "{name}, alpha {alpha}");
        for (channel, expected) in want.into_iter().enumerate() {
            let error = (f64::from(got[channel]) - expected).abs();
            assert!(
                error <= 2.0,
                "{name}, alpha {alpha}: {got:?} is not {want:?}"
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Clip {
    Low,
    High,
}

/// Mode, source, backdrop and the clip they need; even bytes stay exact at half alpha.
const OUT_OF_GAMUT: [(BlendMode, Rgb8, Rgb8, Clip); 14] = [
    (Hue, [250, 220, 0], [20, 10, 90], Clip::Low),
    (Hue, [0, 240, 200], [70, 0, 30], Clip::Low),
    (Hue, [250, 240, 230], [0, 0, 120], Clip::Low),
    (Hue, [20, 0, 250], [250, 240, 100], Clip::High),
    (Saturation, [0, 250, 30], [80, 20, 30], Clip::Low),
    (Saturation, [0, 0, 250], [24, 60, 20], Clip::Low),
    (Saturation, [250, 0, 0], [250, 230, 180], Clip::High),
    (Color, [250, 220, 0], [20, 10, 90], Clip::Low),
    (Color, [0, 60, 250], [80, 10, 0], Clip::Low),
    (Color, [0, 30, 250], [250, 240, 200], Clip::High),
    (Luminosity, [20, 10, 90], [250, 220, 0], Clip::Low),
    (Luminosity, [30, 0, 40], [0, 240, 200], Clip::Low),
    (Luminosity, [0, 0, 120], [254, 200, 60], Clip::Low),
    (Luminosity, [250, 240, 220], [20, 60, 250], Clip::High),
];

// tiny-skia 0.12 skips the low clip, so the CPU is not a reference for these colours.
#[test]
fn clipped_hsl_colors_follow_the_w3c_formulas() {
    if !require_gpu_or_skip("clipped_hsl_colors_follow_the_w3c_formulas") {
        return;
    }
    for mode in HSL_MODES {
        for clip in [Clip::Low, Clip::High] {
            let covered = OUT_OF_GAMUT
                .iter()
                .any(|row| row.0 == mode && row.3 == clip);
            assert!(covered, "{mode:?} has no {clip:?} clip");
        }
    }
    for (mode, source, backdrop, clip) in OUT_OF_GAMUT {
        let (min, max) = hsl_range(mode, source, backdrop);
        let clips = match clip {
            Clip::Low => min < -0.05,
            Clip::High => min >= 0.0 && max > 1.05,
        };
        assert!(
            clips,
            "{mode:?} {source:?}: {min}..{max} needs no {clip:?} clip"
        );
        for route in ROUTES {
            let name = format!("{mode:?} {route:?} of {source:?} over {backdrop:?}");
            let gpu = hsl_scene(mode, source, backdrop, route).render(RenderBackend::Gpu);
            assert_matches_w3c(&name, &gpu, mode, source, backdrop);
        }
    }
}

fn assert_in_gamut(mode: BlendMode, source: Rgb8, backdrop: Rgb8) {
    let (min, max) = hsl_range(mode, source, backdrop);
    let inside = min >= 0.0 && max <= 1.0;
    assert!(
        inside,
        "{mode:?} of {source:?} over {backdrop:?}: {min}..{max}"
    );
}

#[test]
fn unclipped_hsl_colors_match_the_cpu_and_the_w3c_formulas() {
    if !require_gpu_or_skip("unclipped_hsl_colors_match_the_cpu_and_the_w3c_formulas") {
        return;
    }
    let pairs: [[Rgb8; 2]; 4] = [
        [[150, 110, 130], [120, 140, 100]],
        [[100, 130, 160], [150, 130, 110]],
        [[140, 120, 90], [110, 120, 150]],
        [[170, 150, 120], [120, 100, 140]],
    ];
    for mode in HSL_MODES {
        for [source, backdrop] in pairs {
            assert_in_gamut(mode, source, backdrop);
            for route in ROUTES {
                let name = format!("{mode:?} {route:?} of {source:?} over {backdrop:?}");
                let scene = hsl_scene(mode, source, backdrop, route);
                let (gpu, _) = assert_parity(&name, &scene, ALIGNED);
                assert_matches_w3c(&name, &gpu, mode, source, backdrop);
            }
        }
    }
}

/// Modelling both sample patterns gives at most 28 for `Saturation` and 16 for every other mode.
#[test]
fn blends_match_the_cpu_where_antialiased_edges_cross() {
    if !require_gpu_or_skip("blends_match_the_cpu_where_antialiased_edges_cross") {
        return;
    }
    const BASE: Rgb8 = [160, 100, 110];
    const BACKDROP: Rgb8 = [100, 100, 190];
    const SOURCE: Rgb8 = [70, 200, 140];
    const HEIGHT: u32 = 32;
    let shape = |id: &str, kind, xywh, color| filled(id, kind, xywh, rgba(color, 1.0));
    for mode in all_modes() {
        if HSL_MODES.contains(&mode) {
            assert_in_gamut(mode, SOURCE, BASE);
            assert_in_gamut(mode, SOURCE, BACKDROP);
        }
        let base = [0.0, 0.0, 56.0, HEIGHT as f32];
        let backdrop = [17.3, 3.6, 21.4, 24.8];
        let slanted = [2.4, 4.3, 25.7, 23.1];
        let curved = [29.2, 7.7, 23.3, 18.9];
        let slanted = shape("slanted", NodeKind::Polygon, slanted, SOURCE);
        let curved = shape("curved", NodeKind::Ellipse, curved, SOURCE);
        let nodes = vec![
            shape("base", NodeKind::Rectangle, base, BASE),
            shape("backdrop", NodeKind::Ellipse, backdrop, BACKDROP),
            blended(slanted, Route::Fill, mode),
            blended(curved, Route::Layer, mode),
        ];
        let scene = Scene::board(base[2], base[3], nodes);
        let (gpu, _) = assert_parity(&format!("{mode:?} edges"), &scene, ANTIALIASED);

        // These columns lie beside the backdrop ellipse, so only one edge is mixed there.
        for (columns, [x, y]) in [(0..17, [12, 18]), (39..56, [44, 17])] {
            let (inside, outside) = (pixel_at(&gpu.image, x, y), pixel_at(&gpu.image, 0, 0));
            let contrast = |&c: &usize| inside[c].abs_diff(outside[c]);
            let channel = (0..3).max_by_key(contrast).unwrap();
            let (a, b) = (inside[channel], outside[channel]);
            let (low, high) = (a.min(b), a.max(b));
            assert!(high - low >= 30, "{mode:?}: {inside:?} on {outside:?}");
            let levels: BTreeSet<u8> = columns
                .flat_map(|x| (0..HEIGHT).map(move |y| (x, y)))
                .map(|(x, y)| pixel_at(&gpu.image, x, y)[channel])
                .filter(|level| (low + 3..high - 2).contains(level))
                .collect();
            // 2x supersampling alone would give only three levels.
            let mixed = levels.len() > 3;
            assert!(
                mixed,
                "{mode:?} edge at {x},{y}: {levels:?} in {low}..{high}"
            );
        }
    }
}

struct Gradient {
    name: &'static str,
    shape: GradientShape,
    paint: fn(Vec<GradientStop>, Transform2D) -> PaintKind,
    /// `t` of a point relative to the gradient's centre.
    parameter: fn(f64, f64) -> f64,
    /// Whether `t` jumps from 1 back to 0.
    wraps: bool,
    /// Stops per colour swing of the long ramp.
    period: usize,
}

const GRADIENTS: [Gradient; 4] = [
    Gradient {
        name: "linear",
        shape: GradientShape::Linear,
        paint: |stops, transform| PaintKind::GradientLinear {
            stops,
            transform,
            interpolation: Default::default(),
        },
        parameter: |x, _| x + 0.5,
        wraps: false,
        period: 2,
    },
    Gradient {
        name: "radial",
        shape: GradientShape::Radial,
        paint: |stops, transform| PaintKind::GradientRadial {
            stops,
            transform,
            interpolation: Default::default(),
        },
        parameter: |x, y| 2.0 * x.hypot(y),
        wraps: false,
        period: 2,
    },
    // `atan2` is inexact on GPUs, so the ramp must be gentle.
    Gradient {
        name: "angular",
        shape: GradientShape::Angular,
        paint: |stops, transform| PaintKind::GradientAngular {
            stops,
            transform,
            interpolation: Default::default(),
        },
        parameter: |x, y| (y.atan2(x) / TAU).rem_euclid(1.0),
        wraps: true,
        period: 64,
    },
    Gradient {
        name: "diamond",
        shape: GradientShape::Diamond,
        paint: |stops, transform| PaintKind::GradientDiamond {
            stops,
            transform,
            interpolation: Default::default(),
        },
        parameter: |x, y| 2.0 * (x.abs() + y.abs()),
        wraps: false,
        period: 2,
    },
];

/// Whole pixels, twice as wide as high.
const GRADIENT_BOX: [f32; 4] = [4.0, 3.0, 32.0, 16.0];

/// Turned by atan(3/4) and scaled by 1.25 around the centre, exactly in `f32`.
const TURNED: Transform2D = Transform2D {
    m00: 1.0,
    m01: -0.75,
    m02: 0.375,
    m10: 0.75,
    m11: 1.0,
    m12: -0.375,
};

/// Smallest distance in `t` from a sample of the GPU to the jump at 0.5 or at the seam.
fn jump_clearance(gradient: &Gradient, ts: Transform2D) -> f64 {
    let [columns, rows] = [GRADIENT_BOX[2], GRADIENT_BOX[3]].map(|side| 2 * side as u32);
    let texels = (0..rows).flat_map(|y| (0..columns).map(move |x| (x, y)));
    let samples = texels.flat_map(|(x, y)| {
        SAMPLE_OFFSETS_SIXTEENTHS.map(|offset| {
            let [dx, dy] = offset.map(|v| f64::from(v) / 16.0);
            [
                (f64::from(x) + dx) / f64::from(columns),
                (f64::from(y) + dy) / f64::from(rows),
            ]
        })
    });
    let mut clearance = f64::INFINITY;
    for [u, v] in samples {
        let row = |a: f32, b: f32, c: f32| f64::from(a) * u + f64::from(b) * v + f64::from(c);
        let (gx, gy) = (row(ts.m00, ts.m01, ts.m02), row(ts.m10, ts.m11, ts.m12));
        let t = (gradient.parameter)(gx - 0.5, gy - 0.5);
        clearance = clearance.min((t - 0.5).abs());
        if gradient.wraps {
            clearance = clearance.min(t).min(1.0 - t);
        }
    }
    clearance
}

/// [`fill_scene`] by the rule of `raster::exact` with one pass for each place in a texel, in 1/16.
fn reference(
    shape: GradientShape,
    stops: &[GradientStop],
    paint: Transform2D,
    opacity: f32,
    offsets: &[[u8; 2]],
) -> RgbaImage {
    let [left, top, width, height] = GRADIENT_BOX;
    let columns = [
        paint.m00, paint.m10, paint.m01, paint.m11, paint.m02, paint.m12,
    ];
    let node = Affine::scale(2.0) * Affine::translate((f64::from(left), f64::from(top)));
    let paint = Affine::new(columns.map(f64::from));
    let space = GradientSpace::new(shape, node, [width, height], paint).unwrap();
    let colors = stops.iter().map(|stop| (stop.position, stop.color));
    let table = GradientTable::new(shape, colors).unwrap();
    let (noise, rounding) = (NoiseTile::get().unwrap(), FigmaRounding::DEFAULT);
    let texel = |[x, y]: [u32; 2], [dx, dy]: [u8; 2]| {
        let inside = (2 * left as u32..2 * (left + width) as u32).contains(&x)
            && (2 * top as u32..2 * (top + height) as u32).contains(&y);
        if !inside {
            return [255; 4];
        }
        let point = [(x, dx), (y, dy)].map(|(at, offset)| at as f32 + f32::from(offset) / 16.0);
        let color = table.sample(space.position(point));
        let source = dithered_texel(color, opacity, noise.units_at(x, y), rounding);
        over(source, [255; 4])
    };
    let pixel = |[px, py]: [u32; 2]| -> [u8; 4] {
        let passes = offsets.iter().map(|&offset| {
            let quad = [[0, 0], [1, 0], [0, 1], [1, 1]];
            let quad = quad.map(|[x, y]| texel([2 * px + x, 2 * py + y], offset));
            from_fn(|c| pass_store(quad.map(|bytes: [u8; 4]| bytes[c]), rounding))
        });
        let passes: Vec<[u8; 4]> = passes.collect();
        match passes[..] {
            [only] => only,
            [a, b, c, d] => from_fn(|i| blend_passes([a[i], b[i], c[i], d[i]])),
            _ => panic!("one pass or four, not {}", passes.len()),
        }
    };
    let [columns, rows] = [2.0 * left + width, 2.0 * top + height].map(|side| side as u32);
    let pixels = (0..rows).flat_map(|y| (0..columns).map(move |x| [x, y]));
    RgbaImage {
        width: columns,
        height: rows,
        pixels: pixels.flat_map(pixel).collect(),
        ..RgbaImage::default()
    }
}

fn stop(position: f32, [r, g, b, a]: [f32; 4]) -> GradientStop {
    GradientStop {
        position,
        color: ColorRgba::new(r, g, b, a),
        token_ref: None,
    }
}

/// Even stops whose red goes up and down once per `period` stops and whose green is slower.
fn ramp(count: usize, period: usize) -> Vec<GradientStop> {
    let wave = |i: usize, period: usize| {
        let phase = (i % period) as f32 / period as f32;
        1.0 - (2.0 * phase - 1.0).abs()
    };
    let colored = |i: usize| {
        let position = i as f32 / (count - 1) as f32;
        let color = [wave(i, period), wave(i, 3 * period), position, 1.0];
        stop(position, color)
    };
    (0..count).map(colored).collect()
}

/// One rectangle with one fill on an opaque white board.
fn fill_scene(xywh: [f32; 4], kind: PaintKind, opacity: f32) -> Scene {
    let [x, y, w, h] = xywh;
    let mut target = node("target", NodeKind::Rectangle, xywh);
    target.fills = vec![Paint {
        opacity,
        kind,
        ..Paint::default()
    }];
    Scene::board(w + 2.0 * x, h + 2.0 * y, vec![target])
}

/// The GPU takes four samples of a texel and the CPU its centre, so steep ramps differ between them.
#[test]
fn gradients_match_the_rule_where_each_backend_samples_it() {
    if !require_gpu_or_skip("gradients_match_the_rule_where_each_backend_samples_it") {
        return;
    }
    let translucent = [
        stop(0.1, [1.0, 0.0, 0.2, 1.0]),
        stop(0.9, [0.0, 0.6, 1.0, 0.4]),
    ];
    let hard = [
        stop(0.0, [1.0, 0.0, 0.0, 1.0]),
        stop(0.5, [1.0, 1.0, 0.0, 1.0]),
        stop(0.5, [1.0, 1.0, 1.0, 1.0]),
        stop(0.5, [0.0, 1.0, 1.0, 0.8]),
        stop(1.0, [1.0, 0.0, 1.0, 1.0]),
    ];
    for gradient in &GRADIENTS {
        let kind = gradient.name;
        for (placed, transform) in [("identity", Transform2D::identity()), ("turned", TURNED)] {
            // WGSL allows `atan2` 4096 ulp, below 1.6e-4 turns, so an angle this close to a jump may cross it.
            let may_jump = gradient.wraps && jump_clearance(gradient, transform) <= 2e-4;
            for (listed, stops) in [
                ("two translucent stops", translucent.to_vec()),
                ("three stops at 0.5", hard.to_vec()),
                ("1024 stops", ramp(1024, gradient.period)),
            ] {
                for opacity in [1.0, 0.6] {
                    let paint = (gradient.paint)(stops.clone(), transform);
                    let name = format!("{placed} {kind} with {listed} at opacity {opacity}");
                    let scene = fill_scene(GRADIENT_BOX, paint, opacity);
                    for (backend, offsets) in [
                        (RenderBackend::Gpu, &SAMPLE_OFFSETS_SIXTEENTHS[..]),
                        (RenderBackend::Cpu, &[[8, 8]]),
                    ] {
                        let want = reference(gradient.shape, &stops, transform, opacity, offsets);
                        let diff = pixel_diff(&scene.render(backend).image, &want);
                        let crossed = u64::from(may_jump && backend == RenderBackend::Gpu) * 4;
                        let is_exact = diff.max_delta <= 1 || diff.changed_px <= crossed;
                        assert!(is_exact, "{backend}: {name}: {diff}");
                    }
                }
            }
        }
    }
}

/// Four by two texels; six pixels per texel fit it and eight cover the box.
const IMAGE_BOX: [f32; 4] = [4.0, 3.0, 24.0, 16.0];

struct ImageFill {
    scale_mode: ImageScaleMode,
    image_transform: Option<Transform2D>,
    scaling_factor: f32,
    filters: Option<ImageFilters>,
}

/// Fills [`IMAGE_BOX`] with eight opaque colours, both darker and lighter than mid grey.
fn image_scene(fill: ImageFill) -> Scene {
    let texels: [Rgb8; 8] = [
        [230, 40, 50],
        [40, 200, 90],
        [60, 80, 220],
        [240, 210, 60],
        [30, 30, 40],
        [245, 240, 235],
        [120, 60, 150],
        [90, 160, 170],
    ];
    let image = RgbaImage {
        width: 4,
        height: 2,
        pixels: texels.map(|[r, g, b]| [r, g, b, 255]).concat(),
        ..RgbaImage::default()
    };
    let png = encode_rgba_png_deterministic(&image).unwrap();
    let hash = hex::encode(Sha256::digest(&png));
    let paint = PaintKind::Image {
        asset_hash: hash.clone(),
        scale_mode: fill.scale_mode,
        image_transform: fill.image_transform,
        scaling_factor: fill.scaling_factor,
        filters: fill.filters,
        rotation: 0.0,
    };
    let mut scene = fill_scene(IMAGE_BOX, paint, 1.0);
    scene.assets.0.insert(hash, png);
    scene
}

#[test]
fn image_placements_match_the_cpu() {
    if !require_gpu_or_skip("image_placements_match_the_cpu") {
        return;
    }
    let middle = Transform2D {
        m00: 0.5,
        m01: 0.0,
        m02: 0.25,
        m10: 0.0,
        m11: 0.5,
        m12: 0.25,
    };
    let mut painted: Vec<(&str, RgbaImage)> = Vec::new();
    // Only the tiles below one pixel per texel are filtered bilinearly.
    for (name, scale_mode, image_transform, scaling_factor) in [
        ("fill", ImageScaleMode::Fill, None, 1.0),
        ("fit", ImageScaleMode::Fit, None, 1.0),
        ("whole crop", ImageScaleMode::Crop, None, 1.0),
        ("middle crop", ImageScaleMode::Crop, Some(middle), 1.0),
        ("large tiles", ImageScaleMode::Tile, None, 3.0),
        ("small tiles", ImageScaleMode::Tile, None, 0.4),
    ] {
        let scene = image_scene(ImageFill {
            scale_mode,
            image_transform,
            scaling_factor,
            filters: None,
        });
        let (_, cpu) = assert_parity(&format!("{name} image"), &scene, ALIGNED);
        for (other, image) in &painted {
            let delta = pixel_diff(&cpu.image, image).max_delta;
            assert!(delta > 2 * ALIGNED.edge, "{name} looks like {other}");
        }
        painted.push((name, cpu.image));
    }
}

type FilterField = fn(&mut ImageFilters) -> &mut f32;

/// Name, field and strength of every image filter.
const FILTERS: [(&str, FilterField, f32); 7] = [
    ("exposure", |f| &mut f.exposure, 1.0),
    ("contrast", |f| &mut f.contrast, 0.5),
    ("saturation", |f| &mut f.saturation, 0.6),
    ("temperature", |f| &mut f.temperature, 0.8),
    ("tint", |f| &mut f.tint, 0.8),
    ("highlights", |f| &mut f.highlights, 0.8),
    ("shadows", |f| &mut f.shadows, 0.8),
];

#[test]
fn image_filters_match_the_cpu() {
    if !require_gpu_or_skip("image_filters_match_the_cpu") {
        return;
    }
    let mut cases = Vec::new();
    for sign in [1.0, -1.0] {
        let mut combined = ImageFilters::default();
        for (name, field, strength) in FILTERS {
            let mut alone = ImageFilters::default();
            *field(&mut alone) = sign * strength;
            *field(&mut combined) = sign * strength * 0.5;
            cases.push((format!("{name} {}", sign * strength), alone));
        }
        cases.push((format!("all filters times {}", sign * 0.5), combined));
    }
    assert_eq!(cases.len(), 16);

    for (placed, scale_mode, scaling_factor) in [
        ("magnified", ImageScaleMode::Fill, 1.0),
        ("bilinear", ImageScaleMode::Tile, 0.4),
    ] {
        let scene = |filters| {
            image_scene(ImageFill {
                scale_mode,
                image_transform: None,
                scaling_factor,
                filters,
            })
        };
        let plain = scene(None).render(RenderBackend::Cpu);
        for (name, filters) in &cases {
            let name = format!("{placed} image with {name}");
            let (_, cpu) = assert_parity(&name, &scene(Some(*filters)), ALIGNED);
            let change = pixel_diff(&cpu.image, &plain.image).max_delta;
            assert!(change > 2 * ALIGNED.edge, "{name} changes only {change}");
        }
    }
}
