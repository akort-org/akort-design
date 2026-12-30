use std::fs;
use std::path::{Component, Path, PathBuf};

use akort_design::engine::inspect::InspectReport;
use akort_design::error::DesignResult;
use akort_design::perf::{
    ProfileReport, ProfileSession, format_chrome_trace, format_notes, format_waterfall,
};
use serde::Serialize;

use crate::args::{ParsedCmd, invalid_param, print_json};
use crate::io_util::write_file_atomic;
use crate::resolve_workspace_and_file;

use super::json_out::{InspectFilesJson, InspectJsonOutput, RenderOneOutput};

const MAX_SYMLINK_DEPTH: usize = 40;

#[derive(Serialize)]
struct ProfiledJson<'a, T: Serialize> {
    #[serde(flatten)]
    body: &'a T,
    profile: &'a ProfileReport,
}

#[derive(Serialize)]
struct ProfiledInspectJsonOutput<'a> {
    #[serde(flatten)]
    report: &'a InspectReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<&'a InspectFilesJson>,
    profile: &'a ProfileReport,
}

/// Manages one command-wide [`ProfileSession`], waterfall stderr output, and `--trace-out` write.
pub(super) struct CliProfiler {
    profile: bool,
    trace_out: Option<PathBuf>,
    session: Option<ProfileSession>,
}

impl CliProfiler {
    pub(super) fn start(cmd: &ParsedCmd) -> DesignResult<Self> {
        let profile = cmd.has("--profile");
        let trace_out = cmd
            .opt("--trace-out")
            .map(|raw| validate_trace_out_path(cmd, raw))
            .transpose()?;
        let session = (profile || trace_out.is_some()).then(|| {
            let target = cmd.pos(0);
            let label = if target.is_empty() {
                cmd.name.to_owned()
            } else {
                format!("{} {target}", cmd.name)
            };
            ProfileSession::start(label)
        });
        Ok(Self {
            profile,
            trace_out,
            session,
        })
    }

    pub(super) fn finish(mut self) -> DesignResult<Option<ProfileReport>> {
        let Some(session) = self.session.take() else {
            return Ok(None);
        };
        let report = session.finish();
        emit_stderr(self.profile, &report);
        if let Some(path) = self.trace_out.take() {
            write_trace_file(&path, &report)?;
        }
        Ok(self.profile.then_some(report))
    }
}

impl Drop for CliProfiler {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let report = session.finish();
        emit_stderr(self.profile, &report);
        if let Some(path) = self.trace_out.take()
            && let Err(err) = write_trace_file(&path, &report)
        {
            eprintln!("warning[TraceWriteFailed]: {err}");
        }
    }
}

fn validate_trace_out_path(cmd: &ParsedCmd, raw: &str) -> DesignResult<PathBuf> {
    if raw.trim().is_empty() || raw.ends_with('/') || raw.ends_with('\\') {
        return Err(invalid_param(format!("invalid --trace-out path `{raw}`")));
    }
    let trace_path = Path::new(raw);
    let leaf = trace_path
        .file_name()
        .ok_or_else(|| invalid_param(format!("invalid --trace-out path `{raw}`")))?;
    let parent = trace_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_plus_leaf = resolve_comparison_path(parent)?.join(leaf);
    let resolved_trace = resolve_comparison_path(trace_path)?;

    if is_project_source_path(trace_path)
        || is_project_source_path(&parent_plus_leaf)
        || is_project_source_path(&resolved_trace)
    {
        return Err(invalid_param(format!(
            "`--trace-out` `{raw}` cannot overwrite a project source file (.akd, .akdesign, .fig, akdesign.toml)"
        )));
    }

    if !cmd.pos(0).is_empty() {
        let (ws, rel) = resolve_workspace_and_file(cmd.root.as_deref(), cmd.pos(0))?;
        let input_resolved = resolve_comparison_path(&ws.join(&rel))?;
        if resolved_trace == input_resolved || parent_plus_leaf == input_resolved {
            return Err(invalid_param(format!(
                "`--trace-out` `{raw}` cannot be the same file as the input `{}`",
                cmd.pos(0)
            )));
        }
    }

    if let Some(out_raw) = cmd.opt("--out") {
        let out_resolved = resolve_comparison_path(Path::new(out_raw))?;
        let out_is_dir = cmd.name == "inspect-at"
            || cmd.theme.is_matrix()
            || (cmd.name == "render" && cmd.list("--node").len() > 1)
            || out_resolved.is_dir();
        if out_is_dir {
            if resolved_trace.starts_with(&out_resolved)
                || parent_plus_leaf.starts_with(&out_resolved)
            {
                return Err(invalid_param(format!(
                    "`--trace-out` `{raw}` cannot lie inside output directory `--out {out_raw}`"
                )));
            }
        } else if resolved_trace == out_resolved || parent_plus_leaf == out_resolved {
            return Err(invalid_param(format!(
                "`--trace-out` `{raw}` cannot be the same path as `--out {out_raw}`"
            )));
        }
    }

    if let Ok(meta) = fs::symlink_metadata(&parent_plus_leaf) {
        if meta.file_type().is_symlink() {
            return Err(invalid_param(format!(
                "refusing to overwrite symlink `--trace-out` target `{raw}`"
            )));
        }
        if !meta.file_type().is_file() {
            return Err(invalid_param(format!(
                "refusing to overwrite non-regular `--trace-out` target `{raw}`"
            )));
        }
    }

    Ok(trace_path.to_path_buf())
}

fn is_project_source_path(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("akdesign.toml"))
    {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("akd")
                || ext.eq_ignore_ascii_case("akdesign")
                || ext.eq_ignore_ascii_case("fig")
        })
}

fn resolve_comparison_path(path: &Path) -> DesignResult<PathBuf> {
    let mut cur = if path.is_absolute() {
        PathBuf::new()
    } else {
        let cwd = std::env::current_dir()?;
        fs::canonicalize(&cwd).unwrap_or(cwd)
    };
    resolve_components(&mut cur, path, 0)?;
    Ok(fs::canonicalize(&cur).unwrap_or(cur))
}

fn resolve_components(cur: &mut PathBuf, path: &Path, depth: usize) -> DesignResult<()> {
    if depth > MAX_SYMLINK_DEPTH {
        return Err(invalid_param(format!(
            "too many symlink levels while resolving `{}`",
            path.display()
        )));
    }
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => cur.push(prefix.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&*cur)
                    && meta.file_type().is_symlink()
                {
                    let target = fs::read_link(&*cur)?;
                    cur.pop();
                    if target.is_absolute() {
                        cur.clear();
                    }
                    resolve_components(cur, &target, depth + 1)?;
                }
            }
        }
    }
    Ok(())
}

fn emit_stderr(profile: bool, report: &ProfileReport) {
    if profile {
        eprint!("{}", format_waterfall(report));
    } else {
        let notes = format_notes(&report.notes);
        if !notes.is_empty() {
            eprint!("{notes}");
        }
    }
}

fn write_trace_file(path: &Path, report: &ProfileReport) -> DesignResult<()> {
    let trace_json = format_chrome_trace(report)?;
    write_file_atomic(path, trace_json.as_bytes())
}

pub(super) fn print_json_with_profile<T: Serialize>(
    body: &T,
    profile: Option<&ProfileReport>,
) -> DesignResult<()> {
    match profile {
        None => print_json(body),
        Some(profile) => print_json(&ProfiledJson { body, profile }),
    }
}

pub(super) fn print_render_one_json(
    meta: &RenderOneOutput,
    profile: Option<&ProfileReport>,
) -> DesignResult<()> {
    match profile {
        None => print_json(meta),
        Some(profile) => match meta {
            RenderOneOutput::SvgFile(out) => print_json(&ProfiledJson { body: out, profile }),
            RenderOneOutput::SvgInline(out) => print_json(&ProfiledJson { body: out, profile }),
            RenderOneOutput::Png(out) => print_json(&ProfiledJson { body: out, profile }),
        },
    }
}

pub(super) fn print_inspect_json(
    report: &InspectReport,
    files: Option<InspectFilesJson>,
    profile: Option<&ProfileReport>,
) -> DesignResult<()> {
    match profile {
        None => print_json(&InspectJsonOutput { report, files }),
        Some(profile) => print_json(&ProfiledInspectJsonOutput {
            report,
            files: files.as_ref(),
            profile,
        }),
    }
}
