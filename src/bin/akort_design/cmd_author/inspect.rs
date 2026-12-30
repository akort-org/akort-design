use std::fmt::Write as _;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use akort_design::engine::inspect::{InspectDepth, InspectHit, InspectReport, InspectRequest};
use akort_design::engine::{ListCacheMode, ListCacheStatus, RenderRequest};
use akort_design::error::DesignResult;
use akort_design::ir::{
    BlendMode, ColorRgba, CornerRadii, EffectDetails, EffectKindDetails, LetterSpacing, LineHeight,
    MaskKind, PaintDetails, PaintKindDetails, RenderBackend, StrokeDetails, TypographyDetails,
};
use akort_design::raster::display_list::ClipKind;

use crate::args::{ParsedCmd, invalid_param};
use crate::io_util::write_file_atomic;

use super::json_out::{InspectFilesJson, emit_diagnostics_stderr};
use super::open_file;
use super::profile::{CliProfiler, print_inspect_json};

const MAX_TEXT_PREVIEW_CHARS: usize = 80;

pub(super) fn run_inspect(cmd: &ParsedCmd) -> DesignResult<u8> {
    let profiler = CliProfiler::start(cmd)?;
    let x = required_f32(cmd, "--x")?;
    let y = required_f32(cmd, "--y")?;
    let depth = parse_depth(cmd.opt("--depth"))?;
    let pad_px = cmd.opt_num("--pad")?.unwrap_or(24);
    let scale = cmd.opt_f32("--scale")?.unwrap_or(1.0);
    let max_edge = cmd.opt_num("--max-edge")?;
    let backend = cmd.opt_backend()?.unwrap_or(RenderBackend::Auto);
    let rounding = cmd.opt_rounding()?.unwrap_or_default();
    let look = cmd.opt_look()?.unwrap_or_default();
    let list_cache = if cmd.has("--no-cache") {
        ListCacheMode::Off
    } else {
        ListCacheMode::ReadWrite
    };
    let overlay = cmd.theme.to_overlay()?;
    let viewport = cmd.theme.to_viewport()?;
    let node = cmd.opt("--node");
    let out_dir = cmd.opt("--out");

    let png_compression = cmd.opt_png_compression()?.unwrap_or_default();
    let (engine, rel) = open_file(cmd)?;
    engine.set_png_compression(png_compression);
    let req = InspectRequest {
        x,
        y,
        depth,
        pad_px,
        render: RenderRequest {
            overlay,
            viewport,
            scale,
            max_edge,
            background: None,
            backend,
            rounding,
            look,
            emoji: cmd.opt_emoji()?,
            list_cache,
        },
    };
    let report = engine.inspect_at(&rel, node, &req)?;
    let files = out_dir
        .map(|dir| write_inspect_files(Path::new(dir), &report))
        .transpose()?;
    let profile = profiler.finish()?;

    if cmd.json {
        print_inspect_json(&report, files, profile.as_ref())?;
    } else {
        emit_diagnostics_stderr(&report.diagnostics);
        print!("{}", format_human_report(&report, files.as_ref()));
    }
    Ok(0)
}

fn required_f32(cmd: &ParsedCmd, flag: &str) -> DesignResult<f32> {
    cmd.opt_f32(flag)?
        .ok_or_else(|| invalid_param(format!("`inspect-at` requires {flag} <f32>")))
}

fn parse_depth(raw: Option<&str>) -> DesignResult<InspectDepth> {
    let Some(raw) = raw else {
        return Ok(InspectDepth::default());
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(InspectDepth::All);
    }
    let n = trimmed
        .parse::<usize>()
        .map_err(|_| invalid_param(format!("invalid `--depth` `{raw}`: expected N or `all`")))?;
    Ok(match NonZeroUsize::new(n) {
        None => InspectDepth::All,
        Some(count) => InspectDepth::Front(count),
    })
}

fn write_inspect_files(dir: &Path, report: &InspectReport) -> DesignResult<InspectFilesJson> {
    let _span = akort_design::perf::span(akort_design::perf::Stage::FileWrite);
    fs::create_dir_all(dir)?;
    let context_path = dir.join("context.png");
    write_file_atomic(&context_path, &report.context.png_bytes)?;
    let mut elements = Vec::with_capacity(report.hits.len());
    for (idx, hit) in report.hits.iter().enumerate() {
        let written = match &hit.element {
            Some(pic) => {
                let path = dir.join(format!("element_{idx}.png"));
                write_file_atomic(&path, &pic.png_bytes)?;
                Some(path.to_string_lossy().into_owned())
            }
            None => None,
        };
        elements.push(written);
    }
    Ok(InspectFilesJson {
        context: context_path.to_string_lossy().into_owned(),
        elements,
    })
}

fn format_human_report(report: &InspectReport, files: Option<&InspectFilesJson>) -> String {
    let mut out = String::new();
    let [r, g, b, a] = report.rgba;
    let _ = writeln!(
        out,
        "pixel ({}, {}) point ({}, {}) #{r:02x}{g:02x}{b:02x}{a:02x} | {}x{} @{}x | backend {} | cache {}",
        report.pixel[0],
        report.pixel[1],
        report.point[0],
        report.point[1],
        report.picture_size[0],
        report.picture_size[1],
        report.scale_applied,
        report.backend_used,
        cache_status_label(report.list_cache),
    );
    if let Some(files) = files {
        let _ = writeln!(
            out,
            "context: {} ({}x{} at {},{})",
            files.context,
            report.context.size[0],
            report.context.size[1],
            report.context.origin_px[0],
            report.context.origin_px[1],
        );
    }
    if report.hits.is_empty() {
        out.push_str("(no hit)\n");
        return out;
    }
    for (idx, hit) in report.hits.iter().enumerate() {
        let element_path = files
            .and_then(|f| f.elements.get(idx))
            .and_then(|p| p.as_deref());
        write_hit_block(&mut out, idx, hit, element_path);
    }
    if report.has_more {
        out.push_str("... more nodes lie below (use --depth all to show all)\n");
    }
    out
}

fn write_hit_block(out: &mut String, idx: usize, hit: &InspectHit, element_path: Option<&str>) {
    let d = &hit.details;
    let display_id = akort_design::ir::scoped_id::human_node_id(hit.node_id.as_str());
    let _ = write!(out, "[{idx}] {:?} {:?} id={display_id}", d.kind, d.name,);
    if hit.occurrence_id.as_str() != hit.node_id.as_str() {
        let _ = write!(out, " occ={}", hit.occurrence_id.as_str());
    }
    out.push('\n');

    if let Some(span) = &d.source {
        match span.position() {
            Some((line, col)) => {
                let _ = writeln!(out, "  source: {}:{line}:{col}", span.file);
            }
            None => {
                let _ = writeln!(out, "  source: {}", span.file);
            }
        }
    }

    let _ = writeln!(
        out,
        "  world: {}  local: {}",
        fmt_box(hit.world_bounds),
        fmt_box(hit.local_bounds),
    );

    let mut style = format!("opacity: {}", fmt_f32(d.opacity));
    if (hit.effective_opacity - d.opacity).abs() > 1e-4 {
        let _ = write!(style, " (effective {})", fmt_f32(hit.effective_opacity));
    }
    let _ = write!(style, "  blend: {:?}", d.blend_mode);
    if d.clips_content {
        style.push_str("  clips");
    }
    if let Some(radius) = fmt_radii(d.corner_radii, d.corner_smoothing) {
        let _ = write!(style, "  radius: {radius}");
    }
    let _ = writeln!(out, "  {style}");

    if !hit.clips.is_empty() {
        let items: Vec<String> = hit
            .clips
            .iter()
            .map(|c| {
                let kind = match c.kind {
                    ClipKind::Clip => "clip",
                    ClipKind::InvertedClip => "inverted-clip",
                    ClipKind::Mask(MaskKind::Alpha) => "mask(alpha)",
                    ClipKind::Mask(MaskKind::Vector) => "mask(vector)",
                    ClipKind::Mask(MaskKind::Luminance) => "mask(luminance)",
                };
                match &c.owner {
                    Some(owner) => format!("{kind}({})", owner.as_str()),
                    None => kind.to_owned(),
                }
            })
            .collect();
        let _ = writeln!(out, "  clips: {}", items.join(", "));
    }

    if !d.fills.is_empty() {
        let items: Vec<String> = d.fills.iter().map(fmt_paint).collect();
        let _ = writeln!(out, "  fills: {}", items.join("; "));
    }
    if !d.strokes.is_empty() {
        let items: Vec<String> = d.strokes.iter().map(fmt_stroke).collect();
        let _ = writeln!(out, "  strokes: {}", items.join("; "));
    }
    if !d.effects.is_empty() {
        let items: Vec<String> = d.effects.iter().map(fmt_effect).collect();
        let _ = writeln!(out, "  effects: {}", items.join("; "));
    }
    if let Some(t) = &d.typography {
        let _ = writeln!(out, "  text: {}", fmt_typography(t));
    }
    if !d.tokens.is_empty() {
        let items: Vec<String> = d.tokens.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let _ = writeln!(out, "  tokens: {}", items.join(", "));
    }
    if !d.styles.is_empty() {
        let items: Vec<String> = d.styles.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let _ = writeln!(out, "  styles: {}", items.join(", "));
    }
    if let Some(comp) = &d.component {
        let _ = writeln!(out, "  component: {:?} ({})", comp.name, comp.id.as_str());
    }
    if let Some(inst) = &hit.instance {
        let _ = write!(out, "  instance: {}", inst.occurrence_id.as_str());
        if let Some(comp) = &inst.component
            && d.component.as_ref() != Some(comp)
        {
            let _ = write!(out, " -> {:?} ({})", comp.name, comp.id.as_str());
        }
        out.push('\n');
    }
    if !hit.ancestors.is_empty() {
        let crumbs: Vec<String> = hit
            .ancestors
            .iter()
            .map(|a| format!("{:?} {:?}", a.kind, a.name))
            .collect();
        let _ = writeln!(out, "  ancestors: {}", crumbs.join(" > "));
    }
    if let (Some(path), Some(pic)) = (element_path, &hit.element) {
        let _ = writeln!(
            out,
            "  element: {path} ({}x{} at {},{})",
            pic.size[0], pic.size[1], pic.origin_px[0], pic.origin_px[1],
        );
    }
}

fn cache_status_label(status: ListCacheStatus) -> &'static str {
    match status {
        ListCacheStatus::Off => "off",
        ListCacheStatus::Hit => "hit",
        ListCacheStatus::Stored => "stored",
        ListCacheStatus::Rebuilt => "rebuilt",
        ListCacheStatus::Unavailable => "unavailable",
    }
}

fn fmt_f32(v: f32) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn fmt_box(b: [f32; 4]) -> String {
    format!(
        "[{}, {}, {}, {}]",
        fmt_f32(b[0]),
        fmt_f32(b[1]),
        fmt_f32(b[2]),
        fmt_f32(b[3])
    )
}

fn fmt_color_hex8(c: ColorRgba) -> String {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        to_u8(c.r),
        to_u8(c.g),
        to_u8(c.b),
        to_u8(c.a)
    )
}

fn fmt_radii(r: CornerRadii, smoothing: f32) -> Option<String> {
    let all = [r.top_left, r.top_right, r.bottom_right, r.bottom_left];
    if all.iter().all(|v| *v == 0.0) {
        return None;
    }
    let mut s = if all.iter().all(|v| *v == all[0]) {
        fmt_f32(all[0])
    } else {
        format!(
            "{}/{}/{}/{}",
            fmt_f32(all[0]),
            fmt_f32(all[1]),
            fmt_f32(all[2]),
            fmt_f32(all[3])
        )
    };
    if smoothing > 0.0 {
        let _ = write!(s, " (smooth {})", fmt_f32(smoothing));
    }
    Some(s)
}

fn fmt_paint(p: &PaintDetails) -> String {
    let mut s = match &p.kind {
        PaintKindDetails::Solid { color, token } => match token {
            Some(tok) => format!("{} ({tok})", fmt_color_hex8(*color)),
            None => fmt_color_hex8(*color),
        },
        PaintKindDetails::Gradient { shape, stops, .. } => {
            let stop_strs: Vec<String> = stops
                .iter()
                .map(|st| {
                    let pos = format!("{}%", fmt_f32(st.position * 100.0));
                    match &st.token {
                        Some(tok) => format!("{} ({tok})@{pos}", fmt_color_hex8(st.color)),
                        None => format!("{}@{pos}", fmt_color_hex8(st.color)),
                    }
                })
                .collect();
            format!("{shape:?}({})", stop_strs.join(", "))
        }
        PaintKindDetails::Image { asset, scale_mode } => format!("image({asset}, {scale_mode:?})"),
        PaintKindDetails::Video { poster } => match poster {
            Some(p) => format!("video(poster={p})"),
            None => "video".to_owned(),
        },
        PaintKindDetails::Pattern => "pattern".to_owned(),
        PaintKindDetails::Custom { name } => format!("custom({name})"),
    };
    let mut extras = Vec::new();
    if !p.visible {
        extras.push("hidden".to_owned());
    }
    if (p.opacity - 1.0).abs() > 1e-4 {
        extras.push(format!("opacity={}", fmt_f32(p.opacity)));
    }
    if !matches!(p.blend_mode, BlendMode::Normal | BlendMode::PassThrough) {
        extras.push(format!("blend={:?}", p.blend_mode));
    }
    if !extras.is_empty() {
        let _ = write!(s, " [{}]", extras.join(", "));
    }
    s
}

fn fmt_stroke(st: &StrokeDetails) -> String {
    let mut s = format!(
        "{}px {:?} {}",
        fmt_f32(st.weight),
        st.align,
        fmt_paint(&st.paint)
    );
    if !st.dash_pattern.is_empty() {
        let dashes: Vec<String> = st.dash_pattern.iter().map(|v| fmt_f32(*v)).collect();
        let _ = write!(s, " dash=[{}]", dashes.join(","));
    }
    s
}

fn fmt_effect(eff: &EffectDetails) -> String {
    let mut s = match &eff.kind {
        EffectKindDetails::DropShadow {
            color,
            offset,
            radius,
            spread,
        } => format!(
            "drop-shadow({}, {},{}, r={}, spread={})",
            fmt_color_hex8(*color),
            fmt_f32(offset[0]),
            fmt_f32(offset[1]),
            fmt_f32(*radius),
            fmt_f32(*spread),
        ),
        EffectKindDetails::InnerShadow {
            color,
            offset,
            radius,
            spread,
        } => format!(
            "inner-shadow({}, {},{}, r={}, spread={})",
            fmt_color_hex8(*color),
            fmt_f32(offset[0]),
            fmt_f32(offset[1]),
            fmt_f32(*radius),
            fmt_f32(*spread),
        ),
        EffectKindDetails::LayerBlur { radius } => format!("layer-blur(r={})", fmt_f32(*radius)),
        EffectKindDetails::BackgroundBlur { radius } => {
            format!("bg-blur(r={})", fmt_f32(*radius))
        }
        EffectKindDetails::Other { name } => name.clone(),
    };
    if !eff.visible {
        s.push_str(" [hidden]");
    }
    if !matches!(eff.blend_mode, BlendMode::Normal | BlendMode::PassThrough) {
        let _ = write!(s, " [blend={:?}]", eff.blend_mode);
    }
    s
}

fn fmt_typography(t: &TypographyDetails) -> String {
    let mut preview = String::new();
    let mut chars = t.text.chars();
    for ch in chars.by_ref().take(MAX_TEXT_PREVIEW_CHARS) {
        match ch {
            '\n' => preview.push_str("\\n"),
            '\r' => preview.push_str("\\r"),
            '\t' => preview.push_str("\\t"),
            c => preview.push(c),
        }
    }
    if chars.next().is_some() {
        preview.push_str("...");
    }
    let mut s = format!("{preview:?} | {} {} w{}", t.family, t.style, t.weight);
    if t.italic {
        s.push_str(" italic");
    }
    let lh = match t.line_height {
        LineHeight::Auto => "auto".to_owned(),
        LineHeight::Pixels(v) => format!("{}px", fmt_f32(v)),
        LineHeight::Percent(v) => format!("{}%", fmt_f32(v)),
    };
    let ls = match t.letter_spacing {
        LetterSpacing::Pixels(v) => format!("{}px", fmt_f32(v)),
        LetterSpacing::Percent(v) => format!("{}%", fmt_f32(v)),
    };
    let _ = write!(
        s,
        " {}px lh={lh} ls={ls} align={:?}/{:?}",
        fmt_f32(t.size),
        t.align,
        t.align_vertical,
    );
    if let Some(color) = t.color {
        let _ = write!(s, " color={}", fmt_color_hex8(color));
    }
    if t.run_count > 1 {
        let _ = write!(s, " runs={}", t.run_count);
    }
    s
}
