use akort_design::fixtures::INTER_FONT_TTF;
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CompiledGeometry, DerivedTextData, DerivedTextGlyph,
    Effect, EffectKind, FontFaceData, FontSpec, LayoutBox, NodeId, NodeKind, OccurrenceId,
    PreparedRenderData, PreservedFigData, RawBlobRef, ResolvedView, RgbaImage, Stroke, StrokeAlign,
    StrokeCap, StrokeJoin, TextData, TextRun, TextStyle, VectorData, WireGuid,
};
use akort_design::raster::{
    FigmaRounding, RasterOptions, Rasterizer, RequestMemoryBudget, export_svg,
};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper;
use base64::Engine as _;

use crate::common::{
    MEMORY_CEILING_BYTES, MockAssets, MockIcons, MockTextShaper, make_node, memory_ceiling_budget,
    pixel_at, solid_paint,
};

#[test]
fn face_index_one_in_ttc_renders_distinct_glyphs() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_family = |family: &str| {
        let mut doc = AkDesignDocument::default();
        let mut frame = make_node("root", NodeKind::Frame, 0.0, 0.0, 80.0, 40.0);
        frame.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
        let mut txt = make_node("txt", NodeKind::Text, 4.0, 4.0, 72.0, 32.0);
        txt.text = Some(TextData {
            content: "AgM".to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: family.to_owned(),
                    style: "Regular".to_owned(),
                    weight: 400,
                    italic: false,
                },
                font_size: 20.0,
                color: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
                ..TextStyle::default()
            },
            ..TextData::default()
        });
        frame.children = vec![txt.id.clone()];
        doc.nodes.insert(frame.id.clone(), frame);
        doc.nodes.insert(txt.id.clone(), txt);

        let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        rasterizer
            .render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("render ttc text")
    };

    let out_face0 = render_family("TtcFace0");
    let out_face1 = render_family("TtcMono");

    let dark_pixels = |img: &RgbaImage| -> usize {
        img.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 128 && px[1] < 128 && px[2] < 128)
            .count()
    };
    assert!(dark_pixels(&out_face0.image) > 20);
    assert!(dark_pixels(&out_face1.image) > 20);
    assert_ne!(out_face0.png_sha256, out_face1.png_sha256);
}

#[test]
fn text_path_renders_preserved_glyph_outlines_without_fallback() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut blob = Vec::new();
    let push_pt = |buf: &mut Vec<u8>, cmd: u8, x: f32, y: f32| {
        buf.push(cmd);
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
    };
    push_pt(&mut blob, 1, 8.0, 8.0);
    push_pt(&mut blob, 2, 32.0, 8.0);
    push_pt(&mut blob, 2, 32.0, 32.0);
    push_pt(&mut blob, 2, 8.0, 32.0);
    blob.push(0);

    let guid = WireGuid::new(1, 42);
    let mut preserved = PreservedFigData::default();
    preserved.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "test-blob".to_owned(),
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
        },
    );
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 0,
                ..DerivedTextGlyph::default()
            }],
            glyph_blobs: vec![0],
            raw_kiwi_bytes: Vec::new(),
            truncation_start_index: None,
            is_blank_layout: false,
            ..DerivedTextData::default()
        },
    );

    let mut doc = AkDesignDocument {
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    };
    let mut tp = make_node("tp-node", NodeKind::TextPath, 0.0, 0.0, 40.0, 40.0);
    tp.wire_guid = Some(guid);
    tp.text = Some(TextData {
        content: "O".to_owned(),
        default_style: TextStyle {
            color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    doc.nodes.insert(tp.id.clone(), tp);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("tp-node"), &RasterOptions::default())
        .expect("render preserved text path");
    assert!(!out.diagnostics.iter().any(|d| d.code == "TextPathFallback"));
    let center = ((20 * 40 + 20) * 4) as usize;
    assert_eq!(
        &out.image.pixels[center..center + 4],
        &[255_u8, 0, 0, 255][..]
    );
    let corner = ((2 * 40 + 2) * 4) as usize;
    assert_eq!(&out.image.pixels[corner..corner + 4], &[0_u8, 0, 0, 0][..]);
}

#[test]
fn text_path_prepared_glyphs_render_pixels_and_missing_face_falls_back() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut tp = make_node("tp-prep", NodeKind::TextPath, 0.0, 0.0, 80.0, 32.0);
    let text_data = TextData {
        content: "AgM".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 20.0,
            color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    };
    let shaped = shaper
        .shape_text(&text_data, Some(80.0), Some(32.0))
        .expect("shape prepared text");
    tp.text = Some(text_data);
    doc.nodes.insert(tp.id.clone(), tp);

    let mut valid_prepared = PreparedRenderData::default();
    valid_prepared.geometries.insert(
        OccurrenceId::new("tp-prep"),
        CompiledGeometry {
            node_id: OccurrenceId::new("tp-prep"),
            layout: LayoutBox::default(),
            derived_text: Some(shaped.clone()),
        },
    );
    valid_prepared.font_faces.insert(
        "inter#0".to_owned(),
        FontFaceData {
            face_id: "inter#0".to_owned(),
            family: "Inter".to_owned(),
            face_index: 0,
            bytes: INTER_FONT_TTF.to_vec(),
        },
    );

    let count_red = |img: &RgbaImage| -> usize {
        img.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 180 && px[3] > 100)
            .count()
    };

    let out_valid = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&valid_prepared)
        .render_node(&NodeId::new("tp-prep"), &RasterOptions::default())
        .expect("render valid prepared text path");
    assert!(
        !out_valid
            .diagnostics
            .iter()
            .any(|d| d.code == "TextPathFallback")
    );
    assert!(count_red(&out_valid.image) > 10);

    let mut broken_shaped = shaped;
    broken_shaped.runs[0].face_id = "missing-face#0".to_owned();
    let mut missing_prepared = PreparedRenderData::default();
    missing_prepared.geometries.insert(
        OccurrenceId::new("tp-prep"),
        CompiledGeometry {
            node_id: OccurrenceId::new("tp-prep"),
            layout: LayoutBox::default(),
            derived_text: Some(broken_shaped),
        },
    );

    let out_fallback = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&missing_prepared)
        .render_node(&NodeId::new("tp-prep"), &RasterOptions::default())
        .expect("render missing face fallback text path");
    assert!(
        out_fallback
            .diagnostics
            .iter()
            .any(|d| d.code == "TextPathFallback")
    );
    assert!(count_red(&out_fallback.image) > 10);
}

#[test]
fn f55_overlapping_inline_text_runs_last_run_wins_in_png_and_svg() {
    let cosmic = CosmicTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut txt = make_node("txt-overlap", NodeKind::Text, 0.0, 0.0, 96.0, 32.0);
    txt.text = Some(TextData {
        content: "ABCD".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 20.0,
            color: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        runs: vec![
            TextRun {
                start: 0,
                end: 4,
                style: TextStyle {
                    font_size: 20.0,
                    color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                    ..TextStyle::default()
                },
            },
            TextRun {
                start: 0,
                end: 4,
                style: TextStyle {
                    font_size: 20.0,
                    color: Some(ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
                    ..TextStyle::default()
                },
            },
        ],
        ..TextData::default()
    });
    doc.nodes.insert(txt.id.clone(), txt);

    let png = Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &assets, &cosmic, &icons)
        .render_node(&NodeId::new("txt-overlap"), &RasterOptions::default())
        .expect("render overlapping text runs png");
    let mut blue_pixels = 0usize;
    let mut red_pixels = 0usize;
    for px in png.image.pixels.as_chunks::<4>().0 {
        if px[3] > 100 {
            if px[2] > 180 && px[0] < 40 {
                blue_pixels += 1;
            }
            if px[0] > 180 && px[2] < 40 {
                red_pixels += 1;
            }
        }
    }
    assert!(
        blue_pixels > 20,
        "expected blue glyph pixels from last overlapping run, got {blue_pixels}"
    );
    assert_eq!(
        red_pixels, 0,
        "earlier overridden red run must not win over later blue run"
    );

    let svg = export_svg(
        &doc,
        &NodeId::new("txt-overlap"),
        &resolved,
        &cosmic,
        &icons,
    )
    .expect("export overlapping text runs svg");
    assert!(svg.contains("#0000ff"), "expected #0000ff in SVG:\n{svg}");
    assert!(
        !svg.contains("#ff0000"),
        "overridden #ff0000 run must not appear in SVG:\n{svg}"
    );
    let parsed = roxmltree::Document::parse(&svg).expect("valid SVG XML");
    let tspans: Vec<_> = parsed
        .descendants()
        .filter(|n| n.has_tag_name("tspan"))
        .collect();
    assert!(!tspans.is_empty(), "expected at least one <tspan> in SVG");
    for tspan in tspans {
        assert_eq!(
            tspan.attribute("fill"),
            Some("#0000ff"),
            "every overlapped <tspan> must use the last run color #0000ff"
        );
    }
}

#[test]
fn f56_invalidated_text_path_skips_stale_glyphs_and_emits_fallback_diagnostic() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut blob = Vec::new();
    let push_pt = |buf: &mut Vec<u8>, cmd: u8, x: f32, y: f32| {
        buf.push(cmd);
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
    };
    push_pt(&mut blob, 1, 8.0, 8.0);
    push_pt(&mut blob, 2, 32.0, 8.0);
    push_pt(&mut blob, 2, 32.0, 32.0);
    push_pt(&mut blob, 2, 8.0, 32.0);
    blob.push(0);

    let guid = WireGuid::new(9, 56);
    let mut preserved = PreservedFigData::default();
    preserved.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "stale-tp-blob".to_owned(),
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
        },
    );
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 0,
                ..DerivedTextGlyph::default()
            }],
            glyph_blobs: vec![0],
            raw_kiwi_bytes: Vec::new(),
            truncation_start_index: None,
            is_blank_layout: false,
            ..DerivedTextData::default()
        },
    );

    let text_data = TextData {
        content: "AgM".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 20.0,
            color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    };
    let shaped = shaper
        .shape_text(&text_data, Some(80.0), Some(40.0))
        .expect("shape text path");

    let mut doc = AkDesignDocument {
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    };
    let mut tp = make_node("tp-inval", NodeKind::TextPath, 0.0, 0.0, 80.0, 40.0);
    tp.wire_guid = Some(guid);
    tp.text = Some(text_data);
    doc.nodes.insert(tp.id.clone(), tp);

    let mut prepared = PreparedRenderData::default();
    prepared.geometries.insert(
        OccurrenceId::new("tp-inval"),
        CompiledGeometry {
            node_id: OccurrenceId::new("tp-inval"),
            layout: LayoutBox {
                width: 80.0,
                height: 40.0,
                ..LayoutBox::default()
            },
            derived_text: Some(shaped),
        },
    );
    prepared.font_faces.insert(
        "inter#0".to_owned(),
        FontFaceData {
            face_id: "inter#0".to_owned(),
            family: "Inter".to_owned(),
            face_index: 0,
            bytes: INTER_FONT_TTF.to_vec(),
        },
    );

    let out_stale = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&prepared)
        .render_node(&NodeId::new("tp-inval"), &RasterOptions::default())
        .expect("render preserved text path");
    assert!(
        !out_stale
            .diagnostics
            .iter()
            .any(|d| d.code == "TextPathFallback")
    );
    assert_eq!(pixel_at(&out_stale.image, 20, 20), [255, 0, 0, 255]);

    prepared.invalidated_nodes.insert(NodeId::new("tp-inval"));
    let out_inval = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&prepared)
        .render_node(&NodeId::new("tp-inval"), &RasterOptions::default())
        .expect("render invalidated text path");
    assert!(
        out_inval
            .diagnostics
            .iter()
            .any(|d| d.code == "TextPathFallback")
    );
    assert_ne!(out_inval.png_sha256, out_stale.png_sha256);
    let red_pixels = out_inval
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 180 && px[3] > 100)
        .count();
    assert!(red_pixels > 10);
}

#[test]
fn f183_large_layer_blur_renders_at_2x_without_band_seam_at_row_288() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    // Each pass is rounded on its own before the four are blended, so two rows may lie one step further apart than the blur.
    let largest_step = 3;
    let roundings = [FigmaRounding::Plugin, FigmaRounding::Export];
    // At 1920 px even the smallest band for this halo is larger than 6 MiB.
    let sizes = [(1280_u32, 800_u32), (1920, 1080)];
    let cases = sizes
        .into_iter()
        .flat_map(|size| roundings.map(|rule| (size, rule)));
    for ((w, h), rounding) in cases {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("blur-frame", NodeKind::Frame, 0.0, 0.0, w as f32, h as f32);
        root.is_artboard = true;
        root.clips_content = true;
        let rect_x = (w / 2 - 128) as f32;
        let mut rect = make_node("blur-rect", NodeKind::Rectangle, rect_x, 0.0, 256.0, 249.0);
        rect.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        rect.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::LayerBlur { radius: 128.0 },
            color_token: None,
        });
        root.children = vec![rect.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(rect.id.clone(), rect);

        let opts = RasterOptions {
            rounding,
            budget: memory_ceiling_budget(),
            ..RasterOptions::default()
        };
        let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("blur-frame"), &opts)
            .expect("render wide frame with 128px layer blur");
        assert_eq!((out.image.width, out.image.height), (w, h));
        assert!(
            !out.diagnostics
                .iter()
                .any(|d| d.code == "SupersampleBudgetFallback"),
            "expected banded 2x render at {w}x{h} with uncapped 128px halo, got {:?}",
            out.diagnostics
        );

        // The 128 px halo gives bands of 288 rows at both sizes.
        let alpha_at_288 = pixel_at(&out.image, w / 2, 288)[3];
        assert!(
            alpha_at_288 >= 20,
            "expected smooth non-zero blur alpha at row 288 of {w}x{h}, got {alpha_at_288}"
        );
        for y in 268..308 {
            let a0 = pixel_at(&out.image, w / 2, y)[3];
            let a1 = pixel_at(&out.image, w / 2, y + 1)[3];
            assert!(
                a0 >= a1 && a0 - a1 <= largest_step,
                "detected {rounding:?} blur seam at {w}x{h} between rows {y} ({a0}) and {} ({a1})",
                y + 1
            );
        }
    }
}

#[test]
fn f183_chained_bg_blur_siblings_render_at_2x_and_fall_back_to_1x_on_a_tight_budget() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("bg-blur-frame", NodeKind::Frame, 0.0, 0.0, 1280.0, 800.0);
    root.is_artboard = true;
    root.clips_content = true;
    let mut opaque_band = make_node("opaque-band", NodeKind::Rectangle, 0.0, 0.0, 1280.0, 75.0);
    opaque_band.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    let mut blur_a = make_node("bg-blur-a", NodeKind::Rectangle, 0.0, 0.0, 1280.0, 800.0);
    blur_a.fills.push(solid_paint(1.0, 0.0, 0.0, 0.004));
    blur_a.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 128.0 },
        color_token: None,
    });
    let mut blur_b = make_node("bg-blur-b", NodeKind::Rectangle, 0.0, 0.0, 1280.0, 800.0);
    blur_b.fills.push(solid_paint(1.0, 0.0, 0.0, 0.004));
    blur_b.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 128.0 },
        color_token: None,
    });
    root.children = vec![opaque_band.id.clone(), blur_a.id.clone(), blur_b.id.clone()];
    for n in [root, opaque_band, blur_a, blur_b] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let render_with = |budget_bytes: usize| {
        let opts = RasterOptions {
            budget: RequestMemoryBudget::new(budget_bytes),
            ..RasterOptions::default()
        };
        let out = rasterizer
            .render_node(&NodeId::new("bg-blur-frame"), &opts)
            .expect("render 1280x800 frame with chained 128px background blurs");
        assert_eq!((out.image.width, out.image.height), (1280, 800));
        let fell_back = out
            .diagnostics
            .iter()
            .any(|d| d.code == "SupersampleBudgetFallback");
        (out, fell_back)
    };

    let (at_2x, fell_back) = render_with(MEMORY_CEILING_BYTES);
    assert!(
        !fell_back,
        "expected a 2x render within 64 MiB, got {:?}",
        at_2x.diagnostics
    );
    // More than the fills of the two glasses give.
    assert!(pixel_at(&at_2x.image, 640, 204)[3] > 4);
    for y in 180..240 {
        let a0 = pixel_at(&at_2x.image, 640, y)[3];
        let a1 = pixel_at(&at_2x.image, 640, y + 1)[3];
        assert!(
            a0.abs_diff(a1) <= 4,
            "detected blur seam between rows {y} ({a0}) and {} ({a1})",
            y + 1
        );
    }

    // Half of what 24 MiB leaves beside the canvas is just below the smallest band.
    let (tight, tight_fell_back) = render_with(24 * 1024 * 1024);
    let (ref_1x, ref_fell_back) = render_with(14 * 1024 * 1024);
    for (out, fell_back) in [(&tight, tight_fell_back), (&ref_1x, ref_fell_back)] {
        assert!(
            fell_back,
            "expected SupersampleBudgetFallback on a tight budget, got {:?}",
            out.diagnostics
        );
    }
    assert!(pixel_at(&tight.image, 640, 204)[3] > 0);
    // The tighter one has no room for passes of their own, which rounds each pixel once instead of four times.
    let has_merged = |out: &akort_design::raster::RasterOutput| {
        let mut codes = out.diagnostics.iter().map(|d| d.code.as_str());
        codes.any(|code| code == "CpuPassesMerged")
    };
    assert_eq!([&tight, &ref_1x].map(has_merged), [false, true]);
    let pixels = tight.image.pixels.iter().zip(&ref_1x.image.pixels);
    let largest = pixels.map(|(a, b)| a.abs_diff(*b)).max();
    assert!(largest <= Some(2), "{largest:?}");
}

#[test]
fn f184_nested_isolated_layers_retry_at_1x_on_in_pass_limit_exceeded() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut outer = make_node("outer", NodeKind::Frame, 0.0, 0.0, 128.0, 128.0);
    outer.blend_mode = BlendMode::Normal;
    outer.opacity = 0.8;
    let mut inner = make_node("inner", NodeKind::Frame, 0.0, 0.0, 128.0, 128.0);
    inner.blend_mode = BlendMode::Normal;
    inner.opacity = 0.8;
    let mut rect = make_node("box", NodeKind::Rectangle, 32.0, 32.0, 64.0, 64.0);
    rect.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    inner.children = vec![rect.id.clone()];
    outer.children = vec![inner.id.clone()];
    doc.nodes.insert(outer.id.clone(), outer);
    doc.nodes.insert(inner.id.clone(), inner);
    doc.nodes.insert(rect.id.clone(), rect);

    let opts = RasterOptions {
        budget: RequestMemoryBudget::new(768 * 1024),
        ..RasterOptions::default()
    };
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("outer"), &opts)
        .expect("1x retry should succeed under 768 KiB budget");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "SupersampleBudgetFallback"),
        "expected SupersampleBudgetFallback diagnostic, got {:?}",
        out.diagnostics
    );
    let center = pixel_at(&out.image, 64, 64);
    assert!(
        center[0] > 200 && center[3] > 120,
        "expected blended red center pixel from 1x retry, got {center:?}"
    );
}

#[test]
fn f191_resized_vector_missing_network_blob_emits_diagnostic() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut doc = AkDesignDocument::default();
    let mut vec_node = make_node("vec-resized", NodeKind::Vector, 0.0, 0.0, 20.0, 20.0);
    vec_node.vector = Some(VectorData {
        path_commands: vec!["M 0 0 L 20 0 L 20 20 L 0 20 Z".to_owned()],
        stroke_path_commands: vec!["M 0 0 L 20 0 L 20 20 L 0 20 Z".to_owned()],
        network_blob_index: Some(0),
        ..VectorData::default()
    });
    vec_node.strokes.push(Stroke {
        paint: solid_paint(0.0, 0.0, 0.0, 1.0),
        weight: 2.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    });
    doc.nodes.insert(vec_node.id.clone(), vec_node);

    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("vec-resized"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 40.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 40.0,
            render_height: 40.0,
        },
    );

    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("vec-resized"), &RasterOptions::default())
        .expect("render resized vector without preserved blob");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "ResizedVectorStrokeFallback"
                && d.node_id.as_deref() == Some("vec-resized")),
        "expected ResizedVectorStrokeFallback diagnostic, got {:?}",
        out.diagnostics
    );
}
