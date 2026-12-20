use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, CornerRadii, DiffOptions, Effect,
    EffectKind, EllipseArc, FontFaceData, FontSpec, GradientStop, ImageScaleMode, MaskKind, NodeId,
    NodeKind, NodeRecord, PageMeta, Paint, PaintKind, PositionedGlyph, ResolvedView, RgbaImage,
    ShapedGlyphRun, ShapedText, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights,
    TextData, TextDecoration, TextMetrics, TextRun, TextStyle, Transform2D, VectorData,
};
use akort_design::raster::{
    DefaultPixelComparator, DiffBounds, RasterOptions, Rasterizer, RequestMemoryBudget,
    diff_rgba_with_bounds, diff_rgba_with_budget, encode_rgba_png_deterministic, export_svg,
};
use akort_design::traits::{AssetLookup, IconResolver, PixelComparator, TextShaper};
use cosmic_text::skrifa::{FontRef, MetadataProvider, instance::LocationRef, instance::Size};

struct MockAssets {
    blobs: BTreeMap<String, Vec<u8>>,
}

impl MockAssets {
    fn new() -> Self {
        Self {
            blobs: BTreeMap::new(),
        }
    }

    fn insert(&mut self, hash: &str, bytes: Vec<u8>) {
        self.blobs.insert(hash.to_owned(), bytes);
    }
}

impl AssetLookup for MockAssets {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        self.blobs.get(hash).map(Vec::as_slice)
    }
}

struct MockIcons;

impl IconResolver for MockIcons {
    fn resolve_svg(&self, name: &str) -> Option<&'static str> {
        match name {
            "check" => Some(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/><path d="M8 12l3 3 5-6"/></svg>"#,
            ),
            _ => None,
        }
    }

    fn list_icons(&self) -> Vec<&'static str> {
        vec!["check"]
    }
}

fn build_two_face_ttc(font0: &[u8], font1: &[u8]) -> Vec<u8> {
    let header_len: usize = 20;
    let pad0 = (4 - (font0.len() % 4)) % 4;
    let offset0 = header_len;
    let offset1 = header_len + font0.len() + pad0;

    let mut out = Vec::with_capacity(offset1 + font1.len());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&2_u32.to_be_bytes());
    out.extend_from_slice(&(offset0 as u32).to_be_bytes());
    out.extend_from_slice(&(offset1 as u32).to_be_bytes());

    let append_adjusted = |dst: &mut Vec<u8>, src: &[u8], base: usize| {
        let start = dst.len();
        dst.extend_from_slice(src);
        let num_tables = u16::from_be_bytes([src[4], src[5]]) as usize;
        for i in 0..num_tables {
            let rec_off = start + 12 + i * 16 + 8;
            let orig = u32::from_be_bytes([
                dst[rec_off],
                dst[rec_off + 1],
                dst[rec_off + 2],
                dst[rec_off + 3],
            ]);
            let shifted = orig + (base as u32);
            dst[rec_off..rec_off + 4].copy_from_slice(&shifted.to_be_bytes());
        }
    };

    append_adjusted(&mut out, font0, offset0);
    out.resize(offset1, 0);
    append_adjusted(&mut out, font1, offset1);
    out
}

struct MockTextShaper {
    faces: BTreeMap<String, FontFaceData>,
}

impl MockTextShaper {
    fn new() -> Self {
        let ttc = build_two_face_ttc(INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF);
        let mut faces = BTreeMap::new();
        faces.insert(
            "inter#0".to_owned(),
            FontFaceData {
                face_id: "inter#0".to_owned(),
                family: "Inter".to_owned(),
                face_index: 0,
                bytes: INTER_FONT_TTF.to_vec(),
            },
        );
        faces.insert(
            "ttc-face0#0".to_owned(),
            FontFaceData {
                face_id: "ttc-face0#0".to_owned(),
                family: "TtcFace0".to_owned(),
                face_index: 0,
                bytes: ttc.clone(),
            },
        );
        faces.insert(
            "ttc-face1#1".to_owned(),
            FontFaceData {
                face_id: "ttc-face1#1".to_owned(),
                family: "TtcMono".to_owned(),
                face_index: 1,
                bytes: ttc,
            },
        );
        Self { faces }
    }

    fn pick_face(&self, family: &str) -> &FontFaceData {
        match family {
            "TtcMono" => &self.faces["ttc-face1#1"],
            "TtcFace0" => &self.faces["ttc-face0#0"],
            _ => &self.faces["inter#0"],
        }
    }
}

impl TextShaper for MockTextShaper {
    fn measure_text(
        &self,
        text: &TextData,
        max_width: Option<f32>,
        max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        Ok(self.shape_text(text, max_width, max_height)?.metrics)
    }

    fn shape_text(
        &self,
        text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        let face = self.pick_face(&text.default_style.font.family);
        let font = FontRef::from_index(&face.bytes, face.face_index)
            .map_err(|e| DesignError::Render(format!("mock font parse failed: {e}")))?;
        let font_size = text.default_style.font_size.max(8.0);
        let size = Size::new(font_size);
        let loc = LocationRef::default();
        let metrics = font.metrics(size, loc);
        let glyph_metrics = font.glyph_metrics(size, loc);
        let charmap = font.charmap();
        let baseline = metrics.ascent.max(font_size * 0.8);

        let mut cursor_x = 0.0_f32;
        let mut glyphs = Vec::new();
        for (byte_idx, ch) in text.content.char_indices() {
            let gid = charmap.map(ch).unwrap_or_default();
            let adv = glyph_metrics.advance_width(gid).unwrap_or(font_size * 0.55);
            glyphs.push(PositionedGlyph {
                glyph_id: gid.to_u32() as u16,
                x: cursor_x,
                y: baseline,
                x_advance: adv,
                cluster: byte_idx as u32,
            });
            cursor_x += adv;
        }

        let line_h = (metrics.ascent - metrics.descent + metrics.leading).max(font_size * 1.2);
        Ok(ShapedText {
            metrics: TextMetrics {
                width: cursor_x,
                height: line_h,
                baseline,
                line_count: 1,
            },
            runs: vec![ShapedGlyphRun {
                font_family: face.family.clone(),
                font_weight: text.default_style.font.weight,
                font_italic: text.default_style.font.italic,
                font_size,
                face_id: face.face_id.clone(),
                face_index: face.face_index,
                line_y: baseline,
                text: text.content.clone(),
                x: 0.0,
                width: cursor_x,
                glyphs,
            }],
            truncated: false,
        })
    }

    fn font_face(&self, face_id: &str) -> Option<FontFaceData> {
        self.faces.get(face_id).cloned()
    }

    fn available_fonts(&self) -> Vec<String> {
        vec![
            "Inter".to_owned(),
            "TtcFace0".to_owned(),
            "TtcMono".to_owned(),
        ]
    }
}

fn solid_paint(r: f32, g: f32, b: f32, a: f32) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, a),
            token_ref: None,
        },
    }
}

fn make_node(id: &str, kind: NodeKind, x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
    let mut n = NodeRecord {
        id: NodeId::new(id),
        kind,
        name: id.to_owned(),
        width: w,
        height: h,
        ..NodeRecord::default()
    };
    n.transform.m02 = x;
    n.transform.m12 = y;
    n
}

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for _ in 0..(w as usize * h as usize) {
        pixels.extend_from_slice(&rgba);
    }
    let img = RgbaImage {
        width: w,
        height: h,
        pixels,
    };
    encode_rgba_png_deterministic(&img).expect("encode test png")
}

fn build_comprehensive_card_doc() -> (AkDesignDocument, MockAssets) {
    let mut doc = AkDesignDocument {
        name: "ComprehensiveCard".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    let mut assets = MockAssets::new();
    assets.insert("poster-1", make_solid_png(8, 8, [40, 180, 220, 255]));

    let mut card = make_node("card", NodeKind::Frame, 0.0, 0.0, 240.0, 180.0);
    card.corner_radii = CornerRadii {
        top_left: 16.0,
        top_right: 8.0,
        bottom_right: 20.0,
        bottom_left: 4.0,
    };
    card.corner_smoothing = 0.6;
    card.clips_content = true;
    card.fills.push(solid_paint(0.95, 0.96, 0.98, 1.0));
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.25),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 6.0,
            spread: 1.0,
            show_shadow_behind_node: false,
        },
    });
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(1.0, 1.0, 1.0, 0.4),
            offset_x: 0.0,
            offset_y: 2.0,
            radius: 3.0,
            spread: 0.0,
        },
    });

    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(0.95, 0.2, 0.3, 1.0),
            token_ref: None,
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.15, 0.45, 0.95, 1.0),
            token_ref: None,
        },
    ];

    let mut grad_linear = make_node("grad-linear", NodeKind::Rectangle, 8.0, 8.0, 48.0, 32.0);
    grad_linear.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
    });
    grad_linear.strokes.push(Stroke {
        paint: solid_paint(0.1, 0.1, 0.1, 1.0),
        weight: 2.0,
        align: StrokeAlign::Inside,
        cap: StrokeCap::Round,
        join: StrokeJoin::Round,
        miter_limit: 4.0,
        dash_pattern: vec![4.0, 2.0],
    });

    let mut grad_radial = make_node("grad-radial", NodeKind::Rectangle, 62.0, 8.0, 48.0, 32.0);
    grad_radial.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientRadial {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
    });
    grad_radial.strokes.push(Stroke {
        paint: solid_paint(0.0, 0.5, 0.2, 1.0),
        weight: 2.0,
        align: StrokeAlign::Center,
        ..Stroke::default()
    });

    let mut grad_angular = make_node("grad-angular", NodeKind::Rectangle, 116.0, 8.0, 48.0, 32.0);
    grad_angular.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientAngular {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
    });
    grad_angular.strokes.push(Stroke {
        paint: solid_paint(0.8, 0.3, 0.0, 1.0),
        weight: 2.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });

    let mut grad_diamond = make_node("grad-diamond", NodeKind::Rectangle, 170.0, 8.0, 48.0, 32.0);
    grad_diamond.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientDiamond {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
    });
    grad_diamond.stroke_weights = Some(StrokeWeights {
        top: 3.0,
        right: 1.0,
        bottom: 2.0,
        left: 1.0,
    });
    grad_diamond.strokes.push(Stroke {
        paint: solid_paint(0.2, 0.2, 0.8, 1.0),
        weight: 1.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });

    let mut mask_group = make_node("mask-group", NodeKind::Group, 8.0, 48.0, 48.0, 48.0);
    mask_group.blend_mode = BlendMode::PassThrough;
    let mut mask_circle = make_node("mask-circle", NodeKind::Ellipse, 0.0, 0.0, 48.0, 48.0);
    mask_circle.is_mask = true;
    mask_circle.mask_kind = Some(MaskKind::Vector);
    mask_circle.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut masked_rect = make_node("masked-rect", NodeKind::Rectangle, 0.0, 0.0, 48.0, 48.0);
    masked_rect.fills.push(solid_paint(0.2, 0.7, 0.4, 1.0));
    mask_group.children = vec![mask_circle.id.clone(), masked_rect.id.clone()];

    let mut star = make_node("star", NodeKind::Star, 64.0, 48.0, 40.0, 40.0);
    star.polygon_sides = Some(5);
    star.star_inner_radius = Some(0.45);
    star.fills.push(solid_paint(0.95, 0.75, 0.1, 1.0));
    star.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 2.0 },
    });

    let mut donut = make_node("donut", NodeKind::Ellipse, 112.0, 48.0, 40.0, 40.0);
    donut.ellipse_arc = Some(EllipseArc {
        start_angle: 0.0,
        end_angle: 4.71,
        inner_radius: 0.45,
    });
    donut.fills.push(solid_paint(0.5, 0.2, 0.8, 1.0));

    let mut icon = make_node("icon-check", NodeKind::Icon, 160.0, 52.0, 24.0, 24.0);
    icon.icon_name = Some("check".to_owned());
    icon.fills.push(solid_paint(0.1, 0.55, 0.25, 1.0));

    let mut vector_node = make_node("vec", NodeKind::Vector, 192.0, 48.0, 36.0, 36.0);
    vector_node.vector = Some(VectorData {
        winding_rule: Some("evenodd".to_owned()),
        path_commands: vec!["M 4 30 L 18 4 L 32 30 Z".to_owned()],
        ..VectorData::default()
    });
    vector_node.fills.push(solid_paint(0.9, 0.3, 0.6, 1.0));

    let mut bool_node = make_node(
        "bool-sub",
        NodeKind::BooleanOperation,
        8.0,
        102.0,
        48.0,
        32.0,
    );
    bool_node.boolean_op = Some(BooleanOp::Subtract);
    bool_node.fills.push(solid_paint(0.15, 0.35, 0.75, 1.0));
    let b_left = make_node("bool-a", NodeKind::Rectangle, 0.0, 0.0, 36.0, 32.0);
    let b_right = make_node("bool-b", NodeKind::Ellipse, 16.0, 4.0, 24.0, 24.0);
    bool_node.children = vec![b_left.id.clone(), b_right.id.clone()];

    let mut text_node = make_node("title-text", NodeKind::Text, 64.0, 102.0, 160.0, 28.0);
    text_node.text = Some(TextData {
        content: "Akort Design".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "TtcMono".to_owned(),
                style: "Regular".to_owned(),
                weight: 500,
                italic: false,
            },
            font_size: 16.0,
            color: Some(ColorRgba::new(0.1, 0.12, 0.18, 1.0)),
            decoration: TextDecoration::Underline,
            ..TextStyle::default()
        },
        runs: vec![TextRun {
            start: 6,
            end: 12,
            style: TextStyle {
                color: Some(ColorRgba::new(0.85, 0.15, 0.25, 1.0)),
                decoration: TextDecoration::Strikethrough,
                ..TextStyle::default()
            },
        }],
        ..TextData::default()
    });

    let mut diag_node = make_node(
        "diag-text-path",
        NodeKind::TextPath,
        64.0,
        134.0,
        140.0,
        24.0,
    );
    diag_node.text = Some(TextData {
        content: "Curved".to_owned(),
        default_style: TextStyle {
            font_size: 12.0,
            color: Some(ColorRgba::new(0.2, 0.2, 0.2, 1.0)),
            ..TextStyle::default()
        },
        ..TextData::default()
    });
    diag_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: serde_json::json!({ "density": 0.4 }),
        },
    });

    let mut unsupported_paints = make_node(
        "unsupported-paints",
        NodeKind::Rectangle,
        8.0,
        142.0,
        40.0,
        28.0,
    );
    unsupported_paints.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Pattern {
            raw: serde_json::json!({ "tile": "dots" }),
        },
    });
    unsupported_paints.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Video {
            video_hash: "vid-1".to_owned(),
            poster_hash: Some("poster-1".to_owned()),
        },
    });

    card.children = vec![
        grad_linear.id.clone(),
        grad_radial.id.clone(),
        grad_angular.id.clone(),
        grad_diamond.id.clone(),
        mask_group.id.clone(),
        star.id.clone(),
        donut.id.clone(),
        icon.id.clone(),
        vector_node.id.clone(),
        bool_node.id.clone(),
        text_node.id.clone(),
        diag_node.id.clone(),
        unsupported_paints.id.clone(),
    ];

    for node in [
        card,
        grad_linear,
        grad_radial,
        grad_angular,
        grad_diamond,
        mask_group,
        mask_circle,
        masked_rect,
        star,
        donut,
        icon,
        vector_node,
        bool_node,
        b_left,
        b_right,
        text_node,
        diag_node,
        unsupported_paints,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page-1"),
        name: "Page 1".to_owned(),
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        root_children: vec![NodeId::new("card")],
    });
    (doc, assets)
}

#[test]
fn deterministic_png_sha256_comprehensive_scene() {
    let (doc, assets) = build_comprehensive_card_doc();
    let resolved = ResolvedView::default();
    let shaper = MockTextShaper::new();
    let icons = MockIcons;

    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let opts = RasterOptions::default();

    let out1 = rasterizer
        .render_node(&NodeId::new("card"), &opts)
        .expect("first render");
    let out2 = rasterizer
        .render_node(&NodeId::new("card"), &opts)
        .expect("second render");

    assert_eq!(out1.image.width, 240);
    assert_eq!(out1.image.height, 180);
    assert_eq!(out1.png_bytes, out2.png_bytes);
    assert_eq!(out1.png_sha256, out2.png_sha256);
    assert!(out1.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(opts.budget.current_bytes(), 0);

    let codes: Vec<&str> = out1.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"TextPathFallback"));
    assert!(codes.contains(&"UnsupportedEffectDiagnostic"));
    assert!(codes.contains(&"UnsupportedPaintDiagnostic"));
}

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
fn linear_burn_and_linear_dodge_exact_blending() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_blend = |mode: BlendMode| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 16.0, 16.0);
        root.fills.push(solid_paint(0.5, 0.5, 0.5, 1.0));
        let mut overlay = make_node("ov", NodeKind::Rectangle, 0.0, 0.0, 16.0, 16.0);
        overlay.blend_mode = mode;
        overlay.fills.push(solid_paint(0.6, 0.4, 0.2, 1.0));
        root.children = vec![overlay.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(overlay.id.clone(), overlay);

        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        r.render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("blend render")
    };

    let burn = render_blend(BlendMode::LinearBurn);
    let idx = (8 * 16 + 8) * 4;
    let burn_px = &burn.image.pixels[idx..idx + 4];
    assert!((i32::from(burn_px[0]) - 26).abs() <= 2);
    assert!(burn_px[1] <= 1);
    assert!(burn_px[2] <= 1);
    assert_eq!(burn_px[3], 255);

    let dodge = render_blend(BlendMode::LinearDodge);
    let dodge_px = &dodge.image.pixels[idx..idx + 4];
    assert_eq!(dodge_px[0], 255);
    assert!((i32::from(dodge_px[1]) - 230).abs() <= 2);
    assert!((i32::from(dodge_px[2]) - 179).abs() <= 2);
    assert_eq!(dodge_px[3], 255);
}

#[test]
fn background_blur_blurs_backdrop_under_node() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
    let mut left = make_node("left", NodeKind::Rectangle, 0.0, 0.0, 20.0, 40.0);
    left.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    let mut right = make_node("right", NodeKind::Rectangle, 20.0, 0.0, 20.0, 40.0);
    right.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

    let mut glass = make_node("glass", NodeKind::Rectangle, 10.0, 10.0, 20.0, 20.0);
    glass.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 8.0 },
    });
    glass.fills.push(solid_paint(1.0, 1.0, 1.0, 0.1));

    root.children = vec![left.id.clone(), right.id.clone(), glass.id.clone()];
    for n in [root, left, right, glass] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("bg blur render");

    let seam_outside = (2 * 40 + 19) * 4;
    assert_eq!(out.image.pixels[seam_outside], 255);
    assert_eq!(out.image.pixels[seam_outside + 2], 0);

    let seam_inside = (20 * 40 + 19) * 4;
    assert!(out.image.pixels[seam_inside] > 40);
    assert!(out.image.pixels[seam_inside + 2] > 40);
}

#[test]
fn deterministic_svg_export_is_valid_xml_with_sorted_attrs() {
    let (doc, _assets) = build_comprehensive_card_doc();
    let resolved = ResolvedView::default();
    let shaper = MockTextShaper::new();
    let icons = MockIcons;

    let svg1 = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
        .expect("first svg export");
    let svg2 = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
        .expect("second svg export");

    assert_eq!(svg1, svg2);
    assert!(svg1.starts_with(
        r#"<svg height="180" viewBox="0 0 240 180" width="240" xmlns="http://www.w3.org/2000/svg">"#
    ));
    assert!(svg1.contains("<defs>"));
    assert!(svg1.contains("<linearGradient"));
    assert!(svg1.contains("<text "));
    assert!(svg1.contains("<tspan "));
    assert!(svg1.contains(r#"data-icon="check""#));

    roxmltree::Document::parse(&svg1).expect("exported SVG must be well-formed XML");
}

#[test]
fn pixel_diff_exact_zero_tolerance_catches_1lsb_alpha() {
    let w = 16;
    let h = 16;
    let base = vec![120_u8; (w * h * 4) as usize];
    let a = RgbaImage {
        width: w,
        height: h,
        pixels: base.clone(),
    };
    let mut b_pixels = base;
    let target_idx = ((3 * w + 4) * 4) as usize;
    b_pixels[target_idx + 3] = 119;
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_pixels,
    };

    let cmp = DefaultPixelComparator;
    let identical = cmp
        .diff_rgba(
            &a,
            &a,
            DiffOptions {
                threshold: 0.0,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("identical diff");
    assert_eq!(identical.changed_pixels, 0);
    assert_eq!(identical.ssim, 1.0);

    let budget = RequestMemoryBudget::default();
    let (report, bounds) = diff_rgba_with_bounds(
        &a,
        &b,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: true,
        },
        &budget,
    )
    .expect("exact diff");

    assert_eq!(report.changed_pixels, 1);
    assert_eq!(
        bounds,
        Some(DiffBounds {
            min_x: 4,
            min_y: 3,
            max_x: 4,
            max_y: 3,
        })
    );
    let diff_png = report.diff_png.expect("diff png present");
    assert!(diff_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn pixel_diff_perceptual_yiq_aa_and_ssim() {
    let w = 16_u32;
    let h = 16_u32;
    let mut a_px = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let val = if x < 7 {
                0_u8
            } else if x == 7 {
                120_u8
            } else {
                255_u8
            };
            a_px[idx..idx + 4].copy_from_slice(&[val, val, val, 255]);
        }
    }
    let mut b_px = a_px.clone();
    let aa_idx = ((8 * w + 7) * 4) as usize;
    b_px[aa_idx..aa_idx + 4].copy_from_slice(&[200, 200, 200, 255]);

    let a = RgbaImage {
        width: w,
        height: h,
        pixels: a_px,
    };
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_px,
    };

    let cmp = DefaultPixelComparator;
    let with_aa_ignored = cmp
        .diff_rgba(
            &a,
            &b,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: true,
                include_diff_image: true,
            },
        )
        .expect("aa ignored diff");
    assert_eq!(with_aa_ignored.changed_pixels, 0);
    assert!(with_aa_ignored.ssim > 0.95);

    let without_aa_ignored = cmp
        .diff_rgba(
            &a,
            &b,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("aa not ignored diff");
    assert_eq!(without_aa_ignored.changed_pixels, 1);

    let black_5x5 = RgbaImage {
        width: 5,
        height: 5,
        pixels: [0_u8, 0, 0, 255].repeat(25),
    };
    let white_5x5 = RgbaImage {
        width: 5,
        height: 5,
        pixels: [255_u8, 255, 255, 255].repeat(25),
    };
    let inv_report = cmp
        .diff_rgba(
            &black_5x5,
            &white_5x5,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("small image ssim");
    assert_eq!(inv_report.changed_pixels, 25);
    assert!(inv_report.ssim < 0.5);
}

#[test]
fn budget_rejects_oversized_render_surface_before_alloc() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let big = make_node("big", NodeKind::Frame, 0.0, 0.0, 3000.0, 2000.0);
    doc.nodes.insert(big.id.clone(), big);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let err = r
        .render_node(&NodeId::new("big"), &RasterOptions::default())
        .expect_err("surface > MAX_RENDER_PIXELS must fail");
    assert!(matches!(err, DesignError::LimitExceeded { .. }));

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
            limit: "decoded_image_buffer",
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
    assert!(INTER_FONT_TTF.len() > tight_budget.max_bytes());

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
            limit: "retained_font_face_bytes",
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
            limit: "pixel_diff_output_buffer",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
}
