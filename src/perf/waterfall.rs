//! Plain-text waterfall formatter for [`ProfileReport`].

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::types::{OpStat, ProfileCounters, ProfileNote, ProfileReport, StageStat};

const BAR_WIDTH: usize = 30;
const MIN_GPU_LABEL_WIDTH: usize = 20;

/// Formats a [`ProfileReport`] as an aligned plain-text waterfall without ANSI colour codes.
pub fn format_waterfall(report: &ProfileReport) -> String {
    let mut out = String::new();
    let wall_ms = sanitize_non_negative(report.wall_ms);
    let unattributed_ms = sanitize_non_negative(report.unattributed_ms);
    if report.label.is_empty() {
        let _ = writeln!(out, "Profile (wall {wall_ms:.2} ms)");
    } else {
        let _ = writeln!(out, "Profile: {} (wall {wall_ms:.2} ms)", report.label);
    }

    write_stages(&mut out, &report.stages, wall_ms, unattributed_ms);
    write_ops(&mut out, &report.ops);
    write_gpu_passes(&mut out, &report.gpu_passes);
    write_counters(&mut out, &report.counters);

    if let Some(cache) = report.cache {
        let _ = writeln!(out, "\nCache: {}", cache.as_str());
    }

    if !report.notes.is_empty() {
        out.push_str("\nNotes:\n");
        for note in &report.notes {
            let _ = writeln!(out, "  [{}] {}", note.code, note.message);
        }
    }

    out
}

/// Formats profile notes as standalone stderr lines when the waterfall itself is suppressed.
pub fn format_notes(notes: &[ProfileNote]) -> String {
    let mut out = String::new();
    for note in notes {
        let _ = writeln!(out, "note: [{}]: {}", note.code, note.message);
    }
    out
}

fn write_stages(out: &mut String, stages: &[StageStat], wall_ms: f64, unattributed_ms: f64) {
    let unattributed_share = if wall_ms > 0.0 {
        (unattributed_ms / wall_ms).clamp(0.0, 1.0) * 100.0
    } else {
        0.0
    };
    if stages.is_empty() {
        if unattributed_ms > 0.0 {
            let _ = writeln!(
                out,
                "\nUnattributed: {unattributed_ms:.2} ms ({unattributed_share:.1}% of wall)"
            );
        }
        return;
    }
    let mut ordered: Vec<&StageStat> = stages.iter().collect();
    ordered.sort_by(|a, b| {
        sanitize_non_negative(a.start_ms)
            .total_cmp(&sanitize_non_negative(b.start_ms))
            .then_with(|| a.stage.as_str().cmp(b.stage.as_str()))
    });

    let mut scale_ms = wall_ms;
    for stat in &ordered {
        let end = sanitize_non_negative(stat.start_ms) + sanitize_non_negative(stat.total_ms);
        if end > scale_ms {
            scale_ms = end;
        }
    }

    out.push_str("\nStages:\n");
    let _ = writeln!(
        out,
        "  {:<20}  {:>9}  {:>9}  {:>9}  {:>7}  waterfall",
        "stage", "start(ms)", "total(ms)", "self(ms)", "count"
    );
    for stat in ordered {
        let start_ms = sanitize_non_negative(stat.start_ms);
        let total_ms = sanitize_non_negative(stat.total_ms);
        let self_ms = sanitize_non_negative(stat.self_ms);
        let bar = render_bar(start_ms, total_ms, scale_ms);
        let _ = writeln!(
            out,
            "  {:<20}  {:>9.2}  {:>9.2}  {:>9.2}  {:>7}  [{bar}]",
            stat.stage.as_str(),
            start_ms,
            total_ms,
            self_ms,
            stat.count,
        );
    }
    let _ = writeln!(
        out,
        "  {:<20}  {:>9}  {:>9}  {:>9.2}  {:>7}  ({unattributed_share:.1}% of wall)",
        "unattributed", "", "", unattributed_ms, ""
    );
}

fn write_ops(out: &mut String, ops: &[OpStat]) {
    if ops.is_empty() {
        return;
    }
    let mut ordered: Vec<&OpStat> = ops.iter().collect();
    ordered.sort_by(|a, b| {
        sanitize_non_negative(b.self_ms)
            .total_cmp(&sanitize_non_negative(a.self_ms))
            .then_with(|| {
                sanitize_non_negative(b.total_ms).total_cmp(&sanitize_non_negative(a.total_ms))
            })
            .then_with(|| a.op.as_str().cmp(b.op.as_str()))
    });

    let total_self: f64 = ordered
        .iter()
        .map(|stat| sanitize_non_negative(stat.self_ms))
        .sum();

    out.push_str("\nOps (by self time):\n");
    let _ = writeln!(
        out,
        "  {:<20}  {:>9}  {:>9}  {:>7}  {:>6}",
        "op", "self(ms)", "total(ms)", "count", "share"
    );
    for stat in ordered {
        let self_ms = sanitize_non_negative(stat.self_ms);
        let total_ms = sanitize_non_negative(stat.total_ms);
        let share = if total_self > 0.0 {
            (self_ms / total_self) * 100.0
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "  {:<20}  {:>9.2}  {:>9.2}  {:>7}  {:>5.1}%",
            stat.op.as_str(),
            self_ms,
            total_ms,
            stat.count,
            share,
        );
    }
}

fn write_gpu_passes(out: &mut String, passes: &[super::types::GpuPass]) {
    if passes.is_empty() {
        return;
    }
    let mut grouped: BTreeMap<&str, (u64, f64)> = BTreeMap::new();
    for pass in passes {
        let entry = grouped.entry(pass.label.as_str()).or_insert((0, 0.0));
        entry.0 = entry.0.saturating_add(1);
        entry.1 += sanitize_non_negative(pass.duration_us);
    }

    let mut rows: Vec<(&str, u64, f64)> = grouped
        .into_iter()
        .map(|(label, (count, total_us))| (label, count, total_us))
        .collect();
    rows.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(b.0)));

    let label_w = rows
        .iter()
        .map(|(label, _, _)| label.len())
        .max()
        .unwrap_or(MIN_GPU_LABEL_WIDTH)
        .max(MIN_GPU_LABEL_WIDTH);

    out.push_str("\nGPU passes:\n");
    let _ = writeln!(
        out,
        "  {:<label_w$}  {:>9}  {:>9}  {:>7}",
        "pass", "total(ms)", "avg(ms)", "count"
    );
    for (label, count, total_us) in rows {
        let total_ms = total_us / 1_000.0;
        let avg_ms = if count > 0 {
            total_ms / count as f64
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "  {:<label_w$}  {:>9.3}  {:>9.3}  {:>7}",
            label, total_ms, avg_ms, count
        );
    }
}

fn write_counters(out: &mut String, counters: &ProfileCounters) {
    let entries: [(&str, u64, bool); 12] = [
        (
            "display_list_commands",
            counters.display_list_commands,
            false,
        ),
        ("textures_uploaded", counters.textures_uploaded, false),
        ("texture_upload_bytes", counters.texture_upload_bytes, true),
        ("buffer_upload_bytes", counters.buffer_upload_bytes, true),
        ("pipelines_compiled", counters.pipelines_compiled, false),
        ("gpu_submissions", counters.gpu_submissions, false),
        ("peak_surfaces", counters.peak_surfaces, false),
        ("peak_vram_bytes", counters.peak_vram_bytes, true),
        ("peak_request_bytes", counters.peak_request_bytes, true),
        ("cache_hits", counters.cache_hits, false),
        ("cache_misses", counters.cache_misses, false),
        ("cache_bypasses", counters.cache_bypasses, false),
    ];

    if entries.iter().all(|(_, value, _)| *value == 0) {
        return;
    }

    out.push_str("\nCounters:\n");
    for (name, value, is_bytes) in entries {
        if value == 0 {
            continue;
        }
        if is_bytes {
            let _ = writeln!(out, "  {name:<24}  {value:>10} ({})", format_bytes(value));
        } else {
            let _ = writeln!(out, "  {name:<24}  {value:>10}");
        }
    }
}

fn render_bar(start_ms: f64, total_ms: f64, scale_ms: f64) -> String {
    let mut buf = [' '; BAR_WIDTH];
    if scale_ms <= 0.0 {
        buf[0] = '#';
        return buf.into_iter().collect();
    }
    let start_ratio = (start_ms / scale_ms).clamp(0.0, 1.0);
    let end_ratio = ((start_ms + total_ms) / scale_ms).clamp(start_ratio, 1.0);
    let start_col = ((start_ratio * BAR_WIDTH as f64).floor() as usize).min(BAR_WIDTH - 1);
    let end_col = ((end_ratio * BAR_WIDTH as f64).ceil() as usize).clamp(start_col + 1, BAR_WIDTH);
    for slot in &mut buf[start_col..end_col] {
        *slot = '#';
    }
    buf.into_iter().collect()
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn sanitize_non_negative(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}
