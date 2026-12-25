//! Shadows and blurs around the borders of the closed form, on both backends.

use akort_design::ir::{
    BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, GradientStop, NodeKind, NodeRecord,
    PaintKind, Transform2D,
};
use akort_design::raster::RenderBackend;
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::{FigmaRounding, dithered, over, pass_store, store};

use crate::{Scene, assert_parity, effect, filled, has_diag, pixel_at, require_gpu_or_skip};

const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const ISOLATED: &str = "BlurredGroupIsolated";

fn shadow(inner: bool, length: f32, spread: f32) -> Effect {
    let (color, offset_x, offset_y) = (ColorRgba::new(0.0, 0.0, 0.0, 0.5), 0.0, 4.0);
    effect(if inner {
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius: length,
            spread,
        }
    } else {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius: length,
            spread,
            show_shadow_behind_node: false,
        }
    })
}

/// A board that does not grow with its node.
fn clipped_board([w, h]: [f32; 2], node: NodeRecord) -> Scene {
    let mut scene = Scene::board(w, h, vec![node]);
    let board = scene.doc.nodes.get_mut(&scene.root).unwrap();
    board.clips_content = true;
    scene
}

#[test]
fn corners_that_hardly_exceed_half_the_side_render_on_both_backends() {
    if !require_gpu_or_skip("corners_that_hardly_exceed_half_the_side") {
        return;
    }
    let mut pill = filled("pill", NodeKind::Rectangle, [20.0, 20.0, 120.0, 28.0], BLUE);
    pill.corner_radii = CornerRadii {
        top_left: 14.0008,
        ..CornerRadii::uniform(14.0)
    };
    pill.effects = vec![shadow(false, 4.0, 0.0)];
    let bounds = [-501.93753, -503.01672, 1006.56, 1006.56];
    let mut circle = filled("circle", NodeKind::Rectangle, bounds, BLUE);
    circle.corner_radii = CornerRadii::uniform(503.28);
    circle.effects = vec![shadow(true, 4.0, 483.35)];
    for node in [pill, circle] {
        let name = format!("nearly full corners of {}", node.id);
        let mut scene = clipped_board([160.0, 100.0], node);
        scene.scale = 2.0;
        let (gpu, _) = assert_parity(&name, &scene);
        assert!(gpu.diagnostics.is_empty(), "{:?}", gpu.diagnostics);
    }
}

/// A pixel deep inside a blurred opaque fill at @1x: its four canvas texels are dithered in the layer (S9), then laid over the page (S7).
fn blurred_fill_over(fill: [f32; 4], page: [u8; 4], [x, y]: [u32; 2]) -> [u8; 4] {
    let noise = NoiseTile::get().unwrap();
    let texels = [[0, 0], [1, 0], [0, 1], [1, 1]].map(|[right, down]| {
        let offset = noise.at(2 * x + right, 2 * y + down);
        over(dithered(fill, offset).map(store), page)
    });
    std::array::from_fn(|c| pass_store(texels.map(|texel| texel[c]), FigmaRounding::default()))
}

#[test]
fn a_blurred_fill_blends_within_its_layer_alone_on_both_backends() {
    if !require_gpu_or_skip("a_blurred_fill_blends_within_its_layer_alone") {
        return;
    }
    let center = |node_mode, fill_mode| {
        let mut rect = filled("rect", NodeKind::Rectangle, [20.0, 20.0, 60.0, 60.0], BLUE);
        (rect.blend_mode, rect.fills[0].blend_mode) = (node_mode, fill_mode);
        rect.effects = vec![effect(EffectKind::LayerBlur { radius: 4.0 })];
        let mut scene = Scene::board(100.0, 100.0, vec![rect]);
        scene.background = Some(ColorRgba::new(1.0, 0.8, 0.0, 1.0));
        [RenderBackend::Cpu, RenderBackend::Gpu].map(|backend| {
            let out = scene.render(backend);
            (pixel_at(&out.image, 50, 50), has_diag(&out, ISOLATED))
        })
    };
    // The page is opaque (1, 0.8, 0).
    let covered = blurred_fill_over(BLUE, [255, 204, 0, 255], [50, 50]);
    let isolated = center(BlendMode::Normal, BlendMode::Multiply);
    assert_eq!(isolated, [(covered, false); 2]);
    let plain = center(BlendMode::PassThrough, BlendMode::Normal);
    assert_eq!(plain, [(covered, false); 2]);
    let blending = center(BlendMode::PassThrough, BlendMode::Multiply);
    assert_eq!(blending, [(covered, true); 2]);
}

/// Figma's cell `lb-fade` in `BL2-layer-blur`: alpha 91, where a layer that starts empty gives 92.
#[test]
fn a_faded_blurred_rect_fades_the_pixels_below_it_on_both_backends() {
    if !require_gpu_or_skip("a_faded_blurred_rect_fades_the_pixels_below_it") {
        return;
    }
    let mut rect = filled("rect", NodeKind::Rectangle, [20.0, 20.0, 60.0, 60.0], BLUE);
    rect.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    rect.opacity = 0.5;
    let mut scene = clipped_board([100.0, 100.0], rect);
    for background in [None, Some(ColorRgba::new(1.0, 0.8, 0.0, 1.0))] {
        scene.background = background;
        for scale in [1.0, 2.0] {
            scene.scale = scale;
            let name = format!("a faded blurred rect over {background:?} at {scale}x");
            assert_parity(&name, &scene);
        }
    }
}

/// Figma's cells `in-ell` in `SHA-inner` and `ci-ell72x30-b6` in `N10-casters`, at their places on the page, as the noise counts.
#[test]
fn the_noise_of_an_inner_shadow_lies_on_the_stored_light() {
    if !require_gpu_or_skip("the_noise_of_an_inner_shadow") {
        return;
    }
    // The first has a closed form, the second is read from the lattice.
    let (circle, ellipse) = ([912.0, 406.0, 96.0, 96.0], [796.0, 802.0, 72.0, 30.0]);
    let read = [
        (circle, 8.0, [0.0, 0.0], vec![([1004, 456], 211)]),
        (
            ellipse,
            6.0,
            [6.0, 4.0],
            vec![([831, 803], 37), ([840, 804], 69), ([840, 805], 104)],
        ),
    ];
    for (xywh, radius, [offset_x, offset_y], pixels) in read {
        let mut node = filled("node", NodeKind::Ellipse, xywh, [1.0; 4]);
        node.effects = vec![effect(EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset_x,
            offset_y,
            radius,
            spread: 0.0,
        })];
        let mut scene = clipped_board([1024.0, 840.0], node);
        (scene.rounding, scene.scale) = (FigmaRounding::Export, 1.0);
        let (gpu, _) = assert_parity("an inner shadow", &scene);
        for ([x, y], level) in pixels {
            let expected = [level, level, level, 255];
            assert_eq!(pixel_at(&gpu.image, x, y), expected, "{x}, {y}");
        }
    }
}

/// Figma's cells `gradient-alpha` in `SH7-casters` and `fade-*` in `SH9-behind`.
#[test]
fn a_gradient_casts_no_shadow_where_it_shows_nothing_on_both_backends() {
    if !require_gpu_or_skip("a_gradient_casts_no_shadow_where_it_shows_nothing") {
        return;
    }
    let stop = |position, a| GradientStop {
        position,
        color: ColorRgba::new(0.0, 0.0, 1.0, a),
        token_ref: None,
    };
    let mut rect = filled("rect", NodeKind::Rectangle, [20.0, 20.0, 60.0, 60.0], BLUE);
    rect.fills[0].kind = PaintKind::GradientLinear {
        stops: vec![stop(0.0, 1.0), stop(0.5, 0.0)],
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    };
    rect.effects = vec![shadow(false, 8.0, 0.0)];
    let mut scene = clipped_board([100.0, 100.0], rect);
    scene.background = None;
    for (rounding, scale) in [
        (FigmaRounding::Export, 1.0),
        (FigmaRounding::Plugin, 1.0),
        (FigmaRounding::Export, 2.0),
    ] {
        (scene.rounding, scene.scale) = (rounding, scale);
        let name = format!("the shadow of a fading gradient at {scale}x, {rounding:?}");
        let (gpu, _) = assert_parity(&name, &scene);
        let at = |x: f32| pixel_at(&gpu.image, (x * scale) as u32, (54.0 * scale) as u32)[3];
        assert!(at(18.0) > 30, "{name}: {}", at(18.0));
        assert_eq!(at(82.0), 0, "{name}");
    }
}

#[test]
fn no_shadow_of_any_size_fails_a_render() {
    if !require_gpu_or_skip("no_shadow_of_any_size_fails_a_render") {
        return;
    }
    let lengths = [
        0.0,
        1e-30,
        20.0,
        -20.0,
        1e7,
        -1e7,
        f32::MAX,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    for (at, length) in lengths.into_iter().enumerate() {
        for size in [0.01, 40.0, 1e6] {
            let next = |by: usize| lengths[(at + by) % lengths.len()];
            let mut node = filled("node", NodeKind::Rectangle, [30.0, 20.0, size, 40.0], BLUE);
            node.corner_radii = CornerRadii::uniform(next(1));
            node.effects = vec![
                shadow(false, length, next(3)),
                shadow(true, length, next(3)),
            ];
            let scene = clipped_board([100.0, 80.0], node);
            for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
                let rendered = scene.try_render(backend);
                let what = format!("{backend}: size {size}, blur {length}, spread {}", next(3));
                assert!(rendered.is_ok(), "{what}: {:?}", rendered.err());
            }
        }
    }
}
