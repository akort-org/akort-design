use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fixtures::INTER_FONT_TTF;
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, CompiledGeometry, DiffOptions, Effect,
    EffectKind, FontFaceData, FontSpec, ImageScaleMode, LayoutBox, NodeId, NodeKind, OccurrenceId,
    PageMeta, Paint, PaintKind, PreparedRenderData, PropertyValue, ResolvedView, Stroke,
    StrokeAlign, TextData, TextStyle, UnknownPaintRaw,
};
use akort_design::raster::{
    RasterOptions, Rasterizer, RequestMemoryBudget, diff_rgba_with_bounds,
    diff_rgba_with_bounds_precharged, export_svg_with_budget,
};
use akort_design::traits::TextShaper;

use crate::common::{
    MEMORY_CEILING_BYTES, MockAssets, MockIcons, MockTextShaper, make_node, make_solid_png,
    pixel_at, solid_paint,
};

#[test]
fn f47_outputs_retain_budget_guards_and_precharged_diff_borrows_without_double_charge() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut rect = make_node("tile", NodeKind::Rectangle, 0.0, 0.0, 256.0, 256.0);
    rect.fills.push(solid_paint(0.9, 0.2, 0.1, 1.0));
    doc.nodes.insert(rect.id.clone(), rect);

    let budget = RequestMemoryBudget::new(1000 * 1024);
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("tile"),
            &RasterOptions {
                budget: budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect("render 256x256 tile");

    let img_reserved = out.image.budget_guard.reserved_bytes();
    let png_reserved = out.budget_guard.reserved_bytes();
    assert_eq!(img_reserved, 256 * 256 * 4);
    assert!(png_reserved >= out.png_bytes.len());
    let out_reserved = img_reserved + png_reserved;
    assert_eq!(budget.current_bytes(), out_reserved);

    let uncharged_err = diff_rgba_with_bounds(
        &out.image,
        &out.image,
        DiffOptions {
            include_diff_image: true,
            ..DiffOptions::default()
        },
        &budget,
    )
    .expect_err("double-charging live inputs plus diff output must exceed tight budget");
    assert!(matches!(
        uncharged_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(budget.current_bytes(), out_reserved);

    let (report, bounds) = diff_rgba_with_bounds_precharged(
        &out.image,
        &out.image,
        true,
        true,
        DiffOptions {
            include_diff_image: true,
            ..DiffOptions::default()
        },
        &budget,
    )
    .expect("precharged diff must borrow live input reservations without double-charging");
    assert_eq!(report.changed_pixels, 0);
    assert_eq!(bounds, None);
    let report_reserved = report.budget_guard.reserved_bytes();
    assert!(report_reserved > 0);
    assert_eq!(budget.current_bytes(), out_reserved + report_reserved);

    drop(report);
    assert_eq!(budget.current_bytes(), out_reserved);
    drop(out);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn f48_svg_export_budget_and_image_deduplication_and_boolean_budget() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("shared-img", make_solid_png(8, 8, [30, 140, 210, 255]));

    let mut doc = AkDesignDocument::default();
    let mut root_children = Vec::new();
    for i in 0..4_u32 {
        let id = format!("img-{i}");
        let mut rect = make_node(&id, NodeKind::Rectangle, (i * 20) as f32, 0.0, 16.0, 16.0);
        rect.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: "shared-img".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                rotation: 0.0,
            },
        });
        root_children.push(rect.id.clone());
        doc.nodes.insert(rect.id.clone(), rect);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page-svg-dedup"),
        name: "Dedup".to_owned(),
        background: None,
        background_token: None,
        root_children,
    });

    let budget = RequestMemoryBudget::default();
    let out = export_svg_with_budget(
        &doc,
        &NodeId::new("page-svg-dedup"),
        &resolved,
        &assets,
        &shaper,
        &icons,
        &budget,
    )
    .expect("deduplicated SVG export");

    let parsed = roxmltree::Document::parse(&out.svg).expect("valid SVG XML");
    assert_eq!(out.svg.matches("data:image/png;base64,").count(), 1);
    let defs_node = parsed
        .descendants()
        .find(|n| n.has_tag_name("defs"))
        .expect("defs block present");
    let embedded_images = defs_node
        .descendants()
        .filter(|n| n.has_tag_name("image"))
        .count();
    assert_eq!(embedded_images, 1);
    let use_refs = parsed
        .descendants()
        .filter(|n| {
            n.has_tag_name("use")
                && n.attribute("href")
                    .is_some_and(|href| href.starts_with("#img-asset-"))
        })
        .count();
    assert_eq!(use_refs, 4);

    let reserved = out.budget_guard.reserved_bytes();
    assert!(reserved >= out.svg.len());
    assert_eq!(budget.current_bytes(), reserved);
    drop(out);
    assert_eq!(budget.current_bytes(), 0);

    let tiny_budget = RequestMemoryBudget::new(128);
    let tiny_err = export_svg_with_budget(
        &doc,
        &NodeId::new("page-svg-dedup"),
        &resolved,
        &assets,
        &shaper,
        &icons,
        &tiny_budget,
    )
    .expect_err("128-byte budget must reject SVG export");
    assert!(matches!(
        tiny_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tiny_budget.current_bytes(), 0);

    let mut bool_doc = AkDesignDocument::default();
    let mut bool_node = make_node(
        "bool-tight",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        40.0,
        40.0,
    );
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    let mut a = make_node("ba", NodeKind::Rectangle, 0.0, 0.0, 24.0, 24.0);
    a.parent = Some(bool_node.id.clone());
    let mut b = make_node("bb", NodeKind::Rectangle, 12.0, 12.0, 24.0, 24.0);
    b.parent = Some(bool_node.id.clone());
    bool_node.children = vec![a.id.clone(), b.id.clone()];
    for n in [bool_node, a, b] {
        bool_doc.nodes.insert(n.id.clone(), n);
    }

    let bool_budget = RequestMemoryBudget::new(512);
    let bool_err = export_svg_with_budget(
        &bool_doc,
        &NodeId::new("bool-tight"),
        &resolved,
        &assets,
        &shaper,
        &icons,
        &bool_budget,
    )
    .expect_err("boolean SVG export under tight budget must fail cleanly");
    assert!(matches!(
        bool_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(bool_budget.current_bytes(), 0);
}

#[test]
fn f58_standalone_inside_stroked_line_and_blurred_overflowing_child_not_clipped() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut line_doc = AkDesignDocument::default();
    let mut line = make_node("hline", NodeKind::Line, 0.0, 0.0, 80.0, 0.0);
    line.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 8.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });
    line_doc.nodes.insert(line.id.clone(), line);

    let line_out = Rasterizer::new(&line_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("hline"), &RasterOptions::default())
        .expect("render standalone inside-stroked line");
    assert!(line_out.image.height >= 8);
    let painted_red = line_out
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 180 && px[3] > 180)
        .count();
    assert!(painted_red > 200);

    let mut blur_doc = AkDesignDocument::default();
    let mut frame = make_node("blur-frame", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
    frame.clips_content = false;
    frame.blend_mode = BlendMode::Normal;
    frame.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 6.0 },
        color_token: None,
    });
    let mut child = make_node(
        "overflow-child",
        NodeKind::Rectangle,
        60.0,
        10.0,
        20.0,
        20.0,
    );
    child.parent = Some(frame.id.clone());
    child.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    frame.children = vec![child.id.clone()];
    blur_doc.nodes.insert(frame.id.clone(), frame);
    blur_doc.nodes.insert(child.id.clone(), child);

    let blur_out = Rasterizer::new(&blur_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("blur-frame"), &RasterOptions::default())
        .expect("render unclipped blurred frame with overflowing child");
    assert!(blur_out.image.width >= 90);
    let child_right_canvas_x = blur_out.image.width - 6;
    let halo_pixels = (child_right_canvas_x..blur_out.image.width)
        .flat_map(|x| (0..blur_out.image.height).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let px = pixel_at(&blur_out.image, x, y);
            px[1] > 0 && px[3] > 0
        })
        .count();
    assert!(halo_pixels > 0);
}

#[test]
fn f61_multi_image_stack_decodes_on_demand_without_pinning_over_16mib() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("img-a", make_solid_png(512, 512, [240, 20, 20, 255]));
    assets.insert("img-b", make_solid_png(512, 512, [20, 20, 240, 255]));

    let mut doc = AkDesignDocument::default();
    let mut node = make_node("stack", NodeKind::Rectangle, 0.0, 0.0, 64.0, 64.0);
    node.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-a".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });
    node.fills.push(Paint {
        visible: true,
        opacity: 0.5,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-b".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    });
    doc.nodes.insert(node.id.clone(), node);

    // Fits canvas + 1 decoded 512x512 PNG (~2.08 MiB peak), but cannot pin both (~3.08 MiB).
    let tight_budget = RequestMemoryBudget::new(2600 * 1024);
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("stack"),
            &RasterOptions {
                budget: tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect("multi-image stack must evict prior decoded image on demand");
    let px = pixel_at(&out.image, 32, 32);
    assert!(px[0] > 100 && px[2] > 100 && px[3] == 255);
    assert!(tight_budget.peak_bytes() <= 2600 * 1024);
    drop(out);
    assert_eq!(tight_budget.current_bytes(), 0);
}

#[test]
fn f65_generic_shaper_and_prepared_fonts_share_request_budget() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut txt = make_node("txt-gen", NodeKind::Text, 0.0, 0.0, 32.0, 32.0);
    let text_data = TextData {
        content: "BudgetCheck".to_owned(),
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
    };
    let shaped = shaper
        .shape_text(&text_data, Some(32.0), Some(32.0))
        .expect("shape generic text");
    txt.text = Some(text_data);
    doc.nodes.insert(txt.id.clone(), txt);

    let shaped_tight_budget = RequestMemoryBudget::new(32 * 32 * 4 + 8);
    let shaped_err = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("txt-gen"),
            &RasterOptions {
                budget: shaped_tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("generic shaper output must be charged to request budget");
    assert!(matches!(
        shaped_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(shaped_tight_budget.current_bytes(), 0);

    let mut prepared = PreparedRenderData::default();
    prepared.geometries.insert(
        OccurrenceId::new("txt-gen"),
        CompiledGeometry {
            node_id: OccurrenceId::new("txt-gen"),
            layout: LayoutBox {
                width: 32.0,
                height: 32.0,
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
    assert!(prepared.budget_guard.is_empty());

    let prep_tight_budget = RequestMemoryBudget::new(16 * 1024);
    assert!(INTER_FONT_TTF.len() > prep_tight_budget.limit_bytes());
    let prep_err = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&prepared)
        .render_node(
            &NodeId::new("txt-gen"),
            &RasterOptions {
                budget: prep_tight_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect_err("unbudgeted prepared font faces must be charged to request budget");
    assert!(matches!(
        prep_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(prep_tight_budget.current_bytes(), 0);

    let ok_budget = RequestMemoryBudget::default();
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .with_prepared(&prepared)
        .render_node(
            &NodeId::new("txt-gen"),
            &RasterOptions {
                budget: ok_budget.clone(),
                ..RasterOptions::default()
            },
        )
        .expect("prepared render succeeds under sufficient budget");
    let live_reserved = out.image.budget_guard.reserved_bytes() + out.budget_guard.reserved_bytes();
    assert!(live_reserved > 0);
    assert_eq!(ok_budget.current_bytes(), live_reserved);
    drop(out);
    assert_eq!(ok_budget.current_bytes(), 0);
}

#[test]
fn f67_unsupported_paint_diagnostics_on_text_icon_and_video_poster_variants() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("poster-ok", make_solid_png(8, 8, [40, 200, 120, 255]));

    let mut doc = AkDesignDocument::default();
    let mut txt = make_node("txt-custom", NodeKind::Text, 0.0, 0.0, 80.0, 32.0);
    txt.text = Some(TextData {
        content: "Hi".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 16.0,
            color: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    txt.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Custom {
            kind: "MESH".to_owned(),
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::new())),
        },
    });

    let mut ico = make_node("ico-pattern", NodeKind::Icon, 0.0, 0.0, 24.0, 24.0);
    ico.icon_name = Some("check".to_owned());
    ico.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "tile".to_owned(),
                PropertyValue::String("dots".to_owned()),
            )]))),
        },
    });

    let mut vid_poster = make_node("vid-poster", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
    vid_poster.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Video {
            video_hash: "v1".to_owned(),
            poster_hash: Some("poster-ok".to_owned()),
        },
    });

    let mut vid_none = make_node("vid-none", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
    vid_none.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Video {
            video_hash: "v2".to_owned(),
            poster_hash: None,
        },
    });

    for n in [txt, ico, vid_poster, vid_none] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let txt_out = r
        .render_node(&NodeId::new("txt-custom"), &RasterOptions::default())
        .expect("render text with custom fill");
    assert!(txt_out.diagnostics.iter().any(|d| {
        d.code == "UnsupportedPaintDiagnostic" && d.node_id.as_deref() == Some("txt-custom")
    }));

    let ico_out = r
        .render_node(&NodeId::new("ico-pattern"), &RasterOptions::default())
        .expect("render icon with pattern fill");
    assert!(ico_out.diagnostics.iter().any(|d| {
        d.code == "UnsupportedPaintDiagnostic" && d.node_id.as_deref() == Some("ico-pattern")
    }));

    let vp_out = r
        .render_node(&NodeId::new("vid-poster"), &RasterOptions::default())
        .expect("render video with poster");
    let vn_out = r
        .render_node(&NodeId::new("vid-none"), &RasterOptions::default())
        .expect("render video without poster");

    let vp_msg = vp_out
        .diagnostics
        .iter()
        .find(|d| d.code == "UnsupportedPaintDiagnostic")
        .map(|d| d.message.as_str())
        .expect("video with poster must emit diagnostic");
    let vn_msg = vn_out
        .diagnostics
        .iter()
        .find(|d| d.code == "UnsupportedPaintDiagnostic")
        .map(|d| d.message.as_str())
        .expect("video without poster must emit diagnostic");
    assert_ne!(vp_msg, vn_msg);
    assert!(vp_msg.contains("poster fallback"));
    assert!(vn_msg.contains("no decodable poster"));
    assert_eq!(pixel_at(&vp_out.image, 8, 8), [40, 200, 120, 255]);
    assert_eq!(pixel_at(&vn_out.image, 8, 8)[3], 0);
}

#[test]
fn f72_small_passthrough_blur_on_2048_artboard_fits_64mib_budget() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut board = make_node("board-2k", NodeKind::Frame, 0.0, 0.0, 2048.0, 2048.0);
    board.is_artboard = true;
    board.clips_content = true;
    board.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut child = make_node("pt-blur", NodeKind::Rectangle, 200.0, 200.0, 80.0, 80.0);
    child.parent = Some(board.id.clone());
    child.blend_mode = BlendMode::PassThrough;
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    child.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 6.0 },
        color_token: None,
    });
    board.children = vec![child.id.clone()];
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(child.id.clone(), child);

    let opts = RasterOptions {
        budget: RequestMemoryBudget::new(MEMORY_CEILING_BYTES),
        ..RasterOptions::default()
    };
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("board-2k"), &opts)
        .expect("small passthrough blur on 2048x2048 artboard must fit 64 MiB budget");
    assert!(opts.budget.peak_bytes() <= MEMORY_CEILING_BYTES);

    let halo = pixel_at(&out.image, 198, 240);
    assert!(halo[0] > halo[1] && halo[1] < 250 && halo[2] < 250);
    assert_eq!(pixel_at(&out.image, 10, 10), [255, 255, 255, 255]);

    drop(out);
    assert_eq!(opts.budget.current_bytes(), 0);
}
