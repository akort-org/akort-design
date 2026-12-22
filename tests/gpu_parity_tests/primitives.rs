use std::f32::consts::{FRAC_PI_2, PI, TAU};

use akort_design::ir::{
    ColorRgba, CornerRadii, DerivedTextData, DerivedTextGlyph, EllipseArc, FontSpec, NodeId,
    NodeKind, NodeRecord, PreservedFigData, RawBlobRef, RgbaImage, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, TextData, TextDecoration, TextRun, TextStyle, Transform2D, VectorData, WireGuid,
};
use akort_design::raster::display_list::{PathData, PathFillRule, PathVerb};
use akort_design::raster::gpu::MAX_FLATTEN_VERTICES_PER_PATH;
use akort_design::raster::gpu::flatten::{FrameFlattenTracker, WindingRoute, flatten_path};
use akort_design::raster::gpu::replay_state::stroke_res_scale;
use akort_design::raster::{RasterOutput, RequestMemoryBudget};
use akort_design::traits::IconResolver;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::{
    ALIGNED, ANTIALIASED, Bounds, Scene, THIN, assert_parity, filled, has_diag, node, pixel_at,
    require_gpu_or_skip, solid,
};

/// Plain 1x has 4 samples, so one edge is off by up to a quarter pixel, and tiny-skia's chords of a
/// curve lie up to another quarter pixel off the outline that the GPU follows exactly.
const PLAIN_1X: Bounds = Bounds { flat: 3, edge: 128 };
const WHITE: [u8; 4] = [255; 4];
const INK: [f32; 4] = [0.0, 0.2, 0.8, 1.0];
const INK_PX: [u8; 4] = [0, 51, 204, 255];
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const RED_PX: [u8; 4] = [255, 0, 0, 255];

const CELL: u32 = 64;
const SHAPE: [f32; 4] = [16.0, 16.0, 32.0, 32.0];

fn near(got: [u8; 4], want: [u8; 4]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3)
}

fn any_pixel(image: &RgbaImage, [x, y, w, h]: [u32; 4], pred: impl Fn([u8; 4]) -> bool) -> bool {
    (0..w * h).any(|i| pred(pixel_at(image, x + i % w, y + i / w)))
}

fn assert_probes(label: &str, image: &RgbaImage, probes: &[(u32, u32, [u8; 4])]) {
    for &(x, y, want) in probes {
        let got = pixel_at(image, x, y);
        assert!(near(got, want), "{label} ({x},{y}): {got:?} != {want:?}");
    }
}

/// Lays `nodes` out in square cells, checks parity, and requires ink in every cell.
fn grid(
    name: &str,
    [cell, cols]: [u32; 2],
    (scale, bounds): (u32, Bounds),
    nodes: Vec<NodeRecord>,
) -> RasterOutput {
    let count = nodes.len() as u32;
    let rows = count.div_ceil(cols);
    let origin = |i: u32| [i % cols * cell, i / cols * cell];
    let placed = (0..count)
        .zip(nodes)
        .map(|(i, mut n)| {
            let [x, y] = origin(i);
            n.id = NodeId::new(format!("cell-{i}"));
            n.transform.m02 += x as f32;
            n.transform.m12 += y as f32;
            n
        })
        .collect();
    let mut scene = Scene::board((cols * cell) as f32, (rows * cell) as f32, placed);
    scene.scale = scale as f32;
    let (gpu, _) = assert_parity(name, &scene, bounds);
    let px = cell * scale;
    let size = (gpu.image.width, gpu.image.height);
    assert_eq!(size, (cols * px, rows * px), "{name}: the crop moved");
    for i in 0..count {
        let [x, y] = origin(i).map(|v| v * scale);
        let inked = any_pixel(&gpu.image, [x, y, px, px], |p| !near(p, WHITE));
        assert!(inked, "{name}: cell {i} is empty");
    }
    gpu
}

fn shape(kind: NodeKind, edit: impl FnOnce(&mut NodeRecord)) -> NodeRecord {
    let mut n = filled("shape", kind, [6.0, 8.0, 52.0, 44.0], INK);
    edit(&mut n);
    n
}

fn vector(xywh: [f32; 4], data: VectorData) -> NodeRecord {
    let mut n = node("vector", NodeKind::Vector, xywh);
    n.vector = Some(data);
    n
}

fn filled_path(path: &str, winding_rule: &str) -> NodeRecord {
    let data = VectorData {
        winding_rule: Some(winding_rule.to_owned()),
        path_commands: vec![path.to_owned()],
        ..VectorData::default()
    };
    let mut n = vector([0.0, 0.0, 64.0, 64.0], data);
    n.fills = vec![solid(INK)];
    n
}

#[test]
fn shapes_match_cpu() {
    if !require_gpu_or_skip("shapes_match_cpu") {
        return;
    }
    let rounded = |radii: CornerRadii, smoothing: f32| {
        shape(NodeKind::RoundedRectangle, |n| {
            n.corner_radii = radii;
            n.corner_smoothing = smoothing;
        })
    };
    let arc = |start_angle: f32, end_angle: f32, inner_radius: f32| {
        shape(NodeKind::Ellipse, |n| {
            n.ellipse_arc = Some(EllipseArc {
                start_angle,
                end_angle,
                inner_radius,
            });
        })
    };
    let per_corner = CornerRadii {
        top_left: 0.0,
        top_right: 6.0,
        bottom_right: 14.0,
        bottom_left: 22.0,
    };
    let nodes = vec![
        rounded(CornerRadii::uniform(12.0), 0.0),
        rounded(per_corner, 0.0),
        rounded(CornerRadii::uniform(14.0), 0.6),
        rounded(CornerRadii::uniform(14.0), 1.0),
        rounded(CornerRadii::uniform(100.0), 0.0),
        shape(NodeKind::Ellipse, |_| {}),
        arc(0.0, TAU, 0.5),
        arc(-FRAC_PI_2, PI, 0.0),
        arc(0.4, 4.0, 0.6),
        shape(NodeKind::Polygon, |n| n.polygon_sides = Some(3)),
        shape(NodeKind::Polygon, |n| n.polygon_sides = Some(7)),
        shape(NodeKind::Star, |n| {
            n.polygon_sides = Some(5);
            n.star_inner_radius = Some(0.5);
        }),
    ];
    let gpu = grid("shapes", [CELL, 4], (1, ANTIALIASED), nodes);
    let donut_hole = (2 * CELL + 32, CELL + 30, WHITE);
    let donut_ring = (2 * CELL + 32, CELL + 13, INK_PX);
    assert_probes("donut", &gpu.image, &[donut_hole, donut_ring]);
}

#[test]
fn vector_fills_match_cpu() {
    if !require_gpu_or_skip("vector_fills_match_cpu") {
        return;
    }
    let pentagram: String = (0..5)
        .map(|k| {
            let angle = -FRAC_PI_2 + TAU * 0.4 * k as f32;
            let verb = if k == 0 { 'M' } else { 'L' };
            let (x, y) = (32.0 + 28.0 * angle.cos(), 32.0 + 28.0 * angle.sin());
            format!("{verb}{x} {y} ")
        })
        .collect();
    let pentagram = format!("{pentagram}Z");
    let nodes = vec![
        filled_path("M8 52 C8 4 56 4 56 52 Q32 30 8 52 Z", "nonzero"),
        filled_path("M8 12 L56 20 L40 56 L12 44", "nonzero"),
        filled_path("M10 32 A22 16 30 1 1 54 32 L32 58 Z", "nonzero"),
        filled_path(&pentagram, "nonzero"),
        filled_path(&pentagram, "evenodd"),
    ];
    let gpu = grid("vector fills", [CELL, 5], (1, ANTIALIASED), nodes);
    let probes = [
        (3 * CELL + 32, 32, INK_PX),
        (4 * CELL + 32, 32, WHITE),
        (4 * CELL + 32, 12, INK_PX),
    ];
    assert_probes("pentagram", &gpu.image, &probes);
}

const TURNS: u32 = 256;
const SPIRAL_CENTRE: f32 = 32.0;

/// One contour whose radius shrinks from 28 to 12 over 256 turns in one direction.
fn spiral_points(segments: u32) -> Vec<[f32; 2]> {
    let total = TURNS * segments;
    (0..=total)
        .map(|k| {
            let angle = TAU * (k % segments) as f32 / segments as f32;
            let radius = 28.0 - 16.0 * k as f32 / total as f32;
            [angle.cos(), angle.sin()].map(|unit| SPIRAL_CENTRE + radius * unit)
        })
        .collect()
}

/// Signed crossings of the ray from the spiral centre towards +x.
fn winding_at_centre(points: &[[f32; 2]]) -> i32 {
    let c = SPIRAL_CENTRE;
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .filter(|([ax, ay], [bx, by])| {
            (*ay < c) != (*by < c) && ax + (c - ay) / (by - ay) * (bx - ax) > c
        })
        .map(|([_, ay], _)| if *ay < c { 1 } else { -1 })
        .sum()
}

#[test]
fn high_winding_spiral_matches_cpu() {
    if !require_gpu_or_skip("high_winding_spiral_matches_cpu") {
        return;
    }
    let to_2x = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    for (segments, route) in [
        (4, WindingRoute::HighWindingR16Float),
        (8, WindingRoute::HighWindingR16Float),
        (16, WindingRoute::HighWindingRg16FloatChunked),
    ] {
        let points = spiral_points(segments);
        assert_eq!(winding_at_centre(&points).unsigned_abs(), TURNS);

        let mut verbs = vec![PathVerb::LineTo; points.len()];
        verbs[0] = PathVerb::MoveTo;
        verbs.push(PathVerb::Close);
        let path = PathData {
            verbs,
            bounds: PathData::compute_bounds(&points),
            points,
        };
        let flat = flatten_path(
            &path,
            PathFillRule::NonZero,
            &to_2x,
            [2 * CELL; 2],
            &RequestMemoryBudget::default(),
            &mut FrameFlattenTracker::default(),
        )
        .expect("flatten spiral");
        assert!(flat.max_winding_bound >= TURNS, "{segments} segments");
        assert_eq!(flat.route, route, "{segments} segments");
        assert!(flat.vertices().len() < MAX_FLATTEN_VERTICES_PER_PATH);

        let coords: Vec<String> = path
            .points
            .iter()
            .map(|[x, y]| format!("{x} {y}"))
            .collect();
        let svg = format!("M{}Z", coords.join("L"));
        let name = format!("spiral of {segments} segments");
        let nodes = vec![filled_path(&svg, "nonzero")];
        let gpu = grid(&name, [CELL, 1], (1, ANTIALIASED), nodes);
        assert_probes(&name, &gpu.image, &[(32, 32, INK_PX), (2, 2, WHITE)]);
    }
}

fn ink_stroke(align: StrokeAlign) -> Stroke {
    Stroke {
        paint: solid(INK),
        weight: 4.0,
        align,
        ..Stroke::default()
    }
}

fn stroked(mut n: NodeRecord, stroke: Stroke) -> NodeRecord {
    n.strokes = vec![stroke];
    n
}

fn stroked_path(path: &str, stroke: Stroke) -> NodeRecord {
    let data = VectorData {
        stroke_path_commands: vec![path.to_owned()],
        ..VectorData::default()
    };
    stroked(vector(SHAPE, data), stroke)
}

const ZIGZAG: &str = "M2 28 L12 4 L20 26 L30 6";
const CLOSED: &str = "M4 4 L28 8 L16 28 Z";
const CURVE: &str = "M2 24 C10 -8 22 40 30 8";
const ALIGNS: [StrokeAlign; 3] = [
    StrokeAlign::Inside,
    StrokeAlign::Center,
    StrokeAlign::Outside,
];

fn stroke_nodes() -> Vec<NodeRecord> {
    let dashed = |align: StrokeAlign, cap: StrokeCap| Stroke {
        cap,
        dash_pattern: vec![8.0, 6.0],
        ..ink_stroke(align)
    };
    let mut nodes = Vec::new();
    for align in ALIGNS {
        let rect = || node("rect", NodeKind::Rectangle, SHAPE);
        let mut rounded = rect();
        rounded.corner_radii = CornerRadii::uniform(10.0);
        let ellipse = node("ellipse", NodeKind::Ellipse, SHAPE);
        nodes.push(stroked(rect(), ink_stroke(align)));
        nodes.push(stroked(rect(), dashed(align, StrokeCap::None)));
        nodes.push(stroked(rounded, dashed(align, StrokeCap::None)));
        nodes.push(stroked(ellipse, ink_stroke(align)));
        nodes.push(stroked_path(CLOSED, ink_stroke(align)));
    }
    for cap in [
        StrokeCap::None,
        StrokeCap::Round,
        StrokeCap::Square,
        StrokeCap::LineArrow,
        StrokeCap::TriangleArrow,
    ] {
        let stroke = Stroke {
            cap,
            ..ink_stroke(StrokeAlign::Center)
        };
        nodes.push(stroked_path(CURVE, stroke));
    }
    for join in [StrokeJoin::Miter, StrokeJoin::Bevel, StrokeJoin::Round] {
        let stroke = Stroke {
            join,
            ..ink_stroke(StrokeAlign::Center)
        };
        nodes.push(stroked_path(ZIGZAG, stroke));
    }
    for cap in [StrokeCap::None, StrokeCap::Round] {
        nodes.push(stroked_path(CURVE, dashed(StrokeAlign::Center, cap)));
    }
    nodes
}

#[test]
fn strokes_match_cpu_at_2x_and_plain_1x() {
    if !require_gpu_or_skip("strokes_match_cpu_at_2x_and_plain_1x") {
        return;
    }
    for (scale, bounds) in [(1, ANTIALIASED), (4, PLAIN_1X)] {
        let name = format!("strokes at scale {scale}");
        let gpu = grid(&name, [CELL, 5], (scale, bounds), stroke_nodes());
        // Rows are Inside, Center, Outside; the solid rect in column 0 starts at y = 16.
        for (row, top) in [(0, 16), (1, 14), (2, 12)] {
            for y in 11..22 {
                let want = if (top..top + 4).contains(&y) {
                    INK_PX
                } else {
                    WHITE
                };
                let at = |v: u32| v * scale + scale / 2;
                assert_probes(&name, &gpu.image, &[(at(32), at(row * CELL + y), want)]);
            }
        }
    }
}

#[test]
fn sheared_strokes_match_cpu() {
    if !require_gpu_or_skip("sheared_strokes_match_cpu") {
        return;
    }
    const SHEAR_CELL: u32 = 112;
    let shear = Transform2D {
        m01: 1.0,
        ..Transform2D::identity()
    };
    // The stroke must be expanded for more than the canvas scale of 1.
    assert!(stroke_res_scale(shear) > 1.4);
    let nodes = || -> Vec<NodeRecord> {
        let filled_rect = filled("rect", NodeKind::Rectangle, SHAPE, RED);
        let mut dashed = ink_stroke(StrokeAlign::Outside);
        dashed.dash_pattern = vec![8.0, 6.0];
        let ellipse = node("ellipse", NodeKind::Ellipse, SHAPE);
        let mut round = ink_stroke(StrokeAlign::Center);
        (round.cap, round.join) = (StrokeCap::Round, StrokeJoin::Round);
        [
            stroked(filled_rect, ink_stroke(StrokeAlign::Center)),
            stroked(node("dashed", NodeKind::Rectangle, SHAPE), dashed),
            stroked(ellipse, ink_stroke(StrokeAlign::Inside)),
            stroked_path(ZIGZAG, round),
        ]
        .map(|mut n| {
            n.transform.m01 = 1.0;
            n
        })
        .into()
    };
    for (scale, bounds) in [(1, ANTIALIASED), (4, PLAIN_1X)] {
        let name = format!("sheared strokes at scale {scale}");
        let gpu = grid(&name, [SHEAR_CELL, 4], (scale, bounds), nodes());
        // Local (4, 28) and (28, 28) move 28px right; the unsheared bottom left corner is vacated.
        let probes = [(48, 44, RED_PX), (72, 44, RED_PX), (20, 44, WHITE)];
        let scaled = probes.map(|(x, y, want)| (x * scale, y * scale, want));
        assert_probes(&name, &gpu.image, &scaled);
    }
}

fn text_node(id: &str, xywh: [f32; 4], content: &str, default_style: TextStyle) -> NodeRecord {
    let mut n = node(id, NodeKind::Text, xywh);
    n.text = Some(TextData {
        content: content.to_owned(),
        default_style,
        ..TextData::default()
    });
    n
}

fn style(family: &str, font_size: f32, [r, g, b, a]: [f32; 4]) -> TextStyle {
    TextStyle {
        font: FontSpec {
            family: family.to_owned(),
            ..FontSpec::default()
        },
        font_size,
        color: Some(ColorRgba::new(r, g, b, a)),
        ..TextStyle::default()
    }
}

#[test]
fn shaped_text_matches_cpu() {
    if !require_gpu_or_skip("shaped_text_matches_cpu") {
        return;
    }
    let mut runs = text_node(
        "runs",
        [8.0, 4.0, 240.0, 56.0],
        "Hamburg",
        style("Inter", 40.0, [0.0, 0.0, 0.0, 1.0]),
    );
    if let Some(text) = runs.text.as_mut() {
        text.runs = [(0, 3, RED), (3, 5, INK)]
            .map(|(start, end, color)| TextRun {
                start,
                end,
                style: style("Inter", 40.0, color),
            })
            .into();
    }
    let mut underlined = style("JetBrains Mono", 28.0, [0.0, 0.8, 0.0, 1.0]);
    underlined.decoration = TextDecoration::Underline;
    let mono = text_node("mono", [8.0, 68.0, 240.0, 44.0], "mono lines", underlined);

    let scene = Scene::board(256.0, 128.0, vec![runs, mono]);
    let (gpu, _) = assert_parity("shaped text", &scene, ANTIALIASED);
    for code in ["FontFamilyFallback", "TextFontUnavailable"] {
        assert!(!has_diag(&gpu, code), "{code}: {:?}", gpu.diagnostics);
    }
    for color in [RED_PX, INK_PX, [0, 0, 0, 255]] {
        let found = any_pixel(&gpu.image, [0, 0, 256, 64], |p| near(p, color));
        assert!(found, "no glyph pixel of {color:?}");
    }
    // Only the underline can keep a row green across several glyph advances.
    let is_green = |x: u32, y: u32| {
        let [r, g, ..] = pixel_at(&gpu.image, x, y);
        g.saturating_sub(r) > 100
    };
    let underline = (64..128).any(|y| (30..130).all(|x| is_green(x, y)));
    assert!(underline, "the underline is missing");
}

fn glyph_blob(commands: &[(u8, &[f32])]) -> RawBlobRef {
    let mut bytes = Vec::new();
    for (command, coords) in commands {
        bytes.push(*command);
        bytes.extend(coords.iter().flat_map(|v| v.to_le_bytes()));
    }
    RawBlobRef {
        bytes_b64: BASE64_STANDARD.encode(&bytes),
        ..RawBlobRef::default()
    }
}

#[test]
fn preserved_glyph_outlines_match_cpu() {
    if !require_gpu_or_skip("preserved_glyph_outlines_match_cpu") {
        return;
    }
    let square: &[(u8, &[f32])] = &[
        (1, &[0.0, 0.0]),
        (2, &[0.625, 0.0]),
        (2, &[0.625, 0.625]),
        (2, &[0.0, 0.625]),
        (0, &[]),
    ];
    let leaf: &[(u8, &[f32])] = &[
        (1, &[0.0, 0.0]),
        (3, &[0.7, 0.0, 0.7, 0.7]),
        (4, &[0.4, 0.7, 0.0, 0.5, 0.0, 0.0]),
        (0, &[]),
    ];
    let glyph = |commands_blob: u32, x: f32| DerivedTextGlyph {
        commands_blob,
        position_x: Some(x),
        position_y: Some(32.0),
        font_size: 32.0,
        first_character: Some(commands_blob),
        ..DerivedTextGlyph::default()
    };
    let guid = WireGuid::new(1, 42);
    let mut preserved = PreservedFigData::default();
    preserved.extra_blobs.insert(0, glyph_blob(square));
    preserved.extra_blobs.insert(1, glyph_blob(leaf));
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![glyph(0, 8.0), glyph(1, 40.0)],
            ..DerivedTextData::default()
        },
    );

    let bounds = [8.0, 8.0, 80.0, 48.0];
    let mut text = text_node("text", bounds, "OO", style("Inter", 32.0, RED));
    text.wire_guid = Some(guid);
    let mut scene = Scene::board(96.0, 64.0, vec![text]);
    scene.doc.preserved = Some(preserved.into());
    let (gpu, _) = assert_parity("preserved glyphs", &scene, ANTIALIASED);
    assert!(!has_diag(&gpu, "PreservedGlyphDecodeFallback"));
    // The preserved outline is a solid 20px square; a shaped "O" is hollow and round.
    let probes = [
        (16, 20, RED_PX),
        (26, 30, RED_PX),
        (35, 39, RED_PX),
        (14, 30, WHITE),
        (26, 42, WHITE),
    ];
    assert_probes("preserved glyphs", &gpu.image, &probes);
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
            "attribute" => svg!(
                r#"<text x="4" y="24" font-size="22" font-family="Nope Attribute">Hamg</text>"#
            ),
            "css" => svg!(
                r#"<style>.t { font-family: "Nope Css" }</style>"#,
                r#"<text class="t" x="4" y="24" font-size="22">Hamg</text>"#
            ),
            "inherited" => svg!(
                r#"<g font-family="Nope Inherited">"#,
                r#"<text x="4" y="24" font-size="22">Hamg</text></g>"#
            ),
            "cjk" => {
                svg!(r#"<text x="4" y="24" font-size="22" font-family="Inter">A&#x6F22;</text>"#)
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

/// Stacks 64x32 icons, each node named after its icon.
fn svg_icon_scene(names: &[&str]) -> Scene {
    let nodes: Vec<NodeRecord> = (0_u8..)
        .zip(names)
        .map(|(row, name)| {
            let mut icon = node(
                name,
                NodeKind::Icon,
                [0.0, 32.0 * f32::from(row), 64.0, 32.0],
            );
            icon.icon_name = Some((*name).to_owned());
            icon
        })
        .collect();
    let mut scene = Scene::board(64.0, 32.0 * nodes.len() as f32, nodes);
    scene.icons = Box::new(SvgIcons);
    scene
}

#[test]
fn lucide_icons_match_cpu() {
    if !require_gpu_or_skip("lucide_icons_match_cpu") {
        return;
    }
    let icons = ["bell", "settings", "zap", "folder", "qr-code", "wifi"];
    let tints = [INK, RED, [0.0, 0.6, 0.2, 1.0]];
    let tint_px = [INK_PX, RED_PX, [0, 153, 51, 255]];
    let nodes = icons
        .iter()
        .zip(tints.iter().cycle())
        .map(|(name, tint)| {
            let mut icon = filled("icon", NodeKind::Icon, [8.0, 8.0, 48.0, 48.0], *tint);
            icon.icon_name = Some((*name).to_owned());
            icon
        })
        .collect();
    let gpu = grid("lucide icons", [CELL, 3], (1, ANTIALIASED), nodes);
    for code in ["UnknownIconName", "IconRenderFallback"] {
        assert!(!has_diag(&gpu, code), "{code}: {:?}", gpu.diagnostics);
    }
    for ((i, name), want) in (0..).zip(icons).zip(tint_px.into_iter().cycle()) {
        let cell = [i % 3 * CELL, i / 3 * CELL, CELL, CELL];
        let tinted = any_pixel(&gpu.image, cell, |p| near(p, want));
        assert!(tinted, "{name} is not tinted {want:?}");
    }
}

#[test]
fn svg_icon_text_reports_font_misses_on_both_backends() {
    if !require_gpu_or_skip("svg_icon_text_reports_font_misses_on_both_backends") {
        return;
    }
    let expected = [
        ("attribute", "SvgIconFontFallback", "Nope Attribute"),
        ("css", "SvgIconFontFallback", "Nope Css"),
        ("inherited", "SvgIconFontFallback", "Nope Inherited"),
        ("cjk", "SvgIconMissingGlyph", "\u{6f22}"),
    ];
    let scene = svg_icon_scene(&expected.map(|(name, ..)| name));
    let (gpu, cpu) = assert_parity("svg icon text", &scene, THIN);
    for (backend, out) in [("gpu", &gpu), ("cpu", &cpu)] {
        for (row, (name, code, needle)) in (0..).zip(expected) {
            let hits = out.diagnostics.iter().filter(|d| {
                d.code == code && d.node_id.as_deref() == Some(name) && d.message.contains(needle)
            });
            assert_eq!(hits.count(), 1, "{backend} {name}: {:?}", out.diagnostics);
            let inked = any_pixel(&out.image, [0, row * 32, 64, 32], |p| p[0] < 64);
            assert!(inked, "{backend} {name}: no text was drawn");
        }
    }
}

#[test]
fn svg_icon_gradients_outside_the_ir_match_cpu() {
    if !require_gpu_or_skip("svg_icon_gradients_outside_the_ir_match_cpu") {
        return;
    }
    // The linear gradients span 16px: repeat restarts at 16 and 32 while reflect mirrors there.
    let probes: [(&str, &[u32], &[u32]); 3] = [
        ("repeat", &[1, 17, 33], &[14, 30, 46]),
        ("reflect", &[1, 30, 33], &[14, 17, 46]),
        ("focal", &[13], &[62]),
    ];
    let scene = svg_icon_scene(&probes.map(|(name, ..)| name));
    let (gpu, cpu) = assert_parity("svg icon gradients", &scene, ALIGNED);
    for (backend, out) in [("gpu", &gpu), ("cpu", &cpu)] {
        for (row, (name, reds, blues)) in (0..).zip(probes) {
            let red_minus_blue = |x: u32| {
                let [r, _, b, _] = pixel_at(&out.image, x, row * 32 + 16);
                i32::from(r) - i32::from(b)
            };
            for &x in reds {
                assert!(
                    red_minus_blue(x) > 145,
                    "{backend} {name}: x={x} is not red"
                );
            }
            for &x in blues {
                assert!(
                    red_minus_blue(x) < -145,
                    "{backend} {name}: x={x} is not blue"
                );
            }
        }
        // Ignoring the focal point would leave the centre pure red.
        let [r, _, b, _] = pixel_at(&out.image, 32, 2 * 32 + 16);
        assert!(
            (130..=190).contains(&r) && (65..=125).contains(&b),
            "{backend} focal: {r} {b}"
        );
    }
}
