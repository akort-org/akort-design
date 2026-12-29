//! Round-trip, bit-exactness, and sharing tests for the display-list codec.

use std::sync::Arc;

use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::{DL_CACHE_FORMAT_VERSION, Writer, decode_list, encode_list};
use crate::ir::{
    BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, CornerRadii, ImageFilters,
    ImageScaleMode, MaskKind, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, FadingFill, GlassSpec,
    InlineImage, NoiseSpec, PackedGradientStop, PaintCmd, PathData, PathFillRule,
    ProgressiveBlurSpec, ResolvedPaint, RoundedOutline, StrokeSpec, TextureSpec,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::exact::noise_field::NoiseKind;
use crate::raster::pattern_picture::PatternCell;
use crate::traits::AssetLookup;

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

const MIB: usize = 1024 * 1024;
const BIG_LIMIT: usize = 64 * MIB;

pub(super) fn encode_to_vec(list: &DisplayList) -> (Vec<u8>, std::collections::BTreeSet<String>) {
    let mut buf = Vec::new();
    let mut writer = Writer::new(&mut buf, BIG_LIMIT);
    let images = encode_list(list, &mut writer).expect("encode_list should succeed");
    (buf, images)
}

pub(super) fn try_cpu_replay(
    list: &DisplayList,
    width: u32,
    height: u32,
) -> crate::error::DesignResult<Vec<u8>> {
    let mut pixmap = Pixmap::new(width, height).expect("pixmap");
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(32 * MIB);
    let mut diags = Vec::new();
    CpuTinySkiaBackend::new(&NoAssets, budget).replay_into_pixmap(
        list,
        &mut pixmap,
        params,
        &mut diags,
    )?;
    Ok(pixmap.take())
}

pub(super) fn cpu_replay(list: &DisplayList, width: u32, height: u32) -> Vec<u8> {
    try_cpu_replay(list, width, height).expect("CPU replay should succeed")
}

pub(super) fn every_variant_list() -> DisplayList {
    let budget = RequestMemoryBudget::new(16 * MIB);
    let id = Transform2D::identity();

    // Nested pattern cell containing an image asset reference.
    let mut cell_builder =
        DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).unwrap();
    let cell_rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0).unwrap());
    let cell_path = cell_builder.push_tiny_skia_path(&cell_rect).unwrap();
    cell_builder
        .push_cmd(PaintCmd::FillPath {
            path: cell_path,
            fill_rule: PathFillRule::NonZero,
            transform: id,
            node_size: [8.0, 8.0],
            paint: ResolvedPaint::Image {
                asset_hash: "img_in_pattern".to_owned(),
                node_id: "pat-child".to_owned(),
                scale_mode: ImageScaleMode::Fit,
                image_transform: None,
                scaling_factor: 1.0,
                turns: QuarterTurns::from_count(1).unwrap(),
                filters: None,
                is_video_poster: false,
                is_direct: false,
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    let pattern_cell = Arc::new(PatternCell::new(
        cell_builder.finish(),
        [8.0, 8.0],
        8.0,
        "pat-node".to_owned(),
    ));

    // Underlay containing another image asset reference.
    let mut underlay_b = DisplayListBuilder::new(
        [0.0, 0.0, 32.0, 24.0],
        Some(ColorRgba::new(0.9, 0.9, 0.9, 1.0)),
        budget.clone(),
    )
    .unwrap();
    let u_rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 32.0, 24.0).unwrap());
    let u_path = underlay_b.push_tiny_skia_path(&u_rect).unwrap();
    underlay_b
        .push_cmd(PaintCmd::FillPath {
            path: u_path,
            fill_rule: PathFillRule::NonZero,
            transform: id,
            node_size: [32.0, 24.0],
            paint: ResolvedPaint::Image {
                asset_hash: "img_in_underlay".to_owned(),
                node_id: "underlay-node".to_owned(),
                scale_mode: ImageScaleMode::Tile,
                image_transform: Some(id),
                scaling_factor: 2.0,
                turns: QuarterTurns::from_count(3).unwrap(),
                filters: None,
                is_video_poster: true,
                is_direct: false,
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();

    let mut b = DisplayListBuilder::new(
        [0.5, 0.25, 32.0, 24.0],
        Some(ColorRgba::new(0.1, 0.2, 0.3, 1.0)),
        budget,
    )
    .unwrap();
    b.page_origin = Some([100.0, 200.0]);
    b.is_bicubic = true;
    b.uses_emoji_fonts = true;

    let rect = PathBuilder::from_rect(Rect::from_xywh(2.0, 2.0, 20.0, 12.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    let rounded_outline = RoundedOutline::new([12.0, 10.0], CornerRadii::uniform(3.0), 0.0);
    let rounded_skia = rounded_outline.and_then(|r| r.path()).unwrap();
    let rounded_path = b
        .push_rounded_path(
            PathData::from_tiny_skia_path(&rounded_skia),
            rounded_outline,
        )
        .unwrap();

    let stops = b
        .push_stops(vec![
            PackedGradientStop {
                position: 0.0,
                color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            },
            PackedGradientStop {
                position: 1.0,
                color: ColorRgba::new(0.0, 0.0, 1.0, 0.0),
            },
        ])
        .unwrap();

    b.set_fading_fill(
        path,
        FadingFill {
            paints: vec![(
                ResolvedPaint::LinearGradient {
                    stops,
                    transform: id,
                },
                0.8,
            )],
            node_size: [20.0, 12.0],
            node_transform: id,
        },
    )
    .unwrap();

    let leaf = BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: id,
    };
    let bool_id = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![leaf.clone(), leaf],
        })
        .unwrap();

    let bg_blur = BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: id,
        radius: 2.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: Some(EffectSource::Boolean(bool_id)),
        ink: Some([0.0, 0.0, 20.0, 12.0]),
        clip_shadow: None,
    };
    let inline = InlineImage::new(2, 2, [255, 0, 128, 255].repeat(4)).unwrap();

    let begin = b.begin_subtree(Some([0.0, 0.0, 32.0, 24.0])).unwrap();
    let glyph_start = b.commands.len();
    for _ in 0..2 {
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: id,
            node_size: [20.0, 12.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.8, 0.1, 0.2, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.mark_glyph(glyph_start).unwrap();
    }

    let paints = [
        ResolvedPaint::Constant([0.2, 0.3, 0.4, 0.5]),
        ResolvedPaint::LinearGradient {
            stops,
            transform: id,
        },
        ResolvedPaint::RadialGradient {
            stops,
            transform: id,
        },
        ResolvedPaint::AngularGradient {
            stops,
            transform: id,
        },
        ResolvedPaint::DiamondGradient {
            stops,
            transform: id,
        },
        ResolvedPaint::Image {
            asset_hash: "img_top_level".to_owned(),
            node_id: "img-node".to_owned(),
            scale_mode: ImageScaleMode::Crop,
            image_transform: Some(id),
            scaling_factor: 1.5,
            turns: QuarterTurns::from_count(2).unwrap(),
            filters: Some(ImageFilters {
                exposure: 0.1,
                contrast: 0.2,
                saturation: -0.1,
                temperature: 0.05,
                tint: -0.05,
                highlights: 0.3,
                shadows: -0.2,
            }),
            is_video_poster: false,
            is_direct: true,
        },
        ResolvedPaint::Pattern {
            cell: Arc::clone(&pattern_cell),
            start: [1.5, 2.5],
        },
    ];
    for paint in paints {
        b.push_cmd(PaintCmd::FillPath {
            path: rounded_path,
            fill_rule: PathFillRule::EvenOdd,
            transform: id,
            node_size: [12.0, 10.0],
            paint,
            blend_mode: BlendMode::Multiply,
            opacity: 0.75,
        })
        .unwrap();
    }

    b.push_cmd(PaintCmd::StrokePath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: id,
        node_size: [20.0, 12.0],
        stroke: StrokeSpec {
            weight: 2.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Bevel,
            miter_limit: 4.0,
            dash_pattern: vec![3.0, 1.5],
            dash_offset: 0.5,
            ring: Some((CornerRadii::uniform(2.0), 0.25)),
            open_shape: true,
            svg_hairline_compat: false,
        },
        paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.5, 0.5, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 0.9,
    })
    .unwrap();

    b.push_cmd(PaintCmd::PushClip {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: id,
        inverted: true,
    })
    .unwrap();

    let layer_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 0.8,
            blend_mode: BlendMode::Screen,
            layer_blur_radius: Some(2.0),
            bg_blurs: vec![bg_blur],
            bounds_hint: Some([0.0, 0.0, 20.0, 12.0]),
        })
        .unwrap();
    b.mark_progressive_layer_blur(
        layer_idx,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 4.0,
            start: [0.0, 0.0],
            end: [20.0, 12.0],
        },
    )
    .unwrap();
    b.mark_progressive_bg_blur(
        layer_idx,
        0,
        ProgressiveBlurSpec {
            start_radius: 1.0,
            end_radius: 3.0,
            start: [0.0, 0.0],
            end: [10.0, 10.0],
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::ApplyNoise {
        spec: NoiseSpec {
            kind: NoiseKind::Duotone,
            transform: id,
            node_size: [20.0, 12.0],
            noise_size: [4.0, 4.0],
            density: 0.5,
            color: ColorRgba::new(1.0, 1.0, 1.0, 0.5),
            secondary_color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            opacity: 0.6,
            blend_mode: BlendMode::Overlay,
            seed: 42,
        },
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    let tex_layer_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_texture_layer(
        tex_layer_idx,
        TextureSpec {
            transform: id,
            node_size: [20.0, 12.0],
            noise_size: [2.0, 2.0],
            radius: 1.5,
            clip_to_shape: true,
            seed: 7,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    b.push_cmd(PaintCmd::PushPassThroughLayer {
        opacity: 0.5,
        roi_scene_bounds: Some([0.0, 0.0, 20.0, 12.0]),
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopPassThroughLayer).unwrap();
    b.push_cmd(PaintCmd::PopClip).unwrap();

    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Vector,
        vector_mask: Some((path, PathFillRule::NonZero, id)),
    })
    .unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    let bg_cmd_idx = b
        .push_cmd(PaintCmd::BackgroundBlur {
            spec: bg_blur,
            opacity: 0.9,
        })
        .unwrap();
    b.mark_progressive_bg_blur(
        bg_cmd_idx,
        0,
        ProgressiveBlurSpec {
            start_radius: 0.5,
            end_radius: 2.5,
            start: [1.0, 1.0],
            end: [8.0, 8.0],
        },
    )
    .unwrap();

    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: id,
            params: GlassParams {
                size: [20.0, 12.0],
                corner_radii: [2.0; 4],
                depth: 4.0,
                refraction: 1.2,
                dispersion: 0.1,
                light: 0.5,
                angle_deg: 45.0,
                frost: 2.0,
                bevel: 1.0,
                reflection: 0.3,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();

    b.push_cmd(PaintCmd::DropShadow {
        source: EffectSource::RoundRect {
            path: rounded_path,
            rect: [0.0, 0.0, 12.0, 10.0],
            radius: 3.0,
            is_circle: false,
            fill_rule: PathFillRule::NonZero,
            transform: id,
        },
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
        offset: [1.0, 2.0],
        radius: 3.0,
        spread: 0.5,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        is_layered: true,
    })
    .unwrap();

    b.push_cmd(PaintCmd::InnerShadow {
        source: EffectSource::SpreadPath {
            path,
            spread_path: rounded_path,
            fill_rule: PathFillRule::NonZero,
            transform: id,
        },
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.4),
        offset: [0.0, 1.0],
        radius: 2.0,
        spread: 1.0,
        blend_mode: BlendMode::Multiply,
    })
    .unwrap();

    b.push_cmd(PaintCmd::FillBoolean {
        bool_id,
        transform: id,
        node_size: [20.0, 12.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.8, 0.3, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    b.push_cmd(PaintCmd::StrokeBoolean {
        bool_id,
        transform: id,
        node_size: [20.0, 12.0],
        weight: 1.5,
        align: StrokeAlign::Outside,
        paint: ResolvedPaint::Solid(ColorRgba::new(0.1, 0.1, 0.9, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    b.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">"#,
            r##"<rect width="8" height="8" fill="#123456"/></svg>"##
        )
        .to_owned(),
        transform: id,
        svg_size: [8.0, 8.0],
        node_size: [8.0, 8.0],
    })
    .unwrap();

    b.push_cmd(PaintCmd::DrawInlineImage {
        image: inline,
        transform: id,
        node_size: [4.0, 4.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    b.end_subtree(begin).unwrap();

    b.push_diagnostic_dedup(CapabilityDiagnostic {
        code: "DiagSecond".to_owned(),
        node_id: Some("n2".to_owned()),
        message: "kept in recorded order".to_owned(),
    })
    .unwrap();
    b.push_diagnostic_dedup(CapabilityDiagnostic {
        code: "DiagFirst".to_owned(),
        node_id: None,
        message: "still second".to_owned(),
    })
    .unwrap();
    b.set_underlay(underlay_b.finish());
    b.finish()
}

#[test]
fn codec_every_variant_round_trips_bit_exact_and_replays_identically() {
    assert_eq!(DL_CACHE_FORMAT_VERSION, 2);
    let original = every_variant_list();
    let (bytes1, images1) = encode_to_vec(&original);

    assert!(images1.contains("img_top_level"));
    assert!(images1.contains("img_in_pattern"));
    assert!(images1.contains("img_in_underlay"));
    assert_eq!(images1.len(), 3);

    let decode_budget = RequestMemoryBudget::new(16 * MIB);
    let decoded = decode_list(&bytes1, &decode_budget).expect("decode_list");
    assert_eq!(decoded.reserved_bytes(), original.reserved_bytes());
    assert_eq!(decoded.diagnostics, original.diagnostics);
    assert_eq!(decoded.uses_emoji_fonts(), original.uses_emoji_fonts());
    assert_eq!(decoded.page_origin, original.page_origin);
    assert_eq!(decoded.is_bicubic, original.is_bicubic);

    let (bytes2, images2) = encode_to_vec(&decoded);
    assert_eq!(bytes1, bytes2, "encode -> decode -> encode must be stable");
    assert_eq!(images1, images2);

    let px_orig = cpu_replay(&original, 32, 24);
    let px_dec = cpu_replay(&decoded, 32, 24);
    assert_eq!(px_orig, px_dec, "replayed pixels must match byte for byte");
}

#[test]
fn codec_preserves_nan_payloads_and_negative_zero() {
    let nan_a = f32::from_bits(0x7fc1_2345);
    let nan_b = f32::from_bits(0xffc0_abcd);
    let neg_zero = -0.0_f32;
    let nan_f64 = f64::from_bits(0x7ff8_1234_5678_9abc);
    let neg_zero_f64 = -0.0_f64;

    let budget = RequestMemoryBudget::new(4 * MIB);
    let cell_list = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone())
        .unwrap()
        .finish();
    let cell = Arc::new(PatternCell::new(
        cell_list,
        [4.0, 4.0],
        4.0,
        "nan-cell".to_owned(),
    ));

    let mut b = DisplayListBuilder::new(
        [neg_zero, 0.0, 4.0, 4.0],
        Some(ColorRgba {
            r: nan_a,
            g: nan_b,
            b: neg_zero,
            a: 1.0,
        }),
        budget.clone(),
    )
    .unwrap();
    let path = b
        .push_path(PathData {
            verbs: vec![crate::raster::display_list::PathVerb::MoveTo],
            points: vec![[nan_a, neg_zero]],
            bounds: [neg_zero, nan_b, 1.0, 1.0],
        })
        .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D {
            m00: 1.0,
            m01: neg_zero,
            m02: nan_a,
            m10: nan_b,
            m11: 1.0,
            m12: neg_zero,
        },
        node_size: [neg_zero, nan_a],
        paint: ResolvedPaint::Pattern {
            cell,
            start: [nan_f64, neg_zero_f64],
        },
        blend_mode: BlendMode::Normal,
        opacity: nan_b,
    })
    .unwrap();
    let original = b.finish();

    let (bytes1, _) = encode_to_vec(&original);
    let decoded = decode_list(&bytes1, &budget).expect("decode with NaN payloads");
    let (bytes2, _) = encode_to_vec(&decoded);
    assert_eq!(bytes1, bytes2);

    assert_eq!(decoded.crop_bounds[0].to_bits(), neg_zero.to_bits());
    let bg = decoded.background.unwrap();
    assert_eq!(bg.r.to_bits(), nan_a.to_bits());
    assert_eq!(bg.g.to_bits(), nan_b.to_bits());
    assert_eq!(bg.b.to_bits(), neg_zero.to_bits());
    assert_eq!(decoded.paths[0].points[0][0].to_bits(), nan_a.to_bits());
    assert_eq!(decoded.paths[0].points[0][1].to_bits(), neg_zero.to_bits());
    let PaintCmd::FillPath {
        paint: ResolvedPaint::Pattern { start, .. },
        opacity,
        ..
    } = &decoded.commands[0]
    else {
        panic!("expected FillPath with Pattern");
    };
    assert_eq!(start[0].to_bits(), nan_f64.to_bits());
    assert_eq!(start[1].to_bits(), neg_zero_f64.to_bits());
    assert_eq!(opacity.to_bits(), nan_b.to_bits());
}

#[test]
fn codec_preserves_shared_pattern_cells_and_inline_images() {
    let budget = RequestMemoryBudget::new(4 * MIB);
    let cell_list = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone())
        .unwrap()
        .finish();
    let shared_cell = Arc::new(PatternCell::new(
        cell_list,
        [4.0, 4.0],
        4.0,
        "shared".to_owned(),
    ));
    let shared_img = InlineImage::new(2, 2, [10, 20, 30, 255].repeat(4)).unwrap();

    let mut b = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    for offset in [0.0, 2.0] {
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [8.0, 8.0],
            paint: ResolvedPaint::Pattern {
                cell: Arc::clone(&shared_cell),
                start: [offset, 0.0],
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.push_cmd(PaintCmd::DrawInlineImage {
            image: shared_img.clone(),
            transform: Transform2D::identity(),
            node_size: [4.0, 4.0],
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    }
    let original = b.finish();
    let (bytes, _) = encode_to_vec(&original);
    let decoded = decode_list(&bytes, &budget).expect("decode shared");
    assert_eq!(decoded.reserved_bytes(), original.reserved_bytes());

    let cell_of = |cmd: &PaintCmd| match cmd {
        PaintCmd::FillPath {
            paint: ResolvedPaint::Pattern { cell, .. },
            ..
        } => Arc::as_ptr(cell),
        _ => panic!("expected pattern"),
    };
    let img_of = |cmd: &PaintCmd| match cmd {
        PaintCmd::DrawInlineImage { image, .. } => image.rgba().as_ptr(),
        _ => panic!("expected inline image"),
    };
    assert_eq!(cell_of(&decoded.commands[0]), cell_of(&decoded.commands[2]));
    assert_eq!(img_of(&decoded.commands[1]), img_of(&decoded.commands[3]));
}
