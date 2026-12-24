use super::*;
use tiny_skia::{PathBuilder, Rect};

#[test]
fn builder_stores_paths_stops_booleans_commands_and_releases_budget() {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut builder = DisplayListBuilder::new(
        [0.0, 0.0, 200.0, 100.0],
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    assert_eq!(builder.budget().limit_bytes(), 1024 * 1024);
    assert_eq!(builder.reserved_bytes(), 0);

    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap());
    let p0 = builder.push_tiny_skia_path(&rect).unwrap();
    let p1 = builder
        .push_path(PathData::from_tiny_skia_path(&rect))
        .unwrap();
    assert_eq!(p0, PathId(0));
    assert_eq!(p1, PathId(1));

    let range = builder
        .push_stops(vec![
            PackedGradientStop {
                position: 1.5,
                color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            },
            PackedGradientStop {
                position: f32::NAN,
                color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            },
            PackedGradientStop {
                position: -0.25,
                color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            },
            PackedGradientStop {
                position: 0.4,
                color: ColorRgba::new(0.5, 0.5, 0.5, 1.0),
            },
        ])
        .unwrap();
    assert_eq!(range, StopRange { start: 0, len: 4 });

    let bool_expr = BooleanExpr::Combine {
        op: BooleanOp::Subtract,
        children: vec![
            BooleanExpr::Leaf {
                path: p0,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            },
            BooleanExpr::Leaf {
                path: p1,
                fill_rule: PathFillRule::EvenOdd,
                transform: Transform2D::identity(),
            },
        ],
    };
    let bool_id = builder.push_boolean(bool_expr.clone()).unwrap();
    assert_eq!(bool_id, BooleanId(0));

    let begin = builder.begin_subtree(Some([0.0, 0.0, 40.0, 20.0])).unwrap();
    assert_eq!(begin, 0);
    builder
        .push_cmd(PaintCmd::StrokePath {
            path: p0,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [40.0, 20.0],
            stroke: StrokeSpec {
                weight: 2.0,
                align: StrokeAlign::Center,
                cap: StrokeCap::Round,
                join: StrokeJoin::Miter,
                miter_limit: 4.0,
                dash_pattern: vec![4.0, 2.0],
                dash_offset: 1.0,
                ring: Some((CornerRadii::uniform(4.0), 0.6)),
                open_shape: false,
                svg_hairline_compat: false,
            },
            paint: ResolvedPaint::LinearGradient {
                stops: range,
                transform: Transform2D::identity(),
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    builder
        .push_cmd(PaintCmd::FillBoolean {
            bool_id,
            transform: Transform2D::identity(),
            node_size: [40.0, 20.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 0.9,
        })
        .unwrap();
    builder.end_subtree(begin).unwrap();

    let diag = CapabilityDiagnostic {
        code: "test.warn".to_owned(),
        node_id: Some("n1".to_owned()),
        message: "sample".to_owned(),
    };
    builder.push_diagnostic_dedup(diag.clone()).unwrap();
    let reserved_before_dup = builder.reserved_bytes();
    builder.push_diagnostic_dedup(diag).unwrap();
    assert_eq!(builder.reserved_bytes(), reserved_before_dup);

    let reserved = builder.reserved_bytes();
    assert!(reserved > 0);
    assert_eq!(budget.current_bytes(), reserved);

    let dl = builder.finish();
    assert!(dl.reserved_bytes() > 0 && dl.reserved_bytes() < reserved);
    assert_eq!(budget.current_bytes(), dl.reserved_bytes());
    assert_eq!(dl.diagnostics.len(), 1);
    assert!(dl.path(p0).is_some());
    assert!(dl.path(PathId(99)).is_none());
    assert_eq!(dl.boolean(bool_id), Some(&bool_expr));
    assert!(dl.boolean(BooleanId(99)).is_none());
    assert_eq!(
        dl.stops(range)
            .iter()
            .map(|s| s.position)
            .collect::<Vec<_>>(),
        vec![0.0, 0.0, 0.4, 1.0]
    );
    assert_eq!(
        dl.commands.first(),
        Some(&PaintCmd::BeginSubtree {
            cull_bounds: Some([0.0, 0.0, 40.0, 20.0]),
            end_index: 3,
        })
    );
    assert_eq!(dl.commands.get(3), Some(&PaintCmd::EndSubtree));

    drop(dl);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn inline_images_accept_only_exact_pixel_buffers() {
    let pixels: Vec<u8> = (0..24).collect();
    let image = InlineImage::new(3, 2, pixels.clone()).unwrap();
    assert_eq!((image.width(), image.height()), (3, 2));
    assert_eq!(image.rgba(), pixels);

    for (width, height, len) in [
        (0, 2, 0),
        (3, 0, 0),
        (3, 2, 0),
        (3, 2, 23),
        (3, 2, 25),
        (u32::MAX, u32::MAX, 0),
    ] {
        let result = InlineImage::new(width, height, vec![0; len]);
        assert!(
            matches!(result, Err(DesignError::Validation(_))),
            "{width}x{height} accepted {len} bytes"
        );
    }
}

#[test]
fn end_subtree_rejects_invalid_index() {
    let mut builder =
        DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(64 * 1024)).unwrap();
    assert!(builder.end_subtree(0).is_err());
    let idx = builder.push_cmd(PaintCmd::PopClip).unwrap();
    assert!(builder.end_subtree(idx).is_err());
}

#[test]
fn builder_enforces_budget_limit() {
    let budget = RequestMemoryBudget::new(size_of::<PathData>());
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
    let err = builder
        .push_path(PathData {
            verbs: vec![PathVerb::MoveTo],
            points: vec![[1.0, 2.0]],
            bounds: [1.0, 2.0, 1.0, 2.0],
            placement: Placement::Grid,
        })
        .unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(builder.paths.capacity(), 0);
    assert_eq!(builder.reserved_bytes(), 0);
    drop(builder);
    assert_eq!(budget.current_bytes(), 0);
}
