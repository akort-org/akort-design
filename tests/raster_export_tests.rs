use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, CompiledGeometry, CornerRadii,
    DerivedTextSnapshot, DiffOptions, Effect, EffectKind, EllipseArc, FontFaceData, FontSpec,
    GradientStop, ImageScaleMode, LayoutBox, MaskKind, NodeId, NodeKind, NodeRecord, OccurrenceId,
    PageMeta, Paint, PaintKind, PositionedGlyph, PreparedRenderData, PreservedFigData, RawBlobRef,
    ResolvedView, RgbaImage, ShapedGlyphRun, ShapedText, SharedStyle, SharedStyleKind, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, TextData, TextDecoration, TextMetrics,
    TextRun, TextStyle, ThemeOverlay, Transform2D, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue, VectorData, WireGuid,
};
use akort_design::raster::{
    ArtboardRender, DefaultPixelComparator, DiffBounds, RasterOptions, Rasterizer,
    RequestMemoryBudget, diff_rgba_with_bounds, diff_rgba_with_budget,
    encode_rgba_png_deterministic, export_svg, export_svg_with_assets,
};
use akort_design::scene::expand_scene;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{AssetLookup, IconResolver, PixelComparator, TextShaper};
use akort_design::variables::resolve_view_bindings;
use base64::Engine as _;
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
            budget_guard: akort_design::limits::ReservationHandle::default(),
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
        budget_guard: akort_design::limits::ReservationHandle::default(),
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
    card.is_artboard = true;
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
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let mut b_pixels = base;
    let target_idx = ((3 * w + 4) * 4) as usize;
    b_pixels[target_idx + 3] = 119;
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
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
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_px,
        budget_guard: akort_design::limits::ReservationHandle::default(),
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
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let white_5x5 = RgbaImage {
        width: 5,
        height: 5,
        pixels: [255_u8, 255, 255, 255].repeat(25),
        budget_guard: akort_design::limits::ReservationHandle::default(),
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
    let budget = RequestMemoryBudget::default();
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
        root_children,
    });

    let tight_budget = RequestMemoryBudget::new(1024 * 1024);
    let opts = RasterOptions {
        budget: tight_budget.clone(),
        ..RasterOptions::default()
    };
    let rasterizer = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);

    let mut streamed: Vec<(NodeId, u32, u32)> = Vec::new();
    rasterizer
        .render_artboards_streaming(&NodeId::new("page-stream"), &opts, |ab: ArtboardRender| {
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
fn standalone_rotated_and_stroked_node_not_clipped_and_zero_layout_preserved() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut rect = make_node("rot-rect", NodeKind::Rectangle, 50.0, 80.0, 40.0, 20.0);
    rect.rotation = 45.0;
    rect.fills.push(solid_paint(0.1, 0.6, 0.9, 1.0));
    rect.strokes.push(Stroke {
        paint: solid_paint(0.9, 0.2, 0.1, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    doc.nodes.insert(rect.id.clone(), rect);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("rot-rect"), &RasterOptions::default())
        .expect("render standalone rotated stroked node");
    assert!(out.image.width > 48);
    assert!(out.image.height > 48);

    let center_idx =
        (((out.image.height / 2) * out.image.width + (out.image.width / 2)) * 4) as usize;
    assert_eq!(out.image.pixels[center_idx + 3], 255);

    let svg = export_svg(&doc, &NodeId::new("rot-rect"), &resolved, &shaper, &icons)
        .expect("export standalone rotated stroked svg");
    let xml = roxmltree::Document::parse(&svg).expect("valid svg xml");
    let svg_el = xml.root_element();
    let svg_w: f32 = svg_el.attribute("width").unwrap().parse().unwrap();
    let svg_h: f32 = svg_el.attribute("height").unwrap().parse().unwrap();
    assert!(svg_w > 48.0);
    assert!(svg_h > 48.0);

    let mut zero_doc = AkDesignDocument::default();
    let mut host = make_node("host", NodeKind::Frame, 0.0, 0.0, 64.0, 64.0);
    host.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut collapsed = make_node("collapsed", NodeKind::Rectangle, 10.0, 10.0, 40.0, 40.0);
    collapsed.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    host.children = vec![collapsed.id.clone()];
    zero_doc.nodes.insert(host.id.clone(), host);
    zero_doc.nodes.insert(collapsed.id.clone(), collapsed);

    let mut zero_resolved = ResolvedView::default();
    zero_resolved.layout.insert(
        OccurrenceId::new("host"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 64.0,
            height: 64.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 64.0,
            render_height: 64.0,
        },
    );
    zero_resolved.layout.insert(
        OccurrenceId::new("collapsed"),
        LayoutBox {
            x: 10.0,
            y: 10.0,
            width: 0.0,
            height: 0.0,
            render_x: 10.0,
            render_y: 10.0,
            render_width: 0.0,
            render_height: 0.0,
        },
    );

    let r_zero = Rasterizer::new(&zero_doc, &zero_resolved, &assets, &shaper, &icons);
    let zero_out = r_zero
        .render_node(&NodeId::new("host"), &RasterOptions::default())
        .expect("render host with zero-sized child");
    assert!(
        zero_out
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );
}

#[test]
fn page_honors_top_level_sibling_mask_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut mask_circle = make_node("top-mask", NodeKind::Ellipse, 0.0, 0.0, 40.0, 40.0);
    mask_circle.is_mask = true;
    mask_circle.mask_kind = Some(MaskKind::Vector);
    mask_circle.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut target_rect = make_node("top-rect", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
    target_rect.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    doc.pages.push(PageMeta {
        id: NodeId::new("page-mask"),
        name: "Masked Page".to_owned(),
        background: None,
        root_children: vec![mask_circle.id.clone(), target_rect.id.clone()],
    });
    doc.nodes.insert(mask_circle.id.clone(), mask_circle);
    doc.nodes.insert(target_rect.id.clone(), target_rect);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_page(&NodeId::new("page-mask"), &RasterOptions::default())
        .expect("render masked page");
    assert_eq!(out.image.width, 40);
    assert_eq!(out.image.height, 40);

    let center = ((20 * 40 + 20) * 4) as usize;
    assert_eq!(
        &out.image.pixels[center..center + 4],
        &[255_u8, 0, 0, 255][..]
    );
    assert_eq!(&out.image.pixels[0..4], &[0_u8, 0, 0, 0][..]);

    let svg = export_svg(&doc, &NodeId::new("page-mask"), &resolved, &shaper, &icons)
        .expect("export masked page svg");
    roxmltree::Document::parse(&svg).expect("masked page svg valid xml");
    usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("masked page svg valid usvg");
    assert!(svg.contains("<mask "));
    assert!(svg.contains(r#"mask="url(#mask-"#));
}

#[test]
fn polygon_and_star_reject_excessive_sides_before_alloc() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut poly = make_node("huge-poly", NodeKind::Polygon, 0.0, 0.0, 40.0, 40.0);
    poly.polygon_sides = Some(u32::MAX);
    poly.fills.push(solid_paint(0.2, 0.4, 0.8, 1.0));

    let mut star = make_node("huge-star", NodeKind::Star, 0.0, 0.0, 40.0, 40.0);
    star.polygon_sides = Some(u32::MAX);
    star.fills.push(solid_paint(0.8, 0.4, 0.2, 1.0));

    doc.nodes.insert(poly.id.clone(), poly);
    doc.nodes.insert(star.id.clone(), star);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    for id in ["huge-poly", "huge-star"] {
        let raster_err = r
            .render_node(&NodeId::new(id), &RasterOptions::default())
            .expect_err("excessive sides must fail in raster");
        assert!(matches!(
            raster_err,
            DesignError::LimitExceeded {
                limit: "MAX_POLYGON_SIDES",
                ..
            }
        ));
        let svg_err = export_svg(&doc, &NodeId::new(id), &resolved, &shaper, &icons)
            .expect_err("excessive sides must fail in svg");
        assert!(matches!(
            svg_err,
            DesignError::LimitExceeded {
                limit: "MAX_POLYGON_SIDES",
                ..
            }
        ));
    }
}

#[test]
fn pass_through_partial_opacity_blends_against_external_backdrop() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_with_mode = |group_mode: BlendMode| {
        let mut doc = AkDesignDocument::default();
        let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
        root.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

        let mut grp = make_node("grp", NodeKind::Group, 0.0, 0.0, 32.0, 32.0);
        grp.blend_mode = group_mode;
        grp.opacity = 0.5;

        let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
        child.blend_mode = BlendMode::Multiply;
        child.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

        grp.children = vec![child.id.clone()];
        root.children = vec![grp.id.clone()];
        doc.nodes.insert(root.id.clone(), root);
        doc.nodes.insert(grp.id.clone(), grp);
        doc.nodes.insert(child.id.clone(), child);

        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        r.render_node(&NodeId::new("root"), &RasterOptions::default())
            .expect("render blend group")
    };

    let pt = render_with_mode(BlendMode::PassThrough);
    let iso = render_with_mode(BlendMode::Normal);
    let center = ((16 * 32 + 16) * 4) as usize;
    let pt_px = &pt.image.pixels[center..center + 4];
    let iso_px = &iso.image.pixels[center..center + 4];

    assert!((i32::from(pt_px[0]) - 128).abs() <= 2);
    assert!(pt_px[2] <= 2);
    assert_eq!(pt_px[3], 255);

    assert!(iso_px[2] >= 120);
    assert_ne!(pt_px, iso_px);
}

#[test]
fn image_scale_mode_fit_keeps_letterbox_bars_transparent() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("wide-red", make_solid_png(16, 4, [255, 0, 0, 255]));

    let mut doc = AkDesignDocument::default();
    let mut node = make_node("fit-box", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    node.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "wide-red".to_owned(),
            scale_mode: ImageScaleMode::Fit,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
    });
    doc.nodes.insert(node.id.clone(), node);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("fit-box"), &RasterOptions::default())
        .expect("render fit image");

    let center = ((16 * 32 + 16) * 4) as usize;
    assert_eq!(
        &out.image.pixels[center..center + 4],
        &[255_u8, 0, 0, 255][..]
    );

    let top_bar = ((2 * 32 + 16) * 4) as usize;
    let bottom_bar = ((29 * 32 + 16) * 4) as usize;
    assert_eq!(
        &out.image.pixels[top_bar..top_bar + 4],
        &[0_u8, 0, 0, 0][..]
    );
    assert_eq!(
        &out.image.pixels[bottom_bar..bottom_bar + 4],
        &[0_u8, 0, 0, 0][..]
    );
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
    preserved.blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "test-blob".to_owned(),
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(&blob),
        },
    );
    preserved.derived_text.insert(
        guid,
        DerivedTextSnapshot {
            raw_json: serde_json::json!({
                "glyphs": [{ "commandsBlob": 0 }]
            }),
            glyph_blobs: vec![0],
        },
    );

    let mut doc = AkDesignDocument {
        preserved: Some(preserved),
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
fn all_four_gradient_types_produce_distinct_pixel_output() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            token_ref: None,
        },
    ];
    let kinds = [
        PaintKind::GradientLinear {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
        PaintKind::GradientRadial {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
        PaintKind::GradientAngular {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
        PaintKind::GradientDiamond {
            stops,
            transform: Transform2D::identity(),
        },
    ];

    let mut hashes = Vec::new();
    for (idx, kind) in kinds.into_iter().enumerate() {
        let mut doc = AkDesignDocument::default();
        let mut rect = make_node("g", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
        rect.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind,
        });
        doc.nodes.insert(rect.id.clone(), rect);
        let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
        let out = r
            .render_node(&NodeId::new("g"), &RasterOptions::default())
            .expect("render gradient");
        assert!(
            !hashes.contains(&out.png_sha256),
            "gradient variant {idx} collided with an earlier gradient"
        );
        hashes.push(out.png_sha256);
    }
    assert_eq!(hashes.len(), 4);
}

#[test]
fn svg_export_renders_images_angular_diamond_and_booleans() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut assets = MockAssets::new();
    assets.insert("img-asset", make_solid_png(4, 4, [20, 160, 220, 255]));

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 240.0, 160.0);
    root.is_artboard = true;
    root.clips_content = true;

    let mut img_rect = make_node("img-rect", NodeKind::Rectangle, 8.0, 8.0, 32.0, 32.0);
    img_rect.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "img-asset".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
    });

    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(1.0, 0.2, 0.1, 1.0),
            token_ref: None,
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.1, 0.3, 1.0, 1.0),
            token_ref: None,
        },
    ];

    let mut angular = make_node("ang", NodeKind::Rectangle, 48.0, 8.0, 32.0, 32.0);
    angular.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientAngular {
            stops: stops.clone(),
            transform: Transform2D::identity(),
        },
    });

    let mut diamond = make_node("dia", NodeKind::Rectangle, 88.0, 8.0, 32.0, 32.0);
    diamond.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientDiamond {
            stops,
            transform: Transform2D::identity(),
        },
    });

    let mut add_bool = |id: &str, op: BooleanOp, x: f32, y: f32| -> NodeId {
        let mut bn = make_node(id, NodeKind::BooleanOperation, x, y, 40.0, 32.0);
        bn.boolean_op = Some(op);
        bn.fills.push(solid_paint(0.2, 0.5, 0.8, 1.0));
        let a_id = format!("{id}-a");
        let b_id = format!("{id}-b");
        let ca = make_node(&a_id, NodeKind::Rectangle, 0.0, 0.0, 28.0, 28.0);
        let cb = make_node(&b_id, NodeKind::Ellipse, 12.0, 4.0, 24.0, 24.0);
        bn.children = vec![ca.id.clone(), cb.id.clone()];
        let out_id = bn.id.clone();
        doc.nodes.insert(ca.id.clone(), ca);
        doc.nodes.insert(cb.id.clone(), cb);
        doc.nodes.insert(bn.id.clone(), bn);
        out_id
    };

    let b_sub = add_bool("b-sub", BooleanOp::Subtract, 8.0, 56.0);
    let b_int = add_bool("b-int", BooleanOp::Intersect, 56.0, 56.0);
    let b_exc = add_bool("b-exc", BooleanOp::Exclude, 104.0, 56.0);
    let b_uni = add_bool("b-uni", BooleanOp::Union, 152.0, 56.0);

    root.children = vec![
        img_rect.id.clone(),
        angular.id.clone(),
        diamond.id.clone(),
        b_sub,
        b_int,
        b_exc,
        b_uni,
    ];
    for n in [root, img_rect, angular, diamond] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let svg = export_svg_with_assets(
        &doc,
        &NodeId::new("root"),
        &resolved,
        &assets,
        &shaper,
        &icons,
    )
    .expect("export svg with assets");

    roxmltree::Document::parse(&svg).expect("valid XML");
    usvg::Tree::from_str(&svg, &usvg::Options::default()).expect("valid usvg tree");

    assert!(svg.contains("<image "));
    assert!(svg.contains(r#"href="data:image/png;base64,"#));
    assert!(svg.contains(r#"data-gradient-kind="angular""#));
    assert!(svg.contains(r#"data-gradient-kind="diamond""#));
    assert!(!svg.contains("<radialGradient"));
    assert!(svg.contains(r#"data-boolean-op="subtract""#));
    assert!(svg.contains("<mask "));
    assert!(svg.contains(r##"fill="#ffffff""##));
    assert!(svg.contains(r##"fill="#000000""##));
    assert!(svg.contains(r#"data-boolean-op="intersect""#));
    assert!(svg.contains("<clipPath "));
    assert!(svg.contains(r#"data-boolean-op="exclude""#));
    assert!(svg.contains(r#"data-boolean-op="union""#));
}

fn render_svg_to_rgba(svg: &str) -> RgbaImage {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("valid usvg tree");
    let size = tree.size().to_int_size();
    let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).expect("svg pixmap");
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    RgbaImage {
        width: pixmap.width(),
        height: pixmap.height(),
        pixels: pixmap.take_demultiplied(),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    }
}

fn pixel_at(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * img.width + x) * 4) as usize;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}

#[test]
fn standalone_child_of_rotated_parent_renders_inside_crop_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut parent = make_node("rot-parent", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    parent.rotation = 90.0;
    let mut child = make_node("rot-child", NodeKind::Rectangle, 10.0, 20.0, 40.0, 10.0);
    child.parent = Some(parent.id.clone());
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    parent.children = vec![child.id.clone()];
    doc.nodes.insert(parent.id.clone(), parent);
    doc.nodes.insert(child.id.clone(), child);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("rot-child"), &RasterOptions::default())
        .expect("render standalone child of rotated parent");
    assert_eq!(out.image.width, 10);
    assert_eq!(out.image.height, 40);
    assert_eq!(pixel_at(&out.image, 5, 20), [255, 0, 0, 255]);

    let svg = export_svg(&doc, &NodeId::new("rot-child"), &resolved, &shaper, &icons)
        .expect("export standalone child of rotated parent");
    let svg_img = render_svg_to_rgba(&svg);
    assert_eq!(svg_img.width, 10);
    assert_eq!(svg_img.height, 40);
    assert_eq!(pixel_at(&svg_img, 5, 20), [255, 0, 0, 255]);
}

#[test]
fn zero_sized_clipping_container_clips_children_to_empty() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut doc = AkDesignDocument::default();
    let mut host = make_node("host", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
    host.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut clip_box = make_node("clip-box", NodeKind::Frame, 0.0, 0.0, 30.0, 30.0);
    clip_box.parent = Some(host.id.clone());
    clip_box.clips_content = true;

    let mut leak = make_node("leak", NodeKind::Rectangle, 0.0, 0.0, 30.0, 30.0);
    leak.parent = Some(clip_box.id.clone());
    leak.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    clip_box.children = vec![leak.id.clone()];
    host.children = vec![clip_box.id.clone()];
    doc.nodes.insert(host.id.clone(), host);
    doc.nodes.insert(clip_box.id.clone(), clip_box);
    doc.nodes.insert(leak.id.clone(), leak);

    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("host"),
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
    resolved.layout.insert(
        OccurrenceId::new("clip-box"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 0.0,
            render_height: 0.0,
        },
    );
    resolved.layout.insert(
        OccurrenceId::new("leak"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
            render_x: 0.0,
            render_y: 0.0,
            render_width: 30.0,
            render_height: 30.0,
        },
    );

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("host"), &RasterOptions::default())
        .expect("render host with 0x0 clipping container");
    assert!(
        out.image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );

    let svg = export_svg(&doc, &NodeId::new("host"), &resolved, &shaper, &icons)
        .expect("export host svg");
    assert!(!svg.contains(r#"data-node-id="leak""#));
    let svg_img = render_svg_to_rgba(&svg);
    assert!(
        svg_img
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255_u8, 255, 255, 255])
    );
}

#[test]
fn sibling_masks_alpha_luminance_vector_match_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut alpha_doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut alpha_mask = make_node("amask", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    alpha_mask.is_mask = true;
    alpha_mask.mask_kind = Some(MaskKind::Alpha);
    alpha_mask.opacity = 0.5;
    alpha_mask.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut target = make_node("target", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    target.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    root.children = vec![alpha_mask.id.clone(), target.id.clone()];
    for n in [root, alpha_mask, target] {
        alpha_doc.nodes.insert(n.id.clone(), n);
    }
    let alpha_raster = Rasterizer::new(&alpha_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render alpha mask");
    let alpha_svg = render_svg_to_rgba(
        &export_svg(&alpha_doc, &NodeId::new("root"), &resolved, &shaper, &icons)
            .expect("export alpha mask svg"),
    );
    let ar = pixel_at(&alpha_raster.image, 16, 16);
    let asvg = pixel_at(&alpha_svg, 16, 16);
    assert!((i32::from(ar[3]) - 128).abs() <= 2);
    assert!((i32::from(asvg[3]) - 128).abs() <= 2);

    let mut lum_doc = AkDesignDocument::default();
    let mut lroot = make_node("lroot", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut lmask = make_node("lmask", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    lmask.is_mask = true;
    lmask.mask_kind = Some(MaskKind::Luminance);
    let mut lblack = make_node("lblack", NodeKind::Rectangle, 0.0, 0.0, 16.0, 32.0);
    lblack.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut lwhite = make_node("lwhite", NodeKind::Rectangle, 16.0, 0.0, 16.0, 32.0);
    lwhite.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    lmask.children = vec![lblack.id.clone(), lwhite.id.clone()];
    let mut ltarget = make_node("ltarget", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    ltarget.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    lroot.children = vec![lmask.id.clone(), ltarget.id.clone()];
    for n in [lroot, lmask, lblack, lwhite, ltarget] {
        lum_doc.nodes.insert(n.id.clone(), n);
    }
    let lum_raster = Rasterizer::new(&lum_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("lroot"), &RasterOptions::default())
        .expect("render luminance mask");
    let lum_svg = render_svg_to_rgba(
        &export_svg(&lum_doc, &NodeId::new("lroot"), &resolved, &shaper, &icons)
            .expect("export luminance mask svg"),
    );
    assert_eq!(pixel_at(&lum_raster.image, 8, 16)[3], 0);
    assert_eq!(pixel_at(&lum_raster.image, 24, 16), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&lum_svg, 8, 16)[3], 0);
    assert_eq!(pixel_at(&lum_svg, 24, 16), [0, 255, 0, 255]);

    let mut vec_doc = AkDesignDocument::default();
    let mut vroot = make_node("vroot", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    let mut vmask = make_node("vmask", NodeKind::Ellipse, 0.0, 0.0, 32.0, 32.0);
    vmask.is_mask = true;
    vmask.mask_kind = Some(MaskKind::Vector);
    let mut vtarget = make_node("vtarget", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    vtarget.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
    let mut zero_mask = make_node("zmask", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    zero_mask.is_mask = true;
    zero_mask.mask_kind = Some(MaskKind::Alpha);
    zero_mask.opacity = 0.0;
    zero_mask.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut hidden_after = make_node("after", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    hidden_after.fills.push(solid_paint(1.0, 1.0, 0.0, 1.0));
    vroot.children = vec![
        vmask.id.clone(),
        vtarget.id.clone(),
        zero_mask.id.clone(),
        hidden_after.id.clone(),
    ];
    for n in [vroot, vmask, vtarget, zero_mask, hidden_after] {
        vec_doc.nodes.insert(n.id.clone(), n);
    }
    let vec_raster = Rasterizer::new(&vec_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("vroot"), &RasterOptions::default())
        .expect("render vector + zero opacity mask");
    let vec_svg = render_svg_to_rgba(
        &export_svg(&vec_doc, &NodeId::new("vroot"), &resolved, &shaper, &icons)
            .expect("export vector + zero opacity mask svg"),
    );
    assert_eq!(pixel_at(&vec_raster.image, 16, 16), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&vec_raster.image, 0, 0)[3], 0);
    assert_eq!(pixel_at(&vec_svg, 16, 16), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&vec_svg, 0, 0)[3], 0);
}

#[test]
fn pass_through_layer_blur_blends_against_external_backdrop() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 32.0, 32.0);
    root.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));

    let mut grp = make_node("grp", NodeKind::Group, 0.0, 0.0, 32.0, 32.0);
    grp.blend_mode = BlendMode::PassThrough;
    grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
    });

    let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    child.blend_mode = BlendMode::Multiply;
    child.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));

    grp.children = vec![child.id.clone()];
    root.children = vec![grp.id.clone()];
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(grp.id.clone(), grp);
    doc.nodes.insert(child.id.clone(), child);

    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons);
    let out = r
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render pass-through layer blur");
    let center = pixel_at(&out.image, 16, 16);
    assert!(center[0] <= 5);
    assert!(center[1] <= 5);
    assert!(center[2] <= 5);
    assert_eq!(center[3], 255);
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
fn svg_boolean_ops_rendered_pixel_coverage_including_evenodd_and_nested() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let render_bool_svg = |op: BooleanOp| -> RgbaImage {
        let mut doc = AkDesignDocument::default();
        let mut bn = make_node("b", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
        bn.boolean_op = Some(op);
        bn.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        let a = make_node("a", NodeKind::Rectangle, 0.0, 0.0, 20.0, 30.0);
        let b = make_node("c", NodeKind::Rectangle, 10.0, 0.0, 20.0, 30.0);
        bn.children = vec![a.id.clone(), b.id.clone()];
        doc.nodes.insert(a.id.clone(), a);
        doc.nodes.insert(b.id.clone(), b);
        doc.nodes.insert(bn.id.clone(), bn);
        let svg = export_svg(&doc, &NodeId::new("b"), &resolved, &shaper, &icons)
            .expect("export boolean svg");
        render_svg_to_rgba(&svg)
    };

    let union_img = render_bool_svg(BooleanOp::Union);
    assert_eq!(pixel_at(&union_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&union_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&union_img, 25, 15)[3], 255);

    let sub_img = render_bool_svg(BooleanOp::Subtract);
    assert_eq!(pixel_at(&sub_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&sub_img, 15, 15)[3], 0);
    assert_eq!(pixel_at(&sub_img, 25, 15)[3], 0);

    let int_img = render_bool_svg(BooleanOp::Intersect);
    assert_eq!(pixel_at(&int_img, 5, 15)[3], 0);
    assert_eq!(pixel_at(&int_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&int_img, 25, 15)[3], 0);

    let mut excl_doc = AkDesignDocument::default();
    let mut excl = make_node("excl", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    excl.boolean_op = Some(BooleanOp::Exclude);
    excl.fills.push(solid_paint(0.0, 0.5, 1.0, 1.0));
    let mut ring = make_node("ring", NodeKind::Vector, 0.0, 0.0, 30.0, 30.0);
    ring.vector = Some(VectorData {
        winding_rule: Some("evenodd".to_owned()),
        path_commands: vec![
            "M 0 0 L 30 0 L 30 30 L 0 30 Z M 10 10 L 20 10 L 20 20 L 10 20 Z".to_owned(),
        ],
        ..VectorData::default()
    });
    let bar = make_node("bar", NodeKind::Rectangle, 12.0, 0.0, 6.0, 30.0);
    excl.children = vec![ring.id.clone(), bar.id.clone()];
    excl_doc.nodes.insert(ring.id.clone(), ring);
    excl_doc.nodes.insert(bar.id.clone(), bar);
    excl_doc.nodes.insert(excl.id.clone(), excl);

    let excl_svg = export_svg(&excl_doc, &NodeId::new("excl"), &resolved, &shaper, &icons)
        .expect("export exclude evenodd svg");
    let excl_img = render_svg_to_rgba(&excl_svg);
    assert_eq!(pixel_at(&excl_img, 5, 5)[3], 255);
    assert_eq!(pixel_at(&excl_img, 15, 5)[3], 0);
    assert_eq!(pixel_at(&excl_img, 15, 15)[3], 255);
    assert_eq!(pixel_at(&excl_img, 11, 15)[3], 0);

    let mut nested_doc = AkDesignDocument::default();
    let mut outer = make_node("outer", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    outer.boolean_op = Some(BooleanOp::Subtract);
    outer.fills.push(solid_paint(0.2, 0.8, 0.3, 1.0));

    let mut inner = make_node("inner", NodeKind::BooleanOperation, 0.0, 0.0, 30.0, 30.0);
    inner.boolean_op = Some(BooleanOp::Union);
    let na = make_node("na", NodeKind::Rectangle, 0.0, 0.0, 15.0, 30.0);
    let nb = make_node("nb", NodeKind::Rectangle, 15.0, 0.0, 15.0, 30.0);
    inner.children = vec![na.id.clone(), nb.id.clone()];

    let nc = make_node("nc", NodeKind::Rectangle, 10.0, 10.0, 10.0, 10.0);
    outer.children = vec![inner.id.clone(), nc.id.clone()];
    for n in [outer, inner, na, nb, nc] {
        nested_doc.nodes.insert(n.id.clone(), n);
    }
    let nested_svg = export_svg(
        &nested_doc,
        &NodeId::new("outer"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export nested boolean svg");
    let nested_img = render_svg_to_rgba(&nested_svg);
    assert_eq!(pixel_at(&nested_img, 5, 15)[3], 255);
    assert_eq!(pixel_at(&nested_img, 25, 15)[3], 255);
    assert_eq!(pixel_at(&nested_img, 15, 15)[3], 0);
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
fn standalone_nested_occurrence_honors_stored_world_transform_in_raster_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let mut doc = AkDesignDocument::default();
    let mut parent = make_node("parent", NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
    let mut child = make_node("child", NodeKind::Rectangle, 10.0, 20.0, 40.0, 20.0);
    child.parent = Some(parent.id.clone());
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    parent.children = vec![child.id.clone()];
    doc.nodes.insert(parent.id.clone(), parent);
    doc.nodes.insert(child.id.clone(), child);

    let mut resolved = ResolvedView::default();
    resolved.world_transforms.insert(
        OccurrenceId::new("parent/child"),
        Transform2D {
            m00: 0.0,
            m01: -2.0,
            m02: 200.0,
            m10: 2.0,
            m11: 0.0,
            m12: 50.0,
        },
    );

    let raster = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("child"), &RasterOptions::default())
        .expect("render nested standalone child with scaled/rotated world transform");
    assert_eq!(raster.image.width, 40);
    assert_eq!(raster.image.height, 80);
    assert_eq!(pixel_at(&raster.image, 20, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&raster.image, 10, 70), [255, 0, 0, 255]);

    let svg = export_svg(&doc, &NodeId::new("child"), &resolved, &shaper, &icons)
        .expect("export nested standalone child svg");
    let svg_img = render_svg_to_rgba(&svg);
    assert_eq!(svg_img.width, 40);
    assert_eq!(svg_img.height, 80);
    assert_eq!(pixel_at(&svg_img, 20, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&svg_img, 10, 70), [255, 0, 0, 255]);

    let mut page_doc = AkDesignDocument::default();
    let mut box_node = make_node("box", NodeKind::Rectangle, 0.0, 0.0, 20.0, 10.0);
    box_node.fills.push(solid_paint(0.0, 1.0, 0.0, 1.0));
    page_doc.nodes.insert(box_node.id.clone(), box_node);
    page_doc.pages.push(PageMeta {
        id: NodeId::new("page-wt"),
        name: "WT".to_owned(),
        background: None,
        root_children: vec![NodeId::new("box")],
    });
    let mut page_resolved = ResolvedView::default();
    page_resolved.world_transforms.insert(
        OccurrenceId::new("box"),
        Transform2D {
            m00: 0.0,
            m01: -2.0,
            m02: 100.0,
            m10: 2.0,
            m11: 0.0,
            m12: 30.0,
        },
    );
    let page_raster = Rasterizer::new(&page_doc, &page_resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("page-wt"), &RasterOptions::default())
        .expect("render page with stored root world transform");
    let page_svg_img = render_svg_to_rgba(
        &export_svg(
            &page_doc,
            &NodeId::new("page-wt"),
            &page_resolved,
            &shaper,
            &icons,
        )
        .expect("export page svg with stored root world transform"),
    );
    assert_eq!(page_raster.image.width, 20);
    assert_eq!(page_raster.image.height, 40);
    assert_eq!(pixel_at(&page_raster.image, 10, 20), [0, 255, 0, 255]);
    assert_eq!(page_svg_img.width, 20);
    assert_eq!(page_svg_img.height, 40);
    assert_eq!(pixel_at(&page_svg_img, 10, 20), [0, 255, 0, 255]);
}

#[test]
fn pass_through_blur_preserves_external_edge_and_scales_bg_blur_with_opacity() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut root = make_node("root", NodeKind::Frame, 0.0, 0.0, 48.0, 48.0);
    root.clips_content = true;
    let mut bg_left = make_node("bg-l", NodeKind::Rectangle, 0.0, 0.0, 24.0, 48.0);
    bg_left.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut bg_right = make_node("bg-r", NodeKind::Rectangle, 24.0, 0.0, 24.0, 48.0);
    bg_right.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));

    let mut grp = make_node("grp", NodeKind::Group, 2.0, 2.0, 10.0, 10.0);
    grp.blend_mode = BlendMode::PassThrough;
    grp.opacity = 0.5;
    grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 4.0 },
    });
    let mut child = make_node("child", NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
    child.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
    grp.children = vec![child.id.clone()];
    root.children = vec![bg_left.id.clone(), bg_right.id.clone(), grp.id.clone()];
    for n in [root, bg_left, bg_right, grp, child] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("root"), &RasterOptions::default())
        .expect("render pass-through layer blur beside hard edge");
    assert_eq!(pixel_at(&out.image, 23, 24), [0, 0, 0, 255]);
    assert_eq!(pixel_at(&out.image, 24, 24), [255, 255, 255, 255]);
    assert!(pixel_at(&out.image, 6, 6)[0] > 60);

    let mut white_mul_doc = AkDesignDocument::default();
    let mut wm_root = make_node("wm-root", NodeKind::Frame, 0.0, 0.0, 48.0, 48.0);
    wm_root.clips_content = true;
    let mut wm_left = make_node("wm-l", NodeKind::Rectangle, 0.0, 0.0, 24.0, 48.0);
    wm_left.fills.push(solid_paint(0.0, 0.0, 0.0, 1.0));
    let mut wm_right = make_node("wm-r", NodeKind::Rectangle, 24.0, 0.0, 24.0, 48.0);
    wm_right.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    let mut wm_grp = make_node("wm-grp", NodeKind::Group, 8.0, 8.0, 32.0, 32.0);
    wm_grp.blend_mode = BlendMode::PassThrough;
    wm_grp.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 8.0 },
    });
    let mut wm_child = make_node("wm-child", NodeKind::Rectangle, 0.0, 0.0, 32.0, 32.0);
    wm_child.blend_mode = BlendMode::Multiply;
    wm_child.fills.push(solid_paint(1.0, 1.0, 1.0, 1.0));
    wm_grp.children = vec![wm_child.id.clone()];
    wm_root.children = vec![wm_left.id.clone(), wm_right.id.clone(), wm_grp.id.clone()];
    for n in [wm_root, wm_left, wm_right, wm_grp, wm_child] {
        white_mul_doc.nodes.insert(n.id.clone(), n);
    }
    let wm_out = Rasterizer::new(&white_mul_doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("wm-root"), &RasterOptions::default())
        .expect("render white multiply child straddling hard edge");
    assert_eq!(pixel_at(&wm_out.image, 23, 24), [0, 0, 0, 255]);
    assert_eq!(pixel_at(&wm_out.image, 24, 24), [255, 255, 255, 255]);

    let render_bg_blur = |opacity: f32| -> RgbaImage {
        let mut bg_doc = AkDesignDocument::default();
        let mut r = make_node("r", NodeKind::Frame, 0.0, 0.0, 40.0, 40.0);
        let mut left = make_node("l", NodeKind::Rectangle, 0.0, 0.0, 20.0, 40.0);
        left.fills.push(solid_paint(1.0, 0.0, 0.0, 1.0));
        let mut right = make_node("ri", NodeKind::Rectangle, 20.0, 0.0, 20.0, 40.0);
        right.fills.push(solid_paint(0.0, 0.0, 1.0, 1.0));
        let mut glass = make_node("glass", NodeKind::Frame, 10.0, 10.0, 20.0, 20.0);
        glass.blend_mode = BlendMode::PassThrough;
        glass.opacity = opacity;
        glass.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::BackgroundBlur { radius: 8.0 },
        });
        r.children = vec![left.id.clone(), right.id.clone(), glass.id.clone()];
        for n in [r, left, right, glass] {
            bg_doc.nodes.insert(n.id.clone(), n);
        }
        Rasterizer::new(&bg_doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("r"), &RasterOptions::default())
            .expect("render background blur pass-through")
            .image
    };

    let full_blur = render_bg_blur(1.0);
    let low_blur = render_bg_blur(0.2);
    let blue_full = pixel_at(&full_blur, 19, 20)[2];
    let blue_low = pixel_at(&low_blur, 19, 20)[2];
    assert!(blue_full > 40);
    assert!(blue_low > 0);
    assert!(u16::from(blue_low) * 2 < u16::from(blue_full));
}

#[test]
fn svg_nested_right_exclude_stays_linear_bounded() {
    let shaper = MockTextShaper::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let levels = 12usize;
    let leaf = make_node(
        &format!("r-{levels}"),
        NodeKind::Rectangle,
        24.0,
        0.0,
        16.0,
        40.0,
    );
    let mut prev_id = leaf.id.clone();
    doc.nodes.insert(leaf.id.clone(), leaf);

    for i in (0..levels).rev() {
        let rect = make_node(
            &format!("r-{i}"),
            NodeKind::Rectangle,
            (i as f32) * 2.0,
            0.0,
            12.0,
            40.0,
        );
        let mut excl = make_node(
            &format!("e-{i}"),
            NodeKind::BooleanOperation,
            0.0,
            0.0,
            40.0,
            40.0,
        );
        excl.boolean_op = Some(BooleanOp::Exclude);
        if i == 0 {
            excl.fills.push(solid_paint(0.1, 0.5, 0.9, 1.0));
        }
        excl.children = vec![rect.id.clone(), prev_id];
        prev_id = excl.id.clone();
        doc.nodes.insert(rect.id.clone(), rect);
        doc.nodes.insert(excl.id.clone(), excl);
    }

    let svg = export_svg(&doc, &NodeId::new("e-0"), &resolved, &shaper, &icons)
        .expect("export 12-level right-nested exclude svg");
    let mask_count = svg.matches("<mask ").count();
    assert!(
        mask_count < 100,
        "expected linear mask count, got {mask_count}"
    );
    roxmltree::Document::parse(&svg).expect("valid XML");
    let rendered = render_svg_to_rgba(&svg);
    assert_eq!(rendered.width, 40);
    assert_eq!(rendered.height, 40);
    assert_eq!(pixel_at(&rendered, 0, 20)[3], 255);
    assert_eq!(pixel_at(&rendered, 2, 20)[3], 0);
    assert_eq!(pixel_at(&rendered, 4, 20)[3], 255);
    assert_eq!(pixel_at(&rendered, 38, 20)[3], 255);
}

#[test]
fn f75_mode_bindings_and_shared_styles_change_png_and_svg_colors() {
    let hex = |s: &str| ColorRgba::from_hex(s).expect("valid hex color");
    let color_var = |name: &str, light: &str, dark: &str| VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Color,
        values_by_mode: BTreeMap::from([
            ("light".to_owned(), VariableValue::Color(hex(light))),
            ("dark".to_owned(), VariableValue::Color(hex(dark))),
        ]),
        description: None,
    };

    let mut doc = AkDesignDocument {
        name: "ThemeCard".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    doc.collections.insert(
        "theme".to_owned(),
        VariableCollection {
            name: "theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![
                VariableMode {
                    id: "light".to_owned(),
                    name: "Light".to_owned(),
                },
                VariableMode {
                    id: "dark".to_owned(),
                    name: "Dark".to_owned(),
                },
            ],
            variables: BTreeMap::from([
                (
                    "surface".to_owned(),
                    color_var("surface", "#f8fafc", "#0f172a"),
                ),
                (
                    "stroke".to_owned(),
                    color_var("stroke", "#2563eb", "#f59e0b"),
                ),
                ("grad".to_owned(), color_var("grad", "#22c55e", "#ef4444")),
                ("text".to_owned(), color_var("text", "#111827", "#f9fafb")),
                (
                    "shared_text".to_owned(),
                    color_var("shared_text", "#0f766e", "#f472b6"),
                ),
            ]),
        },
    );

    let neutral = ColorRgba::new(0.5, 0.5, 0.5, 1.0);
    doc.styles.insert(
        "style.surface".to_owned(),
        SharedStyle {
            name: "Surface".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: neutral,
                    token_ref: Some("theme.surface".to_owned()),
                },
            }],
            text_style: None,
            effects: Vec::new(),
        },
    );
    doc.styles.insert(
        "style.shadow".to_owned(),
        SharedStyle {
            name: "Shadow".to_owned(),
            kind: SharedStyleKind::Effect,
            paints: Vec::new(),
            text_style: None,
            effects: vec![Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::DropShadow {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 0.35),
                    offset_x: 0.0,
                    offset_y: 4.0,
                    radius: 4.0,
                    spread: 0.0,
                    show_shadow_behind_node: false,
                },
            }],
        },
    );
    doc.styles.insert(
        "style.body".to_owned(),
        SharedStyle {
            name: "Body".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: "Regular".to_owned(),
                    weight: 500,
                    italic: false,
                },
                font_size: 14.0,
                color: Some(neutral),
                color_token: Some("theme.shared_text".to_owned()),
                ..TextStyle::default()
            }),
            effects: Vec::new(),
        },
    );

    let mut card = make_node("card", NodeKind::Frame, 0.0, 0.0, 120.0, 104.0);
    card.is_artboard = true;
    card.clips_content = true;

    let mut surface = make_node("surface", NodeKind::Rectangle, 8.0, 8.0, 48.0, 36.0);
    surface.parent = Some(card.id.clone());
    surface
        .style_refs
        .insert("fill".to_owned(), "style.surface".to_owned());
    surface
        .style_refs
        .insert("effect".to_owned(), "style.shadow".to_owned());
    surface.strokes.push(Stroke {
        paint: Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color: neutral,
                token_ref: Some("theme.stroke".to_owned()),
            },
        },
        weight: 4.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    });

    let mut grad = make_node("grad", NodeKind::Rectangle, 64.0, 8.0, 48.0, 36.0);
    grad.parent = Some(card.id.clone());
    grad.fills.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: neutral,
                    token_ref: Some("theme.grad".to_owned()),
                },
                GradientStop {
                    position: 1.0,
                    color: hex("#334155"),
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
        },
    });

    let mut label = make_node("label", NodeKind::Text, 8.0, 54.0, 104.0, 22.0);
    label.parent = Some(card.id.clone());
    label
        .style_refs
        .insert("text".to_owned(), "style.body".to_owned());
    label.text = Some(TextData {
        content: "Theme".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 500,
                italic: false,
            },
            font_size: 14.0,
            color: Some(neutral),
            color_token: None,
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    let mut direct_label = make_node("direct-label", NodeKind::Text, 8.0, 78.0, 104.0, 22.0);
    direct_label.parent = Some(card.id.clone());
    direct_label.text = Some(TextData {
        content: "Direct".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 500,
                italic: false,
            },
            font_size: 14.0,
            color: Some(neutral),
            color_token: Some("theme.text".to_owned()),
            ..TextStyle::default()
        },
        ..TextData::default()
    });

    card.children = vec![
        surface.id.clone(),
        grad.id.clone(),
        label.id.clone(),
        direct_label.id.clone(),
    ];
    for node in [card, surface, grad, label, direct_label] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages.push(PageMeta {
        id: NodeId::new("page-1"),
        name: "Page 1".to_owned(),
        background: None,
        root_children: vec![NodeId::new("card")],
    });

    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;

    let render_mode = |mode: &str| {
        let overlay = ThemeOverlay {
            active_modes: BTreeMap::from([("theme".to_owned(), mode.to_owned())]),
            ..ThemeOverlay::default()
        };
        let instances = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
        let (tokens, bindings) =
            resolve_view_bindings(&doc, &instances, Some(&overlay)).expect("resolve view bindings");
        let resolved = ResolvedView {
            active_modes: tokens.active_modes.clone(),
            tokens,
            bindings,
            instances,
            ..ResolvedView::default()
        };
        let raster = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("card"), &RasterOptions::default())
            .expect("render themed card png");
        let svg = export_svg(&doc, &NodeId::new("card"), &resolved, &shaper, &icons)
            .expect("export themed card svg");
        (raster, svg)
    };

    let (light_png, light_svg) = render_mode("light");
    let (dark_png, dark_svg) = render_mode("dark");

    assert_ne!(light_png.png_sha256, dark_png.png_sha256);

    let luma = |px: [u8; 4]| -> f32 {
        0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])
    };
    let light_surface = pixel_at(&light_png.image, 32, 26);
    let dark_surface = pixel_at(&dark_png.image, 32, 26);
    assert_eq!(light_surface[3], 255);
    assert_eq!(dark_surface[3], 255);
    assert!(
        luma(light_surface) > luma(dark_surface) + 150.0,
        "expected light surface ({light_surface:?}) much brighter than dark ({dark_surface:?})"
    );

    let light_stroke = pixel_at(&light_png.image, 32, 10);
    let dark_stroke = pixel_at(&dark_png.image, 32, 10);
    assert!(
        light_stroke[2] > light_stroke[0].saturating_add(100),
        "expected blue stroke in light mode, got {light_stroke:?}"
    );
    assert!(
        dark_stroke[0] > dark_stroke[2].saturating_add(100),
        "expected amber stroke in dark mode, got {dark_stroke:?}"
    );

    let light_grad = pixel_at(&light_png.image, 66, 26);
    let dark_grad = pixel_at(&dark_png.image, 66, 26);
    assert!(
        light_grad[1] > light_grad[0].saturating_add(80),
        "expected green gradient start in light mode, got {light_grad:?}"
    );
    assert!(
        dark_grad[0] > dark_grad[1].saturating_add(80),
        "expected red gradient start in dark mode, got {dark_grad:?}"
    );

    assert!(
        pixel_at(&light_png.image, 32, 46)[3] > 0,
        "expected shared effect drop shadow below surface rect"
    );

    let mut light_shared_text_teal_px = 0usize;
    let mut dark_shared_text_pink_px = 0usize;
    for y in 54..76 {
        for x in 8..112 {
            let lpx = pixel_at(&light_png.image, x, y);
            if lpx[3] > 150
                && lpx[1] > lpx[0].saturating_add(60)
                && lpx[2] > lpx[0].saturating_add(60)
            {
                light_shared_text_teal_px += 1;
            }
            let dpx = pixel_at(&dark_png.image, x, y);
            if dpx[3] > 150
                && dpx[0] > dpx[1].saturating_add(80)
                && dpx[2] > dpx[1].saturating_add(40)
            {
                dark_shared_text_pink_px += 1;
            }
        }
    }
    assert!(
        light_shared_text_teal_px > 10,
        "expected teal text glyphs from shared text style in light mode, got {light_shared_text_teal_px}"
    );
    assert!(
        dark_shared_text_pink_px > 10,
        "expected pink text glyphs from shared text style in dark mode, got {dark_shared_text_pink_px}"
    );

    let mut light_direct_text_dark_px = 0usize;
    let mut dark_direct_text_bright_px = 0usize;
    for y in 78..100 {
        for x in 8..112 {
            let lpx = pixel_at(&light_png.image, x, y);
            if lpx[3] > 150 && luma(lpx) < 60.0 {
                light_direct_text_dark_px += 1;
            }
            let dpx = pixel_at(&dark_png.image, x, y);
            if dpx[3] > 150 && luma(dpx) > 200.0 {
                dark_direct_text_bright_px += 1;
            }
        }
    }
    assert!(
        light_direct_text_dark_px > 10,
        "expected dark text glyphs from direct color token in light mode, got {light_direct_text_dark_px}"
    );
    assert!(
        dark_direct_text_bright_px > 10,
        "expected light text glyphs from direct color token in dark mode, got {dark_direct_text_bright_px}"
    );

    assert_ne!(light_svg, dark_svg);
    roxmltree::Document::parse(&light_svg).expect("light SVG must be valid XML");
    roxmltree::Document::parse(&dark_svg).expect("dark SVG must be valid XML");
    for expected in [
        "#f8fafc",
        "#2563eb",
        "#22c55e",
        "#0f766e",
        "#111827",
        "feDropShadow",
    ] {
        assert!(
            light_svg.contains(expected),
            "expected light SVG to contain `{expected}`"
        );
    }
    for expected in [
        "#0f172a",
        "#f59e0b",
        "#ef4444",
        "#f472b6",
        "#f9fafb",
        "feDropShadow",
    ] {
        assert!(
            dark_svg.contains(expected),
            "expected dark SVG to contain `{expected}`"
        );
    }
    assert!(
        !light_svg.contains("#808080") && !dark_svg.contains("#808080"),
        "neutral fallback gray #808080 must be overridden by shared style and token bindings"
    );
}

#[test]
fn f49_pixel_diff_white_alpha_blending_and_complete_window_ssim() {
    let w = 16_u32;
    let h = 16_u32;
    let pixel_count = (w * h) as usize;

    let white_opaque = RgbaImage {
        width: w,
        height: h,
        pixels: vec![255_u8; pixel_count * 4],
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let mut transparent_pixels = Vec::with_capacity(pixel_count * 4);
    for i in 0..pixel_count {
        if i.is_multiple_of(2) {
            transparent_pixels.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            transparent_pixels.extend_from_slice(&[42, 180, 99, 0]);
        }
    }
    let transparent = RgbaImage {
        width: w,
        height: h,
        pixels: transparent_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let cmp = DefaultPixelComparator;
    for threshold in [0.1_f32, 0.0_f32] {
        let report = cmp
            .diff_rgba(
                &white_opaque,
                &transparent,
                DiffOptions {
                    threshold,
                    ignore_aa: true,
                    include_diff_image: false,
                },
            )
            .expect("white vs transparent diff");
        assert_eq!(
            report.changed_pixels, 0,
            "transparent over white must match opaque white at threshold={threshold}"
        );
        assert!(
            (report.ssim - 1.0).abs() < 1e-12,
            "expected SSIM == 1.0 at threshold={threshold}, got {}",
            report.ssim
        );
    }

    let mut corner_black_pixels = vec![255_u8; pixel_count * 4];
    corner_black_pixels[0] = 0;
    corner_black_pixels[1] = 0;
    corner_black_pixels[2] = 0;
    corner_black_pixels[3] = 255;
    let corner_black = RgbaImage {
        width: w,
        height: h,
        pixels: corner_black_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let corner_report = cmp
        .diff_rgba(
            &white_opaque,
            &corner_black,
            DiffOptions {
                threshold: 0.0,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("single corner black pixel diff");
    assert_eq!(corner_report.changed_pixels, 1);

    let n = 121.0_f64;
    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);
    let mu_a = 255.0_f64;
    let mu_b = (120.0 * 255.0) / n;
    let var_b = (120.0 * 255.0 * 255.0) / n - mu_b * mu_b;
    let ssim_corner =
        ((2.0 * mu_a * mu_b + c1) * c2) / ((mu_a * mu_a + mu_b * mu_b + c1) * (var_b + c2));
    let expected_ssim = (35.0 + ssim_corner) / 36.0;

    assert!(
        (corner_report.ssim - expected_ssim).abs() < 1e-9,
        "expected complete 11x11 36-window SSIM {expected_ssim:.12}, got {:.12}",
        corner_report.ssim
    );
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
fn f59_boolean_operation_without_fill_renders_stroke_and_shadows_in_png_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 80.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node(
        "bool-union",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        64.0,
        64.0,
    );
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 12.0,
            radius: 2.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            offset_x: 4.0,
            offset_y: 4.0,
            radius: 1.0,
            spread: 0.0,
        },
    });

    let mut rect_a = make_node("bool-a", NodeKind::Rectangle, 12.0, 12.0, 24.0, 24.0);
    rect_a.parent = Some(bool_node.id.clone());
    let mut rect_b = make_node("bool-b", NodeKind::Rectangle, 24.0, 12.0, 24.0, 24.0);
    rect_b.parent = Some(bool_node.id.clone());
    bool_node.children = vec![rect_a.id.clone(), rect_b.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, rect_a, rect_b] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_boolean_regions = |img: &RgbaImage, backend: &str| {
        let mut red_stroke = 0usize;
        let mut outer_stroke_green = 0usize;
        for y in 8..12 {
            for x in 14..46 {
                let px = pixel_at(img, x, y);
                if px[0] > 180 && px[1] < 50 && px[2] < 50 && px[3] > 150 {
                    red_stroke += 1;
                }
                if px[3] > 0 && (px[1] >= 50 || px[1] > px[0]) {
                    outer_stroke_green += 1;
                }
            }
        }
        assert!(
            red_stroke > 20,
            "{backend}: expected red outside stroke along top boundary of union, got {red_stroke}"
        );
        assert_eq!(
            outer_stroke_green, 0,
            "{backend}: outer stroke pixels along top boundary must be red, not green"
        );

        let center = pixel_at(img, 30, 24);
        assert!(
            center[0] < 50,
            "{backend}: interior center of fill-less union must not be filled red: {center:?}"
        );

        let mut green_inner = 0usize;
        for y in 12..18 {
            for x in 12..18 {
                let px = pixel_at(img, x, y);
                if px[1] > px[0] && px[1] > px[2] && px[3] > 0 {
                    green_inner += 1;
                }
            }
        }
        assert!(
            green_inner > 10,
            "{backend}: expected green inner-shadow pixels near top-left interior edge, got {green_inner}"
        );

        let mut blue_drop = 0usize;
        for y in 42..50 {
            for x in 16..44 {
                let px = pixel_at(img, x, y);
                if px[2] > px[0] && px[2] > px[1] && px[3] > 0 {
                    blue_drop += 1;
                }
            }
        }
        assert!(
            blue_drop > 20,
            "{backend}: expected blue drop-shadow pixels below union, got {blue_drop}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("bool-artboard"), &RasterOptions::default())
        .expect("render fill-less boolean operation png");
    assert_boolean_regions(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export fill-less boolean operation svg");
    roxmltree::Document::parse(&svg).expect("exported boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_boolean_regions(&svg_img, "SVG");
}

#[test]
fn f59_boolean_vector_fallback_with_hidden_operands_renders_shadows_in_png_and_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-vec-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 80.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node("bool-vec", NodeKind::BooleanOperation, 0.0, 0.0, 40.0, 40.0);
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.vector = Some(VectorData {
        path_commands: vec!["M 0 0 L 40 0 L 40 40 L 0 40 Z".to_owned()],
        ..VectorData::default()
    });
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 30.0,
            radius: 0.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::new(0.0, 1.0, 0.0, 1.0),
            offset_x: 8.0,
            offset_y: 8.0,
            radius: 0.0,
            spread: 0.0,
        },
    });

    let mut hidden_child = make_node("bool-vec-hidden", NodeKind::Rectangle, 0.0, 0.0, 40.0, 40.0);
    hidden_child.visible = false;
    hidden_child.parent = Some(bool_node.id.clone());
    bool_node.children = vec![hidden_child.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, hidden_child] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_shadows = |img: &RgbaImage, backend: &str| {
        let shadow = pixel_at(img, 20, 62);
        assert!(
            shadow[2] > 200 && shadow[0] < 40 && shadow[1] < 40 && shadow[3] > 200,
            "{backend}: expected opaque blue drop shadow at (20, 62), got {shadow:?}"
        );
        let inner = pixel_at(img, 4, 4);
        assert!(
            inner[1] > 200 && inner[0] < 40 && inner[2] < 40 && inner[3] > 200,
            "{backend}: expected opaque green inner shadow at (4, 4), got {inner:?}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(&NodeId::new("bool-vec-artboard"), &RasterOptions::default())
        .expect("render vector-fallback boolean png");
    assert_shadows(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-vec-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export vector-fallback boolean svg");
    roxmltree::Document::parse(&svg)
        .expect("exported vector-fallback boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_shadows(&svg_img, "SVG");
}

#[test]
fn f59_boolean_layer_blur_does_not_clip_offset_drop_shadow_in_svg() {
    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();

    let mut doc = AkDesignDocument::default();
    let mut artboard = make_node("bool-blur-artboard", NodeKind::Frame, 0.0, 0.0, 80.0, 100.0);
    artboard.is_artboard = true;
    artboard.clips_content = true;

    let mut bool_node = make_node(
        "bool-blur",
        NodeKind::BooleanOperation,
        0.0,
        0.0,
        40.0,
        40.0,
    );
    bool_node.parent = Some(artboard.id.clone());
    bool_node.boolean_op = Some(BooleanOp::Union);
    bool_node.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Outside,
        ..Stroke::default()
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            offset_x: 0.0,
            offset_y: 45.0,
            radius: 0.0,
            spread: 0.0,
            show_shadow_behind_node: true,
        },
    });
    bool_node.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius: 2.0 },
    });

    let mut rect_a = make_node("bool-blur-a", NodeKind::Rectangle, 0.0, 0.0, 24.0, 40.0);
    rect_a.parent = Some(bool_node.id.clone());
    let mut rect_b = make_node("bool-blur-b", NodeKind::Rectangle, 16.0, 0.0, 24.0, 40.0);
    rect_b.parent = Some(bool_node.id.clone());
    bool_node.children = vec![rect_a.id.clone(), rect_b.id.clone()];
    artboard.children = vec![bool_node.id.clone()];

    for node in [artboard, bool_node, rect_a, rect_b] {
        doc.nodes.insert(node.id.clone(), node);
    }

    let assert_shadow = |img: &RgbaImage, backend: &str| {
        let shadow = pixel_at(img, 20, 62);
        assert!(
            shadow[2] > 200 && shadow[0] < 40 && shadow[1] < 40 && shadow[3] > 200,
            "{backend}: expected opaque blue drop shadow at (20, 62), got {shadow:?}"
        );
    };

    let png = Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
        .render_node(
            &NodeId::new("bool-blur-artboard"),
            &RasterOptions::default(),
        )
        .expect("render blurred boolean png");
    assert_shadow(&png.image, "PNG");

    let svg = export_svg(
        &doc,
        &NodeId::new("bool-blur-artboard"),
        &resolved,
        &shaper,
        &icons,
    )
    .expect("export blurred boolean svg");
    roxmltree::Document::parse(&svg).expect("exported blurred boolean SVG must be valid XML");
    let svg_img = render_svg_to_rgba(&svg);
    assert_shadow(&svg_img, "SVG");
}
