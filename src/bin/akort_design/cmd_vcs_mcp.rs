use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use akort_design::assets::read_bytes_budgeted;
use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ParityReport, ParityTarget, ParseMode, ThemeOverlay,
};
use akort_design::kiwi::{
    FigContainerKind, compile_fig_with_budget, import_fig_with_budget, is_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::limits::{
    MAX_FIG_INPUT_BYTES, MAX_IMAGE_ENCODED_BYTES, MAX_SOURCE_BYTES, RequestMemoryBudget,
};
use akort_design::mcp::run_stdio_server;
use akort_design::parity::{
    OpenPencilConfig, ParityEngine, ParityRunOptions, ParityRunner, compare_png_bytes_with_budget,
};
use akort_design::traits::{DesignFormatter as _, RenderAndCompare};
use akort_design::vcs::{format_textconv_summary, gitattributes_snippet, merge_scenes};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::io_util::{self, write_file_atomic};
use crate::{normalize_under_root, resolve_workspace_and_file};

const MAX_OPENPENCIL_TIMEOUT_SECS: u64 = 86_400;
const MAX_OPENPENCIL_LOG_BYTES: u64 = 512 * 1024;
#[cfg(unix)]
const KILL_HELPER_TIMEOUT_SECS: u64 = 2;
const GIT_CMD_TIMEOUT_SECS: u64 = 15;
const SUBPROCESS_LOG_CAP_BYTES: usize = 64 * 1024;

pub fn dispatch(cmd: &ParsedCmd) -> DesignResult<u8> {
    match cmd.name {
        "mcp" => {
            let engine = DesignEngine::new(cmd.root.as_deref().unwrap_or("."))?;
            run_stdio_server(&engine).map_err(DesignError::Io)?;
            Ok(0)
        }
        "parity" => run_parity(cmd),
        "vcs textconv" => run_vcs_textconv(cmd.pos(0)),
        "vcs merge" => run_vcs_merge(
            cmd.pos(0),
            cmd.pos(1),
            cmd.pos(2),
            cmd.opt("--path"),
            cmd.opt("--out"),
            cmd.json,
        ),
        "vcs recover" => {
            let r =
                DesignEngine::new(cmd.root.as_deref().unwrap_or("."))?.recover_transactions()?;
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
    let ignore_aa = if cmd.has("--no-ignore-aa") {
        Some(false)
    } else {
        cmd.opt_bool("--ignore-aa")?
    };
    let engine = DesignEngine::new(&ws_root)?;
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
        fail_fast: cmd.has("--fail-fast"),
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
    }
    Ok(report.exit_code() as u8)
}

fn validate_timeout_secs(timeout_secs: u64) -> DesignResult<Instant> {
    if !(1..=MAX_OPENPENCIL_TIMEOUT_SECS).contains(&timeout_secs) {
        return Err(invalid_param(format!(
            "invalid --timeout-secs `{timeout_secs}`: must be in 1..={MAX_OPENPENCIL_TIMEOUT_SECS}"
        )));
    }
    Instant::now()
        .checked_add(Duration::from_secs(timeout_secs))
        .ok_or_else(|| {
            invalid_param(format!(
                "invalid --timeout-secs `{timeout_secs}`: deadline overflow"
            ))
        })
}

#[cfg(unix)]
fn find_unix_tool(candidates: &[&'static str]) -> Option<&'static Path> {
    candidates
        .iter()
        .copied()
        .map(Path::new)
        .find(|p| p.is_file())
}

fn command_in_own_pgroup(bin: &str) -> (Command, bool) {
    #[cfg(unix)]
    if let Some(setsid) = find_unix_tool(&["/usr/bin/setsid", "/bin/setsid"]) {
        let mut cmd = Command::new(setsid);
        cmd.arg("--").arg(bin);
        return (cmd, true);
    }
    (Command::new(bin), false)
}

#[cfg(unix)]
fn kill_pgroup_bounded(pid: u32) {
    if pid == 0 {
        return;
    }
    let kill_bin =
        find_unix_tool(&["/usr/bin/kill", "/bin/kill"]).unwrap_or_else(|| Path::new("kill"));
    let Ok(mut helper) = Command::new(kill_bin)
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(KILL_HELPER_TIMEOUT_SECS);
    loop {
        match helper.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = helper.kill();
                    let _ = helper.wait();
                    return;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(Duration::from_millis(5).min(remaining));
            }
        }
    }
}

struct ChildGuard {
    child: Child,
    pgid: u32,
    in_own_pgroup: bool,
    pgroup_killed: bool,
    reaped: bool,
}

impl ChildGuard {
    fn new(child: Child, in_own_pgroup: bool) -> Self {
        let pgid = child.id();
        Self {
            child,
            pgid,
            in_own_pgroup,
            pgroup_killed: false,
            reaped: false,
        }
    }

    fn kill_pgroup_now(&mut self) {
        if self.in_own_pgroup && !self.pgroup_killed {
            self.pgroup_killed = true;
            #[cfg(unix)]
            kill_pgroup_bounded(self.pgid);
            #[cfg(not(unix))]
            let _ = self.pgid;
        }
    }

    fn kill_now(&mut self) {
        self.kill_pgroup_now();
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

fn spawn_bounded_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    total_bytes: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
    max_bytes: usize,
    retain_cap: usize,
) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut retained = Vec::new();
        let mut buf = [0_u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let prev = total_bytes.fetch_add(n, Ordering::AcqRel);
                    if prev.saturating_add(n) > max_bytes {
                        overflow.store(true, Ordering::Release);
                        drop(reader);
                        break;
                    }
                    if retained.len() < retain_cap {
                        let take = n.min(retain_cap - retained.len());
                        retained.extend_from_slice(&buf[..take]);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        retained
    })
}

fn wait_child_bounded(
    guard: &mut ChildGuard,
    total_log_bytes: &AtomicUsize,
    log_overflow: &AtomicBool,
    max_log_bytes: u64,
    deadline: Instant,
    timeout_err: impl FnOnce() -> DesignError,
) -> DesignResult<ExitStatus> {
    let mut poll_ms = 5_u64;
    loop {
        match guard.child.try_wait()? {
            Some(status) => {
                guard.reaped = true;
                guard.kill_pgroup_now();
                return Ok(status);
            }
            None => {
                if log_overflow.load(Ordering::Acquire) {
                    guard.kill_now();
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_OPENPENCIL_LOG_BYTES",
                        actual: total_log_bytes.load(Ordering::Acquire) as u64,
                        max: max_log_bytes,
                    });
                }
                let now = Instant::now();
                if now >= deadline {
                    guard.kill_now();
                    return Err(timeout_err());
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(Duration::from_millis(poll_ms).min(remaining));
                poll_ms = (poll_ms * 2).min(25);
            }
        }
    }
}

struct BoundedRunOpts {
    in_own_pgroup: bool,
    max_log_bytes: u64,
    retain_stdout_cap: usize,
    retain_stderr_cap: usize,
    deadline: Instant,
}

fn run_bounded_command(
    mut cmd: Command,
    opts: BoundedRunOpts,
    spawn_err: impl FnOnce(std::io::Error) -> DesignError,
    timeout_err: impl FnOnce() -> DesignError,
) -> DesignResult<(ExitStatus, Vec<u8>, Vec<u8>)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().map_err(spawn_err)?;
    let mut guard = ChildGuard::new(child, opts.in_own_pgroup);
    let stdout_pipe =
        guard.child.stdout.take().ok_or_else(|| {
            DesignError::Internal("subprocess stdout pipe unavailable".to_owned())
        })?;
    let stderr_pipe =
        guard.child.stderr.take().ok_or_else(|| {
            DesignError::Internal("subprocess stderr pipe unavailable".to_owned())
        })?;

    let total_log_bytes = Arc::new(AtomicUsize::new(0));
    let log_overflow = Arc::new(AtomicBool::new(false));
    let max_bytes = usize::try_from(opts.max_log_bytes).unwrap_or(usize::MAX);
    let stdout_handle = spawn_bounded_pipe_reader(
        stdout_pipe,
        Arc::clone(&total_log_bytes),
        Arc::clone(&log_overflow),
        max_bytes,
        opts.retain_stdout_cap,
    );
    let stderr_handle = spawn_bounded_pipe_reader(
        stderr_pipe,
        Arc::clone(&total_log_bytes),
        Arc::clone(&log_overflow),
        max_bytes,
        opts.retain_stderr_cap,
    );

    let wait_res = wait_child_bounded(
        &mut guard,
        &total_log_bytes,
        &log_overflow,
        opts.max_log_bytes,
        opts.deadline,
        timeout_err,
    );
    guard.kill_now();
    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    let status = wait_res?;
    if log_overflow.load(Ordering::Acquire) {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_OPENPENCIL_LOG_BYTES",
            actual: total_log_bytes.load(Ordering::Acquire) as u64,
            max: opts.max_log_bytes,
        });
    }
    Ok((status, stdout_bytes, stderr_bytes))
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
        let budget = RequestMemoryBudget::new(self.engine.limits().max_peak_request_bytes);
        let tmp = io_util::create_private_temp_dir("akort-op")?;

        let (fig_bytes, fig_res) =
            read_bytes_budgeted(self.engine.fs(), &fig_rel, MAX_FIG_INPUT_BYTES, &budget)?;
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
        let mut report =
            compare_png_bytes_with_budget(&rendered, &expected, target, false, &budget)?;
        drop((rendered, rendered_res, expected, expected_res));
        report.compiled_fig_path = Some(fig_rel);
        report.compiled_fig_sha256 = Some(fig_sha);
        Ok(report)
    }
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

fn run_vcs_textconv(path_str: &str) -> DesignResult<u8> {
    let budget = RequestMemoryBudget::default();
    let (bytes, res) =
        io_util::read_regular_file_budgeted(Path::new(path_str), MAX_FIG_INPUT_BYTES, &budget)?;
    let doc = if is_fig_bytes(&bytes) {
        import_fig_with_budget(&bytes, &budget)?.0
    } else {
        decode_akdesign_or_empty(&bytes, path_str)?
    };
    drop((bytes, res));
    print!("{}", format_textconv_summary(&doc));
    Ok(0)
}

fn run_vcs_merge(
    base_p: &str,
    ours_p: &str,
    theirs_p: &str,
    orig_path: Option<&str>,
    out_path: Option<&str>,
    json_mode: bool,
) -> DesignResult<u8> {
    let budget = RequestMemoryBudget::default();
    let mut detected_fig: Option<bool> = None;
    let mut load_one = |p: &str| -> DesignResult<(AkDesignDocument, Option<AssetStore>)> {
        let (bytes, res) =
            io_util::read_regular_file_budgeted(Path::new(p), MAX_FIG_INPUT_BYTES, &budget)?;
        let decoded = if bytes.is_empty() {
            (AkDesignDocument::default(), None)
        } else {
            let file_is_fig = match detected_fig {
                Some(flag) => flag,
                None => {
                    let flag = is_fig_bytes(&bytes);
                    detected_fig = Some(flag);
                    flag
                }
            };
            if file_is_fig {
                let (doc, assets) = import_fig_with_budget(&bytes, &budget)?;
                (doc, Some(assets))
            } else {
                (decode_akdesign_or_empty(&bytes, p)?, None)
            }
        };
        drop((bytes, res));
        Ok(decoded)
    };

    let (od, oa) = load_one(ours_p)?;
    let (td, ta) = load_one(theirs_p)?;
    let (bd, ba) = load_one(base_p)?;
    let is_fig = detected_fig
        .unwrap_or_else(|| orig_path.is_some_and(|p| p.to_ascii_lowercase().ends_with(".fig")));
    let target_out = Path::new(out_path.unwrap_or(ours_p));

    let merged = merge_scenes(&bd, &od, &td)?;
    drop((bd, od, td));
    let merged_assets = if is_fig {
        let mut combined = AssetStore::new();
        for store in [ba, ta, oa].into_iter().flatten() {
            combined.merge_from(store);
        }
        Some(combined)
    } else {
        None
    };

    if let Some(assets) = merged_assets {
        let compiled = compile_fig_with_budget(&merged.document, &assets, None, &budget)?;
        write_file_atomic(target_out, &compiled)?;
    } else {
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
        print_json(&json!({
            "format": if is_fig { "fig" } else { "akdesign" }, "out": target_out.to_string_lossy(),
            "auto_merged_count": merged.auto_merged_count, "conflict_count": merged.conflicts.len(),
            "conflicts": merged.conflicts,
        }))?;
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

fn decode_akdesign_or_empty(bytes: &[u8], label: &str) -> DesignResult<AkDesignDocument> {
    if bytes.is_empty() {
        return Ok(AkDesignDocument::default());
    }
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SOURCE_BYTES",
            actual: bytes.len() as u64,
            max: MAX_SOURCE_BYTES as u64,
        });
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| DesignError::Codec(format!("`{label}` is not valid UTF-8 .akdesign: {e}")))?;
    if text.trim().is_empty() {
        return Ok(AkDesignDocument::default());
    }
    Ok(parse_source(text, Some(label), ParseMode::LosslessImport)?.document)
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
        print_json(&json!({
            "root": ws.to_string_lossy(), "bin": bin_path,
            "gitattributes": attrs_path.to_string_lossy(), "git_config": git_cfg_path.to_string_lossy(),
            "updated_gitattributes": next_attrs != prev_attrs, "updated_git_config": updated_git_config,
        }))?;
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
