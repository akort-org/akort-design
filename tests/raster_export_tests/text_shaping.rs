use akort_design::fixtures::INTER_FONT_TTF;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, CompiledGeometry, DerivedTextData, DerivedTextGlyph, FontFaceData,
    FontSpec, LayoutBox, NodeId, NodeKind, OccurrenceId, PreparedRenderData, PreservedFigData,
    RawBlobRef, ResolvedView, RgbaImage, TextData, TextRun, TextStyle, WireGuid,
};
use akort_design::raster::{RasterOptions, Rasterizer, export_svg};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper;
use base64::Engine as _;

use crate::common::{MockAssets, MockIcons, MockTextShaper, make_node, pixel_at, solid_paint};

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
