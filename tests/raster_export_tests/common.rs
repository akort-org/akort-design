use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, ColorRgba, CornerRadii, Effect, EffectKind, EllipseArc,
    FontFaceData, FontSpec, GradientStop, MaskKind, NodeId, NodeKind, NodeRecord, PageMeta, Paint,
    PaintKind, PositionedGlyph, PropertyValue, RgbaImage, ShapedGlyphRun, ShapedText, Stroke,
    StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights, TextData, TextDecoration, TextMetrics,
    TextRun, TextStyle, Transform2D, UnknownEffectRaw, UnknownPaintRaw, VectorData,
};
use akort_design::raster::{RequestMemoryBudget, encode_rgba_png_deterministic};
use akort_design::traits::{AssetLookup, IconResolver, TextShaper};
use cosmic_text::skrifa::{FontRef, MetadataProvider, instance::LocationRef, instance::Size};

/// Rendering regressions are held to 64 MiB, well below `MAX_PEAK_REQUEST_BYTES`.
pub(crate) const MEMORY_CEILING_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn memory_ceiling_budget() -> RequestMemoryBudget {
    RequestMemoryBudget::new(MEMORY_CEILING_BYTES)
}

pub(crate) struct MockAssets {
    pub(crate) blobs: BTreeMap<String, Vec<u8>>,
}

impl MockAssets {
    pub(crate) fn new() -> Self {
        Self {
            blobs: BTreeMap::new(),
        }
    }

    pub(crate) fn insert(&mut self, hash: &str, bytes: Vec<u8>) {
        self.blobs.insert(hash.to_owned(), bytes);
    }
}

impl AssetLookup for MockAssets {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        self.blobs.get(hash).map(Vec::as_slice)
    }
}

pub(crate) struct MockIcons;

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

pub(crate) fn build_two_face_ttc(font0: &[u8], font1: &[u8]) -> Vec<u8> {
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

pub(crate) struct MockTextShaper {
    pub(crate) faces: BTreeMap<String, FontFaceData>,
}

impl MockTextShaper {
    pub(crate) fn new() -> Self {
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

    pub(crate) fn pick_face(&self, family: &str) -> &FontFaceData {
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
                is_marker: false,
                text: text.content.clone(),
                x: 0.0,
                width: cursor_x,
                glyphs,
            }],
            truncated: false,
            cut: None,
            diagnostics: Vec::new(),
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

pub(crate) fn solid_paint(r: f32, g: f32, b: f32, a: f32) -> Paint {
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

pub(crate) fn make_node(id: &str, kind: NodeKind, x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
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

pub(crate) fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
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

pub(crate) fn build_comprehensive_card_doc() -> (AkDesignDocument, MockAssets) {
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
        color_token: None,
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
        color_token: None,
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
            interpolation: Default::default(),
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
            interpolation: Default::default(),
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
            interpolation: Default::default(),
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
            interpolation: Default::default(),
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
        color_token: None,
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
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "density".to_owned(),
                PropertyValue::Float(0.4),
            )]))),
        },
        color_token: None,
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
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "tile".to_owned(),
                PropertyValue::String("dots".to_owned()),
            )]))),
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
        background_token: None,
        root_children: vec![NodeId::new("card")],
    });
    (doc, assets)
}

pub(crate) fn render_svg_to_rgba(svg: &str) -> RgbaImage {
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
        pixels: crate::figma_bytes::png_pixels(pixmap),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    }
}

pub(crate) fn pixel_at(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * img.width + x) * 4) as usize;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}
