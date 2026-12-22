use std::mem::size_of;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, LayoutBox, NodeId, NodeKind, OccurrenceId, PageMeta, ResolvedView, RgbaImage,
    Stroke, StrokeAlign, VectorData,
};
use akort_design::raster::display_list::{PaintCmd, PathData, PathVerb};
use akort_design::raster::{
    RasterOptions, RasterOutput, Rasterizer, RenderBackend, RequestMemoryBudget,
    ResolvedRenderBackend, encode_rgba_png_deterministic_budgeted,
};
use akort_design::traits::IconResolver;

use crate::common::{MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, solid_paint};

const PAGE: &str = "page";
const BOARD: &str = "board";
const BUDGET_FALLBACK: &str = "SupersampleBudgetFallback";
const GPU_FALLBACK: &str = "GpuFallbackToCpu";
const FONT_FALLBACK: &str = "SvgIconFontFallback";
const MISSING_GLYPH: &str = "SvgIconMissingGlyph";

fn diag_count(out: &RasterOutput, code: &str) -> usize {
    out.diagnostics.iter().filter(|d| d.code == code).count()
}

fn png_peak_bytes(image: &RgbaImage) -> usize {
    let budget = RequestMemoryBudget::default();
    encode_rgba_png_deterministic_budgeted(image, &budget).expect("encode reference png");
    budget.peak_bytes()
}

fn page_of(root_children: Vec<NodeId>) -> PageMeta {
    PageMeta {
        id: NodeId::new(PAGE),
        name: "Page".to_owned(),
        background: None,
        root_children,
    }
}

#[test]
fn display_list_budget_is_released_before_png_encoding() {
    const NODES: usize = 2_000;
    const CMDS_PER_NODE: usize = 3; // BeginSubtree, FillPath, EndSubtree
    const EDGE: usize = 64;

    let mut doc = AkDesignDocument::default();
    let mut roots = Vec::with_capacity(NODES);
    for i in 0..NODES {
        let (x, y) = ((i % 8 * 8) as f32, (i / 8 % 8 * 8) as f32);
        let mut rect = make_node(&format!("r{i}"), NodeKind::Rectangle, x, y, 8.0, 8.0);
        rect.fills
            .push(solid_paint((i % 7) as f32 / 6.0, 0.5, 0.25, 1.0));
        roots.push(rect.id.clone());
        doc.nodes.insert(rect.id.clone(), rect);
    }
    doc.pages.push(page_of(roots));

    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();
    let opts = RasterOptions {
        budget: budget.clone(),
        ..RasterOptions::default()
    };
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons)
        .render_page(&NodeId::new(PAGE), &opts)
        .expect("render page with many nodes");
    assert_eq!((out.image.width, out.image.height), (64, 64));
    assert_eq!(diag_count(&out, BUDGET_FALLBACK), 0);

    let canvas = EDGE * EDGE * 4;
    let ir_min = NODES * CMDS_PER_NODE * size_of::<PaintCmd>();
    let png_peak = png_peak_bytes(&out.image);
    // A rect path charges PathData + 5 verbs + 4 points; the single 2x band charges 4x the canvas.
    let rect_path = size_of::<PathData>() + 5 * size_of::<PathVerb>() + 4 * size_of::<[f32; 2]>();
    let slack = NODES * rect_path + 4 * canvas;
    assert!(ir_min > 8 * canvas, "IR must dwarf the canvas: {ir_min}");
    assert!(slack < png_peak, "no margin: slack {slack}, png {png_peak}");

    let peak = budget.peak_bytes();
    assert!(
        peak >= canvas + ir_min,
        "IR was never charged: peak {peak}, ir_min {ir_min}"
    );
    assert!(
        peak < canvas + ir_min + png_peak,
        "IR still reserved during PNG encoding: peak {peak}, ir_min {ir_min}, png {png_peak}"
    );

    let retained = out.image.budget_guard.reserved_bytes() + out.budget_guard.reserved_bytes();
    assert!(retained >= canvas + out.png_bytes.len());
    assert_eq!(budget.current_bytes(), retained);
    drop(out);
    assert_eq!(budget.current_bytes(), 0);
}

const STROKE_W: usize = 2048;
const STROKE_H: usize = 64;

fn stroke_doc() -> (AkDesignDocument, ResolvedView) {
    let (w, h) = (STROKE_W as f32, STROKE_H as f32);
    let mut board = make_node(BOARD, NodeKind::Frame, 0.0, 0.0, w, h);
    board.is_artboard = true;
    board.clips_content = true;

    let mut dashed = make_node("dashed", NodeKind::Rectangle, 8.0, 8.0, 40.0, 40.0);
    dashed.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Inside,
        dash_pattern: vec![8.0, 8.0],
        ..Stroke::default()
    });

    let mut miter = make_node("miter", NodeKind::Vector, 80.0, 8.0, 48.0, 48.0);
    miter.vector = Some(VectorData {
        path_commands: vec!["M 8 40 L 24 8 L 40 40".to_owned()],
        ..VectorData::default()
    });
    miter.strokes.push(Stroke {
        paint: solid_paint(0.0, 1.0, 0.0, 1.0),
        weight: 8.0,
        align: StrokeAlign::Center,
        miter_limit: 10.0,
        ..Stroke::default()
    });

    // Authored at 16x16 and laid out at 48x32, so geometry scales by (3, 2) but the weight must not.
    let mut resized = make_node("resized", NodeKind::Vector, 160.0, 8.0, 16.0, 16.0);
    let line = vec!["M 2 8 L 14 8".to_owned()];
    resized.vector = Some(VectorData {
        path_commands: line.clone(),
        stroke_path_commands: line,
        ..VectorData::default()
    });
    resized.strokes.push(Stroke {
        paint: solid_paint(0.0, 0.0, 1.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Center,
        ..Stroke::default()
    });
    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("resized"),
        LayoutBox {
            x: 160.0,
            y: 8.0,
            width: 48.0,
            height: 32.0,
            render_x: 160.0,
            render_y: 8.0,
            render_width: 48.0,
            render_height: 32.0,
        },
    );

    board.children = vec![dashed.id.clone(), miter.id.clone(), resized.id.clone()];
    let mut doc = AkDesignDocument::default();
    doc.pages.push(page_of(vec![board.id.clone()]));
    for node in [board, dashed, miter, resized] {
        doc.nodes.insert(node.id.clone(), node);
    }
    (doc, resolved)
}

fn render_strokes(backend: RenderBackend, budget: RequestMemoryBudget) -> RasterOutput {
    let (doc, resolved) = stroke_doc();
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let opts = RasterOptions {
        budget,
        backend,
        ..RasterOptions::default()
    };
    Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new(BOARD), &opts)
        .expect("render stroke board")
}

fn forced_1x_budget(ample: &RgbaImage) -> RequestMemoryBudget {
    let spare = png_peak_bytes(ample) + 64 * 1024;
    // The planner offers half the spare budget and needs at least 32 rows of the 2x-wide band.
    let min_band = STROKE_W * 2 * 4 * 32;
    assert!(spare / 2 < min_band, "budget {spare} would allow 2x");
    RequestMemoryBudget::new(STROKE_W * STROKE_H * 4 + spare)
}

#[test]
fn stroke_paths_agree_between_2x_and_forced_1x() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0; 4];

    let at_2x = render_strokes(RenderBackend::Cpu, RequestMemoryBudget::default());
    assert_eq!((at_2x.image.width, at_2x.image.height), (2048, 64));
    assert_eq!(diag_count(&at_2x, BUDGET_FALLBACK), 0);
    let at_1x = render_strokes(RenderBackend::Cpu, forced_1x_budget(&at_2x.image));
    assert_eq!(diag_count(&at_1x, BUDGET_FALLBACK), 1);

    for (label, x, y, want) in [
        ("first dash", 13, 9, RED),
        ("inner half of an inside dash", 13, 11, RED),
        ("dash gap", 21, 9, CLEAR),
        ("second dash", 29, 9, RED),
        ("outside the inside-aligned dash", 13, 6, CLEAR),
        ("unfilled rect interior", 28, 28, CLEAR),
        ("miter tip beyond any round join", 103, 10, GREEN),
        ("above the miter tip", 103, 5, CLEAR),
        ("miter leg", 96, 32, GREEN),
        ("between the miter legs", 104, 38, CLEAR),
        ("resized stroke", 184, 23, BLUE),
        ("resized stroke far end", 200, 23, BLUE),
        ("past the resized stroke end", 204, 23, CLEAR),
        ("resized stroke keeps its weight", 184, 20, CLEAR),
        ("authored position before resize", 170, 15, CLEAR),
    ] {
        let (hi, lo) = (pixel_at(&at_2x.image, x, y), pixel_at(&at_1x.image, x, y));
        for (scale, got) in [("2x", hi), ("1x", lo)] {
            let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3);
            assert!(near, "{label} at {scale} ({x},{y}): {got:?} != {want:?}");
        }
        let agree = hi.iter().zip(lo).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(agree, "{label} ({x},{y}): 2x {hi:?} vs 1x {lo:?}");
    }
}

macro_rules! svg {
    ($($part:expr),+) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">"#,
            $($part,)+
            "</svg>"
        )
    };
}

macro_rules! family_svg {
    ($family:literal) => {
        svg!(
            r#"<text x="4" y="22" font-size="16" font-family=""#,
            $family,
            r#"">Hamg</text>"#
        )
    };
}

macro_rules! gradient_svg {
    ($open:literal, $close:literal) => {
        svg!(
            $open,
            r#"<stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>"#,
            $close,
            r#"<rect width="64" height="32" fill="url(#g)"/>"#
        )
    };
}

struct SvgIcons;

impl IconResolver for SvgIcons {
    fn resolve_svg(&self, name: &str) -> Option<&'static str> {
        Some(match name {
            "Inter" => family_svg!("Inter"),
            "JetBrains Mono" => family_svg!("JetBrains Mono"),
            "sans-serif" => family_svg!("sans-serif"),
            "serif" => family_svg!("serif"),
            "cursive" => family_svg!("cursive"),
            "fantasy" => family_svg!("fantasy"),
            "monospace" => family_svg!("monospace"),
            "miss-attribute" => family_svg!("Nope Sans"),
            "miss-css" => svg!(
                r#"<style>.t { font-family: "Nope Sans" }</style>"#,
                r#"<text class="t" x="4" y="22" font-size="16">Hamg</text>"#
            ),
            "miss-inherited" => svg!(
                r#"<g font-family="Nope Sans">"#,
                r#"<text x="4" y="22" font-size="16">Hamg</text></g>"#
            ),
            "cjk" => {
                svg!(r#"<text x="4" y="22" font-size="16" font-family="Inter">A&#x6F22;</text>"#)
            }
            "repeat" => gradient_svg!(
                r#"<linearGradient id="g" x2="0.25" spreadMethod="repeat">"#,
                "</linearGradient>"
            ),
            "reflect" => gradient_svg!(
                r#"<linearGradient id="g" x2="0.25" spreadMethod="reflect">"#,
                "</linearGradient>"
            ),
            "focal" => gradient_svg!(r#"<radialGradient id="g" fx="0.2">"#, "</radialGradient>"),
            _ => return None,
        })
    }

    fn list_icons(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

fn render_icon(name: &str) -> RasterOutput {
    let mut doc = AkDesignDocument::default();
    let mut icon = make_node("icon", NodeKind::Icon, 0.0, 0.0, 64.0, 32.0);
    icon.icon_name = Some(name.to_owned());
    doc.nodes.insert(icon.id.clone(), icon);
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let out = Rasterizer::new(&doc, &ResolvedView::default(), &assets, &shaper, &SvgIcons)
        .render_node(&NodeId::new("icon"), &RasterOptions::default())
        .expect("render svg icon");
    assert_eq!((out.image.width, out.image.height), (64, 32), "{name}");
    assert_eq!(diag_count(&out, "UnknownIconName"), 0, "{name}");
    assert_eq!(diag_count(&out, "IconRenderFallback"), 0, "{name}");
    out
}

fn ink_pixels(image: &RgbaImage) -> usize {
    image
        .pixels
        .iter()
        .skip(3)
        .step_by(4)
        .filter(|&&a| a > 128)
        .count()
}

#[test]
fn svg_icon_generic_families_use_the_embedded_fonts() {
    let (inter, mono) = (render_icon("Inter"), render_icon("JetBrains Mono"));
    assert!(ink_pixels(&inter.image) > 30 && ink_pixels(&mono.image) > 30);
    assert_ne!(inter.image.pixels, mono.image.pixels);
    for (family, expected) in [
        ("sans-serif", &inter),
        ("serif", &inter),
        ("cursive", &inter),
        ("fantasy", &inter),
        ("monospace", &mono),
    ] {
        let out = render_icon(family);
        assert!(out.image.pixels == expected.image.pixels, "{family}");
        assert_eq!(diag_count(&out, FONT_FALLBACK), 0, "{family}");
        assert_eq!(diag_count(&out, MISSING_GLYPH), 0, "{family}");
    }
}

#[test]
fn svg_icon_font_misses_are_reported() {
    let inter = render_icon("Inter");
    for name in ["miss-attribute", "miss-css", "miss-inherited"] {
        let out = render_icon(name);
        assert_eq!(diag_count(&out, FONT_FALLBACK), 1, "{name}");
        assert!(
            out.diagnostics.iter().any(|d| d.code == FONT_FALLBACK
                && d.node_id.as_deref() == Some("icon")
                && d.message.contains("Nope Sans")),
            "{name}: {:?}",
            out.diagnostics
        );
        assert!(out.image.pixels == inter.image.pixels, "{name}");
    }

    let cjk = render_icon("cjk");
    assert_eq!(diag_count(&cjk, FONT_FALLBACK), 0);
    assert_eq!(diag_count(&cjk, MISSING_GLYPH), 1);
    assert!(
        cjk.diagnostics
            .iter()
            .any(|d| d.code == MISSING_GLYPH && d.message.contains('\u{6f22}')),
        "{:?}",
        cjk.diagnostics
    );
}

#[test]
fn svg_icon_gradients_outside_the_ir_still_render() {
    // The gradient spans 16px, so repeat restarts at x=16 and x=32 while reflect mirrors there.
    let reds_and_blues: [(&str, &[u32], &[u32]); 3] = [
        ("repeat", &[1, 17, 33], &[14, 30, 46]),
        ("reflect", &[1, 30, 33], &[14, 17, 46]),
        ("focal", &[13], &[62]),
    ];
    for (name, reds, blues) in reds_and_blues {
        let out = render_icon(name);
        assert!(
            out.image
                .pixels
                .iter()
                .skip(3)
                .step_by(4)
                .all(|&a| a == 255),
            "{name}: gradient must cover the icon"
        );
        for &x in reds {
            let [r, _, b, _] = pixel_at(&out.image, x, 16);
            assert!(r > 200 && b < 55, "{name} x={x}: r={r} b={b}");
        }
        for &x in blues {
            let [r, _, b, _] = pixel_at(&out.image, x, 16);
            assert!(b > 200 && r < 55, "{name} x={x}: r={r} b={b}");
        }
    }
    // t = 0.375 at the centre with fx=0.2; ignoring the focal point would leave it pure red.
    let [r, _, b, _] = pixel_at(&render_icon("focal").image, 32, 16);
    assert!((130..=190).contains(&r) && (65..=125).contains(&b));
}

#[test]
fn auto_backend_matches_cpu_and_reports_the_fallback_once() {
    let cpu = render_strokes(RenderBackend::Cpu, RequestMemoryBudget::default());
    assert_eq!(cpu.backend_used, ResolvedRenderBackend::Cpu);
    assert_eq!(diag_count(&cpu, GPU_FALLBACK), 0);

    let auto = render_strokes(RenderBackend::Auto, RequestMemoryBudget::default());
    assert_eq!(auto.backend_used, ResolvedRenderBackend::Cpu);
    assert_eq!(diag_count(&auto, GPU_FALLBACK), 1);
    assert_eq!(diag_count(&auto, BUDGET_FALLBACK), 0);
    assert!(auto.image.pixels == cpu.image.pixels);

    let cpu_1x = render_strokes(RenderBackend::Cpu, forced_1x_budget(&cpu.image));
    let auto_1x = render_strokes(RenderBackend::Auto, forced_1x_budget(&cpu.image));
    assert_eq!(auto_1x.backend_used, ResolvedRenderBackend::Cpu);
    assert_eq!(diag_count(&auto_1x, BUDGET_FALLBACK), 1);
    assert_eq!(diag_count(&auto_1x, GPU_FALLBACK), 1);
    assert!(auto_1x.image.pixels == cpu_1x.image.pixels);
}

#[test]
fn gpu_backend_is_rejected_by_every_entry_point() {
    let (doc, resolved) = stroke_doc();
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons);
    let opts = RasterOptions {
        backend: RenderBackend::Gpu,
        ..RasterOptions::default()
    };
    let page = NodeId::new(PAGE);

    let node_err = rasterizer
        .render_node(&NodeId::new(BOARD), &opts)
        .expect_err("gpu render_node");
    let page_err = rasterizer
        .render_page(&page, &opts)
        .expect_err("gpu render_page");
    let mut streamed = 0_usize;
    let stream_err = rasterizer
        .render_artboards_streaming(&page, &opts, |_| {
            streamed += 1;
            Ok(())
        })
        .expect_err("gpu render_artboards_streaming");
    for err in [node_err, page_err, stream_err] {
        assert!(matches!(err, DesignError::UnsupportedFeature(_)), "{err:?}");
    }
    assert_eq!(streamed, 0);
    assert_eq!(opts.budget.peak_bytes(), 0);
}
