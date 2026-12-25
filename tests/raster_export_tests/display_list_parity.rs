use std::collections::BTreeMap;
use std::mem::size_of;
use std::sync::OnceLock;

#[cfg(not(feature = "gpu"))]
use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii,
    LayoutBox, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, ResolvedView, RgbaImage,
    Stroke, StrokeAlign, Transform2D, VectorData,
};
use akort_design::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, PackedGradientStop, PaintCmd,
    PathData, PathFillRule, PathVerb, Placement,
};
use akort_design::raster::{
    RasterOptions, RasterOutput, Rasterizer, RenderBackend, RequestMemoryBudget,
    ResolvedRenderBackend, encode_rgba_png_deterministic_budgeted,
};
use akort_design::traits::IconResolver;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, make_solid_png, memory_ceiling_budget,
    pixel_at, render_svg_to_rgba, solid_paint,
};
use crate::figma_bytes::{png_pixels, stored_mean};

const PAGE: &str = "page";
const BOARD: &str = "board";
const BUDGET_FALLBACK: &str = "SupersampleBudgetFallback";
const GPU_FALLBACK: &str = "GpuFallbackToCpu";
const FONT_FALLBACK: &str = "SvgIconFontFallback";
const MISSING_GLYPH: &str = "SvgIconMissingGlyph";
const IMAGE_UNSUPPORTED: &str = "SvgIconImageUnsupported";
const IMAGE_COLOR: [u8; 4] = [10, 200, 90, 255];
const NESTED_GROUPS: usize = 18;
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const CLEAR: [u8; 4] = [0; 4];

fn diag_count(out: &RasterOutput, code: &str) -> usize {
    out.diagnostics.iter().filter(|d| d.code == code).count()
}

fn png_peak_bytes(image: &RgbaImage) -> usize {
    let budget = memory_ceiling_budget();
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
    let budget = memory_ceiling_budget();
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
    // Rect paths own 5 verbs + 4 points, arenas over-allocate by up to 1/8 + 16 slots, and the 2x band is 4x the canvas.
    let spare_slots = |len: usize| len / 8 + 16;
    let rect_path = size_of::<PathData>() + 5 * size_of::<PathVerb>() + 4 * size_of::<[f32; 2]>();
    let growth = spare_slots(NODES * CMDS_PER_NODE) * size_of::<PaintCmd>()
        + spare_slots(NODES) * size_of::<PathData>();
    let slack = NODES * rect_path + growth + 4 * canvas;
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
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    let at_2x = render_strokes(RenderBackend::Cpu, memory_ceiling_budget());
    assert_eq!((at_2x.image.width, at_2x.image.height), (2048, 64));
    assert_eq!(diag_count(&at_2x, BUDGET_FALLBACK), 0);
    let at_1x = render_strokes(RenderBackend::Cpu, forced_1x_budget(&at_2x.image));
    assert_eq!(diag_count(&at_1x, BUDGET_FALLBACK), 1);

    for (label, x, y, want) in [
        ("corner half dash", 9, 9, RED),
        ("dash after the corner", 20, 9, RED),
        ("inner half of an inside dash", 20, 11, RED),
        ("dash gap", 14, 9, CLEAR),
        ("second whole dash", 34, 9, RED),
        ("outside the inside-aligned dash", 20, 6, CLEAR),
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

fn image_svg(mime: &str, data: &[u8]) -> String {
    let below = r#"<rect x="4" y="6" width="20" height="20" fill="red"/>"#;
    let above = r#"<rect x="28" y="6" width="20" height="20" fill="blue"/>"#;
    let href = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(data));
    let image = format!(r#"<image x="16" y="6" width="20" height="20" href="{href}"/>"#);
    sized_svg(64, 32, &format!("{below}{image}{above}"))
}

fn sized_svg(width: usize, height: usize, body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{body}</svg>"#
    )
}

fn build_generated_icons() -> BTreeMap<String, String> {
    // Off-canvas, so it paints nothing, but crispEdges makes the recorder hand the whole icon to resvg.
    const FORCE_RESVG: &str =
        r#"<rect x="-9000" y="-9000" width="4" height="4" shape-rendering="crispEdges"/>"#;
    const GIF_1X1: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00\
        \x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";

    let png = make_solid_png(4, 4, IMAGE_COLOR);
    let idat = png
        .windows(4)
        .position(|tag| tag == b"IDAT")
        .expect("png has an IDAT chunk");
    let len_bytes: [u8; 4] = png[idat - 4..idat].try_into().expect("chunk length");
    let payload = idat + 4..idat + 4 + u32::from_be_bytes(len_bytes) as usize;
    let mut corrupt = png.clone();
    corrupt[payload].fill(0xff);

    let mut icons = BTreeMap::new();
    for (name, mime, data) in [
        ("image-png", "image/png", png.as_slice()),
        ("image-gif", "image/gif", GIF_1X1),
        ("image-truncated", "image/png", &png[..idat + 6]),
        ("image-corrupt", "image/png", corrupt.as_slice()),
        ("image-header", "image/png", &png[..12]),
    ] {
        icons.insert(name.to_owned(), image_svg(mime, data));
    }

    let nested = format!(
        r#"{}<rect x="20" y="20" width="24" height="24" fill="red"/>{}"#,
        r#"<g opacity="0.9">"#.repeat(NESTED_GROUPS),
        "</g>".repeat(NESTED_GROUPS)
    );
    icons.insert("nested-opacity".to_owned(), sized_svg(64, 64, &nested));

    let shapes = concat!(
        r#"<rect x="20" y="18" width="44" height="46" fill="red"/>"#,
        r#"<circle cx="38" cy="37" r="30" fill="blue"/>"#
    );
    let thin = |width: &str| {
        format!(
            r#"<path d="M4 4L60 60M80.5 58.25L2040 6" fill="none" stroke="crimson" stroke-width="{width}"/>"#
        )
    };
    let thin_small = |width: &str| {
        format!(
            r#"<path d="M4 4L60 60M4.5 58.25L60 6" fill="none" stroke="crimson" stroke-width="{width}"/>"#
        )
    };
    let single_multiply = r#"<g style="mix-blend-mode:multiply"><rect x="8" y="8" width="48" height="48" fill="red"/></g>"#;
    for (name, width, height, body) in [
        ("shapes", 64, 64, shapes.to_owned()),
        ("thin-0.5", STROKE_W, STROKE_H, thin("0.5")),
        ("thin-1", STROKE_W, STROKE_H, thin("1")),
        ("thin-0.5-small", 64, 64, thin_small("0.5")),
        ("thin-1-small", 64, 64, thin_small("1")),
        ("thin-2-downscale", 64, 64, thin_small("2")),
        ("single-multiply", 64, 64, single_multiply.to_owned()),
    ] {
        icons.insert(name.to_owned(), sized_svg(width, height, &body));
        let verbatim = sized_svg(width, height, &format!("{body}{FORCE_RESVG}"));
        icons.insert(format!("{name}-verbatim"), verbatim);
    }
    icons
}

fn generated_icon(name: &str) -> Option<&'static str> {
    static ICONS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    ICONS
        .get_or_init(build_generated_icons)
        .get(name)
        .map(String::as_str)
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
            _ => return generated_icon(name),
        })
    }

    fn list_icons(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

fn render_icon_scene(
    name: &str,
    [x, y, w, h]: [f32; 4],
    board: Option<NodeRecord>,
    budget: RequestMemoryBudget,
) -> RasterOutput {
    let mut doc = AkDesignDocument::default();
    let mut icon = make_node("icon", NodeKind::Icon, x, y, w, h);
    icon.icon_name = Some(name.to_owned());
    let mut target = icon.id.clone();
    if let Some(mut board) = board {
        board.children = vec![icon.id.clone()];
        target = board.id.clone();
        doc.nodes.insert(board.id.clone(), board);
    }
    doc.nodes.insert(icon.id.clone(), icon);
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let opts = RasterOptions {
        budget,
        ..RasterOptions::default()
    };
    let out = Rasterizer::new(&doc, &ResolvedView::default(), &assets, &shaper, &SvgIcons)
        .render_node(&target, &opts)
        .expect("render svg icon");
    assert_eq!(diag_count(&out, "UnknownIconName"), 0, "{name}");
    assert_eq!(diag_count(&out, "IconRenderFallback"), 0, "{name}");
    out
}

fn render_icon(name: &str) -> RasterOutput {
    let bounds = [0.0, 0.0, 64.0, 32.0];
    let out = render_icon_scene(name, bounds, None, memory_ceiling_budget());
    assert_eq!((out.image.width, out.image.height), (64, 32), "{name}");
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
    let check_auto = |make_budget: &dyn Fn() -> RequestMemoryBudget, want_budget_fb: usize| {
        let cpu = render_strokes(RenderBackend::Cpu, make_budget());
        assert_eq!(cpu.backend_used, ResolvedRenderBackend::Cpu);
        assert_eq!(diag_count(&cpu, GPU_FALLBACK), 0);
        let auto = render_strokes(RenderBackend::Auto, make_budget());
        if auto.backend_used == ResolvedRenderBackend::Gpu {
            #[cfg(not(feature = "gpu"))]
            panic!("gpu backend resolved without gpu feature");
            assert_eq!(diag_count(&auto, GPU_FALLBACK), 0);
            assert_eq!(auto.image.width, cpu.image.width);
            assert_eq!(auto.image.height, cpu.image.height);
        } else {
            assert_eq!(diag_count(&auto, GPU_FALLBACK), 1);
            assert_eq!(diag_count(&auto, BUDGET_FALLBACK), want_budget_fb);
            assert!(auto.image.pixels == cpu.image.pixels);
        }
        cpu
    };
    let cpu = check_auto(&memory_ceiling_budget, 0);
    let _ = check_auto(&|| forced_1x_budget(&cpu.image), 1);
}

#[test]
fn gpu_backend_is_rejected_by_every_entry_point() {
    let (doc, resolved) = stroke_doc();
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons);
    let opts = RasterOptions {
        backend: RenderBackend::Gpu,
        ..RasterOptions::default()
    };
    let (board, page, mut streamed) = (NodeId::new(BOARD), NodeId::new(PAGE), 0_usize);
    let n = r.render_node(&board, &opts);
    let p = r.render_page(&page, &opts);
    let s = r.render_artboards_streaming(&page, &opts, |_| {
        streamed += 1;
        Ok(())
    });
    #[cfg(not(feature = "gpu"))]
    {
        assert!(matches!(n, Err(DesignError::UnsupportedFeature(_))));
        assert!(matches!(p, Err(DesignError::UnsupportedFeature(_))));
        assert!(matches!(s, Err(DesignError::UnsupportedFeature(_))));
        assert_eq!((streamed, opts.budget.peak_bytes()), (0, 0));
    }
    #[cfg(feature = "gpu")]
    {
        assert_eq!(
            n.expect("gpu node").backend_used,
            ResolvedRenderBackend::Gpu
        );
        assert_eq!(
            p.expect("gpu page").backend_used,
            ResolvedRenderBackend::Gpu
        );
        s.expect("gpu stream");
        assert_eq!(streamed, 1);
    }
}

fn assert_near(label: &str, got: [u8; 4], want: [u8; 4]) {
    let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2);
    assert!(near, "{label}: {got:?} != {want:?}");
}

fn assert_same_pixels(label: &str, got: &RgbaImage, want: &RgbaImage) {
    assert_eq!(got.width, want.width, "{label}");
    assert_eq!(got.pixels.len(), want.pixels.len(), "{label}");
    let changed: Vec<u32> = (0_u32..)
        .zip(
            got.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(want.pixels.as_chunks::<4>().0.iter()),
        )
        .filter(|(_, (g, w))| g != w)
        .map(|(idx, _)| idx)
        .collect();
    if let Some(&first) = changed.first() {
        let (x, y) = (first % got.width, first / got.width);
        panic!(
            "{label}: {} changed pixels, first at ({x},{y}): {:?} != {:?}",
            changed.len(),
            pixel_at(got, x, y),
            pixel_at(want, x, y)
        );
    }
}

/// Coverage counted in samples, sixteen for a pixel at 2x, lies this far from the exact area that resvg takes.
const SAMPLED_EDGE: u8 = 35;

/// An icon drawn as shapes of the scene, against resvg: only edges differ, by what sampling does to them.
fn assert_same_shapes(label: &str, got: &RgbaImage, want: &RgbaImage) {
    assert_eq!(
        (got.width, got.height),
        (want.width, want.height),
        "{label}"
    );
    let premultiplied = |[r, g, b, a]: [u8; 4]| {
        let under = |channel: u8| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
        [under(r), under(g), under(b), a]
    };
    let pixels = |image: &RgbaImage| image.pixels.as_chunks::<4>().0.to_vec();
    let (got, want) = (pixels(got), pixels(want));
    let differences = got.iter().zip(&want).map(|(got, want)| {
        let (got, want) = (premultiplied(*got), premultiplied(*want));
        (0..4).map(|c| got[c].abs_diff(want[c])).max().unwrap_or(0)
    });
    let largest = differences.max().unwrap_or(0);
    assert!(largest <= SAMPLED_EDGE, "{label}: off by {largest}");
}

/// Independent of the crate under test: resvg at 2x plus the export rounding of `figma_bytes`.
fn direct_resvg_2x(svg: &str, background: tiny_skia::Color) -> RgbaImage {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("valid usvg tree");
    let size = tree.size().to_int_size();
    let (width, height) = (size.width(), size.height());
    let mut hi = tiny_skia::Pixmap::new(width * 2, height * 2).expect("2x pixmap");
    hi.fill(background);
    let scale = tiny_skia::Transform::from_scale(2.0, 2.0);
    resvg::render(&tree, scale, &mut hi.as_mut());
    let mut lo = tiny_skia::Pixmap::new(width, height).expect("1x pixmap");
    for y in 0..height {
        for x in 0..width {
            let quad = [(0, 0), (1, 0), (0, 1), (1, 1)]
                .map(|(dx, dy)| hi.pixel(x * 2 + dx, y * 2 + dy).expect("2x pixel"));
            let mean = |channel: fn(tiny_skia::PremultipliedColorU8) -> u8| -> u8 {
                stored_mean(quad.iter().map(|&p| u16::from(channel(p))).sum())
            };
            let a = mean(|p| p.alpha());
            let (r, g, b) = (mean(|p| p.red()), mean(|p| p.green()), mean(|p| p.blue()));
            let px = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a);
            lo.pixels_mut()[(y * width + x) as usize] = px.expect("premultiplied mean");
        }
    }
    RgbaImage {
        width,
        height,
        pixels: png_pixels(lo),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    }
}

#[test]
fn svg_icon_embedded_png_is_drawn_in_z_order() {
    let out = render_icon("image-png");
    assert_eq!(diag_count(&out, IMAGE_UNSUPPORTED), 0);
    for (label, x, want) in [
        ("rect below only", 8, RED),
        ("image over the rect below", 20, IMAGE_COLOR),
        ("image only", 26, IMAGE_COLOR),
        ("rect above over the image", 32, BLUE),
        ("rect above only", 44, BLUE),
        ("outside", 56, CLEAR),
    ] {
        assert_near(label, pixel_at(&out.image, x, 16), want);
    }
}

#[test]
fn svg_icon_undrawable_images_are_reported() {
    for kind in ["gif", "truncated", "corrupt", "header"] {
        let name = format!("image-{kind}");
        let out = render_icon(&name);
        let reported = diag_count(&out, IMAGE_UNSUPPORTED);
        assert_eq!(reported, 1, "{name}: {:?}", out.diagnostics);
        for (label, x, want) in [
            ("rect below", 8, RED),
            ("rect below under the missing image", 20, RED),
            ("missing image", 26, CLEAR),
            ("rect above", 32, BLUE),
        ] {
            let got = pixel_at(&out.image, x, 16);
            assert_near(&format!("{name} {label}"), got, want);
        }
    }
}

fn with_slack<T>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut out = Vec::with_capacity(50);
    out.extend(items);
    out
}

fn slack_string(text: &str) -> String {
    let mut out = String::with_capacity(200);
    out.push_str(text);
    out
}

fn vec_bytes<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

fn expr_heap_bytes(expr: &BooleanExpr) -> usize {
    match expr {
        BooleanExpr::Leaf { .. } => 0,
        BooleanExpr::Combine { children, .. } => {
            vec_bytes(children) + children.iter().map(expr_heap_bytes).sum::<usize>()
        }
    }
}

fn cmd_heap_bytes(cmd: &PaintCmd) -> usize {
    match cmd {
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => vec_bytes(bg_blurs),
        PaintCmd::DrawSvgIcon { tinted_svg, .. } => tinted_svg.capacity(),
        _ => 0,
    }
}

fn allocated_bytes(dl: &DisplayList) -> usize {
    let mut total = vec_bytes(&dl.paths)
        + vec_bytes(&dl.gradient_stops)
        + vec_bytes(&dl.booleans)
        + vec_bytes(&dl.commands)
        + vec_bytes(&dl.diagnostics);
    for path in &dl.paths {
        total += vec_bytes(&path.verbs) + vec_bytes(&path.points);
    }
    for diag in &dl.diagnostics {
        total += diag.code.capacity() + diag.message.capacity();
        total += diag.node_id.as_ref().map_or(0, String::capacity);
    }
    total += dl.booleans.iter().map(expr_heap_bytes).sum::<usize>();
    total + dl.commands.iter().map(cmd_heap_bytes).sum::<usize>()
}

#[test]
fn display_list_reservation_covers_allocated_capacity() {
    const SUBTREES: usize = 1_364;
    let identity = Transform2D::identity();
    let color = ColorRgba::new(1.0, 0.0, 0.0, 1.0);

    let budget = memory_ceiling_budget();
    let mut builder =
        DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).expect("builder");
    let line = PathData {
        verbs: with_slack([PathVerb::MoveTo, PathVerb::LineTo]),
        points: with_slack([[0.0, 0.0], [8.0, 8.0]]),
        bounds: [0.0, 0.0, 8.0, 8.0],
        placement: Placement::Grid,
    };
    let path = builder.push_path(line).expect("path");
    let stops = [0.0, 1.0].map(|position| PackedGradientStop { position, color });
    builder.push_stops(with_slack(stops)).expect("stops");
    let leaf = || BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: identity,
    };
    let union = BooleanExpr::Combine {
        op: BooleanOp::Union,
        children: with_slack([leaf(), leaf()]),
    };
    builder.push_boolean(union).expect("boolean");
    let diag = CapabilityDiagnostic {
        code: slack_string("code"),
        node_id: Some(slack_string("node")),
        message: slack_string("message"),
    };
    builder.push_diagnostic_dedup(diag).expect("diagnostic");

    for _ in 0..SUBTREES {
        let begin = builder.begin_subtree(None).expect("begin subtree");
        let content = PaintCmd::DrawSvgIcon {
            tinted_svg: slack_string("<svg/>"),
            transform: identity,
            svg_size: [8.0, 8.0],
            node_size: [8.0, 8.0],
        };
        builder.push_cmd(content).expect("subtree content");
        builder.end_subtree(begin).expect("end subtree");
    }
    let blur = BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: identity,
        radius: 2.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
    };
    for _ in 0..3 {
        let layer = PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: with_slack([blur]),
            bounds_hint: None,
        };
        for cmd in [layer, PaintCmd::PopIsolatedLayer] {
            builder.push_cmd(cmd).expect("layer command");
        }
    }

    let dl = builder.finish();
    assert_eq!(dl.commands.len(), 4_098);
    let (reserved, allocated) = (dl.reserved_bytes(), allocated_bytes(&dl));
    assert!(
        reserved >= allocated,
        "display list allocates {allocated} bytes but reserves only {reserved}"
    );
    assert_eq!(budget.current_bytes(), reserved);
    drop(dl);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn deeply_nested_icon_opacity_fits_a_64_mib_budget() {
    const EDGE: f32 = 2048.0;
    let mut board = make_node(BOARD, NodeKind::Frame, 0.0, 0.0, EDGE, EDGE);
    board.is_artboard = true;
    let out = render_icon_scene(
        "nested-opacity",
        [992.0, 992.0, 64.0, 64.0],
        Some(board),
        memory_ceiling_budget(),
    );
    assert_eq!((out.image.width, out.image.height), (2048, 2048));
    assert_eq!(diag_count(&out, BUDGET_FALLBACK), 0);

    let kept = 0.9_f32.powi(NESTED_GROUPS as i32);
    let expected = 255.0 * kept;
    // Half an LSB per level, attenuated by the levels above it; one missing level is off by more.
    let tolerance = 0.5 * (1.0 - kept) / (1.0 - 0.9);
    let [r, g, b, a] = pixel_at(&out.image, 1024, 1024);
    assert!(
        (f32::from(a) - expected).abs() <= tolerance,
        "alpha {a}, expected {expected} +/- {tolerance}"
    );
    assert!(r > 200 && g < 10 && b < 10, "[{r}, {g}, {b}, {a}]");
    for (x, y) in [(1040, 1024), (1024, 1005), (100, 100), (1900, 1900)] {
        assert_eq!(pixel_at(&out.image, x, y), CLEAR, "({x},{y})");
    }
}

fn render_shapes(name: &str, clipped: bool, filled: bool) -> RgbaImage {
    let mut board = make_node(BOARD, NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
    board.is_artboard = true;
    if clipped {
        board.clips_content = true;
        board.corner_radii = CornerRadii::uniform(24.0);
    }
    if filled {
        board.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    }
    let bounds = [0.0, 0.0, 64.0, 64.0];
    let out = render_icon_scene(name, bounds, Some(board), memory_ceiling_budget());
    assert_eq!((out.image.width, out.image.height), (64, 64));
    assert_eq!(diag_count(&out, BUDGET_FALLBACK), 0);
    out.image
}

#[test]
fn clipped_icon_shapes_match_resvg() {
    for filled in [false, true] {
        let native = render_shapes("shapes", true, filled);
        let verbatim = render_shapes("shapes-verbatim", true, filled);
        assert_same_shapes(&format!("clipped, filled {filled}"), &native, &verbatim);
    }

    // The circle hides the rect all along this corner, so any red there is conflated clip coverage.
    let native = render_shapes("shapes", true, false);
    let mut partial = 0_usize;
    for (x, y) in (40..64).flat_map(|y| (40..64).map(move |x| (x, y))) {
        let px = pixel_at(&native, x, y);
        assert!(px[0] == 0 && px[1] == 0, "({x},{y}) bleeds: {px:?}");
        partial += usize::from((1..255).contains(&px[3]));
    }
    assert!(partial > 10, "only {partial} partial pixels");
    assert_eq!(pixel_at(&native, 63, 63), CLEAR);
}

#[test]
fn unclipped_icon_shapes_over_an_opaque_frame_match_resvg() {
    let native = render_shapes("shapes", false, true);
    let verbatim = render_shapes("shapes-verbatim", false, true);
    assert_same_shapes("unclipped vs resvg route", &native, &verbatim);
    let svg = SvgIcons.resolve_svg("shapes").expect("shapes icon");
    let direct = direct_resvg_2x(svg, tiny_skia::Color::WHITE);
    assert_same_shapes("unclipped vs direct resvg", &native, &direct);
}

#[test]
fn thin_icon_strokes_match_resvg() {
    let small_bounds = [0.0, 0.0, 64.0, 64.0];
    for name in ["thin-0.5-small", "thin-1-small"] {
        let verbatim = format!("{name}-verbatim");
        let svg = SvgIcons.resolve_svg(name).expect("small thin icon");
        let at_2x = render_icon_scene(name, small_bounds, None, memory_ceiling_budget());
        let routed = render_icon_scene(&verbatim, small_bounds, None, memory_ceiling_budget());
        assert_same_shapes(&format!("{name} 2x route"), &at_2x.image, &routed.image);
        let direct = direct_resvg_2x(svg, tiny_skia::Color::TRANSPARENT);
        assert_same_shapes(&format!("{name} 2x direct"), &at_2x.image, &direct);
    }

    let bounds = [0.0, 0.0, STROKE_W as f32, STROKE_H as f32];
    for name in ["thin-0.5", "thin-1"] {
        let verbatim = format!("{name}-verbatim");
        let svg = SvgIcons.resolve_svg(name).expect("thin icon");

        let ample = memory_ceiling_budget;
        let at_2x = render_icon_scene(name, bounds, None, ample());
        assert_eq!(diag_count(&at_2x, BUDGET_FALLBACK), 0, "{name}");
        let inked = at_2x
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0);
        assert!(inked.count() > 1_000, "{name}: the lines are missing");
        let routed = render_icon_scene(&verbatim, bounds, None, ample());
        assert_same_shapes(&format!("{name} 2x route"), &at_2x.image, &routed.image);

        let tight = || forced_1x_budget(&at_2x.image);
        let at_1x = render_icon_scene(name, bounds, None, tight());
        assert_eq!(diag_count(&at_1x, BUDGET_FALLBACK), 1, "{name}");
        let routed = render_icon_scene(&verbatim, bounds, None, tight());
        assert_eq!(diag_count(&routed, BUDGET_FALLBACK), 1, "{name}");
        assert_same_pixels(&format!("{name} 1x route"), &at_1x.image, &routed.image);
        let direct = render_svg_to_rgba(svg);
        assert_same_pixels(&format!("{name} 1x direct"), &at_1x.image, &direct);
    }

    // Downscaled 2px stroke (scale=0.25 and max_edge=16) hits hairline at replay time.
    for (label, scale, max_edge) in [
        ("scale=0.25", 0.25_f32, None),
        ("max_edge=16", 1.0, Some(16)),
    ] {
        let render = |icon_name: &str| {
            let mut doc = AkDesignDocument::default();
            let mut icon = make_node("icon", NodeKind::Icon, 0.0, 0.0, 64.0, 64.0);
            icon.icon_name = Some(icon_name.to_owned());
            let id = icon.id.clone();
            doc.nodes.insert(id.clone(), icon);
            let opts = RasterOptions {
                scale,
                max_edge,
                ..RasterOptions::default()
            };
            Rasterizer::new(
                &doc,
                &ResolvedView::default(),
                &MockAssets::new(),
                &MockTextShaper::new(),
                &SvgIcons,
            )
            .render_node(&id, &opts)
            .expect("downscaled stroke")
        };
        let native = render("thin-2-downscale");
        let routed = render("thin-2-downscale-verbatim");
        assert_same_pixels(label, &native.image, &routed.image);
    }

    // Clipped single-shape Multiply icon must isolate against transparent before compositing.
    let mut board = make_node(BOARD, NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
    board.clips_content = true;
    board.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    let native = render_icon_scene(
        "single-multiply",
        [0.0, 0.0, 64.0, 64.0],
        Some(board.clone()),
        memory_ceiling_budget(),
    );
    let routed = render_icon_scene(
        "single-multiply-verbatim",
        [0.0, 0.0, 64.0, 64.0],
        Some(board),
        memory_ceiling_budget(),
    );
    assert_same_pixels("clipped single multiply", &native.image, &routed.image);
    assert_eq!(pixel_at(&native.image, 32, 32), RED);
}
