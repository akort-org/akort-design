use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, GradientStop, NodeId, NodeKind,
    NodeRecord, Paint, PaintKind, PropertyValue, ResolvedView, Transform2D, UnknownEffectRaw,
};
use akort_design::raster::{RasterOptions, Rasterizer, RenderBackend};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use std::collections::BTreeMap;

use akort_design::traits::AssetLookup;

struct EmptyAssetStore;
impl AssetLookup for EmptyAssetStore {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn progressive_effect(
    is_bg: bool,
    start_radius: f32,
    end_radius: f32,
    start: [f32; 2],
    end: [f32; 2],
) -> Effect {
    let pt = |[x, y]: [f32; 2]| {
        let mut m = BTreeMap::new();
        m.insert("x".to_owned(), PropertyValue::Float(f64::from(x)));
        m.insert("y".to_owned(), PropertyValue::Float(f64::from(y)));
        PropertyValue::Object(m)
    };
    let mut fields = BTreeMap::new();
    fields.insert(
        "blurOpType".to_owned(),
        PropertyValue::String("PROGRESSIVE".to_owned()),
    );
    fields.insert(
        "radius".to_owned(),
        PropertyValue::Float(f64::from(end_radius)),
    );
    fields.insert(
        "startRadius".to_owned(),
        PropertyValue::Float(f64::from(start_radius)),
    );
    fields.insert("startOffset".to_owned(), pt(start));
    fields.insert("endOffset".to_owned(), pt(end));
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: if is_bg {
                "BACKGROUND_BLUR"
            } else {
                "FOREGROUND_BLUR"
            }
            .to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        },
        color_token: None,
    }
}

#[test]
fn progressive_layer_blur_varies_sharpness_along_axis() {
    let mut board = NodeRecord {
        id: NodeId::new("board"),
        kind: NodeKind::Frame,
        name: "board".to_owned(),
        is_artboard: true,
        blend_mode: BlendMode::PassThrough,
        width: 128.0,
        height: 112.0,
        children: vec![NodeId::new("pf")],
        ..NodeRecord::default()
    };
    board.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            token_ref: None,
        },
    });
    let mut pf = NodeRecord {
        id: NodeId::new("pf"),
        kind: NodeKind::Rectangle,
        name: "pf".to_owned(),
        blend_mode: BlendMode::PassThrough,
        width: 112.0,
        height: 96.0,
        ..NodeRecord::default()
    };
    (pf.transform.m02, pf.transform.m12) = (8.0, 8.0);
    pf.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 0.5,
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 0.5,
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
    });
    pf.effects
        .push(progressive_effect(false, 0.0, 16.0, [0.5, 0.0], [0.5, 1.0]));

    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(pf.id.clone(), pf);
    let assets = EmptyAssetStore;
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let opts = RasterOptions {
        scale: 1.0,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let out = Rasterizer::new_with_cosmic_shaper(
        &doc,
        &ResolvedView::default(),
        &assets,
        &shaper,
        &icons,
    )
    .render_node(&NodeId::new("board"), &opts)
    .unwrap();
    let px = |x: u32, y: u32| -> u8 { out.image.pixels[((y * out.image.width + x) * 4) as usize] };
    // Unclipped board expands by 8 px on each side (pf at 8..120 + blur 16 -> -8..136, -8..120).
    assert_eq!((out.image.width, out.image.height), (144, 128));
    // Edge is at scene x = 64 -> image x = 72. Near top (scene y = 12 -> image y = 20, r ≈ 0.67) the edge stays crisp.
    assert!(
        px(69, 20) < 10 && px(74, 20) > 245,
        "top edge not sharp: left={}, right={}",
        px(69, 20),
        px(74, 20)
    );
    // Near bottom (scene y = 92 -> image y = 100, r ≈ 14) the edge must be strongly blurred.
    assert!(
        px(69, 100) > 40 && px(69, 100) < 150 && px(74, 100) > 100 && px(74, 100) < 220,
        "bottom edge not blurred: left={}, right={}",
        px(69, 100),
        px(74, 100)
    );
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.code == "ProgressiveBlurApproximated"),
        "proven progressive blur emitted unexpected diagnostic: {:?}",
        out.diagnostics
    );
}

#[test]
fn progressive_blur_narrowed_diagnostics_and_svg_export() {
    let make_doc = |is_bg: bool, r_end: f32, turned: bool, ellipse_clip: bool| {
        let mut board = NodeRecord {
            id: NodeId::new("board"),
            kind: NodeKind::Frame,
            name: "board".to_owned(),
            is_artboard: true,
            blend_mode: BlendMode::PassThrough,
            width: 100.0,
            height: 100.0,
            children: vec![if ellipse_clip {
                NodeId::new("clip")
            } else {
                NodeId::new("target")
            }],
            ..NodeRecord::default()
        };
        board.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                token_ref: None,
            },
        });
        let mut target = NodeRecord {
            id: NodeId::new("target"),
            kind: NodeKind::Rectangle,
            name: "target".to_owned(),
            blend_mode: BlendMode::PassThrough,
            width: 60.0,
            height: 60.0,
            ..NodeRecord::default()
        };
        target.transform = if turned {
            let c = 0.866_025_4_f32;
            let s = 0.5_f32;
            Transform2D {
                m00: c,
                m01: -s,
                m02: 20.0,
                m10: s,
                m11: c,
                m12: 20.0,
            }
        } else {
            Transform2D {
                m02: 20.0,
                m12: 20.0,
                ..Transform2D::identity()
            }
        };
        target.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.2, 0.4, 0.8, 1.0),
                token_ref: None,
            },
        });
        target.effects.push(progressive_effect(
            is_bg,
            0.0,
            r_end,
            [0.5, 0.0],
            [0.5, 1.0],
        ));

        let mut doc = AkDesignDocument::default();
        doc.nodes.insert(board.id.clone(), board);
        if ellipse_clip {
            let clip = NodeRecord {
                id: NodeId::new("clip"),
                kind: NodeKind::Ellipse,
                name: "clip".to_owned(),
                clips_content: true,
                width: 90.0,
                height: 90.0,
                children: vec![NodeId::new("target")],
                ..NodeRecord::default()
            };
            doc.nodes.insert(clip.id.clone(), clip);
        }
        doc.nodes.insert(target.id.clone(), target);
        doc
    };

    let assets = EmptyAssetStore;
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let opts = RasterOptions {
        scale: 1.0,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let diag_msgs = |doc: &AkDesignDocument| -> Vec<String> {
        let out = Rasterizer::new_with_cosmic_shaper(
            doc,
            &ResolvedView::default(),
            &assets,
            &shaper,
            &icons,
        )
        .render_node(&NodeId::new("board"), &opts)
        .unwrap();
        out.diagnostics
            .into_iter()
            .filter(|d| d.code == "ProgressiveBlurApproximated")
            .map(|d| d.message)
            .collect()
    };

    for is_bg in [false, true] {
        // Proven upright rect up to R = 512 canvas texels (256 px @ 1x, 64 px @ 4x) -> silent.
        assert!(diag_msgs(&make_doc(is_bg, 64.0, false, false)).is_empty());
        assert!(diag_msgs(&make_doc(is_bg, 256.0, false, false)).is_empty());
        // Turned node -> narrowed diagnostic.
        let turned = diag_msgs(&make_doc(is_bg, 12.0, true, false));
        assert!(
            turned.iter().any(|m| m.contains("turned or sheared")),
            "expected turned diagnostic for is_bg={is_bg}, got {turned:?}"
        );
        // Non-box clip -> narrowed diagnostic.
        let clipped = diag_msgs(&make_doc(is_bg, 12.0, false, true));
        assert!(
            clipped.iter().any(|m| m.contains("non-rectangular clip")),
            "expected non-box clip diagnostic for is_bg={is_bg}, got {clipped:?}"
        );
        // Radius > 256 px @ 1x (R > 512 canvas texels) -> narrowed diagnostic.
        let huge = diag_msgs(&make_doc(is_bg, 257.0, false, false));
        assert!(
            huge.iter().any(|m| m.contains("512 canvas texels")),
            "expected >512-texel diagnostic for is_bg={is_bg}, got {huge:?}"
        );

        // SVG export explicitly reports that progressive blur cannot be held.
        let doc = make_doc(is_bg, 12.0, false, false);
        let budget = akort_design::limits::RequestMemoryBudget::default();
        let svg = akort_design::raster::export_svg_with_budget(
            &doc,
            &NodeId::new("board"),
            &ResolvedView::default(),
            &assets,
            &shaper,
            &icons,
            &budget,
        )
        .unwrap();
        let expected_word = if is_bg {
            "progressive background blur"
        } else {
            "progressive layer blur"
        };
        assert!(
            svg.diagnostics
                .iter()
                .any(|d| d.code == "UnsupportedEffectDiagnostic"
                    && d.message.contains(expected_word)),
            "expected SVG diagnostic mentioning {expected_word}, got {:?}",
            svg.diagnostics
        );
    }
}

#[test]
fn progressive_layer_blur_enforces_peak_memory_budget() {
    let mut board = NodeRecord {
        id: NodeId::new("board"),
        kind: NodeKind::Frame,
        name: "board".to_owned(),
        is_artboard: true,
        clips_content: true,
        blend_mode: BlendMode::PassThrough,
        width: 512.0,
        height: 512.0,
        children: vec![NodeId::new("outer")],
        ..NodeRecord::default()
    };
    board.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            token_ref: None,
        },
    });
    let mut outer = NodeRecord {
        id: NodeId::new("outer"),
        kind: NodeKind::Frame,
        name: "outer".to_owned(),
        blend_mode: BlendMode::PassThrough,
        width: 512.0,
        height: 512.0,
        children: vec![NodeId::new("pf")],
        ..NodeRecord::default()
    };
    outer.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 0.25 },
        color_token: None,
    });
    let mut pf = NodeRecord {
        id: NodeId::new("pf"),
        kind: NodeKind::Rectangle,
        name: "pf".to_owned(),
        blend_mode: BlendMode::PassThrough,
        width: 512.0,
        height: 512.0,
        ..NodeRecord::default()
    };
    pf.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.2, 0.4, 0.8, 1.0),
            token_ref: None,
        },
    });
    pf.effects
        .push(progressive_effect(false, 0.0, 1.0, [0.5, 0.0], [0.5, 1.0]));

    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(outer.id.clone(), outer);
    doc.nodes.insert(pf.id.clone(), pf);
    let assets = EmptyAssetStore;
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    // Inside outer blur's 256x256 picture, single-pass progressive table is ~1.1 MiB; real peak (cells+p1+nz) exceeds 7.6 MB while old 2x charge stayed under 7.2 MB.
    let tight_budget = akort_design::limits::RequestMemoryBudget::new(7_600_000);
    let opts = RasterOptions {
        scale: 1.0,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget: tight_budget,
        backend: RenderBackend::Cpu,
        ..RasterOptions::default()
    };
    let res = Rasterizer::new_with_cosmic_shaper(
        &doc,
        &ResolvedView::default(),
        &assets,
        &shaper,
        &icons,
    )
    .render_node(&NodeId::new("board"), &opts);
    assert!(
        matches!(
            res,
            Err(akort_design::error::DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ),
        "expected MAX_PEAK_REQUEST_BYTES LimitExceeded under 7.6 MB budget, got: {:?}",
        res.map(|o| (o.image.width, o.image.height, opts.budget.peak_bytes()))
    );
}

#[test]
fn progressive_blur_reports_invalid_radii_axes_and_extra_layer_blurs() {
    let render_diags = |effects: Vec<Effect>| -> Vec<(String, String)> {
        let mut board = NodeRecord {
            id: NodeId::new("board"),
            kind: NodeKind::Frame,
            name: "board".to_owned(),
            is_artboard: true,
            blend_mode: BlendMode::PassThrough,
            width: 80.0,
            height: 80.0,
            children: vec![NodeId::new("target")],
            ..NodeRecord::default()
        };
        board.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                token_ref: None,
            },
        });
        let mut target = NodeRecord {
            id: NodeId::new("target"),
            kind: NodeKind::Rectangle,
            name: "target".to_owned(),
            blend_mode: BlendMode::PassThrough,
            width: 48.0,
            height: 48.0,
            effects,
            ..NodeRecord::default()
        };
        (target.transform.m02, target.transform.m12) = (16.0, 16.0);
        target.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.2, 0.4, 0.8, 1.0),
                token_ref: None,
            },
        });
        let mut doc = AkDesignDocument::default();
        doc.nodes.insert(board.id.clone(), board);
        doc.nodes.insert(target.id.clone(), target);
        let assets = EmptyAssetStore;
        let shaper = CosmicTextShaper::new();
        let icons = LucideIconResolver::new();
        let opts = RasterOptions {
            scale: 1.0,
            background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            backend: RenderBackend::Cpu,
            ..RasterOptions::default()
        };
        Rasterizer::new_with_cosmic_shaper(&doc, &ResolvedView::default(), &assets, &shaper, &icons)
            .render_node(&NodeId::new("board"), &opts)
            .unwrap()
            .diagnostics
            .into_iter()
            .map(|d| (d.code, d.message))
            .collect()
    };

    for is_bg in [false, true] {
        // Negative radius (partially negative and all-negative) must emit ProgressiveBlurInvalid.
        let neg_one = render_diags(vec![progressive_effect(
            is_bg,
            -4.0,
            8.0,
            [0.5, 0.0],
            [0.5, 1.0],
        )]);
        assert!(
            neg_one
                .iter()
                .any(|(c, m)| c == "ProgressiveBlurInvalid" && m.contains("radius")),
            "expected invalid radius diagnostic for is_bg={is_bg}, got {neg_one:?}"
        );
        let neg_both = render_diags(vec![progressive_effect(
            is_bg,
            -2.0,
            -6.0,
            [0.5, 0.0],
            [0.5, 1.0],
        )]);
        assert!(
            neg_both
                .iter()
                .any(|(c, m)| c == "ProgressiveBlurInvalid" && m.contains("radius")),
            "expected invalid radius diagnostic for all-negative is_bg={is_bg}, got {neg_both:?}"
        );
        // Non-finite axis offset must emit ProgressiveBlurInvalid.
        let nan_axis = render_diags(vec![progressive_effect(
            is_bg,
            0.0,
            8.0,
            [f32::NAN, 0.0],
            [0.5, 1.0],
        )]);
        assert!(
            nan_axis
                .iter()
                .any(|(c, m)| c == "ProgressiveBlurInvalid" && m.contains("axis")),
            "expected non-finite axis diagnostic for is_bg={is_bg}, got {nan_axis:?}"
        );
        // Zero-length axis must emit ProgressiveBlurInvalid.
        let zero_axis = render_diags(vec![progressive_effect(
            is_bg,
            2.0,
            8.0,
            [0.5, 0.5],
            [0.5, 0.5],
        )]);
        assert!(
            zero_axis
                .iter()
                .any(|(c, m)| c == "ProgressiveBlurInvalid" && m.contains("zero-length")),
            "expected zero-length axis diagnostic for is_bg={is_bg}, got {zero_axis:?}"
        );
    }

    // Second progressive layer blur beside a first progressive layer blur must emit UndrawnEffect.
    let two_progs = render_diags(vec![
        progressive_effect(false, 0.0, 6.0, [0.5, 0.0], [0.5, 1.0]),
        progressive_effect(false, 0.0, 10.0, [0.0, 0.5], [1.0, 0.5]),
    ]);
    assert!(
        two_progs.iter().any(|(c, m)| c == "UndrawnEffect"
            && m.contains("effect 2")
            && m.contains("progressive layer blur")),
        "expected UndrawnEffect for second progressive layer blur, got {two_progs:?}"
    );

    // Progressive layer blur after an even layer blur must also emit UndrawnEffect.
    let even_then_prog = render_diags(vec![
        Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius: 4.0 },
            color_token: None,
        },
        progressive_effect(false, 0.0, 8.0, [0.5, 0.0], [0.5, 1.0]),
    ]);
    assert!(
        even_then_prog.iter().any(|(c, m)| c == "UndrawnEffect"
            && m.contains("effect 2")
            && m.contains("progressive layer blur")),
        "expected UndrawnEffect for progressive layer blur after even blur, got {even_then_prog:?}"
    );
}
