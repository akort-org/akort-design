use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(not(unix))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use akort_design::error::{DesignError, DesignResult};
#[cfg(unix)]
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

use crate::args::invalid_param;

const MAX_OPENPENCIL_TIMEOUT_SECS: u64 = 86_400;
#[cfg(unix)]
const KILL_HELPER_TIMEOUT_MS: u64 = 250;

pub fn validate_timeout_secs(timeout_secs: u64) -> DesignResult<Instant> {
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

pub fn command_in_own_pgroup(bin: &str) -> (Command, bool) {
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
    let deadline = Instant::now() + Duration::from_millis(KILL_HELPER_TIMEOUT_MS);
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

#[cfg(unix)]
fn set_pipe_nonblocking(fd: impl AsFd) -> DesignResult<()> {
    let flags = fcntl_getfl(&fd).map_err(|err| DesignError::Io(err.into()))?;
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK).map_err(|err| DesignError::Io(err.into()))?;
    Ok(())
}

#[cfg(unix)]
struct PipeCapture {
    retained: Vec<u8>,
    retain_cap: usize,
    eof: bool,
}

#[cfg(unix)]
fn drain_pipe_nonblocking<R: Read>(
    pipe: &mut Option<R>,
    cap: &mut PipeCapture,
    total_bytes: &mut usize,
    max_bytes: usize,
) -> Result<bool, u64> {
    let Some(reader) = pipe.as_mut() else {
        cap.eof = true;
        return Ok(false);
    };
    let mut made_progress = false;
    let mut buf = [0_u8; 8192];
    for _ in 0..8 {
        match reader.read(&mut buf) {
            Ok(0) => {
                cap.eof = true;
                *pipe = None;
                return Ok(made_progress);
            }
            Ok(n) => {
                made_progress = true;
                *total_bytes = total_bytes.saturating_add(n);
                if *total_bytes > max_bytes {
                    return Err(*total_bytes as u64);
                }
                if cap.retained.len() < cap.retain_cap {
                    let take = n.min(cap.retain_cap - cap.retained.len());
                    cap.retained.extend_from_slice(&buf[..take]);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(made_progress),
            Err(_) => {
                cap.eof = true;
                *pipe = None;
                return Ok(made_progress);
            }
        }
    }
    Ok(made_progress)
}

#[cfg(not(unix))]
fn spawn_channel_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    total_bytes: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
    max_bytes: usize,
    retain_cap: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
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
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(retained);
    });
    rx
}

pub struct BoundedRunOpts {
    pub in_own_pgroup: bool,
    pub max_log_bytes: u64,
    pub retain_stdout_cap: usize,
    pub retain_stderr_cap: usize,
    pub deadline: Instant,
}

pub fn run_bounded_command(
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

    let max_bytes = usize::try_from(opts.max_log_bytes).unwrap_or(usize::MAX);

    #[cfg(unix)]
    {
        set_pipe_nonblocking(stdout_pipe.as_fd())?;
        set_pipe_nonblocking(stderr_pipe.as_fd())?;
        let mut stdout_pipe = Some(stdout_pipe);
        let mut stderr_pipe = Some(stderr_pipe);
        let mut out_cap = PipeCapture {
            retained: Vec::new(),
            retain_cap: opts.retain_stdout_cap,
            eof: false,
        };
        let mut err_cap = PipeCapture {
            retained: Vec::new(),
            retain_cap: opts.retain_stderr_cap,
            eof: false,
        };
        let mut total_bytes = 0_usize;
        let mut exit_status: Option<ExitStatus> = None;
        let mut poll_ms = 5_u64;
        loop {
            let p1 =
                drain_pipe_nonblocking(&mut stdout_pipe, &mut out_cap, &mut total_bytes, max_bytes);
            let p2 = p1.and_then(|a| {
                drain_pipe_nonblocking(&mut stderr_pipe, &mut err_cap, &mut total_bytes, max_bytes)
                    .map(|b| a || b)
            });
            let made_progress = match p2 {
                Ok(prog) => prog,
                Err(actual) => {
                    guard.kill_now();
                    drop((stdout_pipe, stderr_pipe));
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_OPENPENCIL_LOG_BYTES",
                        actual,
                        max: opts.max_log_bytes,
                    });
                }
            };
            if exit_status.is_none()
                && let Some(status) = guard.child.try_wait()?
            {
                guard.reaped = true;
                guard.kill_pgroup_now();
                exit_status = Some(status);
                if Instant::now() >= opts.deadline {
                    guard.kill_now();
                    drop((stdout_pipe, stderr_pipe));
                    return Err(timeout_err());
                }
                poll_ms = 5;
                continue;
            }
            let now = Instant::now();
            if now >= opts.deadline {
                guard.kill_now();
                drop((stdout_pipe, stderr_pipe));
                return Err(timeout_err());
            }
            if let Some(status) = exit_status
                && out_cap.eof
                && err_cap.eof
            {
                return Ok((status, out_cap.retained, err_cap.retained));
            }
            if made_progress {
                poll_ms = 5;
            } else {
                let remaining = opts.deadline.saturating_duration_since(now);
                std::thread::sleep(Duration::from_millis(poll_ms).min(remaining));
                poll_ms = (poll_ms * 2).min(25);
            }
        }
    }

    #[cfg(not(unix))]
    {
        let total_log_bytes = Arc::new(AtomicUsize::new(0));
        let log_overflow = Arc::new(AtomicBool::new(false));
        let out_rx = spawn_channel_pipe_reader(
            stdout_pipe,
            Arc::clone(&total_log_bytes),
            Arc::clone(&log_overflow),
            max_bytes,
            opts.retain_stdout_cap,
        );
        let err_rx = spawn_channel_pipe_reader(
            stderr_pipe,
            Arc::clone(&total_log_bytes),
            Arc::clone(&log_overflow),
            max_bytes,
            opts.retain_stderr_cap,
        );
        let mut poll_ms = 5_u64;
        let status = loop {
            match guard.child.try_wait()? {
                Some(status) => {
                    guard.reaped = true;
                    guard.kill_pgroup_now();
                    if Instant::now() >= opts.deadline {
                        guard.kill_now();
                        return Err(timeout_err());
                    }
                    break status;
                }
                None => {
                    if log_overflow.load(Ordering::Acquire) {
                        guard.kill_now();
                        return Err(DesignError::LimitExceeded {
                            limit: "MAX_OPENPENCIL_LOG_BYTES",
                            actual: total_log_bytes.load(Ordering::Acquire) as u64,
                            max: opts.max_log_bytes,
                        });
                    }
                    let now = Instant::now();
                    if now >= opts.deadline {
                        guard.kill_now();
                        return Err(timeout_err());
                    }
                    let remaining = opts.deadline.saturating_duration_since(now);
                    std::thread::sleep(Duration::from_millis(poll_ms).min(remaining));
                    poll_ms = (poll_ms * 2).min(25);
                }
            }
        };
        let recv_bounded = |rx: mpsc::Receiver<Vec<u8>>| -> Option<Vec<u8>> {
            let now = Instant::now();
            if now >= opts.deadline {
                return None;
            }
            let rem = opts.deadline.saturating_duration_since(now);
            match rx.recv_timeout(rem) {
                Ok(v) if Instant::now() < opts.deadline => Some(v),
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    (Instant::now() < opts.deadline).then(Vec::new)
                }
            }
        };
        let Some(stdout_bytes) = recv_bounded(out_rx) else {
            guard.kill_now();
            return Err(timeout_err());
        };
        let Some(stderr_bytes) = recv_bounded(err_rx) else {
            guard.kill_now();
            return Err(timeout_err());
        };
        if log_overflow.load(Ordering::Acquire) {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_OPENPENCIL_LOG_BYTES",
                actual: total_log_bytes.load(Ordering::Acquire) as u64,
                max: opts.max_log_bytes,
            });
        }
        if Instant::now() >= opts.deadline {
            guard.kill_now();
            return Err(timeout_err());
        }
        Ok((status, stdout_bytes, stderr_bytes))
    }
}
