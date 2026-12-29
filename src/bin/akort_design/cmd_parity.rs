use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use akort_design::assets::{enforce_budget_ceiling, read_bytes_budgeted};
use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    CapabilityDiagnostic, ParityReport, ParityTarget, RenderBackend, ResolvedRenderBackend,
    summarize_diagnostics,
};
use akort_design::limits::{MAX_IMAGE_ENCODED_BYTES, RequestMemoryBudget};
use akort_design::parity::{OpenPencilConfig, ParityEngine, ParityRunOptions, ParityRunner};
use akort_design::traits::RenderAndCompare;
use sha2::{Digest, Sha256};

use crate::args::{ParsedCmd, invalid_param};
use crate::cmd_vcs_mcp::{
    MAX_OPENPENCIL_LOG_BYTES, SUBPROCESS_LOG_CAP_BYTES, build_target_overlay,
    compare_png_bytes_with_limits,
};
use crate::io_util;
use crate::subproc::{
    BoundedRunOpts, command_in_own_pgroup, run_bounded_command, validate_timeout_secs,
};
use crate::{normalize_under_root, resolve_workspace_and_file};

pub(crate) fn run_parity(cmd: &ParsedCmd) -> DesignResult<u8> {
    let m_arg = cmd
        .opt("--manifest")
        .or_else(|| cmd.pos.first().map(String::as_str));
    let (ws_root, manifest_rel) = match (cmd.root.as_deref(), m_arg) {
        (Some(r), Some(m)) => {
            let p = PathBuf::from(r);
            (p.clone(), Some(normalize_under_root(&p, m)))
        }
        (Some(r), None) => (PathBuf::from(r), None),
        (None, Some(m)) => {
            let (p, rel) = resolve_workspace_and_file(None, m)?;
            (p, Some(rel))
        }
        (None, None) => (PathBuf::from("."), None),
    };

    let engine_kind: ParityEngine = cmd
        .opt("--engine")
        .map(str::parse)
        .transpose()?
        .unwrap_or_default();
    let explicit_backend = cmd.opt_backend()?;
    if engine_kind == ParityEngine::OpenPencil && explicit_backend.is_some() {
        return Err(invalid_param(
            "`--backend` is not supported with `--engine openpencil`",
        ));
    }
    let backend = explicit_backend.unwrap_or(RenderBackend::Auto);
    let rounding = cmd.opt_rounding()?;
    if engine_kind == ParityEngine::OpenPencil && rounding.is_some() {
        return Err(invalid_param(
            "`--rounding` is not supported with `--engine openpencil`",
        ));
    }
    let look = cmd.opt_look()?;
    if engine_kind == ParityEngine::OpenPencil && look.is_some() {
        return Err(invalid_param(
            "`--blur-kernel` and `--dither` are not supported with `--engine openpencil`",
        ));
    }
    let emoji = cmd.opt_emoji()?;
    if engine_kind == ParityEngine::OpenPencil && emoji.is_some() {
        return Err(invalid_param(
            "`--emoji` is not supported with `--engine openpencil`",
        ));
    }
    let ignore_aa = if cmd.has("--no-ignore-aa") {
        Some(false)
    } else {
        cmd.opt_bool("--ignore-aa")?
    };
    let engine = DesignEngine::with_config(&ws_root, cmd.engine_config()?)?;
    let op_cfg = (engine_kind == ParityEngine::OpenPencil)
        .then(|| resolve_openpencil_config(&ws_root, cmd))
        .transpose()?;
    let opts = ParityRunOptions {
        engine: engine_kind,
        openpencil: op_cfg.clone(),
        target_filter: cmd.list("--target"),
        max_diff_pct_override: cmd.opt_f64("--max-diff-pct")?,
        color_threshold_override: cmd.opt_f32("--threshold")?,
        min_ssim_override: cmd.opt_f64("--min-ssim")?,
        ignore_aa_override: ignore_aa,
        scale_override: cmd.opt_f32("--scale")?,
        backend,
        rounding: rounding.unwrap_or_default(),
        look: look.unwrap_or_default(),
        fail_fast: cmd.has("--fail-fast"),
        keep_going: cmd.has("--keep-going"),
    };

    let report = if let Some(cfg) = op_cfg {
        let adapter = OpenPencilProcessRenderer::new(&engine, &ws_root, cfg);
        ParityRunner::new(engine.fs(), &engine)
            .with_openpencil_renderer(&adapter)
            .run_from_path(manifest_rel.as_deref(), &opts)?
    } else {
        ParityRunner::new(engine.fs(), &engine).run_from_path(manifest_rel.as_deref(), &opts)?
    };

    if cmd.json {
        println!("{}", report.to_json_pretty()?);
    } else {
        println!("{}", report.format_table());
        let backends: BTreeSet<&str> = report
            .results
            .iter()
            .filter_map(|r| r.report.backend_used.map(ResolvedRenderBackend::as_str))
            .collect();
        if !backends.is_empty() {
            println!(
                "Backend: {}",
                backends.into_iter().collect::<Vec<_>>().join(", ")
            );
        }
        for result in &report.results {
            for line in short_lines(&result.report.diagnostics) {
                eprintln!("warning[parity:{}]: {line}", result.target_name);
            }
        }
    }
    Ok(report.exit_code() as u8)
}

/// What is no diagnostic of the renderer, then the diagnostics grouped by code; `--json` keeps every line.
fn short_lines(lines: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let (mut short, mut diagnostics) = (Vec::new(), Vec::new());
    for line in lines.iter().filter(|line| seen.insert(line.as_str())) {
        match CapabilityDiagnostic::from_line(line) {
            Some(diag) => diagnostics.push(diag),
            None => short.push(line.clone()),
        }
    }
    let grouped = summarize_diagnostics(&diagnostics);
    short.extend(grouped.iter().map(CapabilityDiagnostic::to_line));
    short
}

fn resolve_openpencil_config(ws_root: &Path, cmd: &ParsedCmd) -> DesignResult<OpenPencilConfig> {
    let env_val = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let bin = cmd
        .opt("--openpencil-bin")
        .map(str::to_owned)
        .or_else(|| env_val("AKORT_OPENPENCIL_BIN"))
        .or_else(|| env_val("OPENPENCIL_BIN"))
        .unwrap_or_else(|| "openpencil".to_owned());
    let cli_dirs = cmd.font_dirs();
    let font_dir = if !cli_dirs.is_empty() {
        let mut all = cli_dirs;
        if let Some(env_dirs) = std::env::var_os("OPENPENCIL_FONT_DIRS") {
            all.extend(std::env::split_paths(&env_dirs).filter(|d| !d.as_os_str().is_empty()));
        }
        std::env::join_paths(all)
            .map_err(|err| invalid_param(format!("invalid `--font-dir` list: {err}")))?
            .to_string_lossy()
            .into_owned()
    } else {
        env_val("OPENPENCIL_FONT_DIRS").unwrap_or_else(|| default_font_dir(ws_root))
    };
    let timeout_secs = cmd.opt_num("--timeout-secs")?.unwrap_or(60);
    validate_timeout_secs(timeout_secs)?;
    Ok(OpenPencilConfig {
        bin: Some(bin),
        font_dir: Some(font_dir),
        font_policy: cmd.opt("--font-policy").unwrap_or("strict").to_owned(),
        timeout_secs,
    })
}

fn default_font_dir(ws_root: &Path) -> String {
    let ws_fonts = ws_root.join("assets").join("fonts");
    if ws_fonts.is_dir() {
        return fs::canonicalize(&ws_fonts)
            .unwrap_or(ws_fonts)
            .to_string_lossy()
            .into_owned();
    }
    let repo_fonts = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("fonts");
    if repo_fonts.is_dir() {
        return repo_fonts.to_string_lossy().into_owned();
    }
    ws_fonts.to_string_lossy().into_owned()
}

struct OpenPencilProcessRenderer<'a> {
    engine: &'a DesignEngine,
    ws_root: PathBuf,
    config: OpenPencilConfig,
}

impl<'a> OpenPencilProcessRenderer<'a> {
    fn new(engine: &'a DesignEngine, ws_root: &Path, config: OpenPencilConfig) -> Self {
        Self {
            engine,
            ws_root: fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf()),
            config,
        }
    }

    fn resolve_fig(&self, target: &ParityTarget) -> DesignResult<String> {
        if target.source.to_ascii_lowercase().ends_with(".fig") {
            return Ok(target.source.clone());
        }
        let ov = build_target_overlay(target);
        let art =
            self.engine
                .compile_to_fig(&target.source, ov.as_ref(), target.viewport.as_ref())?;
        Ok(art.path)
    }

    fn invoke_export(
        &self,
        target: &ParityTarget,
        abs_fig: &Path,
        out_png: &Path,
    ) -> DesignResult<()> {
        let deadline = validate_timeout_secs(self.config.timeout_secs)?;
        let bin = self.config.bin.as_deref().unwrap_or("openpencil");
        let font_dir = self
            .config
            .font_dir
            .clone()
            .unwrap_or_else(|| default_font_dir(&self.ws_root));
        let (mut cmd, in_own_pgroup) = command_in_own_pgroup(bin);
        cmd.arg("export").arg(abs_fig);
        if let Some(nid) = target.node_id.as_deref() {
            cmd.arg("--node").arg(nid);
        }
        cmd.arg("-f").arg("png").arg("-o").arg(out_png);
        if (target.scale - 1.0).abs() > f32::EPSILON {
            cmd.arg("--scale").arg(format!("{}", target.scale));
        }
        cmd.arg("--font-policy")
            .arg(&self.config.font_policy)
            .env("OPENPENCIL_FONT_DIRS", &font_dir);

        let (status, _stdout_bytes, stderr_bytes) = run_bounded_command(
            cmd,
            BoundedRunOpts {
                in_own_pgroup,
                max_log_bytes: MAX_OPENPENCIL_LOG_BYTES,
                retain_stdout_cap: 0,
                retain_stderr_cap: SUBPROCESS_LOG_CAP_BYTES,
                deadline,
            },
            |e| DesignError::Render(format!("spawn `{bin}` failed: {e}")),
            || {
                DesignError::Render(format!(
                    "OpenPencil export timed out after {}s for `{}`",
                    self.config.timeout_secs, target.name
                ))
            },
        )?;
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let detail = stderr.trim();
            return Err(DesignError::Render(format!(
                "OpenPencil export failed for `{}` ({status}){}",
                target.name,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            )));
        }
        Ok(())
    }
}

impl RenderAndCompare for OpenPencilProcessRenderer<'_> {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        let target_png_rel = target
            .target_png
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                invalid_param(format!(
                    "parity target `{}` requires `target_png`",
                    target.name
                ))
            })?;
        let fig_rel = self.resolve_fig(target)?;
        let (effective, budget, fig_bytes, fig_res) =
            self.engine.with_peeked_read_fence(|peeked| {
                let effective = peeked.effective_limits;
                let budget = RequestMemoryBudget::new(effective.max_peak_request_bytes);
                enforce_budget_ceiling(&budget)?;
                let _digests = self.engine.collect_and_verify_workspace_digests(peeked)?;
                let cap = effective.max_fig_input_bytes.min(budget.limit_bytes());
                let mut fig_res = budget.try_reserve(cap)?;
                let fig_bytes = self
                    .engine
                    .read_workspace_bytes_with_limits(&fig_rel, &effective, cap)?;
                let resident = fig_bytes.capacity().max(fig_bytes.len());
                if resident != fig_res.bytes() {
                    fig_res.resize(resident)?;
                }
                Ok((effective, budget, fig_bytes, fig_res))
            })?;
        let tmp = io_util::create_private_temp_dir("akort-op")?;
        let fig_sha = hex::encode(Sha256::digest(&fig_bytes));
        let (staged_fig, mut staged_file) = tmp.create_new_file("input.fig")?;
        staged_file.write_all(&fig_bytes)?;
        staged_file.flush()?;
        drop(staged_file);
        drop(fig_bytes);
        drop(fig_res);

        let out_png = tmp.path().join("out.png");
        self.invoke_export(target, &staged_fig, &out_png)?;

        let (rendered, rendered_res) =
            io_util::read_regular_file_budgeted(&out_png, MAX_IMAGE_ENCODED_BYTES, &budget)?;
        let (expected, expected_res) = read_bytes_budgeted(
            self.engine.fs(),
            target_png_rel,
            MAX_IMAGE_ENCODED_BYTES,
            &budget,
        )?;
        let mut report = compare_png_bytes_with_limits(
            rendered,
            rendered_res,
            expected,
            expected_res,
            target,
            &effective,
            &budget,
        )?;
        report.compiled_fig_path = Some(fig_rel);
        report.compiled_fig_sha256 = Some(fig_sha);
        Ok(report)
    }
}
