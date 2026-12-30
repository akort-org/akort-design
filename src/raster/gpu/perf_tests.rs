use std::borrow::Cow;
use std::sync::PoisonError;

use super::device::GpuContext;
use super::native::{RuntimeSlot, prewarm_slot, render_in_slot};
use super::pass_timer::{
    NOTE_RUNTIME_REBUILT, NOTE_TIMESTAMPS_UNAVAILABLE, PassSlot, RawPassTimestamp,
    TimestampDecision, commit_submitted, convert_timestamps, decide_timestamps, discard_pending,
    install_for_frame, next, pack_resolve_ranges, should_rebuild_for_timestamps,
    unavailable_note_message, with_chunk_queries_for_test,
};
use super::readback::{ensure_healthy, gpu_or_skip};
use super::replay::GpuReplayTarget;
use super::replay::tests::{MIB, NoAssets, SIZE, every_variant};
use crate::ir::{BlurLook, FigmaRounding, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::perf::{ProfileSession, Stage};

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

fn render_pixels(slot: &RuntimeSlot) -> Vec<u8> {
    let dl = every_variant();
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut diags = Vec::new();
    let (pixels, _charge) = render_in_slot(slot, &dl, TARGET, &NoAssets, &budget, &mut diags)
        .expect("GPU render should succeed");
    pixels
}

fn slot_device(slot: &RuntimeSlot) -> Option<wgpu::Device> {
    let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    guard.as_ref().map(|rt| rt.ctx.device.clone())
}

#[test]
fn gpu_init_future_stays_send() {
    fn assert_send<T: Send>(_: &T) {}
    let fut = GpuContext::new_headless_async();
    assert_send(&fut);
    drop(fut);
}

#[test]
fn timestamp_decision_pure_logic_covers_all_combinations() {
    let empty = wgpu::Features::empty();
    let ts = wgpu::Features::TIMESTAMP_QUERY;

    assert_eq!(decide_timestamps(false, empty), TimestampDecision::Inactive);
    assert_eq!(decide_timestamps(false, ts), TimestampDecision::Inactive);
    assert_eq!(
        decide_timestamps(true, empty),
        TimestampDecision::Unavailable
    );
    assert_eq!(decide_timestamps(true, ts), TimestampDecision::Enable);

    assert!(!should_rebuild_for_timestamps(false, empty, ts));
    assert!(!should_rebuild_for_timestamps(false, ts, ts));
    assert!(!should_rebuild_for_timestamps(true, ts, ts));
    assert!(!should_rebuild_for_timestamps(true, empty, empty));
    assert!(should_rebuild_for_timestamps(true, empty, ts));

    let msg = unavailable_note_message("MockGPU", wgpu::Backend::Vulkan);
    assert!(msg.contains("MockGPU"), "{msg}");
    assert!(msg.contains("TIMESTAMP_QUERY"), "{msg}");
}

#[test]
fn convert_timestamps_handles_ordering_zeros_and_invalid_inputs() {
    let ok = convert_timestamps(
        &[
            RawPassTimestamp {
                label: "frame-clear".to_owned(),
                begin: 1_000,
                end: 1_500,
            },
            RawPassTimestamp {
                label: "frame".to_owned(),
                begin: 2_000,
                end: 4_500,
            },
        ],
        2.0,
    )
    .unwrap();
    assert_eq!(ok.len(), 2);
    assert_eq!(ok[0].label, "frame-clear");
    assert!((ok[0].start_us - 0.0).abs() < 1e-6);
    assert!((ok[0].duration_us - 1.0).abs() < 1e-6);
    assert_eq!(ok[1].label, "frame");
    assert!((ok[1].start_us - 2.0).abs() < 1e-6);
    assert!((ok[1].duration_us - 5.0).abs() < 1e-6);

    assert!(convert_timestamps(&[], 1.0).unwrap().is_empty());

    let zeros = convert_timestamps(
        &[RawPassTimestamp {
            label: "frame".to_owned(),
            begin: 0,
            end: 0,
        }],
        1.0,
    );
    assert!(zeros.is_err());

    let reversed = convert_timestamps(
        &[RawPassTimestamp {
            label: "frame".to_owned(),
            begin: 500,
            end: 400,
        }],
        1.0,
    );
    assert!(reversed.is_err());

    for bad_period in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(convert_timestamps(&[], bad_period).is_err());
    }
}

#[test]
fn pack_resolve_ranges_skips_aborted_gaps_and_aligns_offsets() {
    let slot = |chunk, begin, end| PassSlot {
        label: Cow::Borrowed("p"),
        chunk,
        begin_query: begin,
        end_query: end,
    };
    let slots = vec![
        slot(0, 0, 1),
        // Queries 2..4 belonged to an aborted encoder and are omitted.
        slot(0, 4, 5),
        slot(0, 6, 7),
        slot(1, 0, 1),
    ];
    let (ranges, offsets, total) = pack_resolve_ranges(&slots);
    assert_eq!(ranges.len(), 3);
    assert_eq!(
        (
            ranges[0].chunk,
            &ranges[0].query_range,
            ranges[0].dst_offset
        ),
        (0, &(0..2), 0)
    );
    assert_eq!(
        (
            ranges[1].chunk,
            &ranges[1].query_range,
            ranges[1].dst_offset
        ),
        (0, &(4..8), 256)
    );
    assert_eq!(
        (
            ranges[2].chunk,
            &ranges[2].query_range,
            ranges[2].dst_offset
        ),
        (1, &(0..2), 512)
    );
    assert_eq!(offsets, vec![(0, 8), (256, 264), (272, 280), (512, 520)]);
    assert_eq!(total, 528);
    for r in &ranges {
        assert_eq!(r.dst_offset % wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT, 0);
    }
}

#[test]
fn profiled_gpu_frame_records_spans_counters_and_hardware_pass_timings() {
    let Some(probe) =
        gpu_or_skip("profiled_gpu_frame_records_spans_counters_and_hardware_pass_timings")
    else {
        return;
    };
    let supports_ts = probe
        .adapter
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY);
    drop(probe);

    let slot = RuntimeSlot::default();
    let session = ProfileSession::start("gpu-fresh");
    let pixels = render_pixels(&slot);
    let report = session.finish();
    assert!(!pixels.is_empty());

    for required in [
        Stage::GpuAdapterInit,
        Stage::GpuDeviceInit,
        Stage::GpuPipelineCompile,
        Stage::GpuUpload,
        Stage::GpuEncode,
        Stage::GpuSubmitWait,
        Stage::GpuReadback,
    ] {
        assert!(
            report.stages.iter().any(|s| s.stage == required),
            "missing stage {required:?} in {:?}",
            report.stages
        );
    }
    assert!(report.counters.pipelines_compiled > 0);
    assert!(report.counters.buffer_upload_bytes > 0);
    assert!(report.counters.textures_uploaded > 0);
    assert!(report.counters.texture_upload_bytes > 0);
    assert!(report.counters.gpu_submissions > 0);
    assert!(report.counters.peak_surfaces > 0);
    assert!(report.counters.peak_vram_bytes > 0);

    if supports_ts {
        assert!(
            !report.notes.iter().any(|n| n.code == "GpuTimestampsFailed"),
            "unexpected timestamp failure notes: {:?}",
            report.notes
        );
        assert!(
            !report.gpu_passes.is_empty(),
            "expected hardware GPU pass timings on adapter with TIMESTAMP_QUERY"
        );
        let total_us: f64 = report.gpu_passes.iter().map(|p| p.duration_us).sum();
        assert!(
            total_us > 0.0,
            "expected non-zero GPU pass duration, got {total_us}"
        );
        assert!(
            report.gpu_passes.iter().any(|p| p.label == "frame"),
            "expected `frame` pass in {:?}",
            report.gpu_passes
        );
        assert!(
            report.gpu_passes.iter().any(|p| p.label == "final-resolve"),
            "expected `final-resolve` pass in {:?}",
            report.gpu_passes
        );
        let min_start = report
            .gpu_passes
            .iter()
            .map(|p| p.start_us)
            .fold(f64::INFINITY, f64::min);
        assert!(
            min_start.abs() < 1e-6,
            "expected relative start from 0, got {min_start}"
        );
        for pass in &report.gpu_passes {
            assert!(
                pass.start_us >= 0.0 && pass.start_us.is_finite(),
                "{pass:?}"
            );
            assert!(
                pass.duration_us >= 0.0 && pass.duration_us.is_finite(),
                "{pass:?}"
            );
        }
        if std::env::var("AKORT_PRINT_PERF_SAMPLE").is_ok() {
            let mut out = String::new();
            out.push_str(&format!(
                "SAMPLE_4090 adapter={} wall_ms={:.3} passes={} total_gpu_us={:.2} counters={:?}\n",
                report.label,
                report.wall_ms,
                report.gpu_passes.len(),
                total_us,
                report.counters
            ));
            for s in &report.stages {
                out.push_str(&format!(
                    "  stage {:22} count={:3} start={:7.3}ms total={:7.3}ms self={:7.3}ms\n",
                    s.stage.as_str(),
                    s.count,
                    s.start_ms,
                    s.total_ms,
                    s.self_ms
                ));
            }
            for p in &report.gpu_passes {
                out.push_str(&format!(
                    "  pass  {:22} start={:8.2}us dur={:7.2}us\n",
                    p.label, p.start_us, p.duration_us
                ));
            }
            let _ = std::io::Write::write_all(&mut std::io::stderr(), out.as_bytes());
        }
    }
}

#[test]
fn profiling_preserves_pixels_on_fresh_and_cached_runtimes_without_unprofiled_rebuild() {
    let Some(probe) = gpu_or_skip("profiling_preserves_pixels_on_fresh_and_cached_runtimes") else {
        return;
    };
    let supports_ts = probe
        .adapter
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY);
    drop(probe);

    // 1. Fresh unprofiled baseline vs fresh profiled frame.
    let unprofiled_slot = RuntimeSlot::default();
    let baseline = render_pixels(&unprofiled_slot);
    let unprofiled_dev = slot_device(&unprofiled_slot).unwrap();

    let fresh_profiled_slot = RuntimeSlot::default();
    let session = ProfileSession::start("fresh-profiled");
    let fresh_profiled = render_pixels(&fresh_profiled_slot);
    let _ = session.finish();
    assert_eq!(fresh_profiled, baseline);

    // 2. Profiled frame after an unprofiled cached runtime rebuilds if adapter supports timestamps.
    let session = ProfileSession::start("after-unprofiled");
    let after_unprofiled = render_pixels(&unprofiled_slot);
    let report = session.finish();
    assert_eq!(after_unprofiled, baseline);
    let rebuilt_dev = slot_device(&unprofiled_slot).unwrap();
    if supports_ts {
        assert_ne!(rebuilt_dev, unprofiled_dev);
        assert!(
            report.notes.iter().any(|n| n.code == NOTE_RUNTIME_REBUILT),
            "expected rebuild note in {:?}",
            report.notes
        );
        assert!(!report.gpu_passes.is_empty());
    }

    // 3. Unprofiled frame after a profiled runtime NEVER rebuilds it and keeps identical pixels.
    let after_profiled = render_pixels(&unprofiled_slot);
    assert_eq!(after_profiled, baseline);
    assert_eq!(slot_device(&unprofiled_slot).unwrap(), rebuilt_dev);
}

#[test]
fn unsupported_timestamps_device_emits_unavailable_note_and_stays_healthy() {
    let Some(ctx) = gpu_or_skip("unsupported_timestamps_device_emits_unavailable_note") else {
        return;
    };
    // Created while unprofiled, so device lacks TIMESTAMP_QUERY regardless of adapter support.
    assert!(
        !ctx.device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
    );

    let session = ProfileSession::start("unsupported-ts");
    let timer = install_for_frame(&ctx);
    timer.finish_and_record(&ctx);
    let report = session.finish();

    assert!(report.gpu_passes.is_empty());
    let note = report
        .notes
        .iter()
        .find(|n| n.code == NOTE_TIMESTAMPS_UNAVAILABLE)
        .expect("expected GpuTimestampsUnavailable note");
    assert!(note.message.contains(&ctx.adapter_info.name), "{note:?}");
    ensure_healthy(&ctx).unwrap();
}

#[test]
fn pass_timer_grows_beyond_one_query_set_chunk() {
    let Some(probe) = gpu_or_skip("pass_timer_grows_beyond_one_query_set_chunk") else {
        return;
    };
    if !probe
        .adapter
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY)
    {
        return;
    }
    drop(probe);

    let baseline_slot = RuntimeSlot::default();
    let baseline = render_pixels(&baseline_slot);

    let slot = RuntimeSlot::default();
    let session = ProfileSession::start("multi-chunk");
    // 2 queries per chunk = 1 render pass per query set, forcing multiple query sets.
    let pixels = with_chunk_queries_for_test(2, || render_pixels(&slot));
    let report = session.finish();

    assert_eq!(pixels, baseline);
    assert!(
        !report.notes.iter().any(|n| n.code == "GpuTimestampsFailed"),
        "unexpected failure notes: {:?}",
        report.notes
    );
    assert!(
        report.gpu_passes.len() >= 3,
        "expected >= 3 passes across multiple 2-query chunks, got {:?}",
        report.gpu_passes
    );
    let total_us: f64 = report.gpu_passes.iter().map(|p| p.duration_us).sum();
    assert!(
        total_us > 0.0,
        "expected positive GPU pass duration, got {total_us}"
    );
}

#[test]
fn prewarm_with_profile_handle_captures_init_without_counting_lock_wait_as_encode() {
    if gpu_or_skip("prewarm_with_profile_handle").is_none() {
        return;
    }
    let slot = std::sync::Arc::new(RuntimeSlot::default());
    let started = std::sync::Arc::new(std::sync::Barrier::new(2));
    let session = ProfileSession::start("prewarm-capture");
    let handle = crate::perf::handle();
    let slot_bg = std::sync::Arc::clone(&slot);
    let started_bg = std::sync::Arc::clone(&started);
    let worker = std::thread::Builder::new()
        .name("gpu-prewarm-test".to_owned())
        .spawn(move || {
            let _entered = handle.enter();
            let guard = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
            started_bg.wait();
            if guard.is_none() {
                drop(guard);
                prewarm_slot(&slot_bg);
            }
        })
        .unwrap();

    // Release the main thread only once the worker has started; draw waits on the slot lock.
    started.wait();
    let pixels = render_pixels(&slot);
    worker.join().unwrap();
    let report = session.finish();

    assert!(!pixels.is_empty());
    let adapter = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuAdapterInit)
        .expect("missing gpu_adapter_init");
    let device = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuDeviceInit)
        .expect("missing gpu_device_init");
    let compile = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuPipelineCompile)
        .expect("missing gpu_pipeline_compile");
    let encode = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuEncode)
        .expect("missing gpu_encode");
    assert!(encode.start_ms >= adapter.start_ms);
    assert!(encode.start_ms >= device.start_ms);
    assert!(encode.start_ms >= compile.start_ms);
    assert!(report.counters.pipelines_compiled > 0);
}

#[test]
fn aborted_encoder_queries_are_skipped_without_failing_or_poisoning_device() {
    let Some(probe) = gpu_or_skip("aborted_encoder_queries_are_skipped") else {
        return;
    };
    if !probe
        .adapter
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY)
    {
        return;
    }
    drop(probe);

    let session = ProfileSession::start("aborted-encoder");
    let ctx = GpuContext::new_headless_blocking().unwrap();
    let timer = install_for_frame(&ctx);
    let tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("aborted-test-tex"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

    let run_clear = |label: &'static str, submit: bool| {
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let ts = next(label);
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            timestamp_writes: ts.writes(),
            ..Default::default()
        }));
        if submit {
            ctx.submit([encoder.finish()]);
            commit_submitted();
        } else {
            drop(encoder);
            discard_pending();
        }
    };

    run_clear("submitted-first", true);
    run_clear("aborted-middle", false);
    run_clear("submitted-last", true);
    super::readback::wait_for_submission(&ctx, None).unwrap();
    timer.finish_and_record(&ctx);
    ensure_healthy(&ctx).unwrap();

    let report = session.finish();
    assert!(
        !report.notes.iter().any(|n| n.code == "GpuTimestampsFailed"),
        "unexpected failure notes: {:?}",
        report.notes
    );
    let labels: Vec<&str> = report.gpu_passes.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(labels, vec!["submitted-first", "submitted-last"]);
}
