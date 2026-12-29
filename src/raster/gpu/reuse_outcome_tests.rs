use std::io::Cursor;

use super::device::VRAM_LIMIT;
use super::native::{RuntimeSlot, render_in_slot_reported};
use super::readback::gpu_or_skip;
use super::replay::GpuReplayTarget;
use super::replay::tests::{MIB, NoAssets, SIZE, fill, list_of};
use super::{FLATTEN_LIMIT, GpuOutcome, HOST_LIMIT, WORK_LIMIT};
use crate::ir::{BlendMode, BlurLook, FigmaRounding, ImageScaleMode, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, InlineImage, PaintCmd, PathId, ResolvedPaint,
};
use crate::traits::AssetLookup;

const TARGET: GpuReplayTarget = GpuReplayTarget {
    viewport_ts: Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    },
    eff_scale: 1.0,
    target_size: SIZE,
    background: None,
    rounding: FigmaRounding::DEFAULT,
    look: BlurLook::DEFAULT,
};

/// 1024x1024 pixels, whose decoding needs more than 12 MiB at any level.
const PROGRESSIVE_JPEG: &[u8] = include_bytes!("../../../tests/fixtures/progressive_1024.jpg");

struct OneAsset(String, Vec<u8>);

impl AssetLookup for OneAsset {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        (hash == self.0).then_some(self.1.as_slice())
    }
}

fn solid_png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba(pixel))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn image_fill(hash: &str) -> PaintCmd {
    let mut cmd = fill(PathId(0));
    if let PaintCmd::FillPath { paint, .. } = &mut cmd {
        *paint = ResolvedPaint::Image {
            asset_hash: hash.to_owned(),
            node_id: "img".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        };
    }
    cmd
}

fn icon_list(side: f32) -> DisplayList {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#2244cc"/></svg>"##;
    let bounds = [0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32];
    let mut builder =
        DisplayListBuilder::new(bounds, None, RequestMemoryBudget::new(8 * MIB)).unwrap();
    builder
        .push_cmd(PaintCmd::DrawSvgIcon {
            tinted_svg: svg.to_owned(),
            transform: Transform2D::identity(),
            svg_size: [16.0, 16.0],
            node_size: [side, side],
        })
        .unwrap();
    builder.finish()
}

fn inline_list(width: u32, height: u32) -> DisplayList {
    let pixels = vec![200u8; (width as usize) * (height as usize) * 4];
    let image = InlineImage::new(width, height, pixels).unwrap();
    let bounds = [0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32];
    let mut builder =
        DisplayListBuilder::new(bounds, None, RequestMemoryBudget::new(16 * MIB)).unwrap();
    builder
        .push_cmd(PaintCmd::DrawInlineImage {
            image,
            transform: Transform2D::identity(),
            node_size: [SIZE[0] as f32, SIZE[1] as f32],
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    builder.finish()
}

#[test]
fn memory_limited_outcome_never_reverts_to_clean_within_a_frame() {
    for first in [HOST_LIMIT, VRAM_LIMIT] {
        let mut outcome = GpuOutcome::Clean;
        outcome.note_limit(first);
        assert_eq!(outcome, GpuOutcome::MemoryLimited);
        for later in [
            WORK_LIMIT,
            FLATTEN_LIMIT,
            "MAX_GPU_TEXTURE_DIMENSION",
            HOST_LIMIT,
            VRAM_LIMIT,
        ] {
            outcome.note_limit(later);
            assert_eq!(outcome, GpuOutcome::MemoryLimited, "{first} -> {later}");
        }
    }

    for first in [WORK_LIMIT, FLATTEN_LIMIT, "MAX_GPU_TEXTURE_DIMENSION"] {
        let mut outcome = GpuOutcome::Clean;
        outcome.note_limit(first);
        assert_eq!(outcome, GpuOutcome::Clean);
        outcome.note_limit(HOST_LIMIT);
        assert_eq!(outcome, GpuOutcome::MemoryLimited);
        outcome.note_limit(first);
        assert_eq!(outcome, GpuOutcome::MemoryLimited);
    }
}

#[test]
fn reused_gpu_image_icon_and_inline_under_tight_budget_count_as_memory_limited() {
    if gpu_or_skip("reused_gpu_image_icon_and_inline_under_tight_budget").is_none() {
        return;
    }

    let slot = RuntimeSlot::default();
    let run = |dl: &DisplayList, assets: &dyn AssetLookup, cap: usize| {
        let budget = RequestMemoryBudget::new(cap);
        let (mut diags, mut outcome) = (Vec::new(), GpuOutcome::NoDevice);
        let (pixels, _res) =
            render_in_slot_reported(&slot, dl, TARGET, assets, &budget, &mut diags, &mut outcome)
                .unwrap();
        (pixels, outcome, budget.current_bytes())
    };

    // 1. Decoded image asset: 512x512 RGBA upload needs >= 2 MiB on host.
    let hash = "ab".repeat(32);
    let img_dl = list_of(vec![image_fill(&hash)]);
    let assets = OneAsset(hash, solid_png(512, 512, [40, 120, 220, 255]));
    let (warm_px, warm_outcome, _) = run(&img_dl, &assets, 32 * MIB);
    assert_eq!(warm_outcome, GpuOutcome::Clean);
    let (tight_px, tight_outcome, _) = run(&img_dl, &assets, MIB);
    assert_eq!(tight_px, warm_px, "reused image pixels must not change");
    assert_eq!(
        tight_outcome,
        GpuOutcome::MemoryLimited,
        "reused image under tight host budget must mark frame MemoryLimited"
    );
    let (next_px, next_outcome, _) = run(&img_dl, &assets, 32 * MIB);
    assert_eq!(next_px, warm_px);
    assert_eq!(
        next_outcome,
        GpuOutcome::Clean,
        "generous follow-up request must not inherit prior MemoryLimited flag"
    );

    // 2. Rasterized SVG icon: 512x512 icon needs >= 2 MiB (pixmap + staging) on host.
    let svg_dl = icon_list(512.0);
    let (warm_px, warm_outcome, _) = run(&svg_dl, &NoAssets, 32 * MIB);
    assert_eq!(warm_outcome, GpuOutcome::Clean);
    let (tight_px, tight_outcome, _) = run(&svg_dl, &NoAssets, MIB);
    assert_eq!(tight_px, warm_px, "reused icon pixels must not change");
    assert_eq!(
        tight_outcome,
        GpuOutcome::MemoryLimited,
        "reused icon under tight host budget must mark frame MemoryLimited"
    );

    // 3. Inline image: 512x512 staging needs 1 MiB on host.
    let inl_dl = inline_list(512, 512);
    let (warm_px, warm_outcome, _) = run(&inl_dl, &NoAssets, 32 * MIB);
    assert_eq!(warm_outcome, GpuOutcome::Clean);
    let (tight_px, tight_outcome, _) = run(&inl_dl, &NoAssets, 512 * 1024);
    assert_eq!(
        tight_px, warm_px,
        "reused inline image pixels must not change"
    );
    assert_eq!(
        tight_outcome,
        GpuOutcome::MemoryLimited,
        "reused inline image under tight host budget must mark frame MemoryLimited"
    );
}

#[test]
fn an_earlier_peak_of_the_request_does_not_hide_what_a_reused_image_needed() {
    if gpu_or_skip("an_earlier_peak_does_not_hide_what_a_reused_image_needed").is_none() {
        return;
    }
    let slot = RuntimeSlot::default();
    let hash = "cd".repeat(32);
    let dl = list_of(vec![image_fill(&hash)]);
    let assets = OneAsset(hash, PROGRESSIVE_JPEG.to_vec());
    let run = |budget: &RequestMemoryBudget| {
        let (mut diags, mut outcome) = (Vec::new(), GpuOutcome::NoDevice);
        let (pixels, _res) = render_in_slot_reported(
            &slot,
            &dl,
            TARGET,
            &assets,
            budget,
            &mut diags,
            &mut outcome,
        )
        .unwrap();
        (pixels, outcome)
    };

    let primed = RequestMemoryBudget::new(64 * MIB);
    primed.try_reserve(24 * MIB).unwrap().release();
    let (first, outcome) = run(&primed);
    assert_eq!(outcome, GpuOutcome::Clean);
    let (tight, outcome) = run(&RequestMemoryBudget::new(6 * MIB));
    assert_eq!(tight, first, "reused pixels must not change");
    assert_eq!(outcome, GpuOutcome::MemoryLimited);
    let (_, outcome) = run(&RequestMemoryBudget::new(32 * MIB));
    assert_eq!(outcome, GpuOutcome::Clean);
}
