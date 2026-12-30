use super::*;
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    BgBlurSpec, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
};
use crate::traits::AssetLookup;
use tiny_skia::{PathBuilder, Rect, Transform};

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn push_rect(b: &mut DisplayListBuilder, w: f32, h: f32) -> crate::raster::display_list::PathId {
    let r = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, w, h).unwrap());
    b.push_tiny_skia_path(&r).unwrap()
}

fn wide_progressive_layer_dl(w: f32, h: f32) -> DisplayList {
    let mut b =
        DisplayListBuilder::new([0.0, 0.0, w, h], None, RequestMemoryBudget::default()).unwrap();
    let path = push_rect(&mut b, w, h);
    let push = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            bg_blurs: Vec::new(),
            layer_blur_radius: Some(1.0),
            bounds_hint: Some([0.0, 0.0, w, h]),
        })
        .unwrap();
    b.mark_progressive_layer_blur(
        push,
        ProgressiveBlurSpec {
            start: [w * 0.5, 0.0],
            end: [w * 0.5, h],
            start_radius: 0.0,
            end_radius: 1.0,
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        paint: ResolvedPaint::Solid(ColorRgba::new(0.2, 0.5, 0.8, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
        node_size: [w, h],
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.finish()
}

#[test]
fn wide_progressive_layer_charges_every_live_buffer() {
    let (w, h) = (2048_u32, 128_u32);
    let dl = wide_progressive_layer_dl(w as f32, h as f32);
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::One(0),
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    // 4 tiles wide x 1 tile tall: one cell table is ~4.4 MiB; old code charged 2x (~8.8 MiB) while holding ~17.6 MiB.
    let mut target = Pixmap::new(w, h).unwrap();
    let tight = RequestMemoryBudget::new(11 * 1024 * 1024);
    let err = CpuTinySkiaBackend::new(&NoAssets, tight.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "expected LimitExceeded under 11 MiB budget, got {err:?}"
    );
    assert_eq!(tight.current_bytes(), 0);

    let generous = RequestMemoryBudget::new(32 * 1024 * 1024);
    CpuTinySkiaBackend::new(&NoAssets, generous.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap();
    assert!(
        generous.peak_bytes() > 12 * 1024 * 1024,
        "expected peak > 12 MiB for the cells of both stages, the row buffers and the layer, got {}",
        generous.peak_bytes()
    );
    assert_eq!(generous.current_bytes(), 0);
}

#[test]
fn progressive_bg_canvas_charges_live_buffers_and_releases_guards() {
    let (w, h) = (256_u32, 256_u32);
    let mut b =
        DisplayListBuilder::new([0.0, 0.0, 64.0, 64.0], None, RequestMemoryBudget::default())
            .unwrap();
    let path = push_rect(&mut b, 64.0, 64.0);
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        paint: ResolvedPaint::Solid(ColorRgba::new(0.8, 0.2, 0.2, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
        node_size: [64.0, 64.0],
    })
    .unwrap();
    let bg = b
        .push_cmd(PaintCmd::BackgroundBlur {
            spec: BgBlurSpec {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                radius: 8.0,
                is_rect: true,
                is_in_round_clip: false,
                clip_shadow: None,
                cut: None,
                ink: None,
            },
            opacity: 1.0,
        })
        .unwrap();
    b.mark_progressive_bg_blur(
        bg,
        0,
        ProgressiveBlurSpec {
            start: [32.0, 0.0],
            end: [32.0, 64.0],
            start_radius: 0.0,
            end_radius: 8.0,
        },
    )
    .unwrap();
    let dl = b.finish();
    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(4.0, 4.0),
        eff_scale: 4.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut target = Pixmap::new(w, h).unwrap();
    let generous = RequestMemoryBudget::new(32 * 1024 * 1024);
    CpuTinySkiaBackend::new(&NoAssets, generous.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap();
    let peak = generous.peak_bytes();
    assert!(peak > 0);
    assert_eq!(generous.current_bytes(), 0);

    let tight = RequestMemoryBudget::new(peak.saturating_sub(64 * 1024));
    let err = CpuTinySkiaBackend::new(&NoAssets, tight.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight.current_bytes(), 0);
}
