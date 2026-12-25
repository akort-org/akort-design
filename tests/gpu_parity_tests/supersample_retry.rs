//! Order in which a frame over the GPU work cap steps down: 2x exact, 2x in slices, 2x with pyramid blurs, 1x.

use akort_design::error::DesignError;
use akort_design::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, RgbaImage, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId,
};
use akort_design::raster::gpu::MAX_GPU_TEXEL_OPS;
use tiny_skia::{PathBuilder, Rect};

use crate::{pixel_at, render_list, require_gpu_or_skip};

const SIZE: [u32; 2] = [1024, 512];
/// Blur radii at scale 1, which are also the sigmas in pixels of the 2x frame.
const LARGE: f32 = 56.0;
const SMALL: f32 = 24.0;
/// Shadows that each listed radius stands for, because one is little work beside the cap.
const STACK: usize = 4;
/// Upper bound of what a shadow costs per pixel besides its blur.
const SHADOW_OVERHEAD: u64 = 40;

const SLICES: &str = "GpuSliceRetry";
/// How many times [`SMALL`] exceeds the cap even in the most slices that a frame is cut into for its work.
const TOO_MANY: usize = 14;
const FALLBACK: &str = "GpuSupersampleFallback";

/// [`STACK`] shadows of an almost full-frame white rectangle per radius, all drawn with a Gaussian.
fn blurred_shadows(radii: &[f32]) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    let rect = Rect::from_xywh(16.0, 16.0, 992.0, 480.0).unwrap();
    builder
        .push_tiny_skia_path(&PathBuilder::from_rect(rect))
        .unwrap();
    for &radius in radii.iter().flat_map(|radius| [radius; STACK]) {
        let shadow = PaintCmd::DropShadow {
            source: EffectSource::Path {
                path: PathId(0),
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
            },
            color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            offset: [0.0; 2],
            radius,
            // Keeps it from the lattice.
            spread: 0.001,
            show_behind_node: true,
            blend_mode: BlendMode::Normal,
            is_layered: false,
        };
        builder.push_cmd(shadow).unwrap();
    }
    builder.finish()
}

/// Texel reads of the two exact passes of all [`STACK`] blurs in a frame `factor` times [`SIZE`].
fn exact_cost(radius: f32, factor: u32) -> u64 {
    let pixels = u64::from(SIZE[0] * factor) * u64::from(SIZE[1] * factor);
    let sigma = radius * factor as f32 * 0.5;
    STACK as u64 * 2 * pixels * (2 * (sigma * 3.0).ceil() as u64 + 1)
}

fn overhead(stacks: usize, factor: u32) -> u64 {
    let pixels = u64::from(SIZE[0] * factor) * u64::from(SIZE[1] * factor);
    SHADOW_OVERHEAD * pixels * (stacks * STACK) as u64
}

fn render(radii: &[f32]) -> (RgbaImage, Vec<CapabilityDiagnostic>) {
    render_list(&blurred_shadows(radii), SIZE, 1.0).unwrap()
}

fn codes(found: &[CapabilityDiagnostic]) -> Vec<&str> {
    // Present on every frame of a machine without a hardware GPU.
    let codes = found.iter().map(|d| d.code.as_str());
    codes.filter(|code| *code != "GpuSoftwareAdapter").collect()
}

fn assert_shows_the_rectangle(image: &RgbaImage) {
    let alpha = |x, y| pixel_at(image, x, y)[3];
    assert!(alpha(512, 256) >= 245, "centre {}", alpha(512, 256));
    // The more shadows lie over each other, the darker it gets.
    assert!(alpha(0, 0) <= 150, "corner {}", alpha(0, 0));
}

/// Needs no GPU.
#[test]
fn the_scenes_of_this_file_lie_on_their_side_of_the_cap() {
    let (large, small) = (exact_cost(LARGE, 2), exact_cost(SMALL, 2));
    // Exact large blurs leave a quarter of the cap to the rest of the frame.
    assert!(large + overhead(1, 2) < MAX_GPU_TEXEL_OPS / 4 * 3);
    assert!(large + small > MAX_GPU_TEXEL_OPS);
    assert!(2 * small + overhead(2, 2) < MAX_GPU_TEXEL_OPS);
    let many = TOO_MANY as u64;
    // A quarter of the frame has at least a quarter of the work.
    assert!(many * small / 4 > MAX_GPU_TEXEL_OPS);
    let single = exact_cost(LARGE, 1) + many * exact_cost(SMALL, 1) + overhead(TOO_MANY + 1, 1);
    assert!(single < MAX_GPU_TEXEL_OPS);
}

#[test]
fn a_frame_that_fits_at_2x_keeps_its_exact_blurs() {
    if !require_gpu_or_skip("a_frame_that_fits_at_2x_keeps_its_exact_blurs") {
        return;
    }
    for radii in [&[LARGE][..], &[SMALL], &[SMALL, SMALL]] {
        let (image, found) = render(radii);
        assert!(codes(&found).is_empty(), "{radii:?}: {found:?}");
        assert_shows_the_rectangle(&image);
    }
}

#[test]
fn a_frame_over_the_cap_is_retried_at_2x_in_slices_with_exact_blurs() {
    if !require_gpu_or_skip("a_frame_over_the_cap_is_retried_at_2x_in_slices") {
        return;
    }
    for radii in [&[LARGE, SMALL][..], &[LARGE, SMALL, SMALL, SMALL, SMALL]] {
        let (image, found) = render(radii);
        assert_eq!(codes(&found), [SLICES], "{radii:?}: {found:?}");
        assert!(found.iter().any(|d| {
            d.code == SLICES
                && d.message.contains("MAX_GPU_TEXEL_OPS")
                && d.message.contains(&format!("> {MAX_GPU_TEXEL_OPS})"))
        }));
        assert_shows_the_rectangle(&image);
    }
}

#[test]
fn a_frame_over_the_cap_even_in_slices_falls_back_to_1x() {
    if !require_gpu_or_skip("a_frame_over_the_cap_even_in_slices_falls_back_to_1x") {
        return;
    }
    // Without a large blur the pyramid retry would repeat the failed frame, so it is left out.
    let mut with_large = vec![LARGE];
    with_large.extend([SMALL; TOO_MANY]);
    for radii in [with_large.as_slice(), &[SMALL; TOO_MANY]] {
        let (image, found) = render(radii);
        // Nothing of the abandoned 2x attempts is reported, as the 1x blurs are exact.
        assert_eq!(codes(&found), [FALLBACK], "{radii:?}: {found:?}");
        assert_shows_the_rectangle(&image);
    }
}

#[test]
fn a_frame_without_a_smaller_attempt_fails_at_the_cap() {
    if !require_gpu_or_skip("a_frame_without_a_smaller_attempt_fails_at_the_cap") {
        return;
    }
    // Even the last attempt exceeds the cap: with one texel per pixel these radii give sigma 24, which is never approximated.
    let scale = 4.0;
    let stacks = 40;
    let radii = vec![SMALL * 2.0 / scale; stacks];
    assert!(exact_cost(SMALL * 2.0, 1) * stacks as u64 > MAX_GPU_TEXEL_OPS);
    let failed = render_list(&blurred_shadows(&radii), SIZE, scale);
    let Err(DesignError::LimitExceeded { limit, actual, max }) = failed else {
        panic!("{stacks} stacks of blurred shadows did not hit a limit");
    };
    assert_eq!((limit, max), ("MAX_GPU_TEXEL_OPS", MAX_GPU_TEXEL_OPS));
    assert!(actual > max, "{actual}");
}
