//! Chrome Trace Event (`traceEvents`) serialization from strictly typed structs.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::error::{DesignError, DesignResult};

use super::types::{ProfileEventKind, ProfileReport, Stage};

/// Process ID assigned to CPU thread tracks in exported Chrome traces.
pub const CPU_PID: u32 = 1;

/// Process ID assigned to GPU timestamp tracks in exported Chrome traces.
pub const GPU_PID: u32 = 2;

/// Annotation placed on GPU pass events because GPU and CPU clocks are not correlated.
pub const GPU_CLOCK_NOTE: &str = "uncorrelated; anchored to CPU gpu_encode start";

/// Top-level Chrome Trace Event JSON document.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeTrace {
    pub display_time_unit: &'static str,
    pub trace_events: Vec<ChromeTraceEvent>,
}

/// One Chrome trace event entry (`ph: "M"` metadata or `ph: "X"` complete span).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ChromeTraceEvent {
    Metadata(MetadataEvent),
    Complete(CompleteEvent),
}

/// Metadata event naming a process or thread track (`ph: "M"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetadataEvent {
    pub name: &'static str,
    pub ph: &'static str,
    pub pid: u32,
    pub tid: u32,
    pub args: MetadataNameArgs,
}

/// Payload for `process_name` and `thread_name` metadata events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetadataNameArgs {
    pub name: String,
}

/// Complete span event (`ph: "X"`) with microsecond timestamp and duration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompleteEvent {
    pub name: String,
    pub cat: &'static str,
    pub ph: &'static str,
    pub ts: f64,
    pub dur: f64,
    pub pid: u32,
    pub tid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<GpuPassArgs>,
}

/// Extra arguments attached to GPU pass events to explain clock placement.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GpuPassArgs {
    pub clock_correlation: &'static str,
    pub raw_gpu_start_us: f64,
}

/// Builds a typed [`ChromeTrace`] from a [`ProfileReport`].
pub fn build_chrome_trace(report: &ProfileReport) -> ChromeTrace {
    let extra_gpu_meta = if report.gpu_passes.is_empty() { 0 } else { 2 };
    let mut trace_events = Vec::with_capacity(
        1 + report.threads.len() + report.events.len() + report.gpu_passes.len() + extra_gpu_meta,
    );

    trace_events.push(metadata_event("process_name", CPU_PID, 0, "CPU".to_owned()));

    let mut seen_tids = BTreeSet::new();
    for thread in &report.threads {
        if seen_tids.insert(thread.tid) {
            trace_events.push(metadata_event(
                "thread_name",
                CPU_PID,
                thread.tid,
                thread.name.clone(),
            ));
        }
    }
    for event in &report.events {
        if seen_tids.insert(event.tid) {
            let fallback_name = if event.tid == 0 {
                "main".to_owned()
            } else {
                format!("worker-{}", event.tid)
            };
            trace_events.push(metadata_event(
                "thread_name",
                CPU_PID,
                event.tid,
                fallback_name,
            ));
        }
    }

    if !report.gpu_passes.is_empty() {
        trace_events.push(metadata_event("process_name", GPU_PID, 0, "GPU".to_owned()));
        trace_events.push(metadata_event(
            "thread_name",
            GPU_PID,
            0,
            "gpu_passes".to_owned(),
        ));
    }

    for event in &report.events {
        let (cat, name) = match event.kind {
            ProfileEventKind::Stage(stage) => {
                (stage.category().as_str(), stage.as_str().to_owned())
            }
            ProfileEventKind::Op(op) => ("op", op.as_str().to_owned()),
        };
        trace_events.push(ChromeTraceEvent::Complete(CompleteEvent {
            name,
            cat,
            ph: "X",
            ts: sanitize_non_negative(event.start_us),
            dur: sanitize_non_negative(event.duration_us),
            pid: CPU_PID,
            tid: event.tid,
            args: None,
        }));
    }

    if !report.gpu_passes.is_empty() {
        let anchor_us = gpu_encode_anchor_us(report);
        let min_gpu_start_us = report
            .gpu_passes
            .iter()
            .map(|pass| pass.start_us)
            .filter(|v| v.is_finite())
            .fold(f64::INFINITY, f64::min);
        let base_gpu_us = if min_gpu_start_us.is_finite() {
            min_gpu_start_us
        } else {
            0.0
        };

        for pass in &report.gpu_passes {
            let raw_start = if pass.start_us.is_finite() {
                pass.start_us
            } else {
                base_gpu_us
            };
            let offset_us = (raw_start - base_gpu_us).max(0.0);
            trace_events.push(ChromeTraceEvent::Complete(CompleteEvent {
                name: pass.label.clone(),
                cat: "gpu_pass",
                ph: "X",
                ts: anchor_us + offset_us,
                dur: sanitize_non_negative(pass.duration_us),
                pid: GPU_PID,
                tid: 0,
                args: Some(GpuPassArgs {
                    clock_correlation: GPU_CLOCK_NOTE,
                    raw_gpu_start_us: raw_start,
                }),
            }));
        }
    }

    ChromeTrace {
        display_time_unit: "ms",
        trace_events,
    }
}

/// Serializes a [`ProfileReport`] to a Chrome `traceEvents` JSON string.
pub fn format_chrome_trace(report: &ProfileReport) -> DesignResult<String> {
    let trace = build_chrome_trace(report);
    serde_json::to_string(&trace)
        .map_err(|err| DesignError::Internal(format!("failed to serialize chrome trace: {err}")))
}

fn metadata_event(name: &'static str, pid: u32, tid: u32, track_name: String) -> ChromeTraceEvent {
    ChromeTraceEvent::Metadata(MetadataEvent {
        name,
        ph: "M",
        pid,
        tid,
        args: MetadataNameArgs { name: track_name },
    })
}

fn gpu_encode_anchor_us(report: &ProfileReport) -> f64 {
    let from_events = report
        .events
        .iter()
        .filter(|event| event.kind == ProfileEventKind::Stage(Stage::GpuEncode))
        .map(|event| sanitize_non_negative(event.start_us))
        .reduce(f64::min);
    if let Some(ts) = from_events {
        return ts;
    }
    report
        .stages
        .iter()
        .find(|stat| stat.stage == Stage::GpuEncode)
        .map_or(0.0, |stat| sanitize_non_negative(stat.start_ms) * 1_000.0)
}

fn sanitize_non_negative(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}
