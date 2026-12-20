use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::WorkspaceFs;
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
use akort_design::vcs::{
    format_textconv_summary, gitattributes_snippet, gitconfig_snippet, merge_scenes,
};
use serde_json::json;

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::{
    normalize_under_root, read_bounded_file, resolve_workspace_and_file, write_file_atomic,
};

static OP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    Ok(OpenPencilConfig {
        bin: Some(bin),
        font_dir: Some(font_dir),
        font_policy: cmd.opt("--font-policy").unwrap_or("strict").to_owned(),
        timeout_secs: cmd.opt_num("--timeout-secs")?.unwrap_or(60),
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

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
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

    fn resolve_fig(&self, target: &ParityTarget) -> DesignResult<(String, String, PathBuf)> {
        if target.source.to_ascii_lowercase().ends_with(".fig") {
            let d = self.engine.fs().stat_digest(&target.source)?;
            return Ok((
                target.source.clone(),
                d.sha256,
                self.ws_root.join(&target.source),
            ));
        }
        let ov = build_target_overlay(target);
        let art =
            self.engine
                .compile_to_fig(&target.source, ov.as_ref(), target.viewport.as_ref())?;
        Ok((art.path.clone(), art.sha256, self.ws_root.join(&art.path)))
    }

    fn invoke_export(
        &self,
        target: &ParityTarget,
        abs_fig: &Path,
        out_png: &Path,
    ) -> DesignResult<()> {
        let bin = self.config.bin.as_deref().unwrap_or("openpencil");
        let font_dir = self
            .config
            .font_dir
            .clone()
            .unwrap_or_else(|| default_font_dir(&self.ws_root));
        let mut cmd = Command::new(bin);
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
            .env("OPENPENCIL_FONT_DIRS", &font_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| DesignError::Render(format!("spawn `{bin}` failed: {e}")))?;
        let out_h = child.stdout.take().map(drain_pipe);
        let err_h = child.stderr.take().map(drain_pipe);
        let deadline = Instant::now() + Duration::from_secs(self.config.timeout_secs);
        let mut poll_ms = 10_u64;
        let status = loop {
            match child.try_wait()? {
                Some(s) => break s,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DesignError::Render(format!(
                        "OpenPencil export timed out after {}s for `{}`",
                        self.config.timeout_secs, target.name
                    )));
                }
                None => {
                    std::thread::sleep(
                        Duration::from_millis(poll_ms)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                    poll_ms = (poll_ms * 2).min(50);
                }
            }
        };
        let _ = out_h.and_then(|h| h.join().ok());
        let stderr = err_h.and_then(|h| h.join().ok()).unwrap_or_default();
        if !status.success() {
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
        let (fig_rel, fig_sha, abs_fig) = self.resolve_fig(target)?;
        let seq = OP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let out_png =
            std::env::temp_dir().join(format!("akort-op-{}-{seq}.png", std::process::id()));
        let _guard = TempFileGuard(out_png.clone());
        self.invoke_export(target, &abs_fig, &out_png)?;

        let rendered = read_bounded_file(&out_png, MAX_IMAGE_ENCODED_BYTES)?;
        let expected = self
            .engine
            .fs()
            .read_bytes(target_png_rel, MAX_IMAGE_ENCODED_BYTES)?;
        let budget = RequestMemoryBudget::new(self.engine.limits().max_peak_request_bytes);
        let mut report =
            compare_png_bytes_with_budget(&rendered, &expected, target, false, &budget)?;
        report.compiled_fig_path = Some(fig_rel);
        report.compiled_fig_sha256 = Some(fig_sha);
        Ok(report)
    }
}

fn drain_pipe<R: Read + Send + 'static>(reader: R) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.take(64 * 1024).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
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

fn run_vcs_textconv(path_str: &str) -> DesignResult<u8> {
    let bytes = read_bounded_file(Path::new(path_str), MAX_FIG_INPUT_BYTES)?;
    let doc = if is_fig_bytes(&bytes) {
        import_fig_with_budget(&bytes, &RequestMemoryBudget::default())?.0
    } else {
        decode_akdesign_or_empty(&bytes, path_str)?
    };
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
    let base_b = read_bounded_file(Path::new(base_p), MAX_FIG_INPUT_BYTES)?;
    let ours_b = read_bounded_file(Path::new(ours_p), MAX_FIG_INPUT_BYTES)?;
    let theirs_b = read_bounded_file(Path::new(theirs_p), MAX_FIG_INPUT_BYTES)?;

    let is_fig = [ours_b.as_slice(), theirs_b.as_slice(), base_b.as_slice()]
        .into_iter()
        .find(|s| !s.is_empty())
        .map(is_fig_bytes)
        .unwrap_or_else(|| orig_path.is_some_and(|p| p.to_ascii_lowercase().ends_with(".fig")));
    let target_out = Path::new(out_path.unwrap_or(ours_p));
    let budget = RequestMemoryBudget::default();

    let (merged, merged_assets) = if is_fig {
        let dec = |b: &[u8]| -> DesignResult<(AkDesignDocument, AssetStore)> {
            if b.is_empty() {
                Ok((AkDesignDocument::default(), AssetStore::new()))
            } else {
                import_fig_with_budget(b, &budget)
            }
        };
        let ((bd, ba), (od, oa), (td, ta)) = (dec(&base_b)?, dec(&ours_b)?, dec(&theirs_b)?);
        let merged = merge_scenes(&bd, &od, &td)?;
        let mut combined = AssetStore::new();
        for store in [ba, ta, oa] {
            for (h, blob) in store.blobs {
                let meta = store.meta.get(&h).cloned().unwrap_or_default();
                combined.insert(h, blob, meta);
            }
        }
        (merged, Some(combined))
    } else {
        let bd = decode_akdesign_or_empty(&base_b, base_p)?;
        let od = decode_akdesign_or_empty(&ours_b, ours_p)?;
        let td = decode_akdesign_or_empty(&theirs_b, theirs_p)?;
        (merge_scenes(&bd, &od, &td)?, None)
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
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|e| DesignError::Codec(format!("`{label}` is not valid UTF-8 .akdesign: {e}")))?;
    if text.trim().is_empty() {
        return Ok(AkDesignDocument::default());
    }
    Ok(parse_source(&text, Some(label), ParseMode::LosslessImport)?.document)
}

fn run_vcs_install_git_drivers(
    root: Option<&str>,
    explicit_bin: Option<&str>,
    json_mode: bool,
) -> DesignResult<u8> {
    let ws = PathBuf::from(root.unwrap_or("."));
    let git_cfg_path = resolve_git_config_path(&ws)?;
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
    let prev_attrs = if attrs_path.exists() {
        fs::read_to_string(&attrs_path)?
    } else {
        String::new()
    };
    let next_attrs = merge_gitattributes(&prev_attrs, gitattributes_snippet());
    if next_attrs != prev_attrs {
        write_file_atomic(&attrs_path, next_attrs.as_bytes())?;
    }

    let prev_cfg = if git_cfg_path.exists() {
        fs::read_to_string(&git_cfg_path)?
    } else {
        String::new()
    };
    let snippet = gitconfig_snippet().replace("akort-design vcs ", &format!("{quoted_bin} vcs "));
    let next_cfg = merge_gitconfig(&prev_cfg, &snippet);
    if next_cfg != prev_cfg {
        write_file_atomic(&git_cfg_path, next_cfg.as_bytes())?;
    }

    if json_mode {
        print_json(&json!({
            "root": ws.to_string_lossy(), "bin": bin_path,
            "gitattributes": attrs_path.to_string_lossy(), "git_config": git_cfg_path.to_string_lossy(),
            "updated_gitattributes": next_attrs != prev_attrs, "updated_git_config": next_cfg != prev_cfg,
        }))?;
    } else {
        println!(
            "Installed Git drivers in `{}` using `{bin_path}`",
            ws.display()
        );
    }
    Ok(0)
}

fn resolve_git_config_path(ws: &Path) -> DesignResult<PathBuf> {
    let dot_git = ws.join(".git");
    if dot_git.is_dir() {
        return Ok(dot_git.join("config"));
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git)?;
        if let Some(raw) = content.trim().strip_prefix("gitdir:") {
            let dir = Path::new(raw.trim());
            return Ok((if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                ws.join(dir)
            })
            .join("config"));
        }
    }
    Err(DesignError::NotFound(format!(
        "git repository not found under `{}` (.git missing)",
        ws.display()
    )))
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

fn merge_gitconfig(existing: &str, snippet: &str) -> String {
    let mut kept = Vec::new();
    let mut skip = false;
    for line in existing.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            skip = t == "[diff \"akort-design\"]" || t == "[merge \"akort-design\"]";
        }
        if !skip {
            kept.push(line);
        }
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(snippet);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
