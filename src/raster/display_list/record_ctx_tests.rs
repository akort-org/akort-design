use super::*;
use crate::ir::{ImageFilters, ShapedText, TextData, TextMetrics};
use crate::raster::display_list::Placement;

struct NoopServices;
impl TextShaper for NoopServices {
    fn measure_text(
        &self,
        _: &TextData,
        _: Option<f32>,
        _: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        Ok(TextMetrics::default())
    }
    fn shape_text(&self, _: &TextData, _: Option<f32>, _: Option<f32>) -> DesignResult<ShapedText> {
        Ok(ShapedText::default())
    }
    fn font_face(&self, _: &str) -> Option<FontFaceData> {
        None
    }
    fn available_fonts(&self) -> Vec<String> {
        Vec::new()
    }
}
impl IconResolver for NoopServices {
    fn resolve_svg(&self, _: &str) -> Option<&'static str> {
        None
    }
    fn list_icons(&self) -> Vec<&'static str> {
        Vec::new()
    }
}

fn make_ctx<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    svc: &'a NoopServices,
) -> RecordContext<'a> {
    let inputs = RecordInputs {
        doc,
        resolved,
        shaper: svc,
        icons: svc,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(1024 * 1024),
    };
    RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap()
}

fn mk_paint(kind: PaintKind, opacity: f32, blend_mode: BlendMode) -> Paint {
    Paint {
        visible: true,
        opacity,
        blend_mode,
        kind,
    }
}

fn stop(position: f32, color: ColorRgba) -> GradientStop {
    GradientStop {
        position,
        color,
        token_ref: None,
    }
}

#[test]
fn resolve_paint_handles_all_variants_and_diagnostics() {
    let (doc, resolved, svc) = (
        AkDesignDocument::default(),
        ResolvedView::default(),
        NoopServices,
    );
    let mut ctx = make_ctx(&doc, &resolved, &svc);

    let solid = mk_paint(
        PaintKind::Solid {
            color: ColorRgba::new(0.2, 0.4, 0.6, 1.0),
            token_ref: None,
        },
        1.5,
        BlendMode::Multiply,
    );
    let solid_cmd = ctx.resolve_paint(&solid, "n1").unwrap().unwrap();
    assert_eq!(
        (solid_cmd.opacity, solid_cmd.blend_mode),
        (1.0, BlendMode::Multiply)
    );
    assert_eq!(
        solid_cmd.paint,
        ResolvedPaint::Solid(ColorRgba::new(0.2, 0.4, 0.6, 1.0))
    );

    let empty_grad = mk_paint(
        PaintKind::GradientLinear {
            stops: Vec::new(),
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        1.0,
        BlendMode::Normal,
    );
    assert!(ctx.resolve_paint(&empty_grad, "n1").unwrap().is_none());

    let grad = mk_paint(
        PaintKind::GradientRadial {
            stops: vec![
                stop(1.4, ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
                stop(-0.2, ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
                stop(0.5, ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        0.75,
        BlendMode::Normal,
    );
    let ResolvedPaint::RadialGradient { stops: range, .. } =
        ctx.resolve_paint(&grad, "n2").unwrap().unwrap().paint
    else {
        panic!("expected RadialGradient");
    };

    let img = mk_paint(
        PaintKind::Image {
            asset_hash: "img-hash".to_owned(),
            scale_mode: ImageScaleMode::Crop,
            image_transform: Some(Transform2D::identity()),
            scaling_factor: 2.0,
            filters: Some(ImageFilters::default()),
            rotation: 0.0,
        },
        0.8,
        BlendMode::Screen,
    );
    assert_eq!(
        ctx.resolve_paint(&img, "n3").unwrap().unwrap().paint,
        ResolvedPaint::Image {
            asset_hash: "img-hash".to_owned(),
            node_id: "n3".to_owned(),
            scale_mode: ImageScaleMode::Crop,
            image_transform: Some(Transform2D::identity()),
            scaling_factor: 2.0,
            turns: Default::default(),
            filters: Some(ImageFilters::default()),
            is_video_poster: false,
            is_direct: false,
        }
    );

    let video_poster = mk_paint(
        PaintKind::Video {
            video_hash: "vid".to_owned(),
            poster_hash: Some("poster-1".to_owned()),
        },
        0.5,
        BlendMode::Normal,
    );
    assert_eq!(
        ctx.resolve_paint(&video_poster, "n4")
            .unwrap()
            .unwrap()
            .paint,
        ResolvedPaint::Image {
            asset_hash: "poster-1".to_owned(),
            node_id: "n4".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: None,
            is_video_poster: true,
            is_direct: false,
        }
    );

    let no_poster = mk_paint(
        PaintKind::Video {
            video_hash: "vid".to_owned(),
            poster_hash: None,
        },
        1.0,
        BlendMode::Normal,
    );
    let pattern = mk_paint(
        PaintKind::Pattern {
            raw: UnknownPaintRaw::default(),
        },
        1.0,
        BlendMode::Normal,
    );
    let custom = mk_paint(
        PaintKind::Custom {
            kind: "SHADER_X".to_owned(),
            raw: UnknownPaintRaw::default(),
        },
        1.0,
        BlendMode::Normal,
    );
    assert!(ctx.resolve_paint(&no_poster, "n5").unwrap().is_none());
    assert!(ctx.resolve_paint(&pattern, "n6").unwrap().is_none());
    assert!(ctx.resolve_paint(&custom, "n7").unwrap().is_none());

    let (dl, diags) = ctx.finish_with_diagnostics();
    let positions: Vec<f32> = dl.stops(range).iter().map(|s| s.position).collect();
    assert_eq!(positions, vec![0.0, 0.5, 1.0]);
    assert_eq!(diags.len(), 3);
    assert_eq!(
        diags[0].message,
        "video paint has no decodable poster; skipped"
    );
    assert_eq!(
        diags[1].message,
        "pattern paint is unsupported during rasterization"
    );
    assert_eq!(
        diags[2].message,
        "custom paint `SHADER_X` is unsupported during rasterization"
    );
}

#[test]
fn dedup_or_push_glyph_path_reuses_identical_paths() {
    let (doc, resolved, svc) = (
        AkDesignDocument::default(),
        ResolvedView::default(),
        NoopServices,
    );
    let mut ctx = make_ctx(&doc, &resolved, &svc);
    let path_a = PathData {
        verbs: vec![PathVerb::MoveTo, PathVerb::LineTo, PathVerb::Close],
        points: vec![[0.0, 0.0], [10.0, 5.0]],
        bounds: [0.0, 0.0, 10.0, 5.0],
        placement: Placement::Grid,
    };
    let path_b = PathData {
        verbs: vec![PathVerb::MoveTo, PathVerb::LineTo, PathVerb::Close],
        points: vec![[0.0, 0.0], [12.0, 5.0]],
        bounds: [0.0, 0.0, 12.0, 5.0],
        placement: Placement::Grid,
    };
    let id1 = ctx.dedup_or_push_glyph_path(path_a.clone()).unwrap();
    let id2 = ctx.dedup_or_push_glyph_path(path_a).unwrap();
    let id3 = ctx.dedup_or_push_glyph_path(path_b).unwrap();
    assert_eq!(id1, id2);
    assert_ne!(id1, id3);
    assert_eq!(ctx.finish().paths.len(), 2);
}
