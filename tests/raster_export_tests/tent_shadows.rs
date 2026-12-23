use super::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, memory_ceiling_budget, solid_paint,
};
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, NodeId, NodeKind, ResolvedView,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow};
use akort_design::raster::exact::{FigmaRounding, PASS_COUNT, over, pass_store, store};
use akort_design::raster::{RasterOptions, RasterOutput, Rasterizer};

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

fn render(budget: RequestMemoryBudget) -> RasterOutput {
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
        rounding: FigmaRounding::Plugin,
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
    let out = render(memory_ceiling_budget());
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
    let texel = |column: i32, row: i32, channel: usize| {
        let sum: usize = (0..PASS_COUNT)
            .map(|pass| {
                let strength = tables.evaluate(column, row, pass);
                usize::from(over(color.map(|c| store(c * strength)), [255; 4])[channel])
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
                let want = pass_store(want, FigmaRounding::Plugin);
                let got = out.image.pixels[at + channel];
                assert_eq!(got, want, "channel {channel} at {px}, {py}");
                darkest = darkest.min(got);
            }
        }
    }
    assert!(darkest < 230, "{darkest}");
}

#[test]
fn a_far_reaching_shadow_reports_when_no_band_fits() {
    let out = render(RequestMemoryBudget::new(12 * 1024 * 1024));
    assert!(has_fallback(&out), "{:?}", out.diagnostics);
}
