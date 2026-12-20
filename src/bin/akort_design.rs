#![forbid(unsafe_code)]

#[path = "akort_design/args.rs"]
mod args;
#[path = "akort_design/cmd_author.rs"]
mod cmd_author;
#[path = "akort_design/cmd_vcs_mcp.rs"]
mod cmd_vcs_mcp;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use akort_design::error::{DesignError, DesignResult};
use args::{CliAction, exit_code_for_error, parse_args, print_error};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn main() -> ExitCode {
    let action = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(err) => {
            print_error(&err, false, false);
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

pub fn read_bounded_file(path: &Path, max_bytes: usize) -> DesignResult<Vec<u8>> {
    let file = File::open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            DesignError::NotFound(format!("file `{}` not found", path.display()))
        } else {
            DesignError::Io(err)
        }
    })?;
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "read_bounded_file",
            actual: buf.len() as u64,
            max: max_bytes as u64,
        });
    }
    Ok(buf)
}

pub fn write_file_atomic(path: &Path, contents: &[u8]) -> DesignResult<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".akort-tmp-{}-{seq}", std::process::id()));
    let mut file = File::create(&tmp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}
