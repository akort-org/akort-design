use std::collections::HashMap;

use super::lazy_pipeline::{LazyPipeline, LazyShader, Program, Target};
use super::native::{RuntimeSlot, prewarm_slot, render_in_slot};
use super::perf_tests::{TARGET, render_pixels};
use super::pipelines::{COLOR_FORMAT, GpuPipelines, depth_stencil};
use super::readback::{ensure_healthy, gpu_or_skip};
use super::replay::tests::{MIB, NoAssets, every_variant};
use crate::limits::RequestMemoryBudget;
use crate::perf::{ProfileSession, Stage};

fn compiled(pipes: &GpuPipelines) -> Vec<&'static str> {
    let compiled = pipes
        .declared
        .iter()
        .filter(|pipeline| pipeline.is_compiled());
    compiled.map(LazyPipeline::label).collect()
}

/// Compiles, counts and times each pipeline of the renderer; the only place where CI meets shaders that no scene draws with.
#[test]
fn every_declared_pipeline_compiles_exactly_once() {
    let Some(ctx) = gpu_or_skip("every_declared_pipeline_compiles_exactly_once") else {
        return;
    };
    let session = ProfileSession::start("compile-all");
    let pipes = GpuPipelines::new(&ctx.device);
    assert_eq!(compiled(&pipes), Vec::<&str>::new());
    for pipeline in &pipes.declared {
        let _: &wgpu::RenderPipeline = pipeline;
        assert!(pipeline.is_compiled());
        ensure_healthy(&ctx).unwrap_or_else(|error| panic!("{}: {error}", pipeline.label()));
    }
    pipes.compile_all();
    let report = session.finish();

    let declared = pipes.declared.len();
    assert_eq!(report.counters.pipelines_compiled, declared as u64);
    let mut stages = report.stages.iter();
    let stage = stages.find(|stage| stage.stage == Stage::GpuPipelineCompile);
    assert_eq!(stage.map(|stage| stage.count as usize), Some(declared));
}

#[test]
fn a_clip_variant_compiles_alone_and_its_family_shares_the_label() {
    let Some(ctx) = gpu_or_skip("a_clip_variant_compiles_alone") else {
        return;
    };
    let pipes = GpuPipelines::new(&ctx.device);
    let pair = &pipes.cover_direct_stencil_4x;
    let selected = pair.select(true);
    assert!(!selected.is_compiled(), "selecting is not using");
    let _: &wgpu::RenderPipeline = selected;
    assert!(pair.clipped.is_compiled() && !pair.unclipped.is_compiled());
    assert_eq!(compiled(&pipes), ["cover_direct_stencil_4x"]);
    ensure_healthy(&ctx).unwrap();
}

#[test]
fn a_frame_compiles_only_what_it_draws_with_and_a_second_one_nothing() {
    if gpu_or_skip("a_frame_compiles_only_what_it_draws_with").is_none() {
        return;
    }
    let slot = RuntimeSlot::default();
    prewarm_slot(&slot);
    let state = |slot: &RuntimeSlot| {
        let guard = slot.lock().unwrap();
        let pipes = &guard.as_ref().unwrap().pipes;
        let mut uses = HashMap::new();
        for label in compiled(pipes) {
            *uses.entry(label).or_insert(0_usize) += 1;
        }
        (uses, pipes.declared.len())
    };
    let profiled = |name| {
        let session = ProfileSession::start(name);
        let pixels = render_pixels(&slot);
        (pixels, session.finish().counters.pipelines_compiled)
    };
    // The first profiled frame may rebuild the runtime for its timestamps.
    let (first, count) = profiled("first");
    let (uses, declared) = state(&slot);
    assert_eq!(uses.values().sum::<usize>() as u64, count);
    assert!(
        count > 0 && (count as usize) < declared,
        "{count} of {declared}"
    );
    let (second, again) = profiled("second");
    assert_eq!((again, state(&slot).0), (0, uses));
    assert!(first == second);
}

#[test]
fn a_shader_that_breaks_during_a_frame_fails_that_frame_and_empties_the_slot() {
    if gpu_or_skip("a_shader_that_breaks_during_a_frame").is_none() {
        return;
    }
    let slot = RuntimeSlot::default();
    prewarm_slot(&slot);
    {
        let mut guard = slot.lock().unwrap();
        let runtime = guard.as_mut().unwrap();
        let device = &runtime.ctx.device;
        let shader = LazyShader::new(device, "broken.wgsl", "fn vs_fullscreen( {");
        let layout = device.create_pipeline_layout(&Default::default());
        let state = depth_stencil(wgpu::CompareFunction::Always, false, Default::default());
        let broken = Program::fullscreen(&shader, &layout, "vs_fullscreen").pipeline(
            "broken",
            "fs_broken",
            Target::msaa(COLOR_FORMAT).depth_stencil(state),
        );
        runtime.pipes.stencil_nonzero_4x = broken;
        ensure_healthy(&runtime.ctx).unwrap();
    }
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut diags = Vec::new();
    let error = render_in_slot(
        &slot,
        &every_variant(),
        TARGET,
        &NoAssets,
        &budget,
        &mut diags,
    )
    .map(|_| ())
    .unwrap_err()
    .to_string();
    assert!(error.contains("broken.wgsl"), "{error}");
    assert!(slot.lock().unwrap().is_none());
    assert!(
        !render_pixels(&slot).is_empty(),
        "a new runtime renders again"
    );
}
