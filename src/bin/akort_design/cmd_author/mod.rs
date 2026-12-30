mod check_summary;
mod import;
mod inspect;
mod json_out;
mod profile;
mod render_batch;
mod render_watch;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::Path;

#[cfg(unix)]
use rustix::fs::{Mode, OFlags};
#[cfg(unix)]
use rustix::io::retry_on_intr;
use sha2::{Digest as _, Sha256};

use akort_design::assets::ValidationMode;
use akort_design::engine::{CommitReport, DesignEngine, MatrixSweepOptions};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{FileSection, JailedFs};
use akort_design::ir::{
    CompiledFigArtifact, LintFixSkip, LintSeverity, ThemeOverlay, ViewportSpec,
};
use akort_design::limits::DesignLimits;
use akort_design::lint::{LintConfig, LintPreset};
use akort_design::variables::TokenExportFormat;

use akort_design::source_path::strip_source_ext;

use crate::args::{ParsedCmd, ThemeFlags, invalid_param, print_json};
use crate::io_util::write_file_atomic;
use crate::resolve_workspace_and_file;

use check_summary::{findings_report, lint_command};
use json_out::{
    BuildJsonOutput, CheckJsonOutput, ExtractJsonOutput, FmtCheckJsonOutput, FmtWriteJsonOutput,
    LintFixJsonOutput, TokensFileJsonOutput, TokensInlineJsonOutput, emit_diagnostics_of,
    emit_diagnostics_stderr,
};
use profile::{CliProfiler, print_json_with_profile};

const COPY_CHUNK_BYTES: usize = 64 * 1024;

pub fn dispatch(cmd: &ParsedCmd) -> DesignResult<u8> {
    match cmd.name {
        "check" => run_check(cmd),
        "build" => run_build(cmd),
        "import" => import::run_import(cmd),
        "sync-back" => run_sync_back(cmd),
        "extract" => run_extract(cmd),
        "tokens" => run_tokens(cmd),
        "fmt" => run_fmt(cmd),
        "lint" => run_lint(cmd),
        "render" => render_watch::run_render(cmd),
        "inspect-at" => inspect::run_inspect(cmd),
        "diff" => render_watch::run_diff(cmd),
        "watch" => render_watch::run_watch(cmd),
        other => Err(invalid_param(format!("unhandled command `{other}`"))),
    }
}

pub(super) fn open_file(cmd: &ParsedCmd) -> DesignResult<(DesignEngine, String)> {
    let (ws, rel) = resolve_workspace_and_file(cmd.root.as_deref(), cmd.pos(0))?;
    let engine = DesignEngine::with_config(&ws, cmd.engine_config()?)?;
    // These report it among their own diagnostics.
    if !matches!(cmd.name, "build" | "render" | "inspect-at" | "import") {
        warn_raised_limits(&engine)?;
        if matches!(cmd.name, "check" | "lint" | "watch") {
            emit_diagnostics_stderr(engine.shaper().font_diagnostics());
        }
    }
    Ok((engine, rel))
}

/// `--large-file` wins over lower limits of the project, for commands without diagnostics of their own.
pub(super) fn warn_raised_limits(engine: &DesignEngine) -> DesignResult<()> {
    let raised = engine.peek_manifest_snapshot()?.raised_limits;
    emit_diagnostics_stderr(raised.as_slice());
    Ok(())
}

fn run_check(cmd: &ParsedCmd) -> DesignResult<u8> {
    let profiler = CliProfiler::start(cmd)?;
    let (engine, rel) = open_file(cmd)?;
    let mode = if cmd.has("--lossless") {
        ValidationMode::LosslessImport
    } else {
        ValidationMode::StrictAuthoring
    };
    let r = engine.check_strict(&rel, mode)?;
    let profile = profiler.finish()?;
    if cmd.json {
        print_json_with_profile(
            &CheckJsonOutput {
                passed: r.passed,
                file: &rel,
                validation_issues: &r.validation.issues,
                lint: &r.lint,
            },
            profile.as_ref(),
        )?;
    } else {
        let validation = &r.validation.issues;
        let count = |severity| validation.iter().filter(|i| i.severity == severity).count();
        println!(
            "OK `{rel}`: 0 errors, {} warnings, {} info",
            r.lint.warning_count + count(LintSeverity::Warning),
            r.lint.info_count + count(LintSeverity::Info)
        );
        let lint = lint_command(cmd, None);
        print!("{}", findings_report(validation, &r.lint, false, &lint));
    }
    Ok(0)
}

fn run_build(cmd: &ParsedCmd) -> DesignResult<u8> {
    let profiler = CliProfiler::start(cmd)?;
    let (engine, rel) = open_file(cmd)?;
    let (ov, vp, out) = (
        cmd.theme.to_overlay()?,
        cmd.theme.to_viewport()?,
        cmd.opt("--out"),
    );
    if cmd.theme.is_matrix() {
        warn_raised_limits(&engine)?;
        let sweep = engine.sweep_matrix(&rel, &matrix_opts(&cmd.theme, ov, vp, None, true))?;
        if let Some(dir) = out {
            let effective = engine.peek_effective_limits()?;
            fs::create_dir_all(dir)?;
            for (i, c) in sweep.cells.iter().enumerate() {
                if let Some(art) = &c.artifact {
                    let slug = cell_slug(i, &c.active_modes, c.viewport.as_ref());
                    let dest = Path::new(dir).join(format!("{slug}.fig"));
                    export_artifact(&engine, art, &effective, &dest)?;
                }
            }
        }
        let profile = profiler.finish()?;
        for cell in &sweep.cells {
            let name = cell_name(&cell.active_modes, cell.viewport.as_ref());
            emit_diagnostics_of(&name, &cell.diagnostics);
        }
        if cmd.json {
            print_json_with_profile(&sweep, profile.as_ref())?;
        } else {
            println!("Built {} cell(s) for `{rel}`", sweep.total_combinations);
        }
        return Ok(0);
    }
    let (art, diagnostics) = engine.compile_to_fig_reported(&rel, ov.as_ref(), vp.as_ref())?;
    let diagnostics = emit_diagnostics_stderr(&diagnostics);
    if let Some(p) = out {
        let effective = engine.peek_effective_limits()?;
        export_artifact(&engine, &art, &effective, Path::new(p))?;
    }
    let profile = profiler.finish()?;
    if cmd.json {
        print_json_with_profile(
            &BuildJsonOutput {
                file: &rel,
                path: &art.path,
                sha256: &art.sha256,
                bytes_len: art.bytes_len,
                cache_hit: art.cache_hit,
                out,
                diagnostics: &diagnostics,
            },
            profile.as_ref(),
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

/// Streaming counterpart of `write_file_atomic` for a cached `.fig`.
fn export_artifact(
    engine: &DesignEngine,
    art: &CompiledFigArtifact,
    limits: &DesignLimits,
    dest: &Path,
) -> DesignResult<()> {
    let _span = akort_design::perf::span(akort_design::perf::Stage::FileWrite);
    let section = engine.open_fig_section(&art.path, limits)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid_param(format!("invalid target file path `{}`", dest.display())))?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    open_output_dir(parent)?
        .write_atomic_stream(name, &mut |file| copy_verified(&section, &art.sha256, file))
        .map_err(|err| match err {
            DesignError::PathOutsideRoot { reason, .. } => {
                invalid_param(format!("cannot write `{}`: {reason}", dest.display()))
            }
            other => other,
        })
}

#[cfg(unix)]
fn open_output_dir(dir: &Path) -> DesignResult<JailedFs> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = retry_on_intr(|| rustix::fs::open(dir, flags, Mode::empty()))
        .map_err(|err| DesignError::Io(err.into()))?;
    JailedFs::from_dir_fd(fd, dir.display().to_string())
}

#[cfg(not(unix))]
fn open_output_dir(_dir: &Path) -> DesignResult<JailedFs> {
    Err(DesignError::UnsupportedPlatformJail)
}

fn copy_verified(section: &FileSection, sha256: &str, out: &mut fs::File) -> DesignResult<()> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; COPY_CHUNK_BYTES];
    let mut offset = 0u64;
    while offset < section.len() {
        let want = (section.len() - offset).min(COPY_CHUNK_BYTES as u64) as usize;
        section.read_exact_at(offset, &mut chunk[..want])?;
        hasher.update(&chunk[..want]);
        out.write_all(&chunk[..want])?;
        offset += want as u64;
    }
    if hex::encode(hasher.finalize()) != sha256 {
        return Err(DesignError::Merge(format!(
            "compiled file `{}` changed after it was built",
            section.label()
        )));
    }
    Ok(())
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
    let engine =
        DesignEngine::with_config(cmd.root.as_deref().unwrap_or("."), cmd.engine_config()?)?;
    warn_raised_limits(&engine)?;
    let pascal = match cmd.opt("--name") {
        Some(n) => n.to_owned(),
        None => derive_pascal(to)?,
    };
    let node_id = cmd.pos(0);
    let commit = engine.extract(node_id, to, &pascal)?;
    if cmd.json {
        print_json(&ExtractJsonOutput {
            node_id,
            to,
            component: &pascal,
            commit: &commit,
        })?;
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
            let out_json = TokensFileJsonOutput {
                file: &rel,
                format: fmt.as_str(),
                out: p,
                bytes_len: output.len(),
            };
            print_json(&out_json)?;
        } else {
            println!("Wrote {} tokens to `{p}`", fmt.as_str());
        }
    } else if cmd.json && fmt != TokenExportFormat::Json {
        print_json(&TokensInlineJsonOutput {
            file: &rel,
            format: fmt.as_str(),
            output: &output,
        })?;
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
        let effective = engine.peek_effective_limits()?;
        let mut bad = Vec::new();
        for (p, formatted) in &r.formatted_files {
            let raw = engine.read_workspace_bytes_with_limits(
                p,
                &effective,
                effective.max_source_bytes,
            )?;
            let text = String::from_utf8(raw).map_err(|err| {
                DesignError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid UTF-8 in {p}: {err}"),
                ))
            })?;
            if text != *formatted {
                bad.push(p.clone());
            }
        }
        let ok = bad.is_empty();
        if cmd.json {
            print_json(&FmtCheckJsonOutput {
                checked: r.formatted_files.len(),
                passed: ok,
                unformatted: &bad,
            })?;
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
        let files: Vec<&str> = r.formatted_files.keys().map(String::as_str).collect();
        print_json(&FmtWriteJsonOutput {
            formatted_files: files,
            commit: r.commit.as_ref(),
        })?;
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
            print_json(&LintFixJsonOutput {
                file: &rel,
                ops_count: plan.ops.len(),
                plan: &plan,
                commit: commit.as_ref(),
            })?;
        } else {
            println!("Applied {} lint fix(es) on `{rel}`", plan.ops.len());
            print!("{}", skipped_fixes(&plan.skipped));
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
        let command = lint_command(cmd, cmd.opt("--preset"));
        print!("{}", findings_report(&[], &r, cmd.has("--all"), &command));
        println!(
            "Lint `{rel}`: {} error(s), {} warning(s), {} info",
            r.error_count, r.warning_count, r.info_count
        );
    }
    Ok(if r.error_count > 0 { 1 } else { 0 })
}

/// One line for each token that a node could not be bound to, with all its properties.
fn skipped_fixes(skipped: &[LintFixSkip]) -> String {
    if skipped.is_empty() {
        return String::new();
    }
    let mut out = format!("Skipped {} lint fix(es):\n", skipped.len());
    let same = |a: &LintFixSkip, b: &LintFixSkip| {
        (&a.node_id, &a.token, &a.reason) == (&b.node_id, &b.token, &b.reason)
    };
    for group in skipped.chunk_by(same) {
        let first = &group[0];
        let file = first.file.as_deref().map(|file| format!("{file}: "));
        let properties = group.iter().map(|skip| {
            let own = skip.property.as_str();
            own.strip_prefix("variable_bindings.fields.").unwrap_or(own)
        });
        let properties: Vec<&str> = properties.collect();
        out.push_str(&format!(
            "  {}node `{}` {}: `{}` not bound: {}\n",
            file.unwrap_or_default(),
            first.node_id,
            properties.join(", "),
            first.token,
            first.reason
        ));
    }
    out
}

pub(super) fn matrix_opts(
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

pub(super) fn emit_commit(json_mode: bool, label: &str, c: &CommitReport) -> DesignResult<()> {
    emit_diagnostics_stderr(&c.diagnostics);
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

fn derive_pascal(kebab_path: &str) -> DesignResult<String> {
    let name = Path::new(kebab_path)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid_param(format!("invalid --to `{kebab_path}`")))?;
    let out: String = strip_source_ext(name)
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

/// `[theme=mode, size] ` for messages; empty for the only cell of a project without themes.
fn cell_name(modes: &BTreeMap<String, String>, viewport: Option<&ViewportSpec>) -> String {
    let themes = modes.iter().map(|(theme, mode)| format!("{theme}={mode}"));
    let size = viewport.map(|v| format!("{}x{}", v.width, v.height));
    let parts: Vec<String> = themes.chain(size).collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("[{}] ", parts.join(", "))
    }
}

pub(super) fn cell_slug(
    idx: usize,
    modes: &BTreeMap<String, String>,
    vp: Option<&ViewportSpec>,
) -> String {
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
