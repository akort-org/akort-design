use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use akort_design::assets::{ValidationMode, enforce_budget_ceiling};
use akort_design::engine::{
    CommitReport, DesignEngine, MatrixSweepOptions, RenderRequest, WatchConfig,
};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::WorkspaceFs;
use akort_design::ir::{DiffOptions, FilePrecondition, ParityTarget, ThemeOverlay, ViewportSpec};
use akort_design::kiwi::import_fig_with_budget;
use akort_design::lang::AkDesignFormatter;
use akort_design::limits::{
    MAX_FIG_INPUT_BYTES, MAX_SOURCE_BYTES, MemoryReservation, RequestMemoryBudget,
};
use akort_design::lint::{LintConfig, LintPreset};
use akort_design::parity::{SSIM_CHECK_DISABLED, compare_png_bytes_with_budget};
use akort_design::split_io::{plan_single_file_import, split_import_with_digests};
use akort_design::variables::TokenExportFormat;
use akort_design::vcs::{format_diff_ansi, format_diff_markdown};
use serde_json::{Value, json};

use crate::args::{ParsedCmd, ThemeFlags, invalid_param, print_json};
use crate::io_util::{self, write_file_atomic};
use crate::{normalize_under_root, path_to_slash, resolve_workspace_and_file};

pub fn dispatch(cmd: &ParsedCmd) -> DesignResult<u8> {
    match cmd.name {
        "check" => run_check(cmd),
        "build" => run_build(cmd),
        "import" => run_import(cmd),
        "sync-back" => run_sync_back(cmd),
        "extract" => run_extract(cmd),
        "tokens" => run_tokens(cmd),
        "fmt" => run_fmt(cmd),
        "lint" => run_lint(cmd),
        "render" => run_render(cmd),
        "diff" => run_diff(cmd),
        "watch" => run_watch(cmd),
        other => Err(invalid_param(format!("unhandled command `{other}`"))),
    }
}

fn open_file(cmd: &ParsedCmd) -> DesignResult<(DesignEngine, String)> {
    let (ws, rel) = resolve_workspace_and_file(cmd.root.as_deref(), cmd.pos(0))?;
    Ok((DesignEngine::new(&ws)?, rel))
}

fn run_check(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let mode = if cmd.has("--lossless") {
        ValidationMode::LosslessImport
    } else {
        ValidationMode::StrictAuthoring
    };
    let r = engine.check_strict(&rel, mode)?;
    if cmd.json {
        print_json(
            &json!({"passed": r.passed, "file": rel, "validation_issues": r.validation.issues, "lint": r.lint}),
        )?;
    } else {
        println!(
            "OK `{rel}`: 0 errors, {} warnings, {} info",
            r.lint.warning_count, r.lint.info_count
        );
    }
    Ok(0)
}

fn run_build(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let (ov, vp, out) = (
        cmd.theme.to_overlay()?,
        cmd.theme.to_viewport()?,
        cmd.opt("--out"),
    );
    if cmd.theme.is_matrix() {
        let sweep = engine.sweep_matrix(&rel, &matrix_opts(&cmd.theme, ov, vp, None, true))?;
        if let Some(dir) = out {
            fs::create_dir_all(dir)?;
            for (i, c) in sweep.cells.iter().enumerate() {
                if let Some(art) = &c.artifact {
                    let b = engine.fs().read_bytes(&art.path, MAX_FIG_INPUT_BYTES)?;
                    let slug = cell_slug(i, &c.active_modes, c.viewport.as_ref());
                    write_file_atomic(&Path::new(dir).join(format!("{slug}.fig")), &b)?;
                }
            }
        }
        if cmd.json {
            print_json(&sweep)?;
        } else {
            println!("Built {} cell(s) for `{rel}`", sweep.total_combinations);
        }
        return Ok(0);
    }
    let art = engine.compile_to_fig(&rel, ov.as_ref(), vp.as_ref())?;
    if let Some(p) = out {
        let b = engine.fs().read_bytes(&art.path, MAX_FIG_INPUT_BYTES)?;
        write_file_atomic(Path::new(p), &b)?;
    }
    if cmd.json {
        print_json(
            &json!({"file": rel, "path": art.path, "sha256": art.sha256, "bytes_len": art.bytes_len, "cache_hit": art.cache_hit, "out": out}),
        )?;
    } else {
        println!(
            "Built `{rel}` -> {} ({}B, sha256={}, hit={})",
            out.unwrap_or(&art.path),
            art.bytes_len,
            art.sha256,
            art.cache_hit
        );
    }
    Ok(0)
}

fn run_import(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (fig, out) = (cmd.pos(0), cmd.opt("--out"));
    let split = cmd.has("--split")
        || out.is_some_and(|p| {
            let pp = Path::new(p);
            p.ends_with('/')
                || p.ends_with('\\')
                || if let Some(r) = cmd.root.as_deref() {
                    if pp.is_absolute() {
                        pp.is_dir()
                    } else {
                        io_util::validate_jailed_rel_components(p).is_ok_and(|parts| {
                            io_util::is_existing_jailed_dir(Path::new(r), &parts)
                        })
                    }
                } else {
                    pp.is_dir()
                }
        });
    let commit = if let Some(r) = cmd.root.as_deref() {
        run_import_with_root(Path::new(r), fig, out, split)?
    } else if split {
        let dir = out.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&dir)?;
        let engine = DesignEngine::new(&dir)?;
        match try_rel_inside(&dir, Path::new(fig)) {
            Some(rel) => engine.split_import(&rel)?,
            None => import_external(&engine, Path::new(fig), None)?,
        }
    } else if let Some(out_s) = out {
        let out_p = Path::new(out_s);
        let dir = out_p
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let stem = derive_stem(out_p.file_name().and_then(|s| s.to_str()), fig)?;
        let engine = DesignEngine::new(dir)?;
        match try_rel_inside(dir, Path::new(fig)) {
            Some(rel) => engine.import(&rel, &stem)?,
            None => import_external(&engine, Path::new(fig), Some(&stem))?,
        }
    } else {
        let (engine, rel) = open_file(cmd)?;
        engine.import(&rel, &derive_stem(None, fig)?)?
    };
    emit_commit(cmd.json, &format!("Imported `{fig}`"), &commit)?;
    Ok(0)
}

enum RootImportDest {
    Root,
    JailedSubdir(Vec<String>),
    ExternalDir(PathBuf),
}

fn plan_root_import_dest(
    root_path: &Path,
    canon_root: &Path,
    fig: &str,
    out: Option<&str>,
    split: bool,
) -> DesignResult<(RootImportDest, Option<String>)> {
    if split {
        let dest = match out {
            None => RootImportDest::Root,
            Some(out_s) if Path::new(out_s).is_absolute() => {
                if let Some(rel) = try_rel_under_root(root_path, canon_root, Path::new(out_s)) {
                    let parts = io_util::validate_jailed_rel_components(&rel)?;
                    if parts.is_empty() {
                        RootImportDest::Root
                    } else {
                        RootImportDest::JailedSubdir(parts)
                    }
                } else {
                    RootImportDest::ExternalDir(PathBuf::from(out_s))
                }
            }
            Some(out_s) => {
                let parts = io_util::validate_jailed_rel_components(out_s)?;
                if parts.is_empty() {
                    RootImportDest::Root
                } else {
                    RootImportDest::JailedSubdir(parts)
                }
            }
        };
        return Ok((dest, None));
    }

    match out {
        None => Ok((RootImportDest::Root, Some(derive_stem(None, fig)?))),
        Some(out_s) if Path::new(out_s).is_absolute() => {
            if let Some(rel) = try_rel_under_root(root_path, canon_root, Path::new(out_s)) {
                let parts = io_util::validate_jailed_rel_components(&rel)?;
                let Some((file_part, parent_parts)) = parts.split_last() else {
                    return Err(invalid_param(format!("invalid output path `{out_s}`")));
                };
                let stem = derive_stem(Some(file_part.as_str()), fig)?;
                let dest = if parent_parts.is_empty() {
                    RootImportDest::Root
                } else {
                    RootImportDest::JailedSubdir(parent_parts.to_vec())
                };
                Ok((dest, Some(stem)))
            } else {
                let out_p = Path::new(out_s);
                let file_name = out_p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| invalid_param(format!("invalid output path `{out_s}`")))?;
                let stem = derive_stem(Some(file_name), fig)?;
                let dir = out_p
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("/"))
                    .to_path_buf();
                Ok((RootImportDest::ExternalDir(dir), Some(stem)))
            }
        }
        Some(out_s) => {
            let parts = io_util::validate_jailed_rel_components(out_s)?;
            let Some((file_part, parent_parts)) = parts.split_last() else {
                return Err(invalid_param(format!("invalid output path `{out_s}`")));
            };
            let stem = derive_stem(Some(file_part.as_str()), fig)?;
            let dest = if parent_parts.is_empty() {
                RootImportDest::Root
            } else {
                RootImportDest::JailedSubdir(parent_parts.to_vec())
            };
            Ok((dest, Some(stem)))
        }
    }
}

fn run_import_with_root(
    root_path: &Path,
    fig: &str,
    out: Option<&str>,
    split: bool,
) -> DesignResult<CommitReport> {
    let root_engine = DesignEngine::new(root_path)?;
    let canon_root = fs::canonicalize(root_path)?;
    let (dest_plan, stem) = plan_root_import_dest(root_path, &canon_root, fig, out, split)?;
    let fig_is_abs = Path::new(fig).is_absolute();
    let fig_rel = fig.strip_prefix("./").unwrap_or(fig);

    let budget = RequestMemoryBudget::new(root_engine.limits().max_peak_request_bytes);
    let max_fig = root_engine
        .limits()
        .max_fig_input_bytes
        .min(MAX_FIG_INPUT_BYTES);
    let preloaded_fig =
        if !fig_is_abs {
            // Single capped jailed read before creating any output dir avoids stat_digest double-read.
            Some(root_engine.tx().with_read_lock(|| {
                read_jailed_fig_once(root_engine.fs(), fig_rel, max_fig, &budget)
            })?)
        } else {
            None
        };

    let (dest_dir, dest_engine) = match dest_plan {
        RootImportDest::Root => (root_path.to_path_buf(), None),
        RootImportDest::JailedSubdir(parts) => {
            #[cfg(unix)]
            {
                let v = io_util::ensure_jailed_subdir(
                    root_engine.fs().clone_root_fd()?,
                    &canon_root,
                    &parts,
                )?;
                let eng = DesignEngine::from_verified_root_fd(
                    v.path.display().to_string(),
                    v.fd,
                    root_engine.config().clone(),
                )?;
                (v.path, Some(eng))
            }
            #[cfg(not(unix))]
            {
                let v = io_util::ensure_jailed_subdir(&canon_root, &parts)?;
                let eng = DesignEngine::new(&v.path)?;
                (v.path, Some(eng))
            }
        }
        RootImportDest::ExternalDir(dir) => {
            fs::create_dir_all(&dir)?;
            let is_root = fs::canonicalize(&dir).ok().as_deref() == Some(canon_root.as_path());
            let eng = if is_root {
                None
            } else {
                Some(DesignEngine::new(&dir)?)
            };
            (dir, eng)
        }
    };

    if let Some((fig_bytes, fig_res)) = preloaded_fig {
        let target = dest_engine.as_ref().unwrap_or(&root_engine);
        return commit_imported_fig_bytes(target, fig_bytes, fig_res, &budget, stem.as_deref());
    }

    let abs_fig = Path::new(fig);
    let Some(dest_engine) = dest_engine else {
        return match try_rel_inside(root_path, abs_fig) {
            Some(rel) => import_from_jailed_root(&root_engine, &rel, &root_engine, stem.as_deref()),
            None => import_external(&root_engine, abs_fig, stem.as_deref()),
        };
    };
    if let Some(rel) = try_rel_inside(&dest_dir, abs_fig) {
        import_from_jailed_root(&dest_engine, &rel, &dest_engine, stem.as_deref())
    } else if let Some(rel) = try_rel_inside(root_path, abs_fig) {
        import_from_jailed_root(&root_engine, &rel, &dest_engine, stem.as_deref())
    } else {
        import_external(&dest_engine, abs_fig, stem.as_deref())
    }
}

fn run_sync_back(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let commit = engine.sync_back(&rel)?;
    emit_commit(cmd.json, &format!("Synced `{rel}`"), &commit)?;
    Ok(0)
}

fn run_extract(cmd: &ParsedCmd) -> DesignResult<u8> {
    let to = cmd
        .opt("--to")
        .ok_or_else(|| invalid_param("`extract` requires --to <path>"))?;
    let engine = DesignEngine::new(cmd.root.as_deref().unwrap_or("."))?;
    let pascal = match cmd.opt("--name") {
        Some(n) => n.to_owned(),
        None => derive_pascal(to)?,
    };
    let node_id = cmd.pos(0);
    let commit = engine.extract(node_id, to, &pascal)?;
    if cmd.json {
        print_json(&json!({"node_id": node_id, "to": to, "component": pascal, "commit": commit}))?;
    } else {
        println!(
            "Extracted `{node_id}` -> `{to}` as `{pascal}` (writes={})",
            commit.applied_writes
        );
    }
    Ok(0)
}

fn run_tokens(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let fmt = TokenExportFormat::parse(cmd.opt("--format").unwrap_or("json"))?;
    let output = engine.tokens(&rel, cmd.theme.to_overlay()?.as_ref(), fmt)?;
    if let Some(p) = cmd.opt("--out") {
        write_file_atomic(Path::new(p), output.as_bytes())?;
        if cmd.json {
            print_json(
                &json!({"file": rel, "format": fmt.as_str(), "out": p, "bytes_len": output.len()}),
            )?;
        } else {
            println!("Wrote {} tokens to `{p}`", fmt.as_str());
        }
    } else if cmd.json && fmt != TokenExportFormat::Json {
        print_json(&json!({"file": rel, "format": fmt.as_str(), "output": output}))?;
    } else {
        print!("{output}");
        if !output.ends_with('\n') {
            println!();
        }
    }
    Ok(0)
}

fn run_fmt(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let check = cmd.has("--check");
    let r = engine.fmt(&rel, cmd.has("--assign-ids"), !check)?;
    if check {
        let mut bad = Vec::new();
        for (p, formatted) in &r.formatted_files {
            if engine.fs().read_to_string(p, MAX_SOURCE_BYTES)? != *formatted {
                bad.push(p.clone());
            }
        }
        let ok = bad.is_empty();
        if cmd.json {
            print_json(
                &json!({"checked": r.formatted_files.len(), "passed": ok, "unformatted": bad}),
            )?;
        } else if ok {
            println!("Formatted OK ({} file(s))", r.formatted_files.len());
        } else {
            for p in &bad {
                eprintln!("needs formatting: {p}");
            }
        }
        return Ok(if ok { 0 } else { 1 });
    }
    if cmd.json {
        print_json(
            &json!({"formatted_files": r.formatted_files.keys().collect::<Vec<_>>(), "commit": r.commit}),
        )?;
    } else {
        println!("Formatted {} file(s)", r.formatted_files.len());
    }
    Ok(0)
}

fn run_lint(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (engine, rel) = open_file(cmd)?;
    let preset = match cmd
        .opt("--preset")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("all") => LintPreset::All,
        Some("recommended") => LintPreset::Recommended,
        Some("strict") => LintPreset::Strict,
        Some("accessibility" | "a11y") => LintPreset::Accessibility,
        Some(raw) => return Err(invalid_param(format!("invalid --preset `{raw}`"))),
    };
    let (cfg, ov, vp) = (
        LintConfig::for_preset(preset),
        cmd.theme.to_overlay()?,
        cmd.theme.to_viewport()?,
    );
    if cmd.has("--fix") {
        let (plan, commit) = engine.lint_fix(&rel, &cfg, ov.as_ref(), vp.as_ref(), true)?;
        if cmd.json {
            print_json(
                &json!({"file": rel, "ops_count": plan.ops.len(), "plan": plan, "commit": commit}),
            )?;
        } else {
            println!("Applied {} lint fix(es) on `{rel}`", plan.ops.len());
        }
        return Ok(0);
    }
    if cmd.theme.is_matrix() {
        let sweep =
            engine.sweep_matrix(&rel, &matrix_opts(&cmd.theme, ov, vp, Some(cfg), false))?;
        let errs: usize = sweep
            .cells
            .iter()
            .filter_map(|c| c.lint.as_ref())
            .map(|l| l.error_count)
            .sum();
        if cmd.json {
            print_json(&sweep)?;
        } else {
            println!(
                "Lint matrix ({} cells): {errs} error(s)",
                sweep.total_combinations
            );
        }
        return Ok(if errs > 0 { 1 } else { 0 });
    }
    let r = engine.lint(&rel, &cfg, ov.as_ref(), vp.as_ref())?;
    if cmd.json {
        print_json(&r)?;
    } else {
        for i in &r.issues {
            println!("[{}] {:?}: {}", i.rule, i.severity, i.message);
        }
        println!(
            "Lint `{rel}`: {} error(s), {} warning(s)",
            r.error_count, r.warning_count
        );
    }
    Ok(if r.error_count > 0 { 1 } else { 0 })
}

fn run_render(cmd: &ParsedCmd) -> DesignResult<u8> {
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
            let m = render_one(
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
            cells
                .push(json!({"active_modes": c.active_modes, "viewport": c.viewport, "result": m}));
        }
        if cmd.json {
            print_json(
                &json!({"file": rel, "format": fmt, "total_combinations": sweep.total_combinations, "cells": cells}),
            )?;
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
        if let Some(s) = meta.get("svg").and_then(Value::as_str) {
            print!("{s}");
        }
    } else {
        println!("Rendered `{rel}` ({fmt}): {meta}");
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
) -> DesignResult<Value> {
    if fmt == "svg" {
        let svg = engine.export_svg(rel, node, overlay.as_ref(), viewport.as_ref())?;
        if let Some(p) = out_p {
            write_file_atomic(p, svg.svg.as_bytes())?;
            return Ok(
                json!({"file": rel, "format": "svg", "out": p.to_string_lossy(), "bytes_len": svg.svg.len(), "diagnostics": svg.diagnostics}),
            );
        }
        return Ok(
            json!({"file": rel, "format": "svg", "svg": svg.svg, "diagnostics": svg.diagnostics}),
        );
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
    Ok(json!({
        "file": rel, "format": "png", "width": res.output.image.width, "height": res.output.image.height,
        "scale_applied": res.output.scale_applied, "png_sha256": res.output.png_sha256,
        "compiled_fig_path": res.artifact.path, "compiled_fig_sha256": res.artifact.sha256,
        "cache_hit": res.artifact.cache_hit, "out": out_p.map(|p| p.to_string_lossy().into_owned()),
        "diagnostics": res.output.diagnostics,
    }))
}

fn run_diff(cmd: &ParsedCmd) -> DesignResult<u8> {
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

fn run_watch(cmd: &ParsedCmd) -> DesignResult<u8> {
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
            print_json(&json!({"file": rel, "initial": initial, "tick": tick}))?;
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
                print_json(&json!({"event": "recompiled", "tick": tick}))?;
            } else {
                println!("Recompiled `{rel}` -> {} (sha256={})", art.path, art.sha256);
            }
        }
    }
    Ok(0)
}

fn matrix_opts(
    t: &ThemeFlags,
    overlay: Option<ThemeOverlay>,
    vp: Option<ViewportSpec>,
    lint_config: Option<LintConfig>,
    compile_fig: bool,
) -> MatrixSweepOptions {
    MatrixSweepOptions {
        all_modes: t.all_modes,
        all_viewports: t.all_viewports,
        overlay,
        viewports: vp.into_iter().collect(),
        max_matrix: t.max_matrix,
        lint_config,
        check_overlaps: false,
        compile_fig,
    }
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

fn emit_commit(json_mode: bool, label: &str, c: &CommitReport) -> DesignResult<()> {
    if json_mode {
        print_json(c)
    } else {
        println!(
            "{label} (writes={}, deletes={}, elided={})",
            c.applied_writes, c.applied_deletes, c.elided_noops
        );
        Ok(())
    }
}

fn read_jailed_fig_once(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    enforce_budget_ceiling(budget)?;
    let cap = max_bytes.min(budget.limit_bytes());
    let mut reservation = budget.try_reserve(cap)?;
    let bytes = fs.read_bytes(rel_path, cap)?;
    let resident = bytes.capacity().max(bytes.len());
    if resident != reservation.bytes() {
        reservation.resize(resident)?;
    }
    Ok((bytes, reservation))
}

fn commit_imported_fig_bytes(
    dest_engine: &DesignEngine,
    fig_bytes: Vec<u8>,
    fig_res: MemoryReservation,
    budget: &RequestMemoryBudget,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let (doc, assets) = import_fig_with_budget(&fig_bytes, budget)?;
    drop((fig_bytes, fig_res));
    let (fmt, empty) = (AkDesignFormatter::new(), BTreeMap::new());
    let mut plan = match stem {
        Some(s) => plan_single_file_import(s, &doc, &assets, &empty, &fmt)?,
        None => split_import_with_digests(&doc, &assets, &empty, &fmt)?,
    };
    drop((doc, assets));
    dest_engine.tx().with_read_lock(|| {
        for write in &mut plan.writes {
            write.precondition = match dest_engine.fs().stat_digest(&write.rel_path) {
                Ok(digest) => FilePrecondition::from_digest(&digest),
                Err(DesignError::NotFound(_)) => FilePrecondition::Absent,
                Err(err) => return Err(err),
            };
        }
        Ok(())
    })?;
    dest_engine.tx().commit_edit_plan(&plan)
}

fn import_from_jailed_root(
    root_engine: &DesignEngine,
    fig_rel: &str,
    dest_engine: &DesignEngine,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let budget = RequestMemoryBudget::new(
        root_engine
            .limits()
            .max_peak_request_bytes
            .min(dest_engine.limits().max_peak_request_bytes),
    );
    let max_fig = root_engine
        .limits()
        .max_fig_input_bytes
        .min(MAX_FIG_INPUT_BYTES);
    let (bytes, bytes_res) = root_engine
        .tx()
        .with_read_lock(|| read_jailed_fig_once(root_engine.fs(), fig_rel, max_fig, &budget))?;
    commit_imported_fig_bytes(dest_engine, bytes, bytes_res, &budget, stem)
}

fn import_external(
    engine: &DesignEngine,
    fig: &Path,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let budget = RequestMemoryBudget::new(engine.limits().max_peak_request_bytes);
    let (bytes, bytes_res) =
        io_util::read_regular_file_budgeted(fig, MAX_FIG_INPUT_BYTES, &budget)?;
    commit_imported_fig_bytes(engine, bytes, bytes_res, &budget, stem)
}

fn try_rel_under_root(root_path: &Path, canon_root: &Path, abs_path: &Path) -> Option<String> {
    let has_disallowed = |p: &Path| {
        p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    };
    if let Some(rel) = abs_path
        .strip_prefix(root_path)
        .ok()
        .or_else(|| abs_path.strip_prefix(canon_root).ok())
        && !has_disallowed(rel)
    {
        return Some(path_to_slash(rel));
    }
    let mut tail = Vec::new();
    let mut cur = abs_path;
    loop {
        if let Ok(canon_cur) = fs::canonicalize(cur) {
            if let Ok(prefix_rel) = canon_cur.strip_prefix(canon_root) {
                let mut combined = prefix_rel.to_path_buf();
                for part in tail.into_iter().rev() {
                    combined.push(part);
                }
                if !has_disallowed(&combined) {
                    return Some(path_to_slash(&combined));
                }
            }
            return None;
        }
        let name = cur.file_name()?;
        tail.push(name.to_os_string());
        cur = cur.parent()?;
    }
}

fn try_rel_inside(root: &Path, path: &Path) -> Option<String> {
    if fs::symlink_metadata(path)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return None;
    }
    let ar = fs::canonicalize(root).ok()?;
    let ap = if path.is_absolute() {
        fs::canonicalize(path).ok()?
    } else {
        fs::canonicalize(std::env::current_dir().ok()?.join(path)).ok()?
    };
    ap.strip_prefix(&ar).ok().map(path_to_slash)
}

fn derive_stem(out: Option<&str>, fig: &str) -> DesignResult<String> {
    let raw = match out {
        Some(o) => o.strip_suffix(".akdesign").unwrap_or(o).to_owned(),
        None => Path::new(fig)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid_param(format!("invalid `{fig}`")))?
            .to_owned(),
    };
    if raw.trim().is_empty() {
        return Err(invalid_param("empty output stem"));
    }
    Ok(raw)
}

fn derive_pascal(kebab_path: &str) -> DesignResult<String> {
    let name = Path::new(kebab_path)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid_param(format!("invalid --to `{kebab_path}`")))?;
    let out: String = name
        .strip_suffix(".akdesign")
        .unwrap_or(name)
        .split(['-', '_'])
        .filter_map(|p| {
            let mut ch = p.chars();
            ch.next()
                .map(|f| format!("{}{}", f.to_ascii_uppercase(), ch.as_str()))
        })
        .collect();
    if out.is_empty() {
        return Err(invalid_param(format!(
            "cannot derive PascalCase from `{kebab_path}`"
        )));
    }
    Ok(out)
}

fn cell_slug(idx: usize, modes: &BTreeMap<String, String>, vp: Option<&ViewportSpec>) -> String {
    let mut parts: Vec<String> = modes.iter().map(|(c, m)| format!("{c}-{m}")).collect();
    if let Some(v) = vp {
        if let Some(name) = v.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            parts.push(format!("{name}-{}x{}", v.width, v.height));
        } else {
            parts.push(format!("{}x{}", v.width, v.height));
        }
    }
    let sanitized: String = parts
        .join("_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        format!("{idx:03}")
    } else {
        format!("{idx:03}_{sanitized}")
    }
}
