//! Work cut down to what a draw can change shows the same bytes as the whole-canvas work it replaces.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    BgBlurSpec, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId,
    ResolvedPaint,
};
use tiny_skia::{Path, PathBuilder, Transform};

use crate::{render_list, require_gpu_or_skip};

const NONZERO: PathFillRule = PathFillRule::NonZero;
const SIZE: [u32; 2] = [96, 64];
/// Supersampled and plain.
const SCALES: [f32; 2] = [1.0, 4.0];
/// Copies of an outline that overflow the 8-bit stencil without changing what it covers.
const WRAPPING_COPIES: usize = 128;

fn random(seed: u64) -> impl FnMut(u32) -> u32 {
    let mut state = seed;
    move |below| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) % u64::from(below)) as u32
    }
}

fn rounded_rect([x, y, w, h]: [f32; 4], radius: f32) -> Path {
    let handle = radius * (1.0 - 0.552_284_8);
    let mut path = PathBuilder::new();
    path.move_to(radius, 0.0);
    path.line_to(w - radius, 0.0);
    path.cubic_to(w - handle, 0.0, w, handle, w, radius);
    path.line_to(w, h - radius);
    path.cubic_to(w, h - handle, w - handle, h, w - radius, h);
    path.line_to(radius, h);
    path.cubic_to(handle, h, 0.0, h - handle, 0.0, h - radius);
    path.line_to(0.0, radius);
    path.cubic_to(0.0, handle, handle, 0.0, radius, 0.0);
    path.close();
    let path = path.finish().unwrap();
    path.transform(Transform::from_translate(x, y)).unwrap()
}

fn repeated(path: &Path, copies: usize) -> Path {
    let mut all = PathBuilder::new();
    for _ in 0..copies {
        all.push_path(path);
    }
    all.finish().unwrap()
}

/// `commands` refer to `paths` by index.
fn list(paths: &[Path], commands: &[PaintCmd]) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for path in paths {
        builder.push_tiny_skia_path(path).unwrap();
    }
    for command in commands {
        builder.push_cmd(command.clone()).unwrap();
    }
    builder.finish()
}

fn fill(path: u32, [r, g, b, a]: [f32; 4]) -> PaintCmd {
    PaintCmd::FillPath {
        path: PathId(path),
        fill_rule: NONZERO,
        transform: Transform2D::identity(),
        node_size: SIZE.map(|side| side as f32),
        paint: ResolvedPaint::Solid(ColorRgba::new(r, g, b, a)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn clip(path: u32, inverted: bool, transform: Transform2D) -> PaintCmd {
    PaintCmd::PushClip {
        path: PathId(path),
        fill_rule: NONZERO,
        transform,
        inverted,
    }
}

fn pixels(paths: &[Path], commands: &[PaintCmd], scale: f32) -> Vec<u8> {
    let (image, found) = render_list(&list(paths, commands), SIZE, scale).unwrap();
    let mut codes = found.iter().map(|d| d.code.as_str());
    assert!(codes.all(|code| code == "GpuSoftwareAdapter"), "{found:?}");
    image.pixels
}

/// A doubled outline accepts the same samples, but winds twice and so is marked over the whole draw.
#[test]
fn clips_marked_at_their_corners_show_the_bytes_of_clips_marked_everywhere() {
    if !require_gpu_or_skip("clips_marked_at_their_corners") {
        return;
    }
    let mut changed_by_corners = 0;
    for seed in 0..60 {
        let mut random = random(seed);
        let (mut tight, mut whole, mut square) = (Vec::new(), Vec::new(), Vec::new());
        let (mut commands, mut open) = (Vec::new(), 0);
        for _ in 0..40 {
            let index = tight.len() as u32;
            let action = random(10);
            if action < 3 && open > 0 {
                open -= 1;
                commands.push(PaintCmd::PopClip);
                continue;
            }
            // Quarter pixels, partly off the canvas, so that boxes and pixels rarely agree.
            let [x, y] = [random(200), random(120)].map(|v| v as f32 / 4.0 - 8.0);
            let [w, h] = [random(240), random(160)].map(|v| v as f32 / 4.0 + 24.0);
            let bounds = [x, y, w, h];
            let radius = random(48) as f32 / 4.0;
            if action < 7 && open < 5 {
                let mut transform = Transform2D::identity();
                if random(4) == 0 {
                    let (sin, cos) = (random(100) as f32 / 200.0).sin_cos();
                    (transform.m00, transform.m01) = (cos, -sin);
                    (transform.m10, transform.m11) = (sin, cos);
                }
                commands.push(clip(index, random(4) == 0, transform));
                let outline = rounded_rect(bounds, radius);
                whole.push(repeated(&outline, 2));
                tight.push(outline);
                square.push(rounded_rect(bounds, 0.0));
                open += 1;
                continue;
            }
            let color = [random(5), random(5), random(5), 1 + random(4)].map(|v| v as f32 / 4.0);
            commands.push(fill(index, color));
            for paths in [&mut tight, &mut whole, &mut square] {
                paths.push(rounded_rect(bounds, radius));
            }
        }
        commands.extend((0..open).map(|_| PaintCmd::PopClip));
        for scale in SCALES {
            let shown = pixels(&tight, &commands, scale);
            let same = shown == pixels(&whole, &commands, scale);
            assert!(same, "seed {seed}, scale {scale}");
            changed_by_corners += u32::from(shown != pixels(&square, &commands, scale));
        }
    }
    assert!(changed_by_corners > 60, "{changed_by_corners}");
}

/// Nothing is known about the inside of a doubled outline, so its shadow is blurred everywhere.
#[test]
fn shadows_blurred_beside_their_shape_show_the_bytes_of_shadows_blurred_everywhere() {
    if !require_gpu_or_skip("shadows_blurred_beside_their_shape") {
        return;
    }
    let mut tilted = Transform2D::identity();
    let (sin, cos) = 0.3_f32.sin_cos();
    (tilted.m00, tilted.m01, tilted.m10, tilted.m11) = (cos, -sin, sin, cos);
    let shapes = [
        [12.0, 8.0, 70.0, 46.0],
        [12.25, 8.5, 70.0, 46.0],
        // Beyond the left and the lower edge, where the kernel clamps.
        [-20.5, 24.0, 70.0, 60.0],
        [-30.0, -30.0, 160.0, 130.0],
    ];
    let mut random = random(11);
    for (bounds, radius) in shapes.iter().flat_map(|b| [0.0, 7.5].map(|r| (*b, r))) {
        for transform in [Transform2D::identity(), tilted] {
            for blur in [0.0, 3.0, 9.0, 40.0] {
                let quarter = |v: u32| v as f32 / 4.0 - 6.0;
                let shadow = PaintCmd::DropShadow {
                    source: EffectSource::Path {
                        path: PathId(0),
                        fill_rule: NONZERO,
                        transform,
                    },
                    color: ColorRgba::new(0.2, 0.1, 0.6, 0.9),
                    offset: [quarter(random(48)), quarter(random(48))],
                    radius: blur,
                    spread: random(9) as f32 - 4.0,
                    show_behind_node: false,
                    blend_mode: BlendMode::Normal,
                    is_layered: false,
                };
                // Nested in a layer and a clip, whose frame starts at another pixel.
                let commands = [
                    shadow.clone(),
                    clip(1, false, Transform2D::identity()),
                    PaintCmd::PushIsolatedLayer {
                        opacity: 0.7,
                        blend_mode: BlendMode::Normal,
                        layer_blur_radius: None,
                        bg_blurs: Vec::new(),
                        bounds_hint: Some([9.0, 5.0, 90.0, 61.0]),
                    },
                    shadow,
                    PaintCmd::PopIsolatedLayer,
                    PaintCmd::PopClip,
                ];
                let window = rounded_rect([5.0, 3.0, 85.0, 57.0], 9.0);
                let outline = rounded_rect(bounds, radius);
                for scale in SCALES {
                    let shown = |outline: Path| {
                        let paths = [outline, window.clone()];
                        pixels(&paths, &commands, scale)
                    };
                    let everywhere = shown(repeated(&outline, 2));
                    let same = shown(outline.clone()) == everywhere;
                    assert!(
                        same,
                        "{bounds:?}, radius {radius}, blur {blur}, scale {scale}"
                    );
                }
            }
        }
    }
}

/// Like the glyphs of a paragraph: many contours, of which only few share a point.
fn paragraph() -> Path {
    let mut glyphs = PathBuilder::new();
    for (row, column) in (0..7).flat_map(|row| (0..20).map(move |column| (row, column))) {
        let (x, y) = (3.3 + 4.4 * column as f32, 4.1 + 8.3 * row as f32);
        glyphs.move_to(x, y);
        glyphs.line_to(x + 5.2, y + 2.7);
        glyphs.line_to(x + 1.1, y + 6.9);
        glyphs.close();
    }
    glyphs.finish().unwrap()
}

#[test]
fn text_that_fits_the_stencil_shows_the_bytes_of_float_winding() {
    if !require_gpu_or_skip("text_that_fits_the_stencil") {
        return;
    }
    let window = rounded_rect([10.25, 6.5, 70.0, 50.0], 9.0);
    let text = paragraph();
    let wrapping = repeated(&text, WRAPPING_COPIES);
    let (red, blue) = ([0.9, 0.2, 0.1, 0.7], [0.1, 0.3, 0.8, 1.0]);
    let page = rounded_rect([0.0, 0.0, 96.0, 64.0], 0.0);
    let identity = Transform2D::identity();
    let scenes = [
        vec![fill(0, red)],
        vec![clip(1, false, identity), fill(0, red), PaintCmd::PopClip],
        vec![clip(0, false, identity), fill(2, blue), PaintCmd::PopClip],
        vec![clip(0, true, identity), fill(2, blue), PaintCmd::PopClip],
    ];
    for (index, commands) in scenes.iter().enumerate() {
        for scale in SCALES {
            let paths = |text: &Path| [text.clone(), window.clone(), page.clone()];
            let stencil = pixels(&paths(&text), commands, scale);
            assert!(stencil.iter().any(|byte| *byte > 0));
            let float = pixels(&paths(&wrapping), commands, scale);
            assert!(stencil == float, "scene {index}, scale {scale}");
        }
    }
}

#[test]
fn layers_over_a_tight_region_show_the_bytes_of_layers_over_the_canvas() {
    if !require_gpu_or_skip("layers_over_a_tight_region") {
        return;
    }
    let paths = [
        rounded_rect([0.0, 0.0, 96.0, 64.0], 0.0),
        rounded_rect([4.5, 3.25, 60.0, 50.0], 11.0),
        // Reaches beyond the right edge, where blurs clamp.
        rounded_rect([58.0, 20.0, 50.0, 24.0], 5.0),
        rounded_rect([30.0, 26.5, 20.0, 12.0], 3.0),
    ];
    let mut tilted = Transform2D::identity();
    let (sin, cos) = 0.2_f32.sin_cos();
    (tilted.m00, tilted.m01, tilted.m10, tilted.m11) = (cos, -sin, sin, cos);
    let backdrop = [fill(0, [0.9, 0.9, 0.7, 1.0]), fill(1, [0.1, 0.4, 0.8, 1.0])];
    let layer = |blur: Option<f32>, bounds: Option<[f32; 4]>, content: Vec<PaintCmd>| {
        let mut commands = vec![PaintCmd::PushPassThroughLayer {
            opacity: 0.6,
            layer_blur_radius: blur,
            max_bg_blur_radius: 4.0,
            roi_scene_bounds: bounds,
        }];
        commands.extend(content);
        commands.push(PaintCmd::PopPassThroughLayer);
        commands
    };
    let blurred_glass = PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path: PathId(3),
            fill_rule: NONZERO,
            transform: Transform2D::identity(),
            radius: 4.0,
            is_rect: true,
            is_in_round_clip: false,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    };
    let (edge, inner) = ([58.0, 20.0, 108.0, 44.0], [30.0, 26.5, 50.0, 38.5]);
    let ink = [0.8, 0.1, 0.3, 0.8];
    for blur in [None, Some(3.0)] {
        // `tight` picks the bounds of each layer; without them it takes the whole canvas.
        let scene = |tight: bool| {
            let bounds = |bounds| tight.then_some(bounds);
            let mut commands = backdrop.to_vec();
            commands.extend(layer(blur, bounds(edge), vec![fill(2, ink)]));
            commands.push(clip(1, false, tilted));
            let glass = layer(
                None,
                bounds(inner),
                vec![blurred_glass.clone(), fill(3, ink)],
            );
            commands.extend(layer(blur, bounds([4.5, 3.25, 108.0, 53.25]), {
                let mut nested = vec![fill(2, ink)];
                nested.extend(glass);
                nested
            }));
            commands.push(PaintCmd::PopClip);
            commands
        };
        for scale in SCALES {
            let tight = pixels(&paths, &scene(true), scale);
            assert!(tight != pixels(&paths, &backdrop, scale));
            let whole = pixels(&paths, &scene(false), scale);
            assert!(tight == whole, "blur {blur:?}, scale {scale}");
        }
    }
}

/// A design-system board: `cards` stacked cards, and on them small sections, chips, labels, shadows and faded rows.
fn board(size: [f32; 2], cards: usize, sections: usize) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    let [width, height] = size;
    let mut path = |path: &Path| builder.push_tiny_skia_path(path).unwrap().0;
    let card = path(&rounded_rect(
        [60.0, 30.0, width - 120.0, height - 90.0],
        16.0,
    ));
    let chip = path(&rounded_rect([0.0, 0.0, 180.0, 60.0], 8.0));
    let label = path(&paragraph());
    let at = |x: f32, y: f32| Transform2D {
        m02: x,
        m12: y,
        ..Transform2D::identity()
    };
    let placed = |path: u32, x: f32, y: f32, color: [f32; 4]| {
        let mut command = fill(path, color);
        if let PaintCmd::FillPath { transform, .. } = &mut command {
            *transform = at(x, y);
        }
        command
    };
    let shadow = |path: u32, x: f32, y: f32, radius: f32| PaintCmd::DropShadow {
        source: EffectSource::Path {
            path: PathId(path),
            fill_rule: NONZERO,
            transform: at(x, y),
        },
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.4),
        offset: [0.0, 6.0],
        radius,
        // Keeps the Gaussian, which without a spread gives way to the lattice.
        spread: 1.0,
        show_behind_node: false,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    };
    let (paper, ink) = ([0.95, 0.95, 0.97, 1.0], [0.2, 0.2, 0.4, 1.0]);
    let identity = Transform2D::identity();
    let layered = [shadow(card, 0.0, 0.0, 60.0), fill(card, paper)];
    let mut commands: Vec<_> = std::iter::repeat_n(layered, cards).flatten().collect();
    for row in 0..sections {
        let y = 50.0 + 88.0 * (row % 12) as f32;
        commands.push(clip(card, false, identity));
        // Large sections fill the card up to its rounded corners again.
        if row % 4 == 0 {
            commands.push(fill(card, paper));
        }
        for column in 0..7 {
            let x = 90.0 + 215.0 * column as f32;
            commands.extend([
                shadow(chip, x, y, 4.0),
                clip(chip, false, at(x, y)),
                placed(chip, x - 20.0, y, [0.8, 0.85, 1.0, 1.0]),
                placed(label, x + 8.0, y, ink),
                PaintCmd::PopClip,
            ]);
        }
        commands.push(PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            layer_blur_radius: None,
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: Some([90.0, y, 270.0, y + 60.0]),
        });
        commands.push(placed(chip, 90.0, y, ink));
        commands.extend([PaintCmd::PopPassThroughLayer, PaintCmd::PopClip]);
    }
    for command in commands {
        builder.push_cmd(command).unwrap();
    }
    builder.finish()
}

#[test]
fn a_board_of_many_small_effects_stays_at_2x() {
    if !require_gpu_or_skip("a_board_of_many_small_effects_stays_at_2x") {
        return;
    }
    let size = [1720, 1240];
    // The reserve of large blurs lets three of four cards keep exact shadows and leaves room for 28 sections, but not for 48.
    let approximated = &["GpuBlurApproximation"][..];
    // Every slice says it of its own part of a blur.
    let retried = &[
        "GpuSliceRetry",
        "GpuBlurApproximation",
        "GpuBlurApproximation",
    ][..];
    // Half as many sections again must fit too, so the cap is not merely grazed.
    for (cards, sections, expected) in [
        (1, 8, &[][..]),
        (1, 12, &[]),
        (4, 28, approximated),
        (4, 48, retried),
    ] {
        let dl = board(size.map(|side| side as f32), cards, sections);
        let (image, found) = render_list(&dl, size, 1.0).unwrap();
        assert!(image.pixels.iter().any(|byte| *byte > 0));
        let codes = found.iter().map(|d| d.code.as_str());
        let codes: Vec<_> = codes.filter(|code| *code != "GpuSoftwareAdapter").collect();
        assert_eq!(
            codes, expected,
            "{cards} cards, {sections} sections: {found:?}"
        );
    }
}
