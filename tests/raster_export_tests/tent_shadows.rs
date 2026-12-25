use super::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, memory_ceiling_budget, solid_paint,
};
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, NodeId, NodeKind,
    NodeRecord, ResolvedView,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow};
use akort_design::raster::exact::{FigmaRounding, PASS_COUNT, dithered, over, pass_store, store};
use akort_design::raster::{RasterOptions, RasterOutput, Rasterizer};

/// What every render of the CPU says.
const CPU_ONLY: &str = "CpuRenderApproximation";

/// Reaches 696 texels at @2x, like the largest shadow of the dashstack suite.
const BLUR: f32 = 174.0;
const OFFSET_Y: f32 = 9.0;
const FRAME: [f32; 2] = [400.0, 900.0];
const CARD: [f32; 4] = [140.0, 380.0, 120.0, 90.0];
const INK: ColorRgba = ColorRgba {
    r: 0.1,
    g: 0.2,
    b: 0.5,
    a: 0.8,
};

fn render(budget: RequestMemoryBudget, rounding: FigmaRounding) -> RasterOutput {
    let [x, y, w, h] = CARD;
    let mut frame = make_node("frame", NodeKind::Frame, 0.0, 0.0, FRAME[0], FRAME[1]);
    frame.is_artboard = true;
    frame.clips_content = true;
    frame.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut card = make_node("card", NodeKind::Rectangle, x, y, w, h);
    card.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: INK,
            offset_x: 0.0,
            offset_y: OFFSET_Y,
            radius: BLUR,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
    });
    frame.children = vec![card.id.clone()];
    let mut doc = AkDesignDocument::default();
    for node in [frame, card] {
        doc.nodes.insert(node.id.clone(), node);
    }
    let opts = RasterOptions {
        scale: 2.0,
        rounding,
        budget,
        ..RasterOptions::default()
    };
    let (assets, shaper) = (MockAssets::new(), MockTextShaper::new());
    Rasterizer::new(&doc, &ResolvedView::default(), &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new("frame"), &opts)
        .unwrap()
}

fn has_fallback(out: &RasterOutput) -> bool {
    out.diagnostics
        .iter()
        .any(|d| d.code == "SupersampleBudgetFallback")
}

#[test]
fn a_far_reaching_shadow_is_the_formula_in_every_band() {
    for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
        assert_formula_in_every_band(rounding);
    }
}

fn assert_formula_in_every_band(rounding: FigmaRounding) {
    let out = render(memory_ceiling_budget(), rounding);
    assert!(!has_fallback(&out), "{:?}", out.diagnostics);
    let (width, height) = (out.image.width, out.image.height);
    assert_eq!((width, height), (800, 1800));

    let [x, y, w, h] = CARD.map(|v| f64::from(v) * 4.0);
    let y = y + f64::from(OFFSET_Y) * 4.0;
    let caster = TentCaster {
        x: [x, x + w],
        y: [y, y + h],
        corner_radius: 0.0,
    };
    let shadow = TentShadow::new(TentKind::Drop, caster, 0.0, f64::from(BLUR) * 4.0).unwrap();
    let tables = shadow.tables(0..2 * width as i32, 0..2 * height as i32);
    let color = [INK.r * INK.a, INK.g * INK.a, INK.b * INK.a, INK.a];
    let noise = NoiseTile::get().unwrap();
    let texel = |column: i32, row: i32, channel: usize| {
        let sum: usize = (0..PASS_COUNT)
            .map(|pass| {
                let strength = tables.evaluate(column, row, pass);
                if strength <= 0.0 {
                    return 255;
                }
                let offset = noise.at(column as u32, row as u32);
                let source = dithered(color.map(|c| c * strength), offset).map(store);
                usize::from(over(source, [255; 4])[channel])
            })
            .sum();
        ((sum + PASS_COUNT / 2) / PASS_COUNT) as u8
    };
    // Columns beside the card, from the first to the last row, so every band and seam is seen.
    let mut darkest = 255;
    for px in [3, 200, 278, 523, 797] {
        for py in 0..height {
            let at = ((py * width + px) * 4) as usize;
            for channel in 0..3 {
                let (left, top) = (2 * px as i32, 2 * py as i32);
                let texels = [(0, 0), (1, 0), (0, 1), (1, 1)];
                let want = texels.map(|(dx, dy)| texel(left + dx, top + dy, channel));
                let want = pass_store(want, rounding);
                let got = out.image.pixels[at + channel];
                assert_eq!(got, want, "{rounding:?}: channel {channel} at {px}, {py}");
                darkest = darkest.min(got);
            }
        }
    }
    assert!(darkest < 230, "{darkest}");
}

#[test]
fn a_far_reaching_shadow_reports_when_no_band_fits() {
    let out = render(
        RequestMemoryBudget::new(12 * 1024 * 1024),
        FigmaRounding::Plugin,
    );
    assert!(has_fallback(&out), "{:?}", out.diagnostics);
}

/// A node over a page of one colour, without any diagnostic.
fn render_plain(node: NodeRecord, page: [f32; 4], scale: f32) -> RasterOutput {
    let mut frame = make_node("frame", NodeKind::Frame, 0.0, 0.0, 100.0, 80.0);
    frame.is_artboard = true;
    frame.clips_content = true;
    let [r, g, b, a] = page;
    frame.fills.push(solid_paint(r, g, b, a));
    frame.children = vec![node.id.clone()];
    let mut doc = AkDesignDocument::default();
    for node in [frame, node] {
        doc.nodes.insert(node.id.clone(), node);
    }
    let opts = RasterOptions {
        scale,
        ..RasterOptions::default()
    };
    let (assets, shaper) = (MockAssets::new(), MockTextShaper::new());
    Rasterizer::new(&doc, &ResolvedView::default(), &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new("frame"), &opts)
        .unwrap()
}

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
    }
}

#[test]
fn corners_that_hardly_exceed_half_the_side_render() {
    let mut pill = make_node("pill", NodeKind::Rectangle, 20.0, 20.0, 60.0, 28.0);
    pill.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    pill.corner_radii = CornerRadii {
        top_left: 14.0008,
        ..CornerRadii::uniform(14.0)
    };
    pill.effects.push(effect(EffectKind::DropShadow {
        color: INK,
        offset_x: 0.0,
        offset_y: 4.0,
        radius: 4.0,
        spread: 0.0,
        show_shadow_behind_node: false,
    }));
    let mut circle = make_node(
        "circle",
        NodeKind::Rectangle,
        -501.93753,
        -503.01672,
        1006.56,
        1006.56,
    );
    circle.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    circle.corner_radii = CornerRadii::uniform(503.28);
    circle.effects.push(effect(EffectKind::InnerShadow {
        color: INK,
        offset_x: 0.0,
        offset_y: 4.0,
        radius: 4.0,
        spread: 483.35,
    }));
    for node in [pill, circle] {
        let out = render_plain(node, [1.0; 4], 2.0);
        let codes = out.diagnostics.iter().map(|d| d.code.as_str());
        assert!(codes.eq([CPU_ONLY]), "{:?}", out.diagnostics);
    }
}

#[test]
fn no_shadow_of_any_size_fails_a_render() {
    let sizes = [0.01, 40.0, 1e6, f32::MAX];
    let lengths = [
        0.0,
        1e-30,
        -1e-3,
        20.0,
        -20.0,
        1e7,
        -1e7,
        f32::MAX,
        f32::MIN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    for (at, length) in lengths.into_iter().enumerate() {
        for size in sizes {
            let next = |by: usize| lengths[(at + by) % lengths.len()];
            let mut node = make_node("node", NodeKind::Rectangle, 30.0, 20.0, size, 40.0);
            node.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
            node.corner_radii = CornerRadii::uniform(next(1));
            let (offset_x, offset_y, spread) = (next(2), next(3), next(5));
            node.effects = vec![
                effect(EffectKind::DropShadow {
                    color: INK,
                    offset_x,
                    offset_y,
                    radius: length,
                    spread,
                    show_shadow_behind_node: false,
                }),
                effect(EffectKind::InnerShadow {
                    color: INK,
                    offset_x,
                    offset_y,
                    radius: length,
                    spread,
                }),
            ];
            render_plain(node, [1.0; 4], 1.0);
        }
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
fn a_blurred_fill_with_a_mode_of_its_own_blends_with_the_page() {
    let center = |node_mode, fill_mode| {
        let mut rect = make_node("rect", NodeKind::Rectangle, 20.0, 10.0, 60.0, 60.0);
        let mut fill = solid_paint(0.0, 0.0, 1.0, 1.0);
        fill.blend_mode = fill_mode;
        (rect.fills, rect.blend_mode) = (vec![fill], node_mode);
        rect.effects
            .push(effect(EffectKind::LayerBlur { radius: 4.0 }));
        let out = render_plain(rect, [1.0, 0.8, 0.0, 1.0], 1.0);
        let codes: Vec<_> = out.diagnostics.iter().map(|d| d.code.clone()).collect();
        let at = ((40 * out.image.width + 50) * 4) as usize;
        let [r, g, b] = [0, 1, 2].map(|channel| out.image.pixels[at + channel]);
        ([r, g, b], codes)
    };
    let (blended, codes) = center(BlendMode::PassThrough, BlendMode::Multiply);
    assert_eq!(
        (blended, codes),
        (
            [0; 3],
            ["BlurKernelApproximation", CPU_ONLY]
                .map(str::to_owned)
                .to_vec()
        )
    );
    let [r, g, b, _] = blurred_fill_over([0.0, 0.0, 1.0, 1.0], [255, 204, 0, 255], [50, 40]);
    for (node, fill) in [
        (BlendMode::Normal, BlendMode::Multiply),
        (BlendMode::PassThrough, BlendMode::Normal),
    ] {
        assert_eq!(center(node, fill), ([r, g, b], vec![CPU_ONLY.to_owned()]));
    }
}
