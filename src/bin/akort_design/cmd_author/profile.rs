use std::path::{Path, PathBuf};

use akort_design::engine::inspect::InspectReport;
use akort_design::error::DesignResult;
use akort_design::perf::{
    ProfileReport, ProfileSession, format_chrome_trace, format_notes, format_waterfall,
};
use serde::Serialize;

use crate::args::{ParsedCmd, print_json};
use crate::io_util::write_file_atomic;

use super::json_out::{InspectFilesJson, InspectJsonOutput, RenderOneOutput};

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
    pub(super) fn start(cmd: &ParsedCmd) -> Self {
        let profile = cmd.has("--profile");
        let trace_out = cmd.opt("--trace-out").map(PathBuf::from);
        let session = (profile || trace_out.is_some()).then(|| {
            let target = cmd.pos(0);
            let label = if target.is_empty() {
                cmd.name.to_owned()
            } else {
                format!("{} {target}", cmd.name)
            };
            ProfileSession::start(label)
        });
        Self {
            profile,
            trace_out,
            session,
        }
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
