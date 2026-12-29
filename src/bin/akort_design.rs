#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::disallowed_macros,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::exit,
        clippy::mem_forget,
    )
)]

#[path = "akort_design/args.rs"]
mod args;
#[path = "akort_design/cmd_author/mod.rs"]
mod cmd_author;
#[path = "akort_design/cmd_docs.rs"]
mod cmd_docs;
#[path = "akort_design/cmd_icons.rs"]
mod cmd_icons;
#[path = "akort_design/cmd_parity.rs"]
mod cmd_parity;
#[path = "akort_design/cmd_vcs_mcp.rs"]
mod cmd_vcs_mcp;
#[path = "akort_design/io_util.rs"]
mod io_util;
#[path = "akort_design/subproc.rs"]
mod subproc;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use akort_design::error::{DesignError, DesignResult};
use args::{CliAction, exit_code_for_error, parse_args_os, print_error};

#[cfg(feature = "gpu")]
const GPU_SHUTDOWN_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Releases the GPU at every end of `main`, a panic included; NVIDIA's exit handler can crash next to a live device.
struct GpuShutdown;

impl Drop for GpuShutdown {
    fn drop(&mut self) {
        #[cfg(feature = "gpu")]
        if let Err(err) = akort_design::raster::gpu::shutdown_blocking(GPU_SHUTDOWN_LIMIT) {
            eprintln!("warning[GpuShutdown]: {err}");
        }
    }
}

fn main() -> ExitCode {
    let _gpu = GpuShutdown;
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let early_json = raw_args.iter().any(|a| a.to_str() == Some("--json"));
    let action = match parse_args_os(raw_args) {
        Ok(a) => a,
        Err(err) => {
            print_error(&err, early_json, false);
            return ExitCode::from(exit_code_for_error(&err));
        }
    };

    let (json, is_mcp, outcome) = match action {
        CliAction::Help(topic) => {
            print!("{}", args::usage_text(topic.as_deref()));
            (false, false, Ok(0))
        }
        CliAction::Version => {
            println!("akort-design {}", env!("CARGO_PKG_VERSION"));
            (false, false, Ok(0))
        }
        CliAction::Run(cmd) => {
            let json = cmd.json;
            let is_mcp = cmd.name == "mcp";
            let res = match cmd.name {
                "docs" => cmd_docs::run_docs(&cmd),
                "icons" => cmd_icons::run_icons(&cmd),
                "mcp"
                | "parity"
                | "vcs textconv"
                | "vcs merge"
                | "vcs recover"
                | "vcs install-git-drivers" => cmd_vcs_mcp::dispatch(&cmd),
                _ => cmd_author::dispatch(&cmd),
            };
            (json, is_mcp, res)
        }
    };

    match outcome {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            print_error(&err, json, is_mcp);
            ExitCode::from(exit_code_for_error(&err))
        }
    }
}

pub fn resolve_workspace_and_file(
    explicit_root: Option<&str>,
    file_arg: &str,
) -> DesignResult<(PathBuf, String)> {
    if let Some(root_str) = explicit_root {
        let root = PathBuf::from(root_str);
        return Ok((root.clone(), normalize_under_root(&root, file_arg)));
    }
    let candidate = Path::new(file_arg);
    if candidate.is_absolute() {
        let start = if candidate.is_dir() {
            candidate
        } else {
            candidate.parent().unwrap_or_else(|| Path::new("/"))
        };
        let mut cursor = Some(start);
        while let Some(dir) = cursor {
            if dir.join("akdesign.toml").is_file()
                && let Ok(rel) = candidate.strip_prefix(dir)
            {
                return Ok((dir.to_path_buf(), path_to_slash(rel)));
            }
            cursor = dir.parent();
        }
        let parent = candidate.parent().unwrap_or_else(|| Path::new("/"));
        let name = candidate
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| DesignError::InvalidParams(format!("invalid path `{file_arg}`")))?;
        return Ok((parent.to_path_buf(), name.to_owned()));
    }
    Ok((
        PathBuf::from("."),
        file_arg.strip_prefix("./").unwrap_or(file_arg).to_owned(),
    ))
}

pub fn normalize_under_root(root: &Path, path_arg: &str) -> String {
    let p = Path::new(path_arg);
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(root) {
            return path_to_slash(rel);
        }
        if let Ok(cr) = fs::canonicalize(root) {
            if let Ok(rel) = p.strip_prefix(&cr) {
                return path_to_slash(rel);
            }
            if let Ok(cp) = fs::canonicalize(p)
                && let Ok(rel) = cp.strip_prefix(&cr)
            {
                return path_to_slash(rel);
            }
        }
        return path_arg.to_owned();
    }
    path_arg.strip_prefix("./").unwrap_or(path_arg).to_owned()
}

pub fn path_to_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
