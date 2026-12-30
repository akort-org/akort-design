use super::*;
use crate::engine::{DesignEngine, ListCacheMode, RenderRequest};
use crate::ir::RenderBackend;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::DisplayListBuilder;

#[test]
fn an_ellipse_is_no_four_cubics() {
    let shift = Affine::translate((5.0, 7.0));
    let ellipse = ellipse_elements([0.0, 0.0, 1440.0, 1280.0], shift).unwrap();
    let lines = canvas_lines(ellipse).unwrap();
    // Four cubics would lie up to 0.19 texels outside.
    for [x, y] in lines.iter().flatten() {
        let (u, v) = ((x - 725.0) / 720.0, (y - 647.0) / 640.0);
        assert!((u.hypot(v) - 1.0).abs() * 720.0 < 1e-3, "{x}, {y}");
    }
    assert!(lines.windows(2).all(|two| two[0][1] == two[1][0]));
    assert_eq!(lines[0][0], lines[lines.len() - 1][1]);
}

/// `ck-*` and `noclip-stroke` in Figma's oracle, and `mixed` in `SH7`.
#[test]
fn only_even_corners_without_a_stroke_are_cut_from_a_box() {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0, 0.0, 40.0, 30.0], None, budget).unwrap();
    let mut push = |radii: [f32; 4], is_stroked: bool| {
        let rounded = RoundedOutline {
            rect: [0.0, 0.0, 40.0, 30.0],
            radii,
            radii_down: radii,
            has_cubic_corners: false,
            is_stroked,
        };
        let path = PathData::from_tiny_skia_path(&rounded.path().unwrap());
        builder.push_rounded_path(path, Some(rounded)).unwrap()
    };
    let cases = [
        (push([8.0; 4], false), true),
        (push([8.0; 4], true), false),
        (push([8.0, 8.0, 0.0, 8.0], false), false),
    ];
    let dl = builder.finish();
    let empty = ShadowImageMasks::empty();
    for (path, is_cut) in cases {
        let mut outlines = Outlines::new(&dl, &empty, Affine::IDENTITY, false, false);
        let found = outlines.outline(path, PathFillRule::NonZero, Transform2D::identity());
        let found = found.unwrap().unwrap();
        assert_eq!(matches!(found, Silhouette::Rounded(_)), is_cut);
        assert_eq!(outlines.bounds, [0.0, 0.0, 40.0, 30.0]);
    }
}

/// Read from the buttons of material3 57998:43095, the circles of 57998:42888 and the clips of 58650:9294: Figma's card rounds the sides of a shape to its grid, and those of a clip are not.
#[test]
fn round_corners_hold_the_samples_of_true_circles() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Kind {
        Rect,
        Ellipse,
        Clip,
    }
    for (kind, size, radius) in [
        (Kind::Rect, [167.0_f32, 96.0], 28.0_f32),
        (Kind::Rect, [240.0, 130.0], 65.0),
        (Kind::Ellipse, [56.0, 56.0], 28.0),
        (Kind::Ellipse, [133.0, 64.0], 0.0),
        (Kind::Clip, [262.0, 136.0], 28.0),
        (Kind::Clip, [130.0, 130.0], 65.0),
    ] {
        let [w, h] = size;
        let (across, along) = match kind {
            Kind::Ellipse => (w / 2.0, h / 2.0),
            Kind::Rect | Kind::Clip => (radius, radius),
        };
        let rounded = RoundedOutline {
            rect: [0.0, 0.0, w, h],
            radii: [across; 4],
            radii_down: [along; 4],
            has_cubic_corners: false,
            is_stroked: false,
        };
        let budget = RequestMemoryBudget::default();
        let mut builder = DisplayListBuilder::new([0.0, 0.0, w, h], None, budget).unwrap();
        let path = PathData::from_tiny_skia_path(&rounded.path().unwrap());
        let path = builder.push_rounded_path(path, Some(rounded)).unwrap();
        let all = builder
            .push_path(PathData::rect([-9.0, -9.0, w + 9.0, h + 9.0]))
            .unwrap();
        let dl = builder.finish();
        let leaf = |path| BooleanExpr::Leaf {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
        };
        // Of the canvas and of the picture, whose texels are larger.
        for (at, place) in [
            // 16, 63 and 65 are the sides of a right triangle, so some samples lie on the circle.
            ([8.0, 5.0], [1.0, 2.5]),
            // Sides halfway to a sample, as in the menus of 54061:36963, and nearer to it, as in 53977:34279.
            ([8.0, 5.0], [1.0, 2.5 + 0.5 / 256.0]),
            ([8.0, 5.0], [1.0, 2.5 - 0.5 / 256.0]),
            ([8.0, 5.0], [1.0, 2.5 + 0.375 / 256.0]),
            ([8.0, 5.0], [1.0, 2.5 - 0.375 / 256.0]),
            ([4.375, 6.8125], [0.75, 2.303]),
            ([9.0, 7.5], [0.484375, 1.1015625]),
        ] {
            let empty = ShadowImageMasks::empty();
            let mut outlines =
                Outlines::new(&dl, &empty, Affine::translate((at[0], at[1])), false, false);
            let found = if kind == Kind::Clip {
                let children = vec![leaf(path), leaf(all)];
                let op = BooleanOp::Intersect;
                outlines.boolean(&BooleanExpr::Combine { op, children }, 0)
            } else {
                outlines.outline(path, PathFillRule::NonZero, Transform2D::identity())
            };
            let found = found.unwrap().unwrap().rows([place; 2], 0..280);
            let [scale, shift] = place;
            let true_side = |axis: usize, length: f32| {
                let ends = [at[axis], at[axis] + f64::from(length)];
                ends.map(|v| v * scale + shift)
            };
            let side = |axis: usize, length: f32| {
                let nearest = |v: f64| (v * 256.0).round_ties_even() / 256.0;
                let ends = true_side(axis, length);
                if kind == Kind::Clip {
                    ends
                } else {
                    ends.map(nearest)
                }
            };
            // Of the straight sides alone those halfway between two places move inwards.
            let is_in_sides = |axis: usize, length: f32, v: f64| {
                let [low, high] = true_side(axis, length).map(|v| v * 256.0);
                let inner = [(low + 0.5).floor(), (high - 0.5).ceil()];
                kind != Kind::Rect || (inner[0] <= v * 256.0 && v * 256.0 < inner[1])
            };
            let ([x0, x1], [y0, y1]) = (side(0, w), side(1, h));
            let [rx, ry] = match kind {
                Kind::Ellipse => [(x1 - x0) / 2.0, (y1 - y0) / 2.0],
                Kind::Rect | Kind::Clip => [f64::from(radius) * scale; 2],
            };
            let holds = |x: f64, y: f64| {
                let (dx, dy) = (
                    (x0 + rx - x).max(x - x1 + rx),
                    (y0 + ry - y).max(y - y1 + ry),
                );
                let is_cut = dx > 0.0
                    && dy > 0.0
                    && (dx * ry).powi(2) + (dy * rx).powi(2) > (rx * ry).powi(2);
                let is_in_box = x0 <= x && x < x1 && y0 <= y && y < y1;
                is_in_box && !is_cut && is_in_sides(0, w, x) && is_in_sides(1, h, y)
            };
            let mut wrong = 0;
            for (row, spans) in found.iter().enumerate() {
                for column in 0..280 {
                    let expected = holds(column as f64 + 0.5, row as f64 + 0.5);
                    wrong += i32::from(spans.iter().any(|s| s.contains(&column)) != expected);
                }
            }
            assert_eq!(wrong, 0, "{kind:?} {size:?} at {at:?} in {place:?}");
        }
    }
}

#[test]
fn extreme_shadow_flatten_returns_limit_exceeded_instead_of_oom() {
    let budget = RequestMemoryBudget::default();
    let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, budget).unwrap();
    let path = b.push_path(PathData::rect([0.0, 0.0, 10.0, 10.0])).unwrap();
    let dl = b.finish();
    let huge_scale = Transform2D {
        m00: 1.0e30,
        m01: 1.0e30,
        m02: 0.0,
        m10: -1.0e30,
        m11: 1.0e30,
        m12: 0.0,
    };
    let caster = Caster {
        source: EffectSource::RoundRect {
            path,
            rect: [0.0, 0.0, 12.0, 10.0],
            radius: 3.0,
            is_circle: false,
            fill_rule: PathFillRule::NonZero,
            transform: huge_scale,
        },
        offset: [0.0, 0.0],
        radius: 3.0,
        spread: 1.0,
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
        is_inner: false,
        is_layered: false,
    };
    let scale = CanvasScale {
        viewport: tiny_skia::Transform::identity(),
        shift: [0.0, 0.0],
        eff_scale: 1.0,
    };
    let err = raster_shadow(
        &dl,
        caster,
        &ShadowImageMasks::empty(),
        scale,
        (FigmaRounding::Export, BlurLook::default()),
    )
    .expect_err("extreme shadow coordinates must return LimitExceeded");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "SHADOW_CURVE_SEGMENTS",
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn an_outline_of_many_small_curves_is_not_refused() {
    let mut elements = Vec::new();
    for at in 0..100_000 {
        let x = f64::from(at % 1000) * 8.0;
        let y = f64::from(at / 1000) * 8.0;
        elements.push(PathEl::MoveTo(Point::new(x, y)));
        elements.push(PathEl::QuadTo(
            Point::new(x + 2.5, y + 2.5),
            Point::new(x + 5.0, y),
        ));
        elements.push(PathEl::ClosePath);
    }
    assert!(canvas_lines(elements).unwrap().len() >= 100_000);
}

#[test]
fn many_long_straight_quadratics_shadow_renders_like_v110() {
    let mut path = String::with_capacity(8_000 * 44);
    for _ in 0..8_000 {
        path.push_str("M0 2 Q4000 2 8000 2 L8000 6 Q4000 6 0 6 Z ");
    }
    let src = format!(
        "design \"Many Straight Quadratics\" version=1 {{\n  artboard \"Board\" id=\"board\" x=0 y=0 w=50 h=40 clip=true {{\n    vector \"Outline\" id=\"outline\" x=0 y=5 w=8000 h=20 path=\"{path}\" fill=#ffffff {{\n      shadow x=1 y=2 blur=8 spread=0 color=#000000ff\n    }}\n  }}\n}}\n"
    );
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("many_quad.akdesign"), src).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.set_png_compression(crate::raster::PngCompression::Compact);
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        list_cache: ListCacheMode::Off,
        ..RenderRequest::default()
    };
    let rendered = engine
        .render_direct("many_quad.akdesign", Some("board"), &req)
        .expect("straight quadratics shadow must render without limit refusal");
    assert!(
        rendered.output.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        rendered.output.diagnostics
    );
    assert_eq!(
        rendered.output.png_sha256,
        "b6bc1ab8e0921c68b2b768216acbff5346f57e45c946cd2fa8fdad0a63afa48e"
    );
}

#[test]
fn straight_curves_emit_one_segment_and_guards_still_reject_excess() {
    let straight_quad = vec![
        PathEl::MoveTo(Point::new(0.0, 2.0)),
        PathEl::QuadTo(Point::new(4000.0, 2.0), Point::new(8000.0, 2.0)),
    ];
    // One curve segment plus the implicit closing segment back to MoveTo.
    assert_eq!(canvas_lines(straight_quad).unwrap().len(), 2);

    let straight_cubic = vec![
        PathEl::MoveTo(Point::new(0.0, 2.0)),
        PathEl::CurveTo(
            Point::new(2000.0, 2.0),
            Point::new(6000.0, 2.0),
            Point::new(8000.0, 2.0),
        ),
    ];
    assert_eq!(canvas_lines(straight_cubic).unwrap().len(), 2);

    let huge_curved_quad = vec![
        PathEl::MoveTo(Point::new(0.0, 0.0)),
        PathEl::QuadTo(Point::new(1e14, 1e14), Point::new(2e14, 0.0)),
    ];
    assert!(matches!(
        canvas_lines(huge_curved_quad),
        Err(DesignError::LimitExceeded {
            limit: "SHADOW_CURVE_SEGMENTS",
            ..
        })
    ));

    let many_lines: Vec<PathEl> = (0..100)
        .flat_map(|i| {
            let y = f64::from(i);
            [
                PathEl::MoveTo(Point::new(0.0, y)),
                PathEl::LineTo(Point::new(10.0, y)),
            ]
        })
        .collect();
    assert!(matches!(
        canvas_lines_with_limit(many_lines, 50),
        Err(DesignError::LimitExceeded {
            limit: "SHADOW_FLATTEN_SEGMENTS",
            actual: 51,
            max: 50,
        })
    ));
}
