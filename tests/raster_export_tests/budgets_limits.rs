use akort_design::error::DesignError;
use akort_design::fixtures::INTER_FONT_TTF;
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CompiledGeometry, DiffOptions, FontSpec,
    ImageScaleMode, LayoutBox, NodeId, NodeKind, OccurrenceId, PageMeta, Paint, PaintKind,
    PreparedRenderData, ResolvedView, RgbaImage, TextData, TextStyle,
};
use akort_design::limits::{ImageDecodeFormat, estimate_image_decode_total_bytes};
use akort_design::raster::{
    ArtboardRender, RasterOptions, Rasterizer, RequestMemoryBudget, diff_rgba_with_budget,
};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper;
use base64::Engine as _;

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, make_solid_png, pixel_at, solid_paint,
};

#[test]
fn budget_rejects_oversized_render_surface_before_alloc() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let big = make_node("big", NodeKind::Frame, 0.0, 0.0, 8192.0, 4097.0);
    doc.nodes.insert(big.id.clone(), big);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let err = r
        .render_node(&NodeId::new("big"), &RasterOptions::default())
        .expect_err("surface > MAX_CPU_RENDER_PIXELS must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_CPU_RENDER_PIXELS",
            actual: 33_562_624,
            max: 33_554_432,
        }
    ));

    let mut small_doc = AkDesignDocument::default();
    let small = make_node("small", NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
    small_doc.nodes.insert(small.id.clone(), small);
    let tight_budget = RequestMemoryBudget::new(1024);
    let r_small = Rasterizer::new(&small_doc, &resolved, &assets, &shaper, &icons);
    let err2 = r_small
        .render_node(
            &NodeId::new("small"),
            &RasterOptions {
                budget: tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("surface exceeding tight budget must fail");
    assert!(matches!(err2, DesignError::LimitExceeded { .. }));
    assert_eq!(tight_budget.current_bytes(), 0);
    assert_eq!(tight_budget.peak_bytes(), 0);
}

#[test]
fn budget_rejects_oversized_image_asset_before_decode() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("img-64", make_solid_png(64, 64, [20, 120, 240, 255]));
    assets.insert("img-garbage", b"NOT_A_VALID_IMAGE_HEADER".to_vec());

    let mut doc = AkDesignDocument::default();
    let mut node = make_node("pic", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
    node.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-64".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });
    doc.nodes.insert(node.id.clone(), node);

    // 4096 bytes fits the 16x16 render surface (1024 bytes) but rejects the 64x64 RGBA buffer (16384 bytes) before decoding.
    let tight_budget = RequestMemoryBudget::new(4096);
    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let err = r
        .render_node(
            &NodeId::new("pic"),
            &RasterOptions {
                budget: tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("image exceeding budget must fail before decode");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let mut bad_doc = AkDesignDocument::default();
    let mut bad_node = make_node("bad-pic", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
    bad_node.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-garbage".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });
    bad_doc.nodes.insert(bad_node.id.clone(), bad_node);
    let r_bad = Rasterizer::new(&bad_doc, &resolved, &assets, &shaper, &icons);
    let out_bad = r_bad
        .render_node(&NodeId::new("bad-pic"), &RasterOptions::default())
        .expect("unsupported image emits diagnostic");
    assert!(
        out_bad
            .diagnostics
            .iter()
            .any(|d| d.code == "UnsupportedImageFormat")
    );
}

#[test]
fn budget_rejects_retained_font_face_bytes_before_retain() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut text_node = make_node("txt", NodeKind::Text, 0.0, 0.0, 32.0, 32.0);
    text_node.text = Some(TextData {
        content: "Budget".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 14.0,
            color: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    doc.nodes.insert(text_node.id.clone(), text_node);

    // 16 KiB fits the 32x32 render surface (4 KiB) but rejects retaining Inter-Regular.ttf before caching.
    let tight_budget = RequestMemoryBudget::new(16 * 1024);
    assert!(INTER_FONT_TTF.len() > tight_budget.limit_bytes());

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let err = r
        .render_node(
            &NodeId::new("txt"),
            &RasterOptions {
                budget: tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("retained font bytes exceeding budget must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
}

#[test]
fn budget_rejects_pixel_diff_buffer_overflow() {
    let img = RgbaImage {
        width: 32,
        height: 32,
        pixels: vec![100_u8; 32 * 32 * 4],
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let tight_budget = RequestMemoryBudget::new(64);
    let err = diff_rgba_with_budget(
        &img,
        &img,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: true,
        },
        &tight_budget,
    )
    .expect_err("diff image exceeding budget must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
}

#[test]
fn budget_24mib_resident_plus_48mib_diff_fails_closed() {
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let resident = budget
        .try_reserve(24 * 1024 * 1024)
        .expect("reserve 24 MiB resident");

    let w = 2048_u32;
    let h = 2048_u32;
    let byte_len = (w as usize) * (h as usize) * 4;
    let a = RgbaImage {
        width: w,
        height: h,
        pixels: vec![10_u8; byte_len],
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: vec![20_u8; byte_len],
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let err = diff_rgba_with_budget(
        &a,
        &b,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: true,
        },
        &budget,
    )
    .expect_err("24 MiB resident + 48 MiB diff buffers must exceed 64 MiB budget");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    drop(resident);
    assert_eq!(budget.current_bytes(), 0);

    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();
    let mut doc = AkDesignDocument::default();
    let mut root_children = Vec::new();
    for i in 0..3_u32 {
        let id = format!("art-{i}");
        let mut art = make_node(&id, NodeKind::Frame, (i * 300) as f32, 0.0, 256.0, 256.0);
        art.is_artboard = true;
        art.clips_content = true;
        art.fills
            .push(solid_paint(0.2 * (i as f32 + 1.0), 0.4, 0.8, 1.0));
        root_children.push(art.id.clone());
        doc.nodes.insert(art.id.clone(), art);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page-stream"),
        name: "Stream".to_owned(),
        background: None,
        background_token: None,
        root_children,
    });

    let tight_budget = RequestMemoryBudget::new(640 * 1024);
    let opts = RasterOptions {
        budget: tight_budget.clone(),
        ..RasterOptions::default()
    };
    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);

    let mut streamed: Vec<(NodeId, u32, u32)> = Vec::new();
    rasterizer
        .render_artboards_streaming(&NodeId::new("page-stream"), &opts, |ab: ArtboardRender| {
            let live = ab.output().image.budget_guard.reserved_bytes()
                + ab.output().budget_guard.reserved_bytes();
            assert!(live >= 256 * 256 * 4);
            assert!(tight_budget.current_bytes() >= live);
            streamed.push((
                ab.node_id().clone(),
                ab.output().image.width,
                ab.output().image.height,
            ));
            Ok(())
        })
        .expect("streaming artboards fits tight single-artboard budget");
    assert_eq!(streamed.len(), 3);
    assert_eq!(tight_budget.current_bytes(), 0);

    let mut hoarded_stream: Vec<ArtboardRender> = Vec::new();
    let stream_hoard_err = rasterizer
        .render_artboards_streaming(&NodeId::new("page-stream"), &opts, |ab: ArtboardRender| {
            hoarded_stream.push(ab);
            Ok(())
        })
        .expect_err("hoarding ArtboardRender values must exceed tight budget");
    assert!(matches!(
        stream_hoard_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert!(tight_budget.current_bytes() > 0);
    drop(hoarded_stream);
    assert_eq!(tight_budget.current_bytes(), 0);

    let hoard_err = rasterizer
        .render_artboards(&NodeId::new("page-stream"), &opts)
        .expect_err("accumulating all artboards must exceed tight budget");
    assert!(matches!(
        hoard_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
}

#[test]
fn cosmic_shaper_adapter_enforces_budget_before_font_alloc() {
    let cosmic = CosmicTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut txt = make_node("txt", NodeKind::Text, 0.0, 0.0, 64.0, 24.0);
    let text_data = TextData {
        content: "Hello".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 16.0,
            color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    };
    txt.text = Some(text_data);
    doc.nodes.insert(txt.id.clone(), txt);

    let shape_budget = RequestMemoryBudget::new(16 * 1024);
    let shape_err = Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &assets, &cosmic, &icons)
        .render_node(
            &NodeId::new("txt"),
            &RasterOptions {
                budget: shape_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("16 KiB budget must reject cosmic text shaping");
    assert!(matches!(
        shape_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(shape_budget.current_bytes(), 0);

    let font_budget = RequestMemoryBudget::new(64 * 1024);
    assert!(INTER_FONT_TTF.len() > font_budget.limit_bytes());
    let font_err = Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &assets, &cosmic, &icons)
        .render_node(
            &NodeId::new("txt"),
            &RasterOptions {
                budget: font_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("64 KiB budget must pass shaping and reject font face allocation");
    assert!(matches!(
        font_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert!(font_budget.peak_bytes() > 64 * 24 * 4);
    assert!(font_budget.peak_bytes() < INTER_FONT_TTF.len());
    assert_eq!(font_budget.current_bytes(), 0);

    let default_budget = RequestMemoryBudget::default();
    let out = Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &assets, &cosmic, &icons)
        .render_node(
            &NodeId::new("txt"),
            &RasterOptions {
                budget: default_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect("render text with cosmic shaper");
    let count_red_in_x = |img: &RgbaImage, x_min: u32, x_max: u32| -> usize {
        let mut count = 0;
        for y in 0..img.height {
            for x in x_min.min(img.width)..x_max.min(img.width) {
                let px = pixel_at(img, x, y);
                if px[0] > 180 && px[3] > 100 {
                    count += 1;
                }
            }
        }
        count
    };
    assert!(count_red_in_x(&out.image, 0, out.image.width) > 10);
    let reserved = out.image.budget_guard.reserved_bytes() + out.budget_guard.reserved_bytes();
    assert!(reserved > 0);
    assert_eq!(default_budget.current_bytes(), reserved);
    drop(out);
    assert_eq!(default_budget.current_bytes(), 0);

    let mut prep_doc = AkDesignDocument::default();
    let mut prep_txt = make_node("prep-txt", NodeKind::Text, 0.0, 0.0, 120.0, 32.0);
    let prep_text_data = TextData {
        content: "AgM".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 16.0,
            color: Some(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    };
    let mut shifted = cosmic
        .shape_text(&prep_text_data, Some(120.0), Some(32.0))
        .expect("shape prepared baseline");
    for run in &mut shifted.runs {
        for g in &mut run.glyphs {
            g.x += 50.0;
        }
    }
    let face_id = shifted.runs[0].face_id.clone();
    let face_data = cosmic.font_face(&face_id).expect("resolve Inter face data");
    prep_txt.text = Some(prep_text_data);
    prep_doc.nodes.insert(prep_txt.id.clone(), prep_txt);

    let mut prepared = PreparedRenderData::default();
    prepared.geometries.insert(
        OccurrenceId::new("prep-txt"),
        CompiledGeometry {
            node_id: OccurrenceId::new("prep-txt"),
            layout: LayoutBox {
                width: 120.0,
                height: 32.0,
                ..LayoutBox::default()
            },
            derived_text: Some(shifted),
        },
    );
    prepared.font_faces.insert(face_id, face_data);

    let out_prepared =
        Rasterizer::new_with_cosmic_shaper(&prep_doc, &resolved, &assets, &cosmic, &icons)
            .with_prepared(&prepared)
            .render_node(&NodeId::new("prep-txt"), &RasterOptions::default())
            .expect("render valid prepared text");
    assert_eq!(count_red_in_x(&out_prepared.image, 0, 40), 0);
    assert!(count_red_in_x(&out_prepared.image, 45, 120) > 10);

    let mut resized_resolved = ResolvedView::default();
    resized_resolved.layout.insert(
        OccurrenceId::new("prep-txt"),
        LayoutBox {
            width: 90.0,
            height: 32.0,
            ..LayoutBox::default()
        },
    );
    let out_resized =
        Rasterizer::new_with_cosmic_shaper(&prep_doc, &resized_resolved, &assets, &cosmic, &icons)
            .with_prepared(&prepared)
            .render_node(&NodeId::new("prep-txt"), &RasterOptions::default())
            .expect("resized layout must ignore stale prepared glyphs");
    assert!(count_red_in_x(&out_resized.image, 0, 40) > 10);

    prepared.invalidated_nodes.insert(NodeId::new("prep-txt"));
    let out_invalidated =
        Rasterizer::new_with_cosmic_shaper(&prep_doc, &resolved, &assets, &cosmic, &icons)
            .with_prepared(&prepared)
            .render_node(&NodeId::new("prep-txt"), &RasterOptions::default())
            .expect("invalidated prepared text must reshape freshly");
    assert!(count_red_in_x(&out_invalidated.image, 0, 40) > 10);
}

#[test]
fn f44_progressive_jpeg_decode_reserves_codec_scratch() {
    const PROG_JPEG_64X64_B64: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wgARCABAAEADASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAT/xAAWAQEBAQAAAAAAAAAAAAAAAAAABQb/2gAMAwEAAhADEAAAAYxoogAAAAAAAAAAAAAAH//EABQQAQAAAAAAAAAAAAAAAAAAAGD/2gAIAQEAAQUCAf/EABQRAQAAAAAAAAAAAAAAAAAAAED/2gAIAQMBAT8BB//EABQRAQAAAAAAAAAAAAAAAAAAAED/2gAIAQIBAT8BB//EABQQAQAAAAAAAAAAAAAAAAAAAGD/2gAIAQEABj8CAf/EABQQAQAAAAAAAAAAAAAAAAAAAGD/2gAIAQEAAT8hAf/aAAwDAQACAAMAAAAQBBBBBBBBBBBBBBBB/8QAFBEBAAAAAAAAAAAAAAAAAAAAQP/aAAgBAwEBPxAH/8QAFBEBAAAAAAAAAAAAAAAAAAAAQP/aAAgBAgEBPxAH/8QAFBABAAAAAAAAAAAAAAAAAAAAYP/aAAgBAQABPxAB/9k=";
    let jpg_bytes = base64::engine::general_purpose::STANDARD
        .decode(PROG_JPEG_64X64_B64)
        .expect("decode progressive jpeg fixture");
    assert!(jpg_bytes.windows(2).any(|w| w == [0xFF, 0xC2]));

    let png_bytes = make_solid_png(64, 64, [20, 120, 240, 255]);
    let mut assets = MockAssets::new();
    assets.insert("prog-64", jpg_bytes.clone());
    assets.insert("png-64", png_bytes.clone());

    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let build_doc = |asset_hash: &str| {
        let mut doc = AkDesignDocument::default();
        let mut node = make_node("pic", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
        node.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: asset_hash.to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                rotation: 0.0,
            },
        });
        doc.nodes.insert(node.id.clone(), node);
        doc
    };

    let canvas_bytes = 16 * 16 * 4;
    let decoded_bytes = 64 * 64 * 4;

    let prog_doc = build_doc("prog-64");
    let tight_prog_budget =
        RequestMemoryBudget::new(canvas_bytes + jpg_bytes.len() + decoded_bytes + 1024);
    let err = Rasterizer::new(&prog_doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("pic"),
            &RasterOptions {
                budget: tight_prog_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("progressive JPEG without codec scratch headroom must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_prog_budget.current_bytes(), 0);

    let prog_total = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        64,
        64,
        jpg_bytes.len(),
    )
    .expect("progressive jpeg total estimate");
    let ok_prog_budget = RequestMemoryBudget::new(canvas_bytes + prog_total + 640 * 1024);
    let out = Rasterizer::new(&prog_doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("pic"),
            &RasterOptions {
                budget: ok_prog_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect("progressive JPEG with codec scratch budget must succeed");
    assert!(ok_prog_budget.peak_bytes() >= canvas_bytes + prog_total);
    let px = pixel_at(&out.image, 8, 8);
    assert!(px[2] > 180 && px[3] == 255);
    drop(out);
    assert_eq!(ok_prog_budget.current_bytes(), 0);

    let png_doc = build_doc("png-64");
    let tight_png_budget =
        RequestMemoryBudget::new(canvas_bytes + png_bytes.len() + decoded_bytes + 1024);
    let png_err = Rasterizer::new(&png_doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("pic"),
            &RasterOptions {
                budget: tight_png_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("PNG without codec scratch headroom must fail");
    assert!(matches!(
        png_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_png_budget.current_bytes(), 0);
}
