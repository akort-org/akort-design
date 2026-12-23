use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use akort_design::assets::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_bytes_budgeted,
};
use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, AssetStore, DiffOptions, Effect, InstanceOverride, NodeId,
    OverrideValue as Ov, PageMeta, Paint, ParityReport, ParityTarget, ParseMode, PixelDiffReport,
    RenderBackend, ResolvedRenderBackend, SourceId, Stroke, TextRun, ThemeOverlay, VariableMode,
    VariableValue as Vv, normalize_f64,
};
use akort_design::kiwi::convert::{
    compile_fig_with_budget_and_limits, import_fig_with_budget_and_limits,
};
use akort_design::kiwi::{FigContainerKind, is_zip_archive};
use akort_design::lang::{AkDesignFormatter, parse_source_with_limits};
use akort_design::limits::{
    DesignLimits, MAX_IMAGE_ENCODED_BYTES, MAX_SOURCE_BYTES, MemoryReservation, RequestMemoryBudget,
};
use akort_design::mcp::run_stdio_server;
use akort_design::parity::{
    OpenPencilConfig, ParityEngine, ParityRunOptions, ParityRunner, SSIM_CHECK_DISABLED,
    validate_parity_target,
};
use akort_design::raster::diff_rgba_with_bounds_precharged;
use akort_design::traits::{DesignFormatter as _, RenderAndCompare};
use akort_design::vcs::{
    MergeConflict, format_textconv_summary, gitattributes_snippet,
    merge_scenes_with_budget_and_limits,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize)]
struct VcsMergeJsonOutput<'a> {
    format: &'static str,
    out: String,
    auto_merged_count: usize,
    conflict_count: usize,
    conflicts: &'a [MergeConflict],
}

#[derive(Serialize)]
struct VcsInstallGitDriversJsonOutput {
    root: String,
    bin: String,
    gitattributes: String,
    git_config: String,
    updated_gitattributes: bool,
    updated_git_config: bool,
}

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::io_util::{self, write_file_atomic};
use crate::subproc::{
    BoundedRunOpts, command_in_own_pgroup, run_bounded_command, validate_timeout_secs,
};
use crate::{normalize_under_root, resolve_workspace_and_file};

const MAX_OPENPENCIL_LOG_BYTES: u64 = 512 * 1024;
const GIT_CMD_TIMEOUT_SECS: u64 = 15;
const SUBPROCESS_LOG_CAP_BYTES: usize = 64 * 1024;
const DIFF_PCT_TOLERANCE: f64 = 1e-6;

pub fn dispatch(cmd: &ParsedCmd) -> DesignResult<u8> {
    match cmd.name {
        "mcp" => {
            let engine =
                DesignEngine::with_config(cmd.root.as_deref().unwrap_or("."), cmd.engine_config())?;
            run_stdio_server(&engine).map_err(DesignError::Io)?;
            Ok(0)
        }
        "parity" => run_parity(cmd),
        "vcs textconv" => {
            let limits = cmd.engine_config().limits;
            run_vcs_textconv(cmd.pos(0), &limits)
        }
        "vcs merge" => run_vcs_merge(cmd),
        "vcs recover" => {
            let r =
                DesignEngine::with_config(cmd.root.as_deref().unwrap_or("."), cmd.engine_config())?
                    .recover_transactions()?;
            if cmd.json {
                print_json(&r)?;
            } else {
                println!(
                    "Recovered: staging={}, active={}, retired={}, conflicts={}",
                    r.cleaned_staging.len(),
                    r.rolled_back_active.len(),
                    r.cleaned_retired.len(),
                    r.conflicts_archived.len()
                );
            }
            Ok(0)
        }
        "vcs install-git-drivers" => {
            run_vcs_install_git_drivers(cmd.root.as_deref(), cmd.opt("--bin"), cmd.json)
        }
        other => Err(invalid_param(format!("unhandled command `{other}`"))),
    }
}

fn run_parity(cmd: &ParsedCmd) -> DesignResult<u8> {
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
    let ignore_aa = if cmd.has("--no-ignore-aa") {
        Some(false)
    } else {
        cmd.opt_bool("--ignore-aa")?
    };
    let engine = DesignEngine::with_config(&ws_root, cmd.engine_config())?;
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
            let mut seen = BTreeSet::new();
            for diag in &result.report.diagnostics {
                if seen.insert(diag.as_str()) {
                    eprintln!("warning[parity:{}]: {diag}", result.target_name);
                }
            }
        }
    }
    Ok(report.exit_code() as u8)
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
    let font_dir = cmd
        .opt("--font-dir")
        .map(str::to_owned)
        .or_else(|| env_val("OPENPENCIL_FONT_DIRS"))
        .unwrap_or_else(|| default_font_dir(ws_root));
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

fn compare_png_bytes_with_limits(
    rendered_png: Vec<u8>,
    rendered_res: MemoryReservation,
    target_png: Vec<u8>,
    target_res: MemoryReservation,
    target: &ParityTarget,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<ParityReport> {
    validate_parity_target(target)?;
    let rendered = decode_png_rgba_budgeted_precharged(&rendered_png, limits, true, budget)?;
    drop((rendered_png, rendered_res));
    let expected = decode_png_rgba_budgeted_precharged(&target_png, limits, true, budget)?;
    drop((target_png, target_res));
    if rendered.width != expected.width || rendered.height != expected.height {
        return Err(DesignError::InvalidParams(format!(
            "target `{}`: image dimensions mismatch: {}x{} vs {}x{}",
            target.name, rendered.width, rendered.height, expected.width, expected.height
        )));
    }
    let expected_dims = (rendered.width, rendered.height);
    let (diff, _bounds) = diff_rgba_with_bounds_precharged(
        &rendered,
        &expected,
        true,
        true,
        DiffOptions {
            threshold: target.color_threshold,
            ignore_aa: target.ignore_aa,
            include_diff_image: false,
        },
        budget,
    )?;
    drop((rendered, expected));
    finalize_compared_report(diff, expected_dims, target)
}

fn finalize_compared_report(
    mut diff: PixelDiffReport,
    expected_dims: (u32, u32),
    target: &ParityTarget,
) -> DesignResult<ParityReport> {
    diff.normalize();
    if diff.width == 0 || diff.height == 0 || diff.total_pixels == 0 {
        return Err(DesignError::Render(format!(
            "target `{}`: invalid pixel diff dimensions {}x{} (total_pixels={})",
            target.name, diff.width, diff.height, diff.total_pixels
        )));
    }
    let expected_pixels = u64::from(diff.width) * u64::from(diff.height);
    if diff.total_pixels != expected_pixels {
        return Err(DesignError::Render(format!(
            "target `{}`: diff total_pixels {} != {}x{} ({expected_pixels})",
            target.name, diff.total_pixels, diff.width, diff.height
        )));
    }
    if diff.changed_pixels > diff.total_pixels {
        return Err(DesignError::Render(format!(
            "target `{}`: diff changed_pixels {} > total_pixels {}",
            target.name, diff.changed_pixels, diff.total_pixels
        )));
    }
    if !diff.diff_pct.is_finite() || !(0.0..=100.0).contains(&diff.diff_pct) {
        return Err(DesignError::Render(format!(
            "target `{}`: diff_pct {} must be finite and within 0.0..=100.0",
            target.name, diff.diff_pct
        )));
    }
    if !diff.ssim.is_finite() || !(-1.0..=1.0).contains(&diff.ssim) {
        return Err(DesignError::Render(format!(
            "target `{}`: ssim {} must be finite and within -1.0..=1.0",
            target.name, diff.ssim
        )));
    }
    let exact_diff_pct = (diff.changed_pixels as f64 / diff.total_pixels as f64) * 100.0;
    if (diff.diff_pct - exact_diff_pct).abs() > DIFF_PCT_TOLERANCE {
        return Err(DesignError::Render(format!(
            "target `{}`: diff_pct {} does not match changed_pixels/total_pixels ({exact_diff_pct})",
            target.name, diff.diff_pct
        )));
    }
    diff.diff_pct = normalize_f64(exact_diff_pct);
    if (diff.width, diff.height) != expected_dims {
        return Err(DesignError::Render(format!(
            "target `{}`: comparator returned dimensions {}x{} for {}x{} inputs",
            target.name, diff.width, diff.height, expected_dims.0, expected_dims.1
        )));
    }
    let mut diagnostics = Vec::new();
    if exact_diff_pct > target.max_diff_pct {
        diagnostics.push(format!(
            "diff_pct {exact_diff_pct:.3}% exceeded max {:.3}%",
            target.max_diff_pct
        ));
    }
    if target.min_ssim > SSIM_CHECK_DISABLED && diff.ssim < target.min_ssim {
        diagnostics.push(format!(
            "ssim {:.4} below min {:.4}",
            diff.ssim, target.min_ssim
        ));
    }
    Ok(ParityReport {
        target_name: target.name.clone(),
        passed: diagnostics.is_empty(),
        diff: Some(diff),
        compiled_fig_path: None,
        compiled_fig_sha256: None,
        diagnostics,
        backend_used: None,
    })
}

fn build_target_overlay(target: &ParityTarget) -> Option<ThemeOverlay> {
    let mode = target
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let theme = target
        .theme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mode.is_none() && theme.is_none() {
        return None;
    }
    let mut active_modes = BTreeMap::new();
    if let Some(raw) = mode {
        for e in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match e.split_once('=') {
                Some((c, v)) => {
                    active_modes.insert(c.trim().to_owned(), v.trim().to_owned());
                }
                None => {
                    active_modes.insert("Theme".to_owned(), e.to_owned());
                }
            }
        }
    }
    Some(ThemeOverlay {
        active_modes,
        token_overrides: BTreeMap::new(),
        theme_file: theme.map(str::to_owned),
    })
}

fn is_fig_bytes(bytes: &[u8]) -> bool {
    is_zip_archive(bytes) || FigContainerKind::from_magic(bytes).is_some()
}

fn run_vcs_textconv(path_str: &str, limits: &DesignLimits) -> DesignResult<u8> {
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let (bytes, res) = io_util::read_regular_file_budgeted(
        Path::new(path_str),
        limits.max_fig_input_bytes,
        &budget,
    )?;
    let doc = if is_fig_bytes(&bytes) {
        import_fig_with_budget_and_limits(&bytes, &budget, limits)?.0
    } else {
        decode_akdesign_or_empty(&bytes, path_str, limits)?
    };
    drop((bytes, res));
    print!("{}", format_textconv_summary(&doc));
    Ok(0)
}

fn mb<K, V>(m: &BTreeMap<K, V>) -> usize {
    let e = std::mem::size_of::<(K, V)>() + 64;
    usize::from(!m.is_empty()).saturating_mul(640usize.saturating_add(m.len().saturating_mul(e)))
}

fn document_retained_bytes(doc: &AkDesignDocument) -> usize {
    use std::mem::size_of as sz;
    let c = String::capacity;
    let opt = |o: &Option<String>| o.as_ref().map_or(0, c);
    let oid = |o: &Option<NodeId>| o.as_ref().map_or(0, NodeId::capacity);
    let nid = |v: &Vec<NodeId>| {
        v.capacity() * sz::<NodeId>() + v.iter().map(NodeId::capacity).sum::<usize>()
    };
    let sv = |a: &Vec<String>| a.capacity() * sz::<String>() + a.iter().map(c).sum::<usize>();
    let sm = |m: &BTreeMap<String, String>| m.iter().fold(mb(m), |a, (k, v)| a + c(k) + c(v));
    let mut t = c(&doc.name) + doc.pages.capacity() * sz::<PageMeta>();
    let mut add = |x: usize| t = t.saturating_add(x);
    for p in &doc.pages {
        add(p.id.capacity() + c(&p.name) + nid(&p.root_children));
    }
    add(mb(&doc.nodes) + mb(&doc.collections) + mb(&doc.styles) + mb(&doc.code_connect));
    for (id, n) in &doc.nodes {
        add(id.capacity() + n.id.capacity() + c(&n.name) + c(&n.order_key) + nid(&n.children));
        add(n.source_id.as_ref().map_or(0, SourceId::capacity) + oid(&n.parent));
        add(oid(&n.component_id) + opt(&n.icon_name) + opt(&n.image_asset) + opt(&n.slot_name));
        add(n.fills.capacity() * sz::<Paint>() + n.strokes.capacity() * sz::<Stroke>());
        add(n.effects.capacity() * sz::<Effect>() + mb(&n.component_props));
        add(n.instance_overrides.capacity() * sz::<InstanceOverride>() + sm(&n.style_refs));
        add(sm(&n.variable_bindings.fields) + sm(&n.pinned_modes) + sm(&n.component_prop_refs));
        if let Some(tx) = &n.text {
            let (f, r) = (&tx.default_style.font, tx.runs.capacity() * sz::<TextRun>());
            add(c(&tx.content) + c(&f.family) + c(&f.style) + r);
        }
        if let Some(v) = &n.vector {
            let b = (v.fill_geometry_blobs.capacity() + v.stroke_geometry_blobs.capacity()) * 4;
            let p = sv(&v.path_commands) + sv(&v.path_winding_rules) + sv(&v.stroke_path_commands);
            let q = sv(&v.baked_stroke_paths) + sv(&v.baked_stroke_windings);
            add(opt(&v.winding_rule) + b + p + q);
        }
        for (k, p) in &n.component_props {
            add(c(k) + c(&p.name) + p.default_value.estimated_heap_bytes());
        }
        for ov in &n.instance_overrides {
            add(c(&ov.target_path));
            match &ov.value {
                Ov::Text(s) | Ov::Icon(s) | Ov::ImageAsset(s) => add(c(s)),
                Ov::ComponentSwap(id) => add(id.capacity()),
                Ov::Fills(ps) | Ov::StrokePaints(ps) => add(ps.capacity() * sz::<Paint>()),
                Ov::Property(pv) => add(pv.estimated_heap_bytes()),
                Ov::Layer(layer) => add(layer.heap_bytes()),
                Ov::Visible(_) | Ov::Opacity(_) | Ov::Size { .. } => {}
            }
        }
    }
    for (k, col) in &doc.collections {
        add(c(k) + c(&col.name) + c(&col.default_mode) + mb(&col.variables));
        add(col.modes.capacity() * sz::<VariableMode>());
        for (vk, v) in &col.variables {
            add(c(vk) + c(&v.name) + opt(&v.description) + mb(&v.values_by_mode));
            for (mk, mv) in &v.values_by_mode {
                let x = match mv {
                    Vv::String(s) => c(s),
                    Vv::Alias { collection, name } => c(collection) + c(name),
                    _ => 0,
                };
                add(c(mk) + x);
            }
        }
    }
    for (k, s) in &doc.styles {
        let p = s.paints.capacity() * sz::<Paint>() + s.effects.capacity() * sz::<Effect>();
        add(c(k) + c(&s.name) + p);
    }
    for (k, e) in &doc.code_connect {
        add(c(k) + c(&e.node_id) + c(&e.source) + c(&e.component_name) + sm(&e.prop_map));
    }
    if let Some(p) = &doc.provenance {
        add(opt(&p.root_manifest) + sm(&p.module_files) + mb(&p.node_sources));
    }
    t
}

fn assets_retained_bytes(a: &AssetStore) -> usize {
    a.blobs
        .iter()
        .map(|(k, b)| k.capacity() + b.capacity() + 96)
        .sum()
}

fn retained_uncovered_bytes(doc: &AkDesignDocument, assets: Option<&AssetStore>) -> usize {
    let p = doc.preserved.as_ref().map_or(0, |p| {
        p.estimated_heap_bytes()
            .saturating_sub(p.budget_guard().reserved_bytes())
    });
    let a = assets.map_or(0, |s| {
        assets_retained_bytes(s).saturating_sub(s.budget_guard.reserved_bytes())
    });
    document_retained_bytes(doc)
        .saturating_add(p)
        .saturating_add(a)
}

fn run_vcs_merge(cmd: &ParsedCmd) -> DesignResult<u8> {
    let limits = cmd.engine_config().limits;
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    Ok(run_vcs_merge_with_budget(
        cmd.pos(0),
        cmd.pos(1),
        cmd.pos(2),
        cmd.opt("--path"),
        cmd.opt("--out"),
        cmd.json,
        &budget,
        &limits,
    )? as u8)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_vcs_merge_with_budget(
    base_p: &str,
    ours_p: &str,
    theirs_p: &str,
    orig_path: Option<&str>,
    out_path: Option<&str>,
    json_mode: bool,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<i32> {
    enforce_budget_ceiling(budget)?;
    let limits = limits.clamped_to_hard_ceilings();
    let budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    let mut detected_fig: Option<bool> = None;
    let mut load_one =
        |p: &str| -> DesignResult<(AkDesignDocument, Option<AssetStore>, MemoryReservation)> {
            let (bytes, res) = io_util::read_regular_file_budgeted(
                Path::new(p),
                limits.max_fig_input_bytes,
                &budget,
            )?;
            let (doc, assets) = if bytes.is_empty() {
                (AkDesignDocument::default(), None)
            } else if *detected_fig.get_or_insert_with(|| is_fig_bytes(&bytes)) {
                let (d, a) = import_fig_with_budget_and_limits(&bytes, &budget, &limits)?;
                (d, Some(a))
            } else {
                (decode_akdesign_or_empty(&bytes, p, &limits)?, None)
            };
            drop((bytes, res));
            let retained = budget.try_reserve(retained_uncovered_bytes(&doc, assets.as_ref()))?;
            Ok((doc, assets, retained))
        };

    let (od, oa, o_res) = load_one(ours_p)?;
    let (td, ta, t_res) = load_one(theirs_p)?;
    let (bd, ba, b_res) = load_one(base_p)?;
    let is_fig = detected_fig
        .unwrap_or_else(|| orig_path.is_some_and(|p| p.to_ascii_lowercase().ends_with(".fig")));
    let target_out = Path::new(out_path.unwrap_or(ours_p));

    let merged = merge_scenes_with_budget_and_limits(&bd, &od, &td, &budget, &limits)?;
    let merged_doc_res = budget.try_reserve(retained_uncovered_bytes(&merged.document, None))?;
    let merged_assets = is_fig.then(|| {
        let mut combined = AssetStore::new();
        for store in [ba, ta, oa].into_iter().flatten() {
            combined.blobs.extend(store.blobs);
            combined.meta.extend(store.meta);
            combined.lazy_sources.extend(store.lazy_sources);
            drop(store.budget_guard);
        }
        combined
    });
    // Release input docs and superseded reservations before reserving merged assets for compile.
    drop((bd, od, td, o_res, t_res, b_res));

    if let Some(mut assets) = merged_assets {
        assets.attach_reservation(budget.try_reserve(assets_retained_bytes(&assets))?);
        let compiled =
            compile_fig_with_budget_and_limits(&merged.document, &assets, None, &budget, &limits)?;
        drop((assets, merged_doc_res));
        write_file_atomic(target_out, &compiled)?;
    } else {
        drop(merged_doc_res);
        let mut formatted = AkDesignFormatter::new().format(&merged.document);
        if !merged.conflicts.is_empty() {
            if !formatted.ends_with('\n') {
                formatted.push('\n');
            }
            for c in &merged.conflicts {
                formatted.push_str(&format!(
                    "<<<<<<< ours\n// conflict {} [{}]: ours = {}\n||||||| base\n// conflict {} [{}]: base = {}\n=======\n// conflict {} [{}]: theirs = {}\n>>>>>>> theirs\n",
                    c.node_id, c.property, c.ours, c.node_id, c.property, c.base, c.node_id, c.property, c.theirs
                ));
            }
        }
        write_file_atomic(target_out, formatted.as_bytes())?;
    }

    let has_conflicts = !merged.conflicts.is_empty();
    if json_mode {
        print_json(&VcsMergeJsonOutput {
            format: if is_fig { "fig" } else { "akdesign" },
            out: target_out.to_string_lossy().into_owned(),
            auto_merged_count: merged.auto_merged_count,
            conflict_count: merged.conflicts.len(),
            conflicts: &merged.conflicts,
        })?;
    } else if has_conflicts {
        eprintln!(
            "CONFLICT ({} conflict(s)) in `{}`:",
            merged.conflicts.len(),
            orig_path.unwrap_or(ours_p)
        );
        for c in &merged.conflicts {
            eprintln!(
                "  - {} [{}]: base={} ours={} theirs={}",
                c.node_id, c.property, c.base, c.ours, c.theirs
            );
        }
    }
    Ok(if has_conflicts { 1 } else { 0 })
}

fn decode_akdesign_or_empty(
    bytes: &[u8],
    label: &str,
    limits: &DesignLimits,
) -> DesignResult<AkDesignDocument> {
    if bytes.is_empty() {
        return Ok(AkDesignDocument::default());
    }
    if bytes.len() > limits.max_source_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            actual: bytes.len() as u64,
            max: limits.max_source_bytes as u64,
        });
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| DesignError::Codec(format!("`{label}` is not valid UTF-8 .akdesign: {e}")))?;
    if text.trim().is_empty() {
        return Ok(AkDesignDocument::default());
    }
    Ok(parse_source_with_limits(text, Some(label), ParseMode::LosslessImport, limits)?.document)
}

fn run_git_bounded(ws: &Path, args: &[&str]) -> DesignResult<(ExitStatus, String, String)> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(GIT_CMD_TIMEOUT_SECS))
        .ok_or_else(|| DesignError::Internal("git timeout deadline overflow".to_owned()))?;
    let (mut cmd, in_own_pgroup) = command_in_own_pgroup("git");
    cmd.arg("-C")
        .arg(ws)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    let (status, stdout_bytes, stderr_bytes) = run_bounded_command(
        cmd,
        BoundedRunOpts {
            in_own_pgroup,
            max_log_bytes: MAX_OPENPENCIL_LOG_BYTES,
            retain_stdout_cap: SUBPROCESS_LOG_CAP_BYTES,
            retain_stderr_cap: SUBPROCESS_LOG_CAP_BYTES,
            deadline,
        },
        |e| {
            DesignError::Io(std::io::Error::new(
                e.kind(),
                format!("spawn `git` failed: {e}"),
            ))
        },
        || {
            DesignError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("git command timed out after {GIT_CMD_TIMEOUT_SECS}s"),
            ))
        },
    )?;
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    Ok((status, stdout, stderr))
}

fn run_vcs_install_git_drivers(
    root: Option<&str>,
    explicit_bin: Option<&str>,
    json_mode: bool,
) -> DesignResult<u8> {
    let ws = PathBuf::from(root.unwrap_or("."));
    let (rev_status, rev_out, rev_err) = run_git_bounded(&ws, &["rev-parse", "--git-common-dir"])?;
    let common_raw = rev_out.trim();
    if !rev_status.success() || common_raw.is_empty() {
        let detail = rev_err.trim();
        return Err(DesignError::NotFound(format!(
            "git repository not found under `{}`{}",
            ws.display(),
            if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            }
        )));
    }
    let common_dir = if Path::new(common_raw).is_absolute() {
        PathBuf::from(common_raw)
    } else {
        ws.join(common_raw)
    };
    let git_cfg_path = common_dir.join("config");

    let bin_path = match explicit_bin {
        Some(b) => b.to_owned(),
        None => std::env::current_exe()
            .map_err(DesignError::Io)?
            .to_string_lossy()
            .into_owned(),
    };
    let quoted_bin = if !bin_path.is_empty()
        && bin_path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':'))
    {
        bin_path.clone()
    } else {
        format!("'{}'", bin_path.replace('\'', "'\\''"))
    };

    let attrs_path = ws.join(".gitattributes");
    let prev_attrs = match io_util::read_regular_file_budgeted(
        &attrs_path,
        MAX_SOURCE_BYTES,
        &RequestMemoryBudget::default(),
    ) {
        Ok((bytes, _res)) => String::from_utf8(bytes).map_err(|e| {
            DesignError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("`.gitattributes` is not valid UTF-8: {e}"),
            ))
        })?,
        Err(DesignError::NotFound(_)) => String::new(),
        Err(err) => return Err(err),
    };
    let next_attrs = merge_gitattributes(&prev_attrs, gitattributes_snippet());
    if next_attrs != prev_attrs {
        write_file_atomic(&attrs_path, next_attrs.as_bytes())?;
    }

    let entries: [(&str, String); 4] = [
        (
            "diff.akort-design.textconv",
            format!("{quoted_bin} vcs textconv"),
        ),
        ("diff.akort-design.cachetextconv", "true".to_owned()),
        (
            "merge.akort-design.name",
            "akort-design semantic 3-way merge driver".to_owned(),
        ),
        (
            "merge.akort-design.driver",
            format!("{quoted_bin} vcs merge %O %A %B -o %A"),
        ),
    ];
    let mut updated_git_config = false;
    for (key, desired) in &entries {
        let (get_status, get_out, _) =
            run_git_bounded(&ws, &["config", "--local", "--get-all", key])?;
        let trimmed = get_out.trim_end_matches(['\r', '\n']);
        if get_status.success() && !trimmed.contains('\n') && trimmed == desired.as_str() {
            continue;
        }
        let (set_status, _, set_err) =
            run_git_bounded(&ws, &["config", "--local", "--replace-all", key, desired])?;
        if !set_status.success() {
            return Err(DesignError::Io(std::io::Error::other(format!(
                "git config --local {key} failed: {}",
                set_err.trim()
            ))));
        }
        updated_git_config = true;
    }

    if json_mode {
        print_json(&VcsInstallGitDriversJsonOutput {
            root: ws.to_string_lossy().into_owned(),
            bin: bin_path,
            gitattributes: attrs_path.to_string_lossy().into_owned(),
            git_config: git_cfg_path.to_string_lossy().into_owned(),
            updated_gitattributes: next_attrs != prev_attrs,
            updated_git_config,
        })?;
    } else {
        println!(
            "Installed Git drivers in `{}` using `{bin_path}`",
            ws.display()
        );
    }
    Ok(0)
}

fn merge_gitattributes(existing: &str, snippet: &str) -> String {
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for line in snippet.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !existing.lines().any(|l| l.trim() == line) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
#[path = "cmd_vcs_mcp_tests.rs"]
mod tests;
