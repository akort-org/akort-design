//! Line, baked and thin-ring strokes, and the export size of clipping artboards, in PNG and SVG.

use std::f32::consts::{PI, TAU};

use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, EllipseArc, NodeId, NodeKind,
    NodeRecord, ResolvedView, RgbaImage, Stroke, StrokeAlign, StrokeCap, VectorData,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg};

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, render_svg_to_rgba, solid_paint,
};

const ALIGNS: [StrokeAlign; 3] = [
    StrokeAlign::Inside,
    StrokeAlign::Center,
    StrokeAlign::Outside,
];

fn stroke(weight: f32, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: solid_paint(0.0, 0.0, 1.0, 1.0),
        weight,
        align,
        ..Stroke::default()
    }
}

fn stroked(mut node: NodeRecord, stroke: Stroke) -> NodeRecord {
    node.strokes.push(stroke);
    node
}

fn single(node: NodeRecord) -> AkDesignDocument {
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(node.id.clone(), node);
    doc
}

fn artboard(w: f32, h: f32) -> NodeRecord {
    let mut board = make_node("board", NodeKind::Frame, 0.0, 0.0, w, h);
    board.is_artboard = true;
    board.clips_content = true;
    board
}

fn filled_artboard(w: f32, h: f32) -> NodeRecord {
    let mut board = artboard(w, h);
    board.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    board
}

fn with_child(mut board: NodeRecord, mut child: NodeRecord) -> AkDesignDocument {
    child.parent = Some(board.id.clone());
    board.children.push(child.id.clone());
    let mut doc = single(board);
    doc.nodes.insert(child.id.clone(), child);
    doc
}

fn png_of(doc: &AkDesignDocument, target: &str) -> RgbaImage {
    let (assets, shaper) = (MockAssets::new(), MockTextShaper::new());
    Rasterizer::new(doc, &ResolvedView::default(), &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new(target), &RasterOptions::default())
        .expect("render png")
        .image
}

fn svg_of(doc: &AkDesignDocument, target: &str) -> String {
    let (view, shaper) = (ResolvedView::default(), MockTextShaper::new());
    export_svg(doc, &NodeId::new(target), &view, &shaper, &MockIcons).expect("export svg")
}

/// Renders `target` as PNG and SVG, both of which must measure `size`.
fn render_both(
    doc: &AkDesignDocument,
    target: &str,
    size: (u32, u32),
) -> [(&'static str, RgbaImage); 2] {
    let (w, h) = size;
    let svg = svg_of(doc, target);
    let header = format!(r#"<svg height="{h}" viewBox="0 0 {w} {h}" width="{w}" "#);
    assert!(svg.starts_with(&header), "expected {header}: {svg}");
    let images = [
        ("png", png_of(doc, target)),
        ("svg", render_svg_to_rgba(&svg)),
    ];
    for (backend, image) in &images {
        assert_eq!((image.width, image.height), size, "{backend}");
    }
    images
}

/// `want` gives the ink of a pixel, or `None` where antialiasing decides.
fn assert_ink(image: &RgbaImage, label: &str, want: impl Fn(u32, u32) -> Option<bool>) {
    for y in 0..image.height {
        for x in 0..image.width {
            let alpha = pixel_at(image, x, y)[3];
            match want(x, y) {
                Some(true) => assert!(alpha >= 250, "{label}: ({x},{y}) is unpainted: {alpha}"),
                Some(false) => assert!(alpha <= 5, "{label}: ({x},{y}) is painted: {alpha}"),
                None => {}
            }
        }
    }
}

fn assert_color(image: &RgbaImage, (x, y): (u32, u32), want: [u8; 4], label: &str) {
    let px = pixel_at(image, x, y);
    let close = px
        .iter()
        .zip(want)
        .all(|(got, want)| got.abs_diff(want) <= 3);
    assert!(close, "{label} at ({x},{y}): {px:?} != {want:?}");
}

fn line(x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
    make_node("line", NodeKind::Line, x, y, w, h)
}

fn assert_line_band(line: &NodeRecord, stroke: &Stroke, band: [u32; 4], label: &str) {
    let [left, top, right, bottom] = band;
    let doc = with_child(artboard(60.0, 60.0), stroked(line.clone(), stroke.clone()));
    for (backend, image) in render_both(&doc, "board", (60, 60)) {
        assert_ink(&image, &format!("{backend} {label}"), |x, y| {
            Some((left..right).contains(&x) && (top..bottom).contains(&y))
        });
    }
}

#[test]
fn line_stroke_lies_above_the_line_for_every_alignment() {
    for align in ALIGNS {
        for weight in [1_u32, 3, 4] {
            let band = [10, 30 - weight, 50, 30];
            let label = format!("{align:?} weight {weight}");
            let stroke = stroke(weight as f32, align);
            assert_line_band(&line(10.0, 30.0, 40.0, 0.0), &stroke, band, &label);
        }
    }
}

#[test]
fn vertical_lines_paint_right_of_the_line() {
    let mut turned = line(20.0, 10.0, 40.0, 0.0);
    turned.transform.m00 = 0.0;
    turned.transform.m01 = -1.0;
    turned.transform.m10 = 1.0;
    turned.transform.m11 = 0.0;
    // `rotation` turns around the middle of the line, which is (20, 30) here.
    let mut rotated = line(0.0, 30.0, 40.0, 0.0);
    rotated.rotation = 90.0;
    let authored = line(20.0, 10.0, 0.0, 40.0);
    for (label, node) in [
        ("authored", authored),
        ("transform", turned),
        ("rotation", rotated),
    ] {
        for align in ALIGNS {
            let label = format!("{label} {align:?}");
            assert_line_band(&node, &stroke(4.0, align), [20, 10, 24, 50], &label);
        }
    }
}

#[test]
fn round_line_caps_stay_within_the_line() {
    for align in ALIGNS {
        let mut round = stroke(8.0, align);
        round.cap = StrokeCap::Round;
        let node = stroked(line(10.0, 30.0, 40.0, 0.0), round);
        let doc = with_child(artboard(60.0, 60.0), node);
        for (backend, image) in render_both(&doc, "board", (60, 60)) {
            assert_ink(&image, &format!("{backend} {align:?}"), |x, y| {
                if !(10..50).contains(&x) || !(22..30).contains(&y) {
                    Some(false)
                } else if (18..42).contains(&x) {
                    Some(true)
                } else {
                    None
                }
            });
        }
    }
}

#[test]
fn standalone_line_exports_exactly_its_stroke() {
    for align in ALIGNS {
        let doc = single(stroked(line(0.0, 0.0, 320.0, 0.0), stroke(1.0, align)));
        let png = png_of(&doc, "line");
        assert_eq!((png.width, png.height), (320, 1));
        assert_ink(&png, &format!("png {align:?}"), |_, _| Some(true));

        let svg = svg_of(&doc, "line");
        let header = r#"<svg height="1" viewBox="0 0 320 1" width="320" "#;
        assert!(svg.starts_with(header), "expected {header}: {svg}");
        assert!(svg.contains(r#"transform="translate(0 1)""#), "{svg}");
        assert!(
            svg.contains(r#"x1="0" x2="320" y1="-0.5" y2="-0.5""#),
            "{svg}"
        );

        // tiny-skia 0.12 skips 1px hairlines on <=2px-tall pixmaps (clip.inset(1,1) == None),
        // so render the 320x1 SVG at 2x scale and verify 1x resvg on a 3px-tall standalone line.
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("valid usvg");
        let mut pixmap = tiny_skia::Pixmap::new(640, 2).expect("2x pixmap");
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(2.0, 2.0),
            &mut pixmap.as_mut(),
        );
        let svg_2x = RgbaImage {
            width: 640,
            height: 2,
            pixels: pixmap.take_demultiplied(),
            budget_guard: akort_design::limits::ReservationHandle::default(),
        };
        assert_ink(&svg_2x, &format!("svg@2x {align:?}"), |_, _| Some(true));

        let thick = single(stroked(line(0.0, 0.0, 320.0, 0.0), stroke(3.0, align)));
        for (backend, image) in render_both(&thick, "line", (320, 3)) {
            assert_ink(&image, &format!("{backend} thick {align:?}"), |_, _| {
                Some(true)
            });
        }
    }
}

#[test]
fn baked_vector_stroke_is_clipped_by_open_and_closed_fill_paths() {
    const OPEN: &str = "M 20 20 L 80 20 L 80 80 L 20 80";
    let closed = format!("{OPEN} Z");
    for path in [OPEN, closed.as_str()] {
        for align in ALIGNS {
            let mut node = make_node("vector", NodeKind::Vector, 0.0, 0.0, 100.0, 100.0);
            // The baked outline covers 10..90 and the fill path 20..80.
            node.vector = Some(VectorData {
                path_commands: vec![path.to_owned()],
                baked_stroke_paths: vec!["M 10 10 L 90 10 L 90 90 L 10 90 Z".to_owned()],
                ..VectorData::default()
            });
            let node = stroked(node, stroke(10.0, align));
            let image = png_of(&with_child(artboard(100.0, 100.0), node), "board");
            assert_ink(&image, &format!("{path} {align:?}"), |x, y| {
                let within = |lo: u32, hi: u32| (lo..hi).contains(&x) && (lo..hi).contains(&y);
                let (baked, shape) = (within(10, 90), within(20, 80));
                Some(match align {
                    StrokeAlign::Inside => shape,
                    StrokeAlign::Center => baked,
                    StrokeAlign::Outside => baked && !shape,
                })
            });
        }
    }
}

#[test]
fn zero_width_ellipse_ring_paints_its_inside_stroke() {
    for (label, end_angle) in [("full", TAU), ("lower half", PI)] {
        let mut ellipse = make_node("ellipse", NodeKind::Ellipse, 10.0, 10.0, 80.0, 80.0);
        ellipse.ellipse_arc = Some(EllipseArc {
            start_angle: 0.0,
            end_angle,
            inner_radius: 1.0,
        });
        let node = stroked(ellipse, stroke(10.0, StrokeAlign::Inside));
        let doc = with_child(artboard(100.0, 100.0), node);
        for (backend, image) in render_both(&doc, "board", (100, 100)) {
            assert_ink(&image, &format!("{backend} {label}"), |x, y| {
                let (dx, dy) = (x as f32 - 49.5, y as f32 - 49.5);
                let radius = dx.hypot(dy);
                if !(28.0..=42.0).contains(&radius) {
                    return Some(false);
                }
                if end_angle < TAU && dy < 6.0 {
                    return if dy < -6.0 { Some(false) } else { None };
                }
                (32.0..=38.0).contains(&radius).then_some(true)
            });
        }
    }
}

#[test]
fn clipping_artboard_exports_its_own_shadow_but_not_overflowing_children() {
    let mut board = filled_artboard(768.0, 480.0);
    board.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            offset_x: 0.0,
            offset_y: 0.0,
            radius: 28.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: None,
    });
    let mut child = make_node("child", NodeKind::Rectangle, 700.0, 400.0, 200.0, 200.0);
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    let doc = with_child(board, child);
    for (backend, image) in render_both(&doc, "board", (824, 536)) {
        assert_color(&image, (100, 100), [255; 4], backend);
        assert_color(&image, (28 + 760, 28 + 470), [255, 0, 0, 255], backend);
        for (x, y) in [(28 + 772, 28 + 440), (28 + 734, 28 + 484)] {
            let [r, g, b, a] = pixel_at(&image, x, y);
            assert_eq!([r, g, b], [0; 3], "{backend} ({x},{y}) shows the child");
            assert!((1..255).contains(&a), "{backend} ({x},{y}) lacks shadow");
        }
    }
}

#[test]
fn clipping_artboard_grows_only_by_its_outside_stroke() {
    let plain = filled_artboard(100.0, 60.0);
    for (backend, image) in render_both(&single(plain.clone()), "board", (100, 60)) {
        assert_ink(&image, &format!("{backend} plain"), |_, _| Some(true));
    }
    let doc = single(stroked(plain, stroke(4.0, StrokeAlign::Outside)));
    for (backend, image) in render_both(&doc, "board", (108, 68)) {
        for at in [(1, 34), (106, 34), (54, 1), (54, 66)] {
            assert_color(&image, at, [0, 0, 255, 255], backend);
        }
        for at in [(5, 34), (102, 34), (54, 5), (54, 62)] {
            assert_color(&image, at, [255; 4], backend);
        }
    }
}

#[test]
fn rendered_artboards_ignore_size_noise_up_to_a_hundredth() {
    for (width, expected) in [
        (100.002, 100),
        (1_100.001_95_f64 as f32, 1100),
        (100.014, 101),
    ] {
        render_both(
            &single(filled_artboard(width, 40.0)),
            "board",
            (expected, 40),
        );
    }
}
