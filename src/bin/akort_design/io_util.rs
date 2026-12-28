use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(unix))]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

#[cfg(unix)]
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
#[cfg(unix)]
use rustix::io::{Errno, retry_on_intr};

use akort_design::assets::enforce_budget_ceiling;
use akort_design::error::{DesignError, DesignResult};
use akort_design::limits::{MemoryReservation, RequestMemoryBudget};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_ATTEMPTS: usize = 64;

fn unique_suffix() -> (u32, u64, u128) {
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    (pid, seq, nanos)
}

fn read_probe_byte(file: &mut File) -> std::io::Result<bool> {
    let mut probe = [0u8; 1];
    loop {
        match file.read(&mut probe) {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

fn not_regular_err(path: &Path) -> DesignError {
    DesignError::InvalidParams(format!("`{}` is not a regular file", path.display()))
}

#[cfg(unix)]
fn open_regular_nonblock(path: &Path) -> DesignResult<(File, u64)> {
    let flags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
    let fd = retry_on_intr(|| rustix::fs::open(path, flags, Mode::empty())).map_err(
        |err| match err {
            Errno::NOENT => DesignError::NotFound(format!("file `{}` not found", path.display())),
            Errno::LOOP => {
                DesignError::InvalidParams(format!("refusing to open symlink `{}`", path.display()))
            }
            Errno::ISDIR | Errno::NXIO | Errno::OPNOTSUPP => not_regular_err(path),
            other => DesignError::Io(other.into()),
        },
    )?;
    let st = rustix::fs::fstat(&fd).map_err(|err| DesignError::Io(err.into()))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(not_regular_err(path));
    }
    let size = u64::try_from(st.st_size).map_err(|_| {
        DesignError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "negative file size for `{}`: {}",
                path.display(),
                st.st_size
            ),
        ))
    })?;
    Ok((File::from(fd), size))
}

#[cfg(not(unix))]
fn open_regular_nonblock(path: &Path) -> DesignResult<(File, u64)> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            DesignError::NotFound(format!("file `{}` not found", path.display()))
        } else {
            DesignError::Io(err)
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(DesignError::InvalidParams(format!(
            "refusing to open symlink `{}`",
            path.display()
        )));
    }
    if !meta.file_type().is_file() {
        return Err(not_regular_err(path));
    }
    Ok((File::open(path)?, meta.len()))
}

pub fn read_regular_file_budgeted(
    path: &Path,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    enforce_budget_ceiling(budget)?;
    let (mut file, size) = open_regular_nonblock(path)?;
    if size > max_bytes as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "read_regular_file_budgeted",
            actual: size,
            max: max_bytes as u64,
        });
    }
    let expected = usize::try_from(size).map_err(|_| DesignError::LimitExceeded {
        limit: "read_regular_file_budgeted",
        actual: size,
        max: max_bytes as u64,
    })?;
    let mut reservation = budget.try_reserve(expected)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(expected).map_err(|err| {
        DesignError::Io(std::io::Error::new(
            ErrorKind::OutOfMemory,
            format!(
                "failed to allocate {expected} bytes for `{}`: {err}",
                path.display()
            ),
        ))
    })?;
    buf.resize(expected, 0);
    let mut filled = 0usize;
    while filled < expected {
        match file.read(&mut buf[filled..expected]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(DesignError::Io(err)),
        }
    }
    buf.truncate(filled);
    if filled == expected && read_probe_byte(&mut file)? {
        return Err(DesignError::LimitExceeded {
            limit: "read_regular_file_budgeted",
            actual: (expected as u64).saturating_add(1),
            max: expected.min(max_bytes) as u64,
        });
    }
    let resident = buf.capacity().max(buf.len());
    if resident != reservation.bytes() {
        reservation.resize(resident)?;
    }
    Ok((buf, reservation))
}

fn target_type_err(path: &Path, is_symlink: bool) -> DesignError {
    let kind = if is_symlink { "symlink" } else { "non-regular" };
    DesignError::InvalidParams(format!(
        "refusing to overwrite {kind} target `{}`",
        path.display()
    ))
}

fn check_target_not_symlink(path: &Path) -> DesignResult<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(target_type_err(path, true));
        }
        if !meta.file_type().is_file() {
            return Err(target_type_err(path, false));
        }
    }
    Ok(())
}

fn unique_tmp_err() -> DesignError {
    DesignError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "failed to create unique temporary file",
    ))
}

pub fn write_file_atomic(path: &Path, contents: &[u8]) -> DesignResult<()> {
    check_target_not_symlink(path)?;
    let file_name = path.file_name().ok_or_else(|| {
        DesignError::InvalidParams(format!("invalid target file path `{}`", path.display()))
    })?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    #[cfg(unix)]
    {
        let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let dir_fd = retry_on_intr(|| rustix::fs::open(parent, dir_flags, Mode::empty()))
            .map_err(|err| DesignError::Io(err.into()))?;
        let verify_leaf = || -> DesignResult<()> {
            match rustix::fs::statat(&dir_fd, file_name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if FileType::from_raw_mode(st.st_mode) == FileType::Symlink => {
                    Err(target_type_err(path, true))
                }
                Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                    Err(target_type_err(path, false))
                }
                Ok(_) | Err(Errno::NOENT) => Ok(()),
                Err(err) => Err(DesignError::Io(err.into())),
            }
        };
        verify_leaf()?;
        let open_flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let open_mode = Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH;
        let mut tmp_pair: Option<(String, OwnedFd)> = None;
        for _ in 0..MAX_TEMP_ATTEMPTS {
            let (pid, seq, nanos) = unique_suffix();
            let candidate = format!(".akort-tmp-{pid}-{seq}-{nanos}");
            match retry_on_intr(|| {
                rustix::fs::openat(&dir_fd, candidate.as_str(), open_flags, open_mode)
            }) {
                Ok(fd) => {
                    tmp_pair = Some((candidate, fd));
                    break;
                }
                Err(Errno::EXIST) => continue,
                Err(err) => return Err(DesignError::Io(err.into())),
            }
        }
        let (tmp_name, tmp_fd) = tmp_pair.ok_or_else(unique_tmp_err)?;
        let write_res: std::io::Result<()> = (|| {
            let mut file = File::from(tmp_fd);
            file.write_all(contents)?;
            file.sync_all()
        })();
        if let Err(err) = write_res {
            let _ = rustix::fs::unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(DesignError::Io(err));
        }
        if let Err(err) = verify_leaf() {
            let _ = rustix::fs::unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(err);
        }
        if let Err(err) =
            retry_on_intr(|| rustix::fs::renameat(&dir_fd, tmp_name.as_str(), &dir_fd, file_name))
        {
            let _ = rustix::fs::unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(DesignError::Io(err.into()));
        }
        retry_on_intr(|| rustix::fs::fsync(&dir_fd)).map_err(|err| DesignError::Io(err.into()))?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let mut tmp_pair: Option<(PathBuf, File)> = None;
        for _ in 0..MAX_TEMP_ATTEMPTS {
            let (pid, seq, nanos) = unique_suffix();
            let candidate = parent.join(format!(".akort-tmp-{pid}-{seq}-{nanos}"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    tmp_pair = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(DesignError::Io(err)),
            }
        }
        let (tmp_path, mut file) = tmp_pair.ok_or_else(unique_tmp_err)?;
        let write_res = file.write_all(contents).and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(DesignError::Io(err));
        }
        if let Err(err) = check_target_not_symlink(path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(DesignError::Io(err));
        }
        Ok(())
    }
}

pub struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create_new_file(&self, name: &str) -> DesignResult<(PathBuf, File)> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
            return Err(DesignError::InvalidParams(format!(
                "invalid scratch filename `{name}`"
            )));
        }
        let path = self.path.join(name);
        #[cfg(unix)]
        {
            let flags =
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let fd = retry_on_intr(|| rustix::fs::open(&path, flags, Mode::RUSR | Mode::WUSR))
                .map_err(|err| DesignError::Io(err.into()))?;
            Ok((path, File::from(fd)))
        }
        #[cfg(not(unix))]
        {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            Ok((path, file))
        }
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn create_private_temp_dir(prefix: &str) -> DesignResult<PrivateTempDir> {
    let base = std::env::temp_dir();
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let (pid, seq, nanos) = unique_suffix();
        let candidate = base.join(format!("{prefix}-{pid}-{seq}-{nanos}"));
        #[cfg(unix)]
        match retry_on_intr(|| rustix::fs::mkdir(&candidate, Mode::RUSR | Mode::WUSR | Mode::XUSR))
        {
            Ok(()) => return Ok(PrivateTempDir { path: candidate }),
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(DesignError::Io(err.into())),
        }
        #[cfg(not(unix))]
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(PrivateTempDir { path: candidate }),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(DesignError::Io(err)),
        }
    }
    Err(DesignError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        format!("failed to create private temporary directory `{prefix}`"),
    )))
}

fn path_outside_root(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_owned(),
        reason: reason.to_owned(),
    }
}

pub fn validate_jailed_rel_components(raw: &str) -> DesignResult<Vec<String>> {
    if raw.contains('\0') {
        return Err(path_outside_root(raw, "contains NUL byte"));
    }
    if raw.contains('\\') {
        return Err(path_outside_root(raw, "backslash separator is forbidden"));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(path_outside_root(raw, "Windows drive prefix is forbidden"));
    }
    let mut parts = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| path_outside_root(raw, "non-UTF-8 path component"))?;
                parts.push(s.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(path_outside_root(raw, "path escapes --root"));
            }
        }
    }
    Ok(parts)
}

pub fn is_existing_jailed_dir(root: &Path, parts: &[String]) -> bool {
    #[cfg(unix)]
    {
        let Ok(mut cur_fd) = retry_on_intr(|| {
            rustix::fs::open(
                root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
        }) else {
            return false;
        };
        let step_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for seg in parts {
            let Ok(next_fd) = retry_on_intr(|| {
                rustix::fs::openat(&cur_fd, seg.as_str(), step_flags, Mode::empty())
            }) else {
                return false;
            };
            cur_fd = next_fd;
        }
        true
    }
    #[cfg(not(unix))]
    {
        let mut cur = root.to_path_buf();
        if !cur.is_dir() {
            return false;
        }
        for seg in parts {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => {}
                _ => return false,
            }
        }
        true
    }
}

#[cfg(unix)]
fn map_subdir_err(err: Errno, parent_fd: &OwnedFd, seg: &str, path: &Path) -> DesignError {
    match err {
        Errno::LOOP | Errno::MLINK => path_outside_root(
            &path.to_string_lossy(),
            "symlink directory component inside --root is forbidden",
        ),
        Errno::NOTDIR => {
            if rustix::fs::statat(parent_fd, seg, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Symlink)
            {
                path_outside_root(
                    &path.to_string_lossy(),
                    "symlink directory component inside --root is forbidden",
                )
            } else {
                DesignError::InvalidParams(format!(
                    "output path component `{}` is not a directory",
                    path.display()
                ))
            }
        }
        other => DesignError::Io(other.into()),
    }
}

pub struct VerifiedJailedDir {
    pub path: PathBuf,
    #[cfg(unix)]
    pub fd: OwnedFd,
}

#[cfg(unix)]
pub fn ensure_jailed_subdir(
    root_fd: OwnedFd,
    canon_root: &Path,
    parts: &[String],
) -> DesignResult<VerifiedJailedDir> {
    let mut cur_fd = root_fd;
    let step_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir_mode = Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH;
    let mut cur_path = canon_root.to_path_buf();
    for seg in parts {
        cur_path.push(seg);
        let next_fd = match retry_on_intr(|| {
            rustix::fs::openat(&cur_fd, seg.as_str(), step_flags, Mode::empty())
        }) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                match retry_on_intr(|| rustix::fs::mkdirat(&cur_fd, seg.as_str(), dir_mode)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(err) => return Err(map_subdir_err(err, &cur_fd, seg, &cur_path)),
                }
                retry_on_intr(|| {
                    rustix::fs::openat(&cur_fd, seg.as_str(), step_flags, Mode::empty())
                })
                .map_err(|err| map_subdir_err(err, &cur_fd, seg, &cur_path))?
            }
            Err(err) => return Err(map_subdir_err(err, &cur_fd, seg, &cur_path)),
        };
        cur_fd = next_fd;
    }
    let canon_dest = fs::canonicalize(&cur_path)?;
    if canon_dest.strip_prefix(canon_root).is_err() {
        return Err(path_outside_root(
            &cur_path.to_string_lossy(),
            "resolved output directory escapes --root",
        ));
    }
    let fd_st = rustix::fs::fstat(&cur_fd).map_err(|err| DesignError::Io(err.into()))?;
    let dest_meta = fs::symlink_metadata(&canon_dest)?;
    if FileType::from_raw_mode(fd_st.st_mode) != FileType::Directory
        || !dest_meta.file_type().is_dir()
        || i128::from(fd_st.st_dev) != i128::from(dest_meta.dev())
        || i128::from(fd_st.st_ino) != i128::from(dest_meta.ino())
    {
        return Err(path_outside_root(
            &cur_path.to_string_lossy(),
            "resolved output directory changed during verification",
        ));
    }
    Ok(VerifiedJailedDir {
        path: canon_dest,
        fd: cur_fd,
    })
}

#[cfg(not(unix))]
pub fn ensure_jailed_subdir(
    canon_root: &Path,
    parts: &[String],
) -> DesignResult<VerifiedJailedDir> {
    let mut cur = canon_root.to_path_buf();
    for seg in parts {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(path_outside_root(
                        &cur.to_string_lossy(),
                        "symlink directory component inside --root is forbidden",
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(DesignError::InvalidParams(format!(
                        "output path component `{}` is not a directory",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(DesignError::Io(e)),
                }
                let meta = fs::symlink_metadata(&cur)?;
                if meta.file_type().is_symlink() {
                    return Err(path_outside_root(
                        &cur.to_string_lossy(),
                        "symlink directory component inside --root is forbidden",
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(DesignError::InvalidParams(format!(
                        "output path component `{}` is not a directory",
                        cur.display()
                    )));
                }
            }
            Err(err) => return Err(DesignError::Io(err)),
        }
    }
    let canon_dest = fs::canonicalize(&cur)?;
    if canon_dest.strip_prefix(canon_root).is_err() {
        return Err(path_outside_root(
            &cur.to_string_lossy(),
            "resolved output directory escapes --root",
        ));
    }
    Ok(VerifiedJailedDir { path: canon_dest })
}

/// `raw` as one word of a POSIX shell command.
pub fn shell_quote(raw: &str) -> Cow<'_, str> {
    let is_plain =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':');
    if !raw.is_empty() && raw.bytes().all(is_plain) {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(format!("'{}'", raw.replace('\'', "'\\''")))
    }
}
