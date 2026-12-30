use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn nesting_and_self_time() {
    let session = ProfileSession::start("nesting");
    {
        let _outer = span(Stage::TaffyLayout);
        thread::sleep(Duration::from_millis(8));
        {
            let _inner = span(Stage::TextShape);
            thread::sleep(Duration::from_millis(12));
            {
                let _leaf = span(Stage::GlyphOutline);
                thread::sleep(Duration::from_millis(6));
            }
        }
        thread::sleep(Duration::from_millis(6));
    }
    let report = session.finish();

    assert_eq!(report.label, "nesting");
    assert_eq!(report.stages.len(), 3);
    assert_eq!(
        report.stages.iter().map(|s| s.stage).collect::<Vec<_>>(),
        vec![Stage::TaffyLayout, Stage::TextShape, Stage::GlyphOutline]
    );

    let outer = &report.stages[0];
    let inner = &report.stages[1];
    let leaf = &report.stages[2];

    assert_eq!(outer.count, 1);
    assert_eq!(inner.count, 1);
    assert_eq!(leaf.count, 1);
    assert!(outer.start_ms <= inner.start_ms);
    assert!(inner.start_ms <= leaf.start_ms);
    assert!(outer.total_ms > inner.total_ms);
    assert!(inner.total_ms > leaf.total_ms);
    assert!(outer.self_ms < outer.total_ms);
    assert!(inner.self_ms < inner.total_ms);
    assert!((leaf.self_ms - leaf.total_ms).abs() < 1e-6);

    let sum_self: f64 = report.stages.iter().map(|s| s.self_ms).sum();
    assert!(
        sum_self <= report.wall_ms + 1e-6,
        "sum_self ({sum_self}) exceeded wall_ms ({})",
        report.wall_ms
    );
    assert!(
        (sum_self - outer.total_ms).abs() < 1.0,
        "sum_self ({sum_self}) should match outer.total_ms ({})",
        outer.total_ms
    );
}

#[test]
fn recursion_of_one_stage_and_mutual_recursion() {
    let session = ProfileSession::start("direct-recursion");
    {
        let _outer = span(Stage::DisplayListRecord);
        thread::sleep(Duration::from_millis(8));
        {
            let _inner = span(Stage::DisplayListRecord);
            thread::sleep(Duration::from_millis(12));
        }
        thread::sleep(Duration::from_millis(8));
    }
    let report = session.finish();

    assert_eq!(report.stages.len(), 1);
    let stat = &report.stages[0];
    assert_eq!(stat.stage, Stage::DisplayListRecord);
    assert_eq!(stat.count, 2);
    assert!(
        stat.total_ms <= report.wall_ms + 1e-6,
        "recursive total_ms ({}) must not double-count beyond wall_ms ({})",
        stat.total_ms,
        report.wall_ms
    );
    assert!(
        (stat.self_ms - stat.total_ms).abs() < 1.0,
        "direct recursion self_ms ({}) should equal total_ms ({})",
        stat.self_ms,
        stat.total_ms
    );

    let session2 = ProfileSession::start("mutual-recursion");
    {
        let _a1 = span(Stage::TaffyLayout);
        thread::sleep(Duration::from_millis(6));
        {
            let _b = span(Stage::TextShape);
            thread::sleep(Duration::from_millis(10));
            {
                let _a2 = span(Stage::TaffyLayout);
                thread::sleep(Duration::from_millis(6));
            }
        }
    }
    let report2 = session2.finish();
    let a = report2
        .stages
        .iter()
        .find(|s| s.stage == Stage::TaffyLayout)
        .expect("TaffyLayout stat");
    let b = report2
        .stages
        .iter()
        .find(|s| s.stage == Stage::TextShape)
        .expect("TextShape stat");
    assert_eq!(a.count, 2);
    assert_eq!(b.count, 1);
    assert!(a.total_ms <= report2.wall_ms + 1e-6);
    assert!(a.self_ms < a.total_ms);
    assert!(b.self_ms < b.total_ms);
    assert!(a.self_ms + b.self_ms <= report2.wall_ms + 1e-6);
}

#[test]
fn event_cap_records_note_and_preserves_exact_totals() {
    let extra = 25usize;
    let total_spans = MAX_EVENTS + extra;
    let session = ProfileSession::start("event-cap");
    for _ in 0..total_spans {
        let _g = span(Stage::TextShape);
    }
    let report = session.finish();

    assert_eq!(report.events.len(), MAX_EVENTS);
    assert_eq!(report.stages.len(), 1);
    assert_eq!(report.stages[0].stage, Stage::TextShape);
    assert_eq!(report.stages[0].count, total_spans as u64);

    let cap_note = report
        .notes
        .iter()
        .find(|n| n.code == NOTE_EVENTS_CAPPED)
        .expect("EventsCapped note");
    assert!(
        cap_note.message.contains(&extra.to_string()),
        "note should mention {extra} dropped events: {}",
        cap_note.message
    );
    let expected_unattributed = (report.wall_ms - report.stages[0].self_ms).max(0.0);
    assert!(
        (report.unattributed_ms - expected_unattributed).abs() < 0.5,
        "unattributed_ms ({}) must remain exact past event cap (expected ~{expected_unattributed})",
        report.unattributed_ms
    );
}

#[test]
fn unattributed_time_excludes_worker_threads_and_handles_nested_stages() {
    let session = ProfileSession::start("unattributed-worker-nested");
    let h = handle();
    let worker = thread::spawn(move || {
        let _entered = h.enter();
        let _work = span(Stage::CpuReplay);
        thread::sleep(Duration::from_millis(35));
    });

    thread::sleep(Duration::from_millis(20));
    {
        let _outer = span(Stage::FigEncode);
        thread::sleep(Duration::from_millis(6));
        {
            let _inner = span(Stage::TextShape);
            let _paint = op(PaintOp::Fill);
            thread::sleep(Duration::from_millis(12));
        }
        thread::sleep(Duration::from_millis(6));
    }
    worker.join().expect("join worker");
    let report = session.finish();

    let fig_encode = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::FigEncode)
        .expect("FigEncode stat");
    let text_shape = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::TextShape)
        .expect("TextShape stat");
    let cpu_replay = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::CpuReplay)
        .expect("worker CpuReplay stat");
    assert!(cpu_replay.self_ms >= 25.0);

    let main_self_ms = fig_encode.self_ms + text_shape.self_ms;
    let expected_unattributed = (report.wall_ms - main_self_ms).max(0.0);
    assert!(
        (report.unattributed_ms - expected_unattributed).abs() < 0.5,
        "unattributed_ms ({}) != wall ({}) - main_self ({main_self_ms})",
        report.unattributed_ms,
        report.wall_ms
    );
    assert!(
        report.unattributed_ms >= 15.0,
        "worker time must not cancel main-thread unattributed_ms ({})",
        report.unattributed_ms
    );
}

#[test]
fn worker_thread_records_through_handle_and_render_pool() {
    let session = ProfileSession::start("worker-handle");
    let h = handle();
    let worker = thread::Builder::new()
        .name("perf-test-worker".to_owned())
        .spawn(move || {
            let _entered = h.enter();
            assert!(is_active());
            let _s = span(Stage::ImageDecode);
            let _o = op(PaintOp::Image);
            count(Counter::TexturesUploaded, 4);
            count(Counter::PeakSurfaces, 9);
            note("WorkerNote", || "from worker".to_owned());
        })
        .expect("spawn worker");
    worker.join().expect("join worker");

    let items = [1u32, 2, 3, 4];
    let out = crate::engine::render_pool::run_ordered(
        &items,
        2,
        |_idx, item| {
            let _s = span(Stage::CpuReplay);
            count(Counter::DisplayListCommands, u64::from(*item));
            *item * 2
        },
        |_| false,
    );
    assert_eq!(out, vec![2, 4, 6, 8]);

    let report = session.finish();
    let img = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::ImageDecode)
        .expect("worker ImageDecode stage");
    assert_eq!(img.count, 1);
    let replay = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::CpuReplay)
        .expect("pool CpuReplay stage");
    assert_eq!(replay.count, 4);
    assert_eq!(report.ops.len(), 1);
    assert_eq!(report.ops[0].op, PaintOp::Image);
    assert_eq!(report.counters.textures_uploaded, 4);
    assert_eq!(report.counters.peak_surfaces, 9);
    assert_eq!(report.counters.display_list_commands, 10);
    assert!(report.notes.iter().any(|n| n.code == "WorkerNote"));
    assert!(report.threads.iter().any(|t| t.name == "perf-test-worker"));
    assert!(report.events.iter().any(|e| e.tid > 0));
}

#[test]
fn two_sessions_on_two_threads_are_isolated() {
    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let t1 = thread::spawn(move || {
        let session = ProfileSession::start("thread-1");
        b1.wait();
        {
            let _s = span(Stage::FileRead);
            let _o = op(PaintOp::Fill);
            count(Counter::TexturesUploaded, 3);
            count(Counter::PeakVramBytes, 1024);
            set_cache(CacheOutcome::Hit);
            note("NoteA", || "first".to_owned());
            note("NoteA", || "duplicate ignored".to_owned());
        }
        b1.wait();
        session.finish()
    });

    let t2 = thread::spawn(move || {
        let session = ProfileSession::start("thread-2");
        b2.wait();
        {
            let _s = span(Stage::SvgEmit);
            let _o = op(PaintOp::Blur);
            count(Counter::GpuSubmissions, 7);
            count(Counter::PeakVramBytes, 4096);
            set_cache(CacheOutcome::Miss);
            note("NoteB", || "second".to_owned());
        }
        b2.wait();
        session.finish()
    });

    let r1 = t1.join().expect("join t1");
    let r2 = t2.join().expect("join t2");

    assert_eq!(r1.label, "thread-1");
    assert_eq!(r1.stages.len(), 1);
    assert_eq!(r1.stages[0].stage, Stage::FileRead);
    assert_eq!(r1.ops.len(), 1);
    assert_eq!(r1.ops[0].op, PaintOp::Fill);
    assert_eq!(r1.counters.textures_uploaded, 3);
    assert_eq!(r1.counters.gpu_submissions, 0);
    assert_eq!(r1.counters.peak_vram_bytes, 1024);
    assert_eq!(r1.cache, Some(CacheOutcome::Hit));
    assert_eq!(r1.notes.len(), 1);
    assert_eq!(r1.notes[0].code, "NoteA");
    assert_eq!(r1.notes[0].message, "first");

    assert_eq!(r2.label, "thread-2");
    assert_eq!(r2.stages.len(), 1);
    assert_eq!(r2.stages[0].stage, Stage::SvgEmit);
    assert_eq!(r2.ops.len(), 1);
    assert_eq!(r2.ops[0].op, PaintOp::Blur);
    assert_eq!(r2.counters.textures_uploaded, 0);
    assert_eq!(r2.counters.gpu_submissions, 7);
    assert_eq!(r2.counters.peak_vram_bytes, 4096);
    assert_eq!(r2.cache, Some(CacheOutcome::Miss));
    assert_eq!(r2.notes.len(), 1);
    assert_eq!(r2.notes[0].code, "NoteB");
}

#[test]
fn nested_sessions_on_same_thread_restore_outer() {
    let outer = ProfileSession::start("outer");
    {
        let _s1 = span(Stage::FileRead);
        let inner = ProfileSession::start("inner");
        {
            let _s2 = span(Stage::AkdParse);
            count(Counter::DisplayListCommands, 5);
        }
        let inner_report = inner.finish();
        assert_eq!(inner_report.stages.len(), 1);
        assert_eq!(inner_report.stages[0].stage, Stage::AkdParse);
        assert_eq!(inner_report.counters.display_list_commands, 5);
    }
    {
        let _s3 = span(Stage::LinkGraph);
    }
    let outer_report = outer.finish();
    assert_eq!(
        outer_report
            .stages
            .iter()
            .map(|s| s.stage)
            .collect::<Vec<_>>(),
        vec![Stage::FileRead, Stage::LinkGraph]
    );
    assert_eq!(outer_report.counters.display_list_commands, 0);
}

#[test]
fn nothing_recorded_when_inactive() {
    assert!(!is_active());
    let called = AtomicBool::new(false);
    {
        let _s = span(Stage::FileRead);
        let _o = op(PaintOp::Fill);
        count(Counter::DisplayListCommands, 99);
        set_cache(CacheOutcome::Hit);
        record_gpu_passes(
            std::time::Instant::now(),
            vec![GpuPass {
                label: "pass".to_owned(),
                start_us: 1.0,
                duration_us: 2.0,
            }],
        );
        note("ShouldNotRun", || {
            called.store(true, Ordering::Relaxed);
            "never".to_owned()
        });
        let h = handle();
        let _g = h.enter();
        assert!(!is_active());
    }
    assert!(!called.load(Ordering::Relaxed));

    // Even while another thread has an active session, this thread stays inactive.
    let barrier = Arc::new(Barrier::new(2));
    let b = Arc::clone(&barrier);
    let other = thread::spawn(move || {
        let session = ProfileSession::start("other");
        b.wait();
        b.wait();
        session.finish()
    });
    barrier.wait();
    assert!(!is_active());
    note("StillShouldNotRun", || {
        called.store(true, Ordering::Relaxed);
        "never".to_owned()
    });
    {
        let _s = span(Stage::PngEncode);
    }
    barrier.wait();
    let other_report = other.join().expect("join other");
    assert!(!called.load(Ordering::Relaxed));
    assert!(other_report.stages.is_empty());
    assert!(other_report.notes.is_empty());
}

#[test]
fn serde_round_trip_and_counters_and_gpu_passes() {
    let session = ProfileSession::start("round-trip");
    {
        let _s = span(Stage::GpuEncode);
        let _o1 = op(PaintOp::Blur);
        let _o2 = op(PaintOp::Fill);
        count(Counter::DisplayListCommands, 10);
        count(Counter::DisplayListCommands, 5);
        count(Counter::TexturesUploaded, 2);
        count(Counter::TextureUploadBytes, 4096);
        count(Counter::BufferUploadBytes, 512);
        count(Counter::PipelinesCompiled, 3);
        count(Counter::GpuSubmissions, 1);
        count(Counter::PeakSurfaces, 8);
        count(Counter::PeakSurfaces, 4);
        count(Counter::PeakVramBytes, 100);
        count(Counter::PeakVramBytes, 250);
        count(Counter::PeakRequestBytes, 500);
        count(Counter::PeakRequestBytes, 300);
        set_cache(CacheOutcome::Bypass);
        note("GpuTimestampsUnavailable", || "test adapter".to_owned());
        record_gpu_passes(
            std::time::Instant::now(),
            vec![GpuPass {
                label: "backdrop_blur".to_owned(),
                start_us: 12.5,
                duration_us: 45.25,
            }],
        );
    }
    let report = session.finish();
    assert!(!report.events.is_empty());
    assert_eq!(report.counters.display_list_commands, 15);
    assert_eq!(report.counters.peak_surfaces, 8);
    assert_eq!(report.counters.peak_vram_bytes, 250);
    assert_eq!(report.counters.peak_request_bytes, 500);
    assert_eq!(report.gpu_passes.len(), 1);

    let json = serde_json::to_string(&report).expect("serialize ProfileReport");
    assert!(!json.contains("\"events\""));
    assert!(!json.contains("\"threads\""));

    let mut decoded: ProfileReport =
        serde_json::from_str(&json).expect("deserialize ProfileReport");
    assert!(decoded.events.is_empty());
    assert!(decoded.threads.is_empty());

    let mut expected = report.clone();
    expected.events.clear();
    expected.threads.clear();
    // `serde_json` f64 parsing can differ by 1 ULP on arbitrary Instant-derived timestamps.
    assert!(
        (decoded.gpu_passes[0].start_us - expected.gpu_passes[0].start_us).abs() < 1e-12,
        "gpu_passes[0].start_us drifted: {} vs {}",
        decoded.gpu_passes[0].start_us,
        expected.gpu_passes[0].start_us
    );
    decoded.gpu_passes[0].start_us = expected.gpu_passes[0].start_us;
    assert_eq!(decoded, expected);
    decoded.events = report.events.clone();
    decoded.threads = report.threads.clone();
    assert_eq!(decoded, report);
}

#[test]
fn exact_stage_names_and_categories() {
    let expected: [(Stage, &str, StageCategory); Stage::COUNT] = [
        (Stage::FileRead, "file_read", StageCategory::Ingest),
        (Stage::FigZipOpen, "fig_zip_open", StageCategory::Ingest),
        (Stage::KiwiDecode, "kiwi_decode", StageCategory::Ingest),
        (Stage::AkdParse, "akd_parse", StageCategory::Ingest),
        (Stage::LinkGraph, "link_graph", StageCategory::Ingest),
        (Stage::FontDbInit, "font_db_init", StageCategory::Layout),
        (Stage::TaffyLayout, "taffy_layout", StageCategory::Layout),
        (Stage::TextShape, "text_shape", StageCategory::Layout),
        (Stage::GlyphOutline, "glyph_outline", StageCategory::Layout),
        (Stage::CacheKeyHash, "cache_key_hash", StageCategory::Cache),
        (Stage::CacheDlRead, "cache_dl_read", StageCategory::Cache),
        (Stage::FigEncode, "fig_encode", StageCategory::Cache),
        (
            Stage::DisplayListRecord,
            "display_list_record",
            StageCategory::Cpu,
        ),
        (Stage::CacheDlWrite, "cache_dl_write", StageCategory::Cache),
        (Stage::ImageDecode, "image_decode", StageCategory::Ingest),
        (Stage::GpuInitWait, "gpu_init_wait", StageCategory::Gpu),
        (
            Stage::GpuAdapterInit,
            "gpu_adapter_init",
            StageCategory::Gpu,
        ),
        (Stage::GpuDeviceInit, "gpu_device_init", StageCategory::Gpu),
        (
            Stage::GpuPipelineCompile,
            "gpu_pipeline_compile",
            StageCategory::Gpu,
        ),
        (Stage::GpuUpload, "gpu_upload", StageCategory::Gpu),
        (Stage::GpuEncode, "gpu_encode", StageCategory::Gpu),
        (Stage::GpuSubmitWait, "gpu_submit_wait", StageCategory::Gpu),
        (Stage::GpuReadback, "gpu_readback", StageCategory::Gpu),
        (Stage::CpuReplay, "cpu_replay", StageCategory::Cpu),
        (Stage::PngEncode, "png_encode", StageCategory::Output),
        (Stage::SvgEmit, "svg_emit", StageCategory::Output),
        (Stage::FileWrite, "file_write", StageCategory::Output),
    ];

    assert_eq!(Stage::ALL.len(), expected.len());
    for (idx, (stage, name, category)) in expected.into_iter().enumerate() {
        assert_eq!(Stage::ALL[idx], stage);
        assert_eq!(stage.as_str(), name);
        assert_eq!(stage.category(), category);
        let serialized = serde_json::to_string(&stage).expect("serialize stage");
        assert_eq!(serialized, format!("\"{name}\""));
        let round_trip: Stage = serde_json::from_str(&serialized).expect("deserialize stage");
        assert_eq!(round_trip, stage);
    }
}

#[test]
fn guard_send_bounds_match_contract() {
    trait NotSendFallback {
        const IS_SEND: bool = false;
    }
    struct Check<T>(std::marker::PhantomData<T>);
    impl<T> NotSendFallback for Check<T> {}
    impl<T: Send> Check<T> {
        const IS_SEND: bool = true;
    }

    const {
        assert!(Check::<SpanGuard>::IS_SEND, "SpanGuard must be Send");
        assert!(Check::<OpGuard>::IS_SEND, "OpGuard must be Send");
        assert!(
            Check::<ProfileHandle>::IS_SEND,
            "ProfileHandle must be Send"
        );
        assert!(
            !Check::<ProfileSession>::IS_SEND,
            "ProfileSession must be !Send"
        );
        assert!(
            !Check::<ProfileEnterGuard>::IS_SEND,
            "ProfileEnterGuard must be !Send"
        );
    }
}

#[test]
fn cross_thread_span_and_op_drop_records_note_without_disturbing_parents() {
    let session = ProfileSession::start("cross-thread-drop");
    let handle_for_peer = handle();

    {
        let _outer = span(Stage::GpuEncode);
        thread::sleep(Duration::from_millis(6));
        let moved_same_stage = span(Stage::GpuEncode);
        let moved_op = op(PaintOp::Blur);

        // Drop on a worker that ALSO has the same session entered and its own active frame #1.
        let peer = thread::spawn(move || {
            let _entered = handle_for_peer.enter();
            let _peer_own = span(Stage::CpuReplay);
            thread::sleep(Duration::from_millis(8));
            drop(moved_same_stage);
            drop(moved_op);
            thread::sleep(Duration::from_millis(4));
        });

        {
            let _child = span(Stage::GpuUpload);
            thread::sleep(Duration::from_millis(8));
        }
        peer.join().expect("join peer");
        thread::sleep(Duration::from_millis(6));
    }

    // A later GpuEncode on the origin thread must still record its own total_ms cleanly.
    {
        let _second = span(Stage::GpuEncode);
        thread::sleep(Duration::from_millis(8));
    }

    let report = session.finish();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.code == NOTE_SPAN_MOVED_THREAD),
        "expected SpanMovedThread note: {:?}",
        report.notes
    );
    assert!(
        report.ops.iter().all(|o| o.op != PaintOp::Blur),
        "moved op guard must not record timing: {:?}",
        report.ops
    );

    let encode = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuEncode)
        .expect("GpuEncode stat");
    let upload = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::GpuUpload)
        .expect("GpuUpload stat");
    let replay = report
        .stages
        .iter()
        .find(|s| s.stage == Stage::CpuReplay)
        .expect("peer CpuReplay stat");

    assert_eq!(encode.count, 2, "only the 2 unmoved GpuEncode spans count");
    assert_eq!(upload.count, 1);
    assert_eq!(replay.count, 1, "peer thread's own frame must stay intact");
    assert!(replay.total_ms >= 8.0);
    assert!(
        encode.total_ms >= 20.0,
        "outer + second GpuEncode totals must not be lost: {encode:?}"
    );
    assert!(
        (encode.total_ms - encode.self_ms - upload.total_ms).abs() < 1.5,
        "child duration must be subtracted from outer self_ms despite abandoned middle frame: encode={encode:?} upload={upload:?}"
    );
}

#[test]
fn cache_aggregation_tracks_single_mixed_and_counters() {
    let s_hit = ProfileSession::start("all-hits");
    set_cache(CacheOutcome::Hit);
    set_cache(CacheOutcome::Hit);
    let r_hit = s_hit.finish();
    assert_eq!(r_hit.cache, Some(CacheOutcome::Hit));
    assert_eq!(r_hit.counters.cache_hits, 2);
    assert_eq!(r_hit.counters.cache_misses, 0);
    assert_eq!(r_hit.counters.cache_bypasses, 0);

    let s_mixed = ProfileSession::start("mixed");
    set_cache(CacheOutcome::Miss);
    set_cache(CacheOutcome::Hit);
    set_cache(CacheOutcome::Bypass);
    let r_mixed = s_mixed.finish();
    assert_eq!(r_mixed.cache, Some(CacheOutcome::Mixed));
    assert_eq!(r_mixed.counters.cache_hits, 1);
    assert_eq!(r_mixed.counters.cache_misses, 1);
    assert_eq!(r_mixed.counters.cache_bypasses, 1);

    let s_bypass = ProfileSession::start("bypasses");
    set_cache(CacheOutcome::Bypass);
    set_cache(CacheOutcome::Bypass);
    let r_bypass = s_bypass.finish();
    assert_eq!(r_bypass.cache, Some(CacheOutcome::Bypass));
    assert_eq!(r_bypass.counters.cache_bypasses, 2);
}
