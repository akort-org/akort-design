use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use akort_design::engine::{DesignEngine, RenderRequest, WatchConfig};
use akort_design::error::DesignResult;
use akort_design::ir::{DiffOptions, ParityTarget, ThemeOverlay, ViewportSpec};
use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::{SSIM_CHECK_DISABLED, compare_png_bytes_with_budget};
use akort_design::vcs::{format_diff_ansi, format_diff_markdown};

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::io_util::write_file_atomic;
use crate::{normalize_under_root, resolve_workspace_and_file};

use super::json_out::{
    RenderMatrixCellOutput, RenderMatrixJsonOutput, RenderOneOutput, RenderPngOutput,
    RenderSvgFileOutput, RenderSvgInlineOutput, WatchOnceJsonOutput, WatchRecompiledJsonOutput,
};
use super::{cell_slug, matrix_opts, open_file};

pub(super) fn run_render(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let (ov, vp, out) = (
        cmd.theme.to_overlay()?,
        cmd.theme.to_viewport()?,
        cmd.opt("--out"),
    );
    let fmt = match cmd
        .opt("--format")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "png",
        Some("svg") => "svg",
        Some(o) => return Err(invalid_param(format!("unsupported --format `{o}`"))),
        None if out.is_some_and(|p| p.to_ascii_lowercase().ends_with(".svg")) => "svg",
        None => "png",
    };
    let (node, scale, max_edge) = (
        cmd.opt("--node"),
        cmd.opt_f32("--scale")?.unwrap_or(1.0),
        cmd.opt_num("--max-edge")?,
    );

    if cmd.theme.is_matrix() {
        let sweep =
            engine.sweep_matrix(&rel, &matrix_opts(&cmd.theme, ov.clone(), vp, None, false))?;
        if let Some(dir) = out {
            fs::create_dir_all(dir)?;
        }
        let mut cells = Vec::with_capacity(sweep.cells.len());
        for (i, c) in sweep.cells.iter().enumerate() {
            let eff = overlay_for_cell(ov.as_ref(), &c.active_modes);
            let out_p = out.map(|d| {
                Path::new(d).join(format!(
                    "{}.{fmt}",
                    cell_slug(i, &c.active_modes, c.viewport.as_ref())
                ))
            });
            let result = render_one(
                &engine,
                &rel,
                node,
                fmt,
                eff,
                c.viewport.clone(),
                scale,
                max_edge,
                out_p.as_deref(),
            )?;
            cells.push(RenderMatrixCellOutput {
                active_modes: c.active_modes.clone(),
                viewport: c.viewport.clone(),
                result,
            });
        }
        if cmd.json {
            print_json(&RenderMatrixJsonOutput {
                file: &rel,
                format: fmt,
                total_combinations: sweep.total_combinations,
                cells: &cells,
            })?;
        } else {
            println!(
                "Rendered {} matrix cell(s) ({fmt}) for `{rel}`",
                cells.len()
            );
        }
        return Ok(0);
    }

    let out_p = out.map(Path::new);
    let meta = render_one(&engine, &rel, node, fmt, ov, vp, scale, max_edge, out_p)?;
    if cmd.json {
        print_json(&meta)?;
    } else if fmt == "svg" && out_p.is_none() {
        if let Some(s) = meta.inline_svg() {
            print!("{s}");
        }
    } else {
        println!("Rendered `{rel}` ({fmt}): {}", meta.summary_json());
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn render_one(
    engine: &DesignEngine,
    rel: &str,
    node: Option<&str>,
    fmt: &str,
    overlay: Option<ThemeOverlay>,
    viewport: Option<ViewportSpec>,
    scale: f32,
    max_edge: Option<u32>,
    out_p: Option<&Path>,
) -> DesignResult<RenderOneOutput> {
    if fmt == "svg" {
        let svg = engine.export_svg(rel, node, overlay.as_ref(), viewport.as_ref())?;
        if let Some(p) = out_p {
            write_file_atomic(p, svg.svg.as_bytes())?;
            return Ok(RenderOneOutput::SvgFile(RenderSvgFileOutput {
                file: rel.to_owned(),
                format: "svg",
                out: p.to_string_lossy().into_owned(),
                bytes_len: svg.svg.len(),
                diagnostics: svg.diagnostics,
            }));
        }
        return Ok(RenderOneOutput::SvgInline(RenderSvgInlineOutput {
            file: rel.to_owned(),
            format: "svg",
            svg: svg.svg,
            diagnostics: svg.diagnostics,
        }));
    }
    let req = RenderRequest {
        overlay,
        viewport,
        scale,
        max_edge,
        background: None,
    };
    let res = engine.render(rel, node, &req)?;
    if let Some(p) = out_p {
        write_file_atomic(p, &res.output.png_bytes)?;
    }
    Ok(RenderOneOutput::Png(RenderPngOutput {
        file: rel.to_owned(),
        format: "png",
        width: res.output.image.width,
        height: res.output.image.height,
        scale_applied: res.output.scale_applied,
        png_sha256: res.output.png_sha256,
        compiled_fig_path: res.artifact.path,
        compiled_fig_sha256: res.artifact.sha256,
        cache_hit: res.artifact.cache_hit,
        out: out_p.map(|p| p.to_string_lossy().into_owned()),
        diagnostics: res.output.diagnostics,
    }))
}

pub(super) fn run_diff(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (ws, base_rel, head_rel) = match cmd.root.as_deref() {
        Some(r) => {
            let p = PathBuf::from(r);
            (
                p.clone(),
                normalize_under_root(&p, cmd.pos(0)),
                normalize_under_root(&p, cmd.pos(1)),
            )
        }
        None => {
            let (p, b) = resolve_workspace_and_file(None, cmd.pos(0))?;
            let h = normalize_under_root(&p, cmd.pos(1));
            (p, b, h)
        }
    };
    let engine = DesignEngine::new(&ws)?;
    let threshold = cmd.opt_f32("--threshold")?.unwrap_or(0.1);
    let ignore_aa = if cmd.has("--no-ignore-aa") {
        false
    } else {
        cmd.opt_bool("--ignore-aa")?.unwrap_or(true)
    };
    let opts = DiffOptions {
        threshold,
        ignore_aa,
        include_diff_image: false,
    };
    let (node, visual) = (cmd.opt("--node"), cmd.has("--visual"));

    let mut result = if visual && cmd.theme.has_overrides() {
        let mut res = engine.diff(&base_rel, &head_rel, node, false, opts)?;
        let req = RenderRequest {
            overlay: cmd.theme.to_overlay()?,
            viewport: cmd.theme.to_viewport()?,
            scale: 1.0,
            max_edge: None,
            background: None,
        };
        let b_png = engine.render(&base_rel, node, &req)?.output.png_bytes;
        let h_png = engine.render(&head_rel, node, &req)?.output.png_bytes;
        let budget = RequestMemoryBudget::new(engine.limits().max_peak_request_bytes);
        let tgt = ParityTarget {
            name: "diff".to_owned(),
            source: head_rel.clone(),
            node_id: node.map(str::to_owned),
            mode: None,
            theme: None,
            viewport: req.viewport,
            target_png: None,
            capture_cmd: None,
            scale: 1.0,
            max_diff_pct: 100.0,
            color_threshold: threshold,
            min_ssim: SSIM_CHECK_DISABLED,
            ignore_aa,
        };
        res.visual = compare_png_bytes_with_budget(&h_png, &b_png, &tgt, false, &budget)?.diff;
        res
    } else {
        engine.diff(&base_rel, &head_rel, node, visual, opts)?
    };
    if let Some(v) = &mut result.visual {
        v.diff_png = None;
    }

    let fmt = cmd
        .opt("--format")
        .unwrap_or(if cmd.json { "json" } else { "ansi" });
    match fmt.to_ascii_lowercase().as_str() {
        "json" => print_json(&result)?,
        "markdown" | "md" => {
            print!("{}", format_diff_markdown(&result.semantic));
            if let Some(v) = &result.visual {
                println!(
                    "\nVisual ({}x{}): {:.4}% changed, SSIM {:.4}",
                    v.width, v.height, v.diff_pct, v.ssim
                );
            }
        }
        "ansi" | "text" => {
            print!("{}", format_diff_ansi(&result.semantic));
            if let Some(v) = &result.visual {
                println!(
                    "Visual ({}x{}): {:.4}% changed, SSIM {:.4}",
                    v.width, v.height, v.diff_pct, v.ssim
                );
            }
        }
        other => return Err(invalid_param(format!("invalid diff --format `{other}`"))),
    }
    Ok(0)
}

pub(super) fn run_watch(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let (ov, vp) = (cmd.theme.to_overlay()?, cmd.theme.to_viewport()?);
    let interval = Duration::from_millis(cmd.opt_num("--interval-ms")?.unwrap_or(250));
    let mut cfg = WatchConfig::new(&rel);
    cfg.poll_interval = interval;
    let mut watcher = engine.watch(cfg)?;
    let initial = engine.compile_to_fig(&rel, ov.as_ref(), vp.as_ref())?;

    if cmd.has("--once") {
        let tick = engine.watch_tick(&mut watcher, ov.as_ref(), vp.as_ref())?;
        if cmd.json {
            print_json(&WatchOnceJsonOutput {
                file: &rel,
                initial: &initial,
                tick: &tick,
            })?;
        } else {
            println!(
                "Watched `{rel}` -> {} (changes={})",
                initial.path,
                tick.changes.all_paths().len()
            );
        }
        return Ok(0);
    }
    let max_ticks: Option<usize> = cmd.opt_num("--max-ticks")?;
    let mut ticks = 0usize;
    loop {
        if max_ticks.is_some_and(|l| ticks >= l) {
            break;
        }
        if !interval.is_zero() {
            std::thread::sleep(interval);
        }
        let tick = engine.watch_tick(&mut watcher, ov.as_ref(), vp.as_ref())?;
        ticks += 1;
        if let Some(art) = &tick.artifact {
            if cmd.json {
                print_json(&WatchRecompiledJsonOutput {
                    event: "recompiled",
                    tick: &tick,
                })?;
            } else {
                println!("Recompiled `{rel}` -> {} (sha256={})", art.path, art.sha256);
            }
        }
    }
    Ok(0)
}

fn overlay_for_cell(
    base: Option<&ThemeOverlay>,
    modes: &BTreeMap<String, String>,
) -> Option<ThemeOverlay> {
    let mut ov = base.cloned().unwrap_or_default();
    ov.active_modes = modes.clone();
    if ov.active_modes.is_empty() && ov.token_overrides.is_empty() && ov.theme_file.is_none() {
        None
    } else {
        Some(ov)
    }
}
