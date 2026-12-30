use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, ImageScaleMode, MaskKind, RenderBackend, StrokeAlign,
    StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::perf::{PaintOp, ProfileReport, ProfileSession, Stage};
use crate::raster::RasterOptions;
use crate::raster::coverage::Passes;
use crate::raster::cpu::images::test_assets::{OneAsset, Served, small_jpeg, small_png};
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend, ImageVariant};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, GlassSpec, InlineImage,
    NoiseSpec, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint, StrokeSpec, TextureSpec,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::exact::noise_field::NoiseKind;
use crate::raster::frame::{FrameHead, render_frame};
use crate::traits::AssetLookup;

const RULE: PathFillRule = PathFillRule::NonZero;
const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const BLUE: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) -> PathId {
    let path = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
    b.push_tiny_skia_path(&path).unwrap()
}

fn solid_fill(b: &mut DisplayListBuilder, xywh: [f32; 4], color: ColorRgba) {
    let path = rect(b, xywh);
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [xywh[2], xywh[3]],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

fn stroke_spec() -> StrokeSpec {
    StrokeSpec {
        weight: 2.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
        dash_offset: 0.0,
        ring: None,
        open_shape: false,
        svg_hairline_compat: false,
    }
}

fn op_count(report: &ProfileReport, op: PaintOp) -> u64 {
    report
        .ops
        .iter()
        .find(|s| s.op == op)
        .map_or(0, |s| s.count)
}

fn stage_count(report: &ProfileReport, stage: Stage) -> u64 {
    report
        .stages
        .iter()
        .find(|s| s.stage == stage)
        .map_or(0, |s| s.count)
}

fn replay_once(dl: &DisplayList, assets: &dyn AssetLookup, size: u32) -> Pixmap {
    let mut target = Pixmap::new(size, size).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let mut diags = Vec::new();
    CpuTinySkiaBackend::new(assets, budget)
        .replay_into_pixmap(dl, &mut target, params, &mut diags)
        .unwrap();
    target
}

fn all_ops_list() -> DisplayList {
    let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 40.0, 40.0], None, budget).unwrap();

    // 1. Fill
    solid_fill(&mut b, [0.0, 0.0, 40.0, 40.0], RED);

    // 2. Glass (rounded box; redraws the background fill across 4 passes under Passes::Mean)
    let glass_path = rect(&mut b, [20.0, 2.0, 16.0, 16.0]);
    b.push_cmd(PaintCmd::Glass {
        spec: GlassSpec {
            path: glass_path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            params: GlassParams {
                size: [16.0, 16.0],
                corner_radii: [4.0; 4],
                depth: 4.0,
                refraction: 0.5,
                dispersion: 0.0,
                light: 0.3,
                angle_deg: 45.0,
                frost: 2.0,
                bevel: 0.0,
                reflection: 0.0,
            },
            is_rounded_box: true,
        },
        opacity: 1.0,
    })
    .unwrap();

    // 3. Stroke
    let stroke_path = rect(&mut b, [4.0, 4.0, 12.0, 12.0]);
    b.push_cmd(PaintCmd::StrokePath {
        path: stroke_path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [12.0, 12.0],
        stroke: stroke_spec(),
        paint: ResolvedPaint::Solid(BLUE),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    // 4. Layer blur (inner fill replays across 4 passes under Passes::Mean)
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: Some(2.0),
        bg_blurs: Vec::new(),
        bounds_hint: Some([4.0, 4.0, 20.0, 20.0]),
    })
    .unwrap();
    solid_fill(&mut b, [6.0, 6.0, 10.0, 10.0], BLUE);
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // 5. Standalone BackgroundBlur
    let bg_spec = BgBlurSpec {
        path: rect(&mut b, [2.0, 2.0, 16.0, 16.0]),
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 4.0,
        is_rect: true,
        is_in_round_clip: false,
        clip_shadow: None,
        cut: None,
        ink: None,
    };
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: bg_spec,
        opacity: 1.0,
    })
    .unwrap();

    // 6. Layer-applied backdrop blur on PopIsolatedLayer
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 0.8,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: vec![bg_spec],
        bounds_hint: None,
    })
    .unwrap();
    solid_fill(&mut b, [2.0, 2.0, 12.0, 12.0], RED);
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // 7. Noise
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: Some([2.0, 20.0, 18.0, 36.0]),
    })
    .unwrap();
    solid_fill(&mut b, [2.0, 20.0, 16.0, 16.0], RED);
    b.push_cmd(PaintCmd::ApplyNoise {
        spec: NoiseSpec {
            kind: NoiseKind::Monotone,
            transform: Transform2D::identity(),
            node_size: [16.0, 16.0],
            noise_size: [4.0, 4.0],
            density: 0.5,
            color: BLUE,
            secondary_color: RED,
            opacity: 0.5,
            blend_mode: BlendMode::Normal,
            seed: 1,
        },
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // 8. Shadows (drop + inner)
    let shadow_path = rect(&mut b, [22.0, 22.0, 12.0, 12.0]);
    let source = EffectSource::Path {
        path: shadow_path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
    };
    b.push_cmd(PaintCmd::DropShadow {
        source,
        color: BLUE,
        offset: [2.0, 2.0],
        radius: 2.0,
        spread: 0.0,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    })
    .unwrap();
    b.push_cmd(PaintCmd::InnerShadow {
        source,
        color: BLUE,
        offset: [1.0, 1.0],
        radius: 2.0,
        spread: 0.0,
        blend_mode: BlendMode::Normal,
    })
    .unwrap();

    // 9. Masks: 1 alpha (build + apply = 2) and 1 vector (build = 1)
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    solid_fill(&mut b, [20.0, 20.0, 12.0, 12.0], RED);
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    solid_fill(&mut b, [20.0, 20.0, 12.0, 12.0], BLUE);
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    let vmask = rect(&mut b, [0.0, 0.0, 10.0, 10.0]);
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Vector,
        vector_mask: Some((vmask, RULE, Transform2D::identity())),
    })
    .unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    solid_fill(&mut b, [0.0, 0.0, 10.0, 10.0], RED);
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    // 10. Image paint + Inline image
    let img_path = rect(&mut b, [0.0, 0.0, 16.0, 16.0]);
    b.push_cmd(PaintCmd::FillPath {
        path: img_path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [16.0, 16.0],
        paint: ResolvedPaint::Image {
            asset_hash: "asset-png".to_owned(),
            node_id: "img1".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: QuarterTurns::default(),
            filters: None,
            is_video_poster: false,
            is_direct: true,
        },
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    let inline = InlineImage::new(2, 2, vec![255; 16]).unwrap();
    b.push_cmd(PaintCmd::DrawInlineImage {
        image: inline,
        transform: Transform2D::identity(),
        node_size: [4.0, 4.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    b.finish()
}

#[test]
fn all_paint_ops_counted_and_pixels_identical_with_and_without_session() {
    let dl = all_ops_list();
    let assets = OneAsset {
        bytes: small_png(),
        served: Served::InMemory,
    };
    let without = replay_once(&dl, &assets, 40);
    let session = ProfileSession::start("cpu-all-ops");
    let with = replay_once(&dl, &assets, 40);
    let report = session.finish();

    assert_eq!(with.data(), without.data());
    assert_eq!(op_count(&report, PaintOp::Stroke), 1);
    assert_eq!(op_count(&report, PaintOp::Blur), 1);
    assert_eq!(op_count(&report, PaintOp::BackdropBlur), 2);
    assert_eq!(op_count(&report, PaintOp::Glass), 1);
    assert_eq!(op_count(&report, PaintOp::Noise), 1);
    assert_eq!(op_count(&report, PaintOp::Shadow), 2);
    assert_eq!(op_count(&report, PaintOp::Mask), 3);
    assert_eq!(op_count(&report, PaintOp::Image), 2);
    // 6 top-level fills + 4 glass-backdrop redraws + 4 blurred-layer passes = 14.
    assert_eq!(op_count(&report, PaintOp::Fill), 14);
    assert_eq!(stage_count(&report, Stage::ImageDecode), 1);
    for op in PaintOp::ALL {
        assert!(op_count(&report, op) > 0, "missing op {op}");
    }
}

#[test]
fn culled_and_hidden_commands_record_no_ops() {
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 40.0], None, budget.clone()).unwrap();
    solid_fill(&mut b, [0.0, 0.0, 10.0, 10.0], RED);
    // Outside band cull bounds.
    let begin = b.begin_subtree(Some([0.0, 5000.0, 20.0, 5020.0])).unwrap();
    solid_fill(&mut b, [0.0, 0.0, 10.0, 10.0], BLUE);
    let sp = rect(&mut b, [0.0, 0.0, 10.0, 10.0]);
    b.push_cmd(PaintCmd::StrokePath {
        path: sp,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [10.0, 10.0],
        stroke: stroke_spec(),
        paint: ResolvedPaint::Solid(BLUE),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.end_subtree(begin).unwrap();
    // Outside kept_rows (0..15) so hidden by row culling.
    solid_fill(&mut b, [0.0, 30.0, 10.0, 10.0], BLUE);
    let dl = b.finish();

    let mut target = Pixmap::new(20, 40).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::One(0),
        band_cull_active: true,
        band_cull_pad_px: 0.0,
    };
    let session = ProfileSession::start("culled-hidden");
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_band_into_pixmap(&dl, &mut target, params, 0..15, &mut Vec::new())
        .unwrap();
    let report = session.finish();

    assert_eq!(op_count(&report, PaintOp::Fill), 1);
    assert_eq!(op_count(&report, PaintOp::Stroke), 0);
}

#[test]
fn cpu_frame_emits_one_cpu_replay_span_across_all_passes_and_keeps_pixels_identical() {
    let head = FrameHead {
        size: [32.0, 32.0],
        background: None,
    };
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        ..RasterOptions::default()
    };
    let build = || {
        let mut b =
            DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, opts.budget.clone()).unwrap();
        solid_fill(&mut b, [2.0, 2.0, 20.0, 20.0], RED);
        Ok(b.finish())
    };
    let without = render_frame(head, &opts, &NoAssets, build, &|| 0).unwrap();
    let session = ProfileSession::start("cpu-frame");
    let with = render_frame(head, &opts, &NoAssets, build, &|| 0).unwrap();
    let report = session.finish();

    assert_eq!(with.image.pixels, without.image.pixels);
    assert_eq!(stage_count(&report, Stage::CpuReplay), 1);
    // 2x supersample replays 4 passes, counting each executed fill honestly.
    assert_eq!(op_count(&report, PaintOp::Fill), 4);
}

#[test]
fn image_decode_fires_once_for_in_memory_and_streamed_variants() {
    let cases = [
        (
            "in-memory-png",
            OneAsset {
                bytes: small_png(),
                served: Served::InMemory,
            },
        ),
        (
            "streamed-png",
            OneAsset {
                bytes: small_png(),
                served: Served::Lazily,
            },
        ),
        (
            "streamed-jpeg",
            OneAsset {
                bytes: small_jpeg(),
                served: Served::Lazily,
            },
        ),
    ];
    let variant = ImageVariant::full("asset-1");
    for (label, assets) in cases {
        let session = ProfileSession::start(label);
        let decoded = CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::default())
            .decode_variant(&variant, "n1")
            .unwrap();
        assert!(decoded.is_ok(), "{label} failed to decode");
        let report = session.finish();
        assert_eq!(stage_count(&report, Stage::ImageDecode), 1, "{label}");
    }
}

#[test]
fn boolean_icon_textured_and_glyph_run_map_to_expected_ops() {
    let budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, budget).unwrap();

    // Boolean fill + stroke
    let a = rect(&mut b, [2.0, 2.0, 12.0, 12.0]);
    let c = rect(&mut b, [6.0, 6.0, 12.0, 12.0]);
    let leaf = |path| BooleanExpr::Leaf {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
    };
    let bool_id = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![leaf(a), leaf(c)],
        })
        .unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::Solid(RED),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::StrokeBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        weight: 2.0,
        align: StrokeAlign::Center,
        paint: ResolvedPaint::Solid(BLUE),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    // SVG icon -> Fill
    b.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#.to_owned(),
        transform: Transform2D::identity(),
        svg_size: [10.0, 10.0],
        node_size: [10.0, 10.0],
    })
    .unwrap();

    // Textured layer -> Blur (replays inner fill across 4 memoized source passes)
    let push = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: Some([0.0, 0.0, 16.0, 16.0]),
        })
        .unwrap();
    b.mark_texture_layer(
        push,
        TextureSpec {
            transform: Transform2D::identity(),
            node_size: [16.0, 16.0],
            noise_size: [4.0, 4.0],
            radius: 2.0,
            clip_to_shape: true,
            seed: 0,
        },
    )
    .unwrap();
    solid_fill(&mut b, [2.0, 2.0, 10.0, 10.0], RED);
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // Overlapping translucent glyph run -> single combined Fill op
    let g0 = b
        .push_path(PathData::rect([10.0, 10.0, 20.0, 20.0]))
        .unwrap();
    let g1 = b
        .push_path(PathData::rect([14.0, 10.0, 24.0, 20.0]))
        .unwrap();
    let half_red = ColorRgba::new(1.0, 0.0, 0.0, 0.5);
    for path in [g0, g1] {
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            node_size: [10.0, 10.0],
            paint: ResolvedPaint::Solid(half_red),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        b.mark_glyph(0).unwrap();
    }

    let dl = b.finish();
    let session = ProfileSession::start("extra-ops");
    let _ = replay_once(&dl, &NoAssets, 32);
    let report = session.finish();

    assert_eq!(op_count(&report, PaintOp::Stroke), 1);
    assert_eq!(op_count(&report, PaintOp::Blur), 1);
    // 1 FillBoolean + 1 DrawSvgIcon + 4 textured-source fills + 1 combined glyph run = 7.
    assert_eq!(op_count(&report, PaintOp::Fill), 7);
}

#[test]
fn culled_out_of_band_ops_do_not_increment_paint_op_counts() {
    let budget = RequestMemoryBudget::new(16 * 1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 40.0, 240.0], None, budget).unwrap();

    // Every command below sits at y = 200..220, far outside the visible band y = 0..20.
    let off_rect = rect(&mut b, [4.0, 200.0, 20.0, 20.0]);
    let off_rect_b = rect(&mut b, [8.0, 202.0, 20.0, 20.0]);

    // 1. Out-of-band stroke (reaches replay_stroke and is culled by draws_no_visible_row).
    b.push_cmd(PaintCmd::StrokePath {
        path: off_rect,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        stroke: stroke_spec(),
        paint: ResolvedPaint::Solid(BLUE),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    // 2. Out-of-band image-painted fill (bypasses index_after_hidden for diagnostics).
    b.push_cmd(PaintCmd::FillPath {
        path: off_rect,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::Image {
            asset_hash: "asset-1".to_owned(),
            node_id: "n-img".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: QuarterTurns::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        },
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    // 3. Out-of-band Boolean fill, Boolean stroke, and Boolean shadow.
    let leaf = |path| BooleanExpr::Leaf {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
    };
    let off_bool = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![leaf(off_rect), leaf(off_rect_b)],
        })
        .unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id: off_bool,
        transform: Transform2D::identity(),
        node_size: [24.0, 22.0],
        paint: ResolvedPaint::Solid(RED),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::StrokeBoolean {
        bool_id: off_bool,
        transform: Transform2D::identity(),
        node_size: [24.0, 22.0],
        weight: 2.0,
        align: StrokeAlign::Center,
        paint: ResolvedPaint::Solid(BLUE),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::DropShadow {
        source: EffectSource::Boolean(off_bool),
        color: BLUE,
        offset: [0.0, 2.0],
        radius: 2.0,
        spread: 0.0,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    })
    .unwrap();
    b.push_cmd(PaintCmd::InnerShadow {
        source: EffectSource::Boolean(off_bool),
        color: BLUE,
        offset: [0.0, 1.0],
        radius: 2.0,
        spread: 0.0,
        blend_mode: BlendMode::Normal,
    })
    .unwrap();

    // 4. Out-of-band inline image + SVG icon, plus singular (non-invertible) inline image.
    let inline = InlineImage::new(2, 2, vec![255; 16]).unwrap();
    let shift_off = Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 200.0,
    };
    b.push_cmd(PaintCmd::DrawInlineImage {
        image: inline.clone(),
        transform: shift_off,
        node_size: [12.0, 12.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::DrawInlineImage {
        image: inline,
        transform: Transform2D {
            m00: 0.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 0.0,
            m12: 0.0,
        },
        node_size: [12.0, 12.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#.to_owned(),
        transform: shift_off,
        svg_size: [10.0, 10.0],
        node_size: [10.0, 10.0],
    })
    .unwrap();

    let dl = b.finish();
    let assets = OneAsset {
        bytes: small_png(),
        served: Served::InMemory,
    };
    let mut target = Pixmap::new(40, 240).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: true,
        band_cull_pad_px: 0.0,
    };
    let mut backend = CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::new(32 * 1024 * 1024));
    let mut diags = Vec::new();
    let session = ProfileSession::start("culled-band");
    backend
        .replay_band_into_pixmap(&dl, &mut target, params, 0..20, &mut diags)
        .unwrap();
    let report = session.finish();

    assert_eq!(op_count(&report, PaintOp::Stroke), 0, "{:?}", report.ops);
    assert_eq!(op_count(&report, PaintOp::Fill), 0, "{:?}", report.ops);
    assert_eq!(op_count(&report, PaintOp::Shadow), 0, "{:?}", report.ops);
    assert_eq!(op_count(&report, PaintOp::Image), 0, "{:?}", report.ops);
}
