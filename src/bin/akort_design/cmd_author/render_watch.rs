use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use akort_design::engine::{DesignEngine, ListCacheMode, RenderRequest, RenderResult, WatchConfig};
use akort_design::error::DesignResult;
use akort_design::ir::{
    BlurLook, DiffOptions, FigmaRounding, ParityTarget, RenderBackend, ResolvedRenderBackend,
    ThemeOverlay, ViewportSpec, extend_diagnostics_dedup,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::{SSIM_CHECK_DISABLED, compare_png_bytes_with_budget};
use akort_design::vcs::{format_diff_ansi, format_diff_markdown};

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::io_util::write_file_atomic;
use crate::{normalize_under_root, resolve_workspace_and_file};

use super::json_out::{
    DiffJsonOutput, RenderMatrixCellOutput, RenderMatrixJsonOutput, RenderOneOutput,
    RenderPngOutput, RenderSvgFileOutput, RenderSvgInlineOutput, WatchOnceJsonOutput,
    WatchRecompiledJsonOutput, emit_diagnostics_stderr,
};
use super::profile::{CliProfiler, print_json_with_profile, print_render_one_json};
use super::render_batch::{BatchArgs, run_render_batch};
use super::{cell_slug, matrix_opts, open_file};

pub(super) fn run_render(cmd: &ParsedCmd) -> DesignResult<u8> {
    let profiler = CliProfiler::start(cmd)?;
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
    let explicit_backend = cmd.opt_backend()?;
    if fmt == "svg" && explicit_backend.is_some() {
        return Err(invalid_param(
            "`--backend` is not supported for SVG render output",
        ));
    }
    let backend = explicit_backend.unwrap_or(RenderBackend::Auto);
    let explicit_rounding = cmd.opt_rounding()?;
    if fmt == "svg" && explicit_rounding.is_some() {
        return Err(invalid_param(
            "`--rounding` is not supported for SVG render output",
        ));
    }
    let rounding = explicit_rounding.unwrap_or_default();
    let explicit_look = cmd.opt_look()?;
    if fmt == "svg" && explicit_look.is_some() {
        return Err(invalid_param(
            "`--blur-kernel` and `--dither` are not supported for SVG render output",
        ));
    }
    let look = explicit_look.unwrap_or_default();
    let explicit_emoji = cmd.opt_emoji()?;
    if fmt == "svg" && explicit_emoji.is_some() {
        return Err(invalid_param(
            "`--emoji` is not supported for SVG render output",
        ));
    }
    let explicit_compression = cmd.opt_png_compression()?;
    if fmt == "svg" && explicit_compression.is_some() {
        return Err(invalid_param(
            "`--png-compression` is not supported for SVG render output",
        ));
    }
    engine.set_png_compression(explicit_compression.unwrap_or_default());
    let direct = cmd.has("--direct");
    let no_cache = cmd.has("--no-cache");
    let is_fig = rel.to_ascii_lowercase().ends_with(".fig");

    if is_fig && (cmd.theme.is_matrix() || cmd.theme.max_matrix.is_some()) {
        return Err(invalid_param(
            "matrix flags (--all-modes, --all-viewports, --matrix, --max-matrix) are not supported when rendering `.fig` files directly",
        ));
    }

    let nodes = cmd.list("--node");
    if nodes.len() > 1 {
        if fmt == "svg" || cmd.theme.is_matrix() {
            return Err(invalid_param(
                "repeated `--node` renders PNG only and cannot be combined with matrix flags",
            ));
        }
        let req = RenderRequest {
            overlay: ov,
            viewport: vp,
            scale,
            max_edge,
            background: None,
            backend,
            rounding,
            look,
            list_cache: ListCacheMode::Off,
            emoji: explicit_emoji,
        };
        return run_render_batch(
            &engine,
            profiler,
            &BatchArgs {
                rel: &rel,
                nodes: &nodes,
                req: &req,
                out_dir: out.map(Path::new),
                direct,
                is_fig,
                json: cmd.json,
            },
        );
    }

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
                RenderOneArgs {
                    rel: &rel,
                    node,
                    fmt,
                    overlay: eff,
                    viewport: c.viewport.clone(),
                    scale,
                    max_edge,
                    backend,
                    rounding,
                    look,
                    out_p: out_p.as_deref(),
                    direct,
                    no_cache,
                    is_fig,
                },
            )?;
            cells.push(RenderMatrixCellOutput {
                active_modes: c.active_modes.clone(),
                viewport: c.viewport.clone(),
                result,
            });
        }
        let profile = profiler.finish()?;
        if cmd.json {
            print_json_with_profile(
                &RenderMatrixJsonOutput {
                    file: &rel,
                    format: fmt,
                    total_combinations: sweep.total_combinations,
                    cells: &cells,
                },
                profile.as_ref(),
            )?;
        } else {
            for cell in &mut cells {
                cell.result.report_diagnostics();
            }
            println!(
                "Rendered {} matrix cell(s) ({fmt}) for `{rel}`",
                cells.len()
            );
        }
        return Ok(0);
    }

    let out_p = out.map(Path::new);
    let mut meta = render_one(
        &engine,
        RenderOneArgs {
            rel: &rel,
            node,
            fmt,
            overlay: ov,
            viewport: vp,
            scale,
            max_edge,
            backend,
            rounding,
            look,
            out_p,
            direct,
            no_cache,
            is_fig,
        },
    )?;
    let profile = profiler.finish()?;
    if cmd.json {
        print_render_one_json(&meta, profile.as_ref())?;
    } else if fmt == "svg" && out_p.is_none() {
        meta.report_diagnostics();
        if let Some(s) = meta.inline_svg() {
            print!("{s}");
        }
    } else {
        meta.report_diagnostics();
        println!("Rendered `{rel}` ({fmt}): {}", meta.summary_json()?);
    }
    Ok(0)
}

struct RenderOneArgs<'a> {
    rel: &'a str,
    node: Option<&'a str>,
    fmt: &'a str,
    overlay: Option<ThemeOverlay>,
    viewport: Option<ViewportSpec>,
    scale: f32,
    max_edge: Option<u32>,
    backend: RenderBackend,
    rounding: FigmaRounding,
    look: BlurLook,
    out_p: Option<&'a Path>,
    direct: bool,
    no_cache: bool,
    is_fig: bool,
}

fn render_one(engine: &DesignEngine, args: RenderOneArgs<'_>) -> DesignResult<RenderOneOutput> {
    if args.fmt == "svg" {
        let svg = if args.direct {
            engine.export_svg_direct(
                args.rel,
                args.node,
                args.overlay.as_ref(),
                args.viewport.as_ref(),
            )?
        } else {
            engine.export_svg(
                args.rel,
                args.node,
                args.overlay.as_ref(),
                args.viewport.as_ref(),
            )?
        };
        if let Some(p) = args.out_p {
            {
                let _span = akort_design::perf::span(akort_design::perf::Stage::FileWrite);
                write_file_atomic(p, svg.svg.as_bytes())?;
            }
            return Ok(RenderOneOutput::SvgFile(RenderSvgFileOutput {
                file: args.rel.to_owned(),
                format: "svg",
                out: p.to_string_lossy().into_owned(),
                bytes_len: svg.svg.len(),
                diagnostics: svg.diagnostics,
            }));
        }
        return Ok(RenderOneOutput::SvgInline(RenderSvgInlineOutput {
            file: args.rel.to_owned(),
            format: "svg",
            svg: svg.svg,
            diagnostics: svg.diagnostics,
        }));
    }
    let req = RenderRequest {
        overlay: args.overlay,
        viewport: args.viewport,
        scale: args.scale,
        max_edge: args.max_edge,
        background: None,
        backend: args.backend,
        rounding: args.rounding,
        look: args.look,
        list_cache: if args.no_cache {
            ListCacheMode::Off
        } else {
            ListCacheMode::ReadWrite
        },
        emoji: None,
    };
    let res = if args.direct {
        engine.render_direct(args.rel, args.node, &req)?
    } else {
        engine.render(args.rel, args.node, &req)?
    };
    let png = write_png_output(
        args.rel,
        args.direct || args.is_fig,
        (args.out_p, args.look),
        res,
    )?;
    Ok(RenderOneOutput::Png(png))
}

pub(super) fn write_png_output(
    rel: &str,
    direct: bool,
    (out_p, look): (Option<&Path>, BlurLook),
    res: RenderResult,
) -> DesignResult<RenderPngOutput> {
    if let Some(p) = out_p {
        let _span = akort_design::perf::span(akort_design::perf::Stage::FileWrite);
        write_file_atomic(p, &res.output.png_bytes)?;
    }
    let backend_used = res.backend_used();
    Ok(RenderPngOutput {
        file: rel.to_owned(),
        format: "png",
        width: res.output.image.width,
        height: res.output.image.height,
        scale_applied: res.output.scale_applied,
        png_sha256: res.output.png_sha256,
        compiled_fig_path: res.artifact.path,
        compiled_fig_sha256: res.artifact.sha256,
        cache_hit: res.artifact.cache_hit,
        list_cache: res.list_cache,
        direct,
        backend_used,
        look: look.changed(),
        out: out_p.map(|p| p.to_string_lossy().into_owned()),
        diagnostics: res.output.diagnostics,
    })
}

fn report_look(look: BlurLook) {
    if let Some(BlurLook { kernel, dither }) = look.changed() {
        let dither = if dither { "on" } else { "off" };
        println!("Rendered with blur-kernel={kernel} dither={dither}, not Figma's look");
    }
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
    let engine = DesignEngine::with_config(&ws, cmd.engine_config()?)?;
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
    let backend = cmd.opt_backend()?.unwrap_or(RenderBackend::Auto);

    let look = cmd.opt_look()?;
    if look.is_some() && !visual {
        return Err(invalid_param(
            "`--blur-kernel` and `--dither` need `--visual`",
        ));
    }
    let look = look.unwrap_or_default();

    let mut result = if visual && (cmd.theme.has_overrides() || look.changed().is_some()) {
        let mut res = engine.diff(&base_rel, &head_rel, node, false, opts)?;
        let req = RenderRequest {
            overlay: cmd.theme.to_overlay()?,
            viewport: cmd.theme.to_viewport()?,
            scale: 1.0,
            max_edge: None,
            background: None,
            backend,
            rounding: FigmaRounding::DEFAULT,
            look,
            list_cache: ListCacheMode::Off,
            emoji: None,
        };
        let mut b_out = engine.render(&base_rel, node, &req)?.output;
        let head_backend =
            if backend == RenderBackend::Auto && b_out.backend_used == ResolvedRenderBackend::Cpu {
                RenderBackend::Cpu
            } else {
                backend
            };
        let h_req = RenderRequest {
            backend: head_backend,
            ..req.clone()
        };
        let h_out = engine.render(&head_rel, node, &h_req)?.output;
        // Only `Auto` can differ here: the head fell back, so its diagnostic covers both sides.
        if b_out.backend_used != h_out.backend_used {
            let b_req = RenderRequest {
                backend: RenderBackend::Cpu,
                ..req.clone()
            };
            b_out = engine.render(&base_rel, node, &b_req)?.output;
        }
        res.backend_used = Some(b_out.backend_used);
        res.backend_used_right = Some(h_out.backend_used);
        let rendered = b_out.diagnostics.into_iter().chain(h_out.diagnostics);
        extend_diagnostics_dedup(&mut res.diagnostics, rendered);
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
        res.visual = compare_png_bytes_with_budget(
            &h_out.png_bytes,
            &b_out.png_bytes,
            &tgt,
            false,
            &budget,
        )?
        .diff;
        res
    } else {
        engine.diff_with_backend(&base_rel, &head_rel, node, visual, opts, backend)?
    };
    if let Some(v) = &mut result.visual {
        v.diff_png = None;
    }

    let fmt = cmd
        .opt("--format")
        .unwrap_or(if cmd.json { "json" } else { "ansi" });
    match fmt.to_ascii_lowercase().as_str() {
        "json" => print_json(&DiffJsonOutput {
            diff: &result,
            look: look.changed(),
        })?,
        "markdown" | "md" => {
            print!("{}", format_diff_markdown(&result.semantic));
            if let Some(v) = &result.visual {
                println!(
                    "\nVisual ({}x{}): {:.4}% changed, SSIM {:.4}",
                    v.width, v.height, v.diff_pct, v.ssim
                );
            }
            report_look(look);
            emit_diagnostics_stderr(&result.diagnostics);
        }
        "ansi" | "text" => {
            print!("{}", format_diff_ansi(&result.semantic));
            if let Some(v) = &result.visual {
                println!(
                    "Visual ({}x{}): {:.4}% changed, SSIM {:.4}",
                    v.width, v.height, v.diff_pct, v.ssim
                );
            }
            report_look(look);
            emit_diagnostics_stderr(&result.diagnostics);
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
