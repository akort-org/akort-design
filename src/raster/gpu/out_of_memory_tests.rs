//! The VRAM budget allows a frame, but the adapter refuses one of its allocations.

use std::sync::PoisonError;

use super::GpuOutcome;
use super::device::{PoolTextureFormat, TextureKey};
use super::native::{RuntimeSlot, prewarm_slot, render_in_slot, render_in_slot_reported};
use super::readback::{ensure_healthy, gpu_or_skip, readback_texture_rgba_blocking};
use super::replay::tests::{MIB, NoAssets, Rendered, Rig, SIZE, every_variant, list_of};
use super::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use super::replay_state::UPLOAD_CHUNK_BYTES;
use crate::error::DesignError;
use crate::ir::{BlendMode, BlurLook, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{DisplayList, InlineImage, PaintCmd};

/// Large enough that at 2x its depth-stencil, and not an upload chunk, is the largest allocation.
const FRAME: [u32; 2] = [120, 90];
/// 4 samples of 8 bytes for each of the four pixels that 2x makes of one.
const DEPTH_2X: u64 = FRAME[0] as u64 * FRAME[1] as u64 * 4 * 4 * 8;
const _: () = assert!(DEPTH_2X / 4 > UPLOAD_CHUNK_BYTES);

fn view(target_size: [u32; 2]) -> GpuReplayTarget {
    GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size,
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    }
}

fn render(rig: &mut Rig, dl: &DisplayList) -> Rendered {
    render_at(rig, dl, FRAME)
}

fn render_at(rig: &mut Rig, dl: &DisplayList, size: [u32; 2]) -> Rendered {
    let mut found = Vec::new();
    let rendered =
        render_display_list_to_rgba_blocking(rig.resources(), dl, view(size), &mut found);
    rendered.map(|(pixels, _reservation)| (pixels, found))
}

fn assert_out_of_memory<T>(result: Result<T, DesignError>) {
    let Err(DesignError::Render(message)) = result else {
        panic!("expected an error that names the exhausted memory");
    };
    assert!(message.contains("GPU out of memory"), "{message}");
}

fn wide_image() -> PaintCmd {
    PaintCmd::DrawInlineImage {
        image: InlineImage::new(300, 300, vec![255; 300 * 300 * 4]).unwrap(),
        transform: Transform2D::identity(),
        node_size: [8.0, 8.0],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

#[test]
fn a_double_size_frame_the_adapter_refuses_becomes_a_reported_1x_frame() {
    let name = "a_double_size_frame_the_adapter_refuses";
    let (Some(mut rig), Some(mut single)) = (Rig::new(name), Rig::new(name)) else {
        return;
    };
    let dl = every_variant();
    let (double, plain_found) = render(&mut rig, &dl).unwrap();
    // No 2x frame fits these textures, and it is too small to be cut, so this is what a frame at 1x looks like.
    single.limit_texture_edge(2 * FRAME[0] - 1);
    let (expected, _) = render(&mut single, &dl).unwrap();
    assert_ne!(double, expected);

    let memory = rig.ctx.memory().simulated.clone();
    memory.refuse_above(DEPTH_2X - 1);
    let (pixels, mut found) = render(&mut rig, &dl).unwrap();
    assert!(pixels == expected);
    let at = found
        .iter()
        .position(|d| d.code == "GpuSupersampleFallback");
    let stepped = found.remove(at.unwrap());
    let reason = "2x supersampling failed (GPU out of memory: simulated); falling back to 1x";
    assert!(stepped.message.starts_with(reason), "{stepped:?}");
    assert_eq!(found, plain_found);
    ensure_healthy(&rig.ctx).unwrap();
    assert_eq!(rig.budget.current_bytes(), 0);

    // The refused textures must not come back from the pool once there is memory again.
    memory.refuse_above(u64::MAX);
    assert!(render(&mut rig, &dl).unwrap() == (double, plain_found));
}

/// Stands in for a pipeline whose own compilation ran out of memory, which wgpu keeps as an invalid handle.
#[test]
fn a_retry_never_draws_with_a_pipeline_that_failed_to_compile() {
    let name = "a_retry_never_draws_with_a_pipeline";
    let (Some(mut rig), Some(mut single)) = (Rig::new(name), Rig::new(name)) else {
        return;
    };
    let dl = every_variant();
    single.limit_texture_edge(2 * FRAME[0] - 1);
    let (expected, _) = render(&mut single, &dl).unwrap();

    rig.break_pipelines();
    rig.ctx.memory().simulated.refuse_above(DEPTH_2X - 1);
    let (pixels, found) = render(&mut rig, &dl).unwrap();
    assert!(found.iter().any(|d| d.code == "GpuSupersampleFallback"));
    assert!(pixels == expected);
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn a_frame_the_adapter_refuses_as_a_whole_is_drawn_in_slices_before_it_loses_quality() {
    // At 2x it has three tiles above each other.
    const TALL: [u32; 2] = [200, 600];
    const DEPTH_1X: u64 = 200 * 600 * 4 * 8;
    let Some(mut rig) = Rig::new("a_frame_the_adapter_refuses_as_a_whole") else {
        return;
    };
    // Its effects lie in the first slice, where no cut can reach them.
    let dl = every_variant();
    let (expected, plain_found) = render_at(&mut rig, &dl, TALL).unwrap();
    let memory = rig.ctx.memory().simulated.clone();
    memory.refuse_above(4 * DEPTH_1X - 1);
    let (pixels, mut found) = render_at(&mut rig, &dl, TALL).unwrap();
    assert!(pixels == expected);
    let at = found.iter().position(|d| d.code == "GpuSliceRetry");
    let retry = found.remove(at.unwrap());
    let reason = "2x supersampling failed (GPU out of memory: simulated); retrying at 2x in";
    assert!(retry.message.starts_with(reason), "{retry:?}");
    assert_eq!(found, plain_found);
    ensure_healthy(&rig.ctx).unwrap();
    assert_eq!(rig.budget.current_bytes(), 0);

    // One tile is still larger than the whole frame at 1x.
    memory.refuse_above(DEPTH_1X);
    let (_, found) = render_at(&mut rig, &dl, TALL).unwrap();
    let codes: Vec<_> = found.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"GpuSupersampleFallback"), "{codes:?}");
    assert!(!codes.contains(&"GpuSliceRetry"), "{codes:?}");
}

#[test]
fn refused_textures_buffers_and_images_fail_a_frame_that_cannot_shrink() {
    let list_with_image = list_of(vec![wide_image()]);
    for (what, dl, largest) in [
        ("everything", every_variant(), 0),
        (
            "the upload buffers",
            every_variant(),
            UPLOAD_CHUNK_BYTES - 1,
        ),
        ("an image", list_with_image, UPLOAD_CHUNK_BYTES),
    ] {
        let Some(mut rig) = Rig::new("refused_textures_buffers_and_images") else {
            return;
        };
        // Small enough that at 2x too only what `what` names is refused.
        let render = |rig: &mut Rig| {
            let (view, mut found) = (view(SIZE), Vec::new());
            render_display_list_to_rgba_blocking(rig.resources(), &dl, view, &mut found)
        };
        assert!(render(&mut rig).is_ok(), "{what} fits at first");
        rig.ctx.memory().simulated.refuse_above(largest);
        // The first frame left its image in the cache.
        rig.forget_images();
        assert_out_of_memory(render(&mut rig));
    }
}

#[test]
fn a_refused_readback_buffer_is_an_error() {
    let Some(ctx) = gpu_or_skip("a_refused_readback_buffer") else {
        return;
    };
    let key = TextureKey {
        width: SIZE[0],
        height: SIZE[1],
        format: PoolTextureFormat::Rgba8Unorm,
        sample_count: 1,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
    };
    let texture = ctx.memory().create_texture("finished-frame", key);
    ctx.memory().simulated.refuse_above(0);
    let (budget, [width, height]) = (RequestMemoryBudget::new(MIB), SIZE);
    let vram = ctx.vram_budget();
    let straight = Some(FigmaRounding::DEFAULT);
    let read =
        readback_texture_rgba_blocking(&ctx, vram, &budget, &texture, width, height, straight);
    assert_out_of_memory(read);
}

#[test]
fn a_failed_frame_frees_its_budget_and_the_next_one_gets_a_new_device() {
    if gpu_or_skip("a_failed_frame_frees_its_budget").is_none() {
        return;
    }
    let slot = RuntimeSlot::default();
    prewarm_slot(&slot);
    let budget = RequestMemoryBudget::new(8 * MIB);
    let render = |dl: &DisplayList| {
        let rendered = render_in_slot(&slot, dl, view(SIZE), &NoAssets, &budget, &mut Vec::new());
        let rendered = rendered.map(|(pixels, _reservation)| pixels);
        // The CPU fallback of `auto` goes on with this budget.
        assert_eq!(budget.current_bytes(), 0);
        rendered
    };
    let runtime = || slot.lock().unwrap_or_else(PoisonError::into_inner);
    let expected = render(&every_variant()).unwrap();
    let refuse = runtime().as_ref().unwrap().ctx.memory().simulated.clone();
    refuse.refuse_above(0);
    assert_out_of_memory(render(&every_variant()));
    assert!(runtime().is_none());
    assert!(render(&every_variant()).unwrap() == expected);
}

#[test]
fn a_refused_allocation_is_reported_whether_or_not_a_retry_saves_the_frame() {
    if gpu_or_skip("a_refused_allocation_is_reported").is_none() {
        return;
    }
    let slot = RuntimeSlot::default();
    prewarm_slot(&slot);
    let budget = RequestMemoryBudget::new(8 * MIB);
    let render = |refuse_above: u64, single_texel: bool| {
        if let Some(runtime) = slot.lock().unwrap().as_mut() {
            runtime.ctx.memory().simulated.refuse_above(refuse_above);
            runtime.ctx.single_texel = single_texel;
        }
        // Whatever an earlier frame left there must not survive.
        let (mut found, mut outcome) = (Vec::new(), GpuOutcome::MemoryLimited);
        let (dl, view) = (every_variant(), view(FRAME));
        let rendered = render_in_slot_reported(
            &slot,
            &dl,
            view,
            &NoAssets,
            &budget,
            &mut found,
            &mut outcome,
        );
        let fell_back = found.iter().any(|d| d.code == "GpuSupersampleFallback");
        let rendered = rendered.map(|(pixels, _reservation)| pixels);
        (rendered, fell_back, outcome)
    };
    let (double, fell_back, outcome) = render(u64::MAX, false);
    assert_eq!((fell_back, outcome), (false, GpuOutcome::Clean));

    let (single, fell_back, outcome) = render(DEPTH_2X - 1, false);
    assert_eq!((fell_back, outcome), (true, GpuOutcome::MemoryLimited));
    assert!(single.unwrap() != double.unwrap());

    // The error ends the runtime, so each of these frames needs a new one.
    for single_texel in [false, true] {
        prewarm_slot(&slot);
        let (failed, _, outcome) = render(0, single_texel);
        assert_out_of_memory(failed);
        assert_eq!(outcome, GpuOutcome::MemoryLimited, "{single_texel}");
    }
    let (_, _, outcome) = render(u64::MAX, false);
    assert_eq!(outcome, GpuOutcome::Clean);
}
