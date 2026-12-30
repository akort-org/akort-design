use serde::Deserialize;

use super::*;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParsedTrace {
    display_time_unit: String,
    trace_events: Vec<ParsedTraceEvent>,
}

#[derive(Debug, Deserialize)]
struct ParsedTraceEvent {
    name: String,
    ph: String,
    pid: u32,
    tid: u32,
    cat: Option<String>,
    ts: Option<f64>,
    dur: Option<f64>,
    args: Option<ParsedArgs>,
}

#[derive(Debug, Deserialize)]
struct ParsedArgs {
    name: Option<String>,
    clock_correlation: Option<String>,
}

fn sample_full_report() -> ProfileReport {
    ProfileReport {
        label: "render minimal.akdesign".to_owned(),
        wall_ms: 40.0,
        unattributed_ms: 20.0,
        stages: vec![
            StageStat {
                stage: Stage::PngEncode,
                category: StageCategory::Output,
                count: 1,
                start_ms: 30.0,
                total_ms: 10.0,
                self_ms: 10.0,
            },
            StageStat {
                stage: Stage::FileRead,
                category: StageCategory::Ingest,
                count: 2,
                start_ms: 0.5,
                total_ms: 2.0,
                self_ms: 2.0,
            },
            StageStat {
                stage: Stage::GpuEncode,
                category: StageCategory::Gpu,
                count: 1,
                start_ms: 10.0,
                total_ms: 12.0,
                self_ms: 8.0,
            },
        ],
        ops: vec![
            OpStat {
                op: PaintOp::Fill,
                count: 10,
                total_ms: 6.0,
                self_ms: 4.0,
            },
            OpStat {
                op: PaintOp::Blur,
                count: 2,
                total_ms: 9.0,
                self_ms: 9.0,
            },
        ],
        gpu_passes: vec![
            GpuPass {
                label: "backdrop_blur".to_owned(),
                start_us: 100.0,
                duration_us: 600.0,
            },
            GpuPass {
                label: "final_resolve".to_owned(),
                start_us: 750.0,
                duration_us: 200.0,
            },
            GpuPass {
                label: "backdrop_blur".to_owned(),
                start_us: 1_000.0,
                duration_us: 400.0,
            },
        ],
        counters: ProfileCounters {
            display_list_commands: 120,
            textures_uploaded: 3,
            texture_upload_bytes: 8_192,
            buffer_upload_bytes: 0,
            pipelines_compiled: 0,
            gpu_submissions: 1,
            peak_surfaces: 4,
            peak_vram_bytes: 0,
            peak_request_bytes: 2_097_152,
            cache_hits: 0,
            cache_misses: 1,
            cache_bypasses: 0,
        },
        cache: Some(CacheOutcome::Miss),
        notes: vec![ProfileNote {
            code: "GpuTimestampsUnavailable".to_owned(),
            message: "adapter software does not support timestamps".to_owned(),
        }],
        events: vec![
            ProfileEvent {
                kind: ProfileEventKind::Stage(Stage::FileRead),
                tid: 0,
                start_us: 500.0,
                duration_us: 2_000.0,
            },
            ProfileEvent {
                kind: ProfileEventKind::Stage(Stage::GpuEncode),
                tid: 1,
                start_us: 10_000.0,
                duration_us: 12_000.0,
            },
            ProfileEvent {
                kind: ProfileEventKind::Op(PaintOp::Blur),
                tid: 1,
                start_us: 11_000.0,
                duration_us: 9_000.0,
            },
        ],
        threads: vec![
            ThreadInfo {
                tid: 0,
                name: "main".to_owned(),
            },
            ThreadInfo {
                tid: 1,
                name: "render-worker-1".to_owned(),
            },
        ],
    }
}

#[test]
fn waterfall_orders_stages_ops_gpu_passes_and_omits_ansi() {
    let report = sample_full_report();
    let text = format_waterfall(&report);

    assert!(!text.contains('\x1b'), "waterfall must have no ANSI codes");
    assert!(text.contains("Profile: render minimal.akdesign (wall 40.00 ms)"));

    let idx_read = text.find("file_read").expect("file_read");
    let idx_encode = text.find("gpu_encode").expect("gpu_encode");
    let idx_png = text.find("png_encode").expect("png_encode");
    assert!(
        idx_read < idx_encode && idx_encode < idx_png,
        "stages must be ordered by start_ms:\n{text}"
    );

    let ops_block = text
        .split("Ops (by self time):")
        .nth(1)
        .expect("ops section");
    let idx_blur = ops_block.find("blur").expect("blur op");
    let idx_fill = ops_block.find("fill").expect("fill op");
    assert!(
        idx_blur < idx_fill,
        "ops must be sorted by self_ms descending:\n{ops_block}"
    );

    let gpu_block = text.split("GPU passes:").nth(1).expect("gpu section");
    let idx_bg = gpu_block.find("backdrop_blur").expect("backdrop_blur");
    let idx_fr = gpu_block.find("final_resolve").expect("final_resolve");
    assert!(
        idx_bg < idx_fr,
        "GPU passes must sort by total duration:\n{gpu_block}"
    );
    assert!(
        gpu_block.contains("1.000"),
        "aggregated total 1.000 ms:\n{gpu_block}"
    );
    assert!(
        gpu_block.contains("0.500"),
        "aggregated avg 0.500 ms:\n{gpu_block}"
    );

    assert!(text.contains("display_list_commands"));
    assert!(text.contains("8.0 KiB"));
    assert!(text.contains("2.00 MiB"));
    assert!(!text.contains("buffer_upload_bytes"));
    assert!(!text.contains("pipelines_compiled"));
    assert!(!text.contains("peak_vram_bytes"));

    assert!(text.contains("Cache: miss"));
    assert!(
        text.contains("[GpuTimestampsUnavailable] adapter software does not support timestamps")
    );

    let stage_lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains('[') && l.contains(']') && l.contains('#'))
        .collect();
    assert_eq!(stage_lines.len(), 3);
    assert_eq!(stage_lines[0].len(), stage_lines[1].len());
    assert_eq!(stage_lines[1].len(), stage_lines[2].len());
    assert!(
        text.contains("unattributed") && text.contains("20.00") && text.contains("(50.0% of wall)"),
        "waterfall must show unattributed time and share under stages:\n{text}"
    );
}

#[test]
fn waterfall_omits_empty_sections_and_formats_standalone_notes() {
    let empty = ProfileReport {
        label: "check file.akd".to_owned(),
        wall_ms: 1.25,
        unattributed_ms: 0.0,
        stages: Vec::new(),
        ops: Vec::new(),
        gpu_passes: Vec::new(),
        counters: ProfileCounters::default(),
        cache: None,
        notes: Vec::new(),
        events: Vec::new(),
        threads: Vec::new(),
    };
    let text = format_waterfall(&empty);
    assert_eq!(text, "Profile: check file.akd (wall 1.25 ms)\n");
    assert!(!text.contains("Stages:"));
    assert!(!text.contains("Ops"));
    assert!(!text.contains("GPU passes:"));
    assert!(!text.contains("Counters:"));
    assert!(!text.contains("Cache:"));
    assert!(!text.contains("Notes:"));

    let notes_str = format_notes(&[ProfileNote {
        code: "EventsCapped".to_owned(),
        message: "dropped 5 events".to_owned(),
    }]);
    assert_eq!(notes_str, "note: [EventsCapped]: dropped 5 events\n");
    assert!(format_notes(&[]).is_empty());
}

#[test]
fn chrome_trace_serializes_metadata_cpu_events_and_anchored_gpu_passes() {
    let report = sample_full_report();
    let json = format_chrome_trace(&report).expect("serialize trace");
    let parsed: ParsedTrace = serde_json::from_str(&json).expect("deserialize trace");

    assert_eq!(parsed.display_time_unit, "ms");

    let meta: Vec<&ParsedTraceEvent> = parsed.trace_events.iter().filter(|e| e.ph == "M").collect();
    assert!(meta.iter().any(|e| e.name == "process_name"
        && e.pid == CPU_PID
        && e.args.as_ref().and_then(|a| a.name.as_deref()) == Some("CPU")));
    assert!(meta.iter().any(|e| e.name == "thread_name"
        && e.pid == CPU_PID
        && e.tid == 1
        && e.args.as_ref().and_then(|a| a.name.as_deref()) == Some("render-worker-1")));
    assert!(meta.iter().any(|e| e.name == "process_name"
        && e.pid == GPU_PID
        && e.args.as_ref().and_then(|a| a.name.as_deref()) == Some("GPU")));

    let complete: Vec<&ParsedTraceEvent> =
        parsed.trace_events.iter().filter(|e| e.ph == "X").collect();
    assert_eq!(complete.len(), 6);
    for ev in &complete {
        assert!(ev.ts.is_some(), "missing ts on {ev:?}");
        assert!(ev.dur.is_some(), "missing dur on {ev:?}");
        assert!(ev.cat.is_some(), "missing cat on {ev:?}");
        assert!(!ev.name.is_empty(), "empty name on {ev:?}");
    }

    let gpu_events: Vec<&ParsedTraceEvent> = complete
        .iter()
        .copied()
        .filter(|e| e.pid == GPU_PID)
        .collect();
    assert_eq!(gpu_events.len(), 3);
    assert_eq!(gpu_events[0].ts, Some(100.0));
    assert_eq!(gpu_events[1].ts, Some(750.0));
    assert_eq!(gpu_events[2].ts, Some(1_000.0));
    for ev in gpu_events {
        let args = ev.args.as_ref().expect("GPU pass args");
        assert!(
            args.clock_correlation
                .as_deref()
                .is_some_and(|s| s.contains("uncorrelated")),
            "expected uncorrelated clock note: {args:?}"
        );
    }
}

#[test]
fn chrome_trace_places_two_frames_gpu_passes_without_overlap() {
    use std::thread;
    use std::time::{Duration, Instant};

    let session = ProfileSession::start("two-gpu-frames");
    let frame1_start = Instant::now();
    record_gpu_passes(
        frame1_start,
        vec![
            GpuPass {
                label: "frame1_draw".to_owned(),
                start_us: 0.0,
                duration_us: 400.0,
            },
            GpuPass {
                label: "frame1_resolve".to_owned(),
                start_us: 400.0,
                duration_us: 200.0,
            },
        ],
    );
    thread::sleep(Duration::from_millis(10));
    let frame2_start = Instant::now();
    record_gpu_passes(
        frame2_start,
        vec![
            GpuPass {
                label: "frame2_draw".to_owned(),
                start_us: 0.0,
                duration_us: 300.0,
            },
            GpuPass {
                label: "frame2_resolve".to_owned(),
                start_us: 300.0,
                duration_us: 150.0,
            },
        ],
    );
    let report = session.finish();

    let json = format_chrome_trace(&report).expect("serialize two-frame trace");
    let parsed: ParsedTrace = serde_json::from_str(&json).expect("deserialize two-frame trace");
    let gpu_events: Vec<&ParsedTraceEvent> = parsed
        .trace_events
        .iter()
        .filter(|e| e.ph == "X" && e.pid == GPU_PID)
        .collect();
    assert_eq!(gpu_events.len(), 4);

    let f1_end = gpu_events[1].ts.expect("f1 ts") + gpu_events[1].dur.expect("f1 dur");
    let f2_start = gpu_events[2].ts.expect("f2 ts");
    assert!(
        f1_end < f2_start,
        "frame 2 passes ({f2_start} us) must start after frame 1 passes end ({f1_end} us)"
    );
    for ev in gpu_events {
        let note = ev
            .args
            .as_ref()
            .and_then(|a| a.clock_correlation.as_deref())
            .expect("clock_correlation arg");
        assert!(note.contains("uncorrelated"), "missing clock note: {note}");
    }
}

#[test]
fn chrome_trace_omits_gpu_process_when_no_gpu_passes() {
    let mut report = sample_full_report();
    report.gpu_passes.clear();
    let json = format_chrome_trace(&report).expect("serialize trace");
    let parsed: ParsedTrace = serde_json::from_str(&json).expect("deserialize trace");

    assert!(parsed.trace_events.iter().all(|e| e.pid != GPU_PID));
    assert_eq!(
        parsed.trace_events.iter().filter(|e| e.ph == "X").count(),
        3
    );
}
