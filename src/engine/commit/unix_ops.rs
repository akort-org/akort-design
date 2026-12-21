use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Stat, fstat, fsync, mkdirat, open, openat, statat,
    unlinkat,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::fs::{RenameFlags, renameat_with};
use rustix::io::{Errno, retry_on_intr};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::limits::HARD_MAX_PROJECT_TOTAL_BYTES;

use super::{
    AKORT_DIR, AtomicRenameError, CommitFailpoint, CommitHooks, DirHandle, STREAM_BUF_LEN,
    TxStepError,
};

pub(super) fn failpoint_error(fp: CommitFailpoint) -> DesignError {
    DesignError::Internal(format!("commit failpoint triggered: {fp:?}"))
}

pub(super) fn io_err(err: Errno) -> DesignError {
    DesignError::Io(err.into())
}

pub(super) fn path_outside(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn map_dir_open_err(err: Errno, rel_path: &str) -> DesignError {
    match err {
        Errno::LOOP | Errno::MLINK => path_outside(rel_path, "symlink traversal is forbidden"),
        Errno::NOTDIR => path_outside(rel_path, "non-directory or symlink component in path"),
        Errno::NOENT => DesignError::NotFound(rel_path.to_string()),
        other => DesignError::Io(other.into()),
    }
}

pub(super) fn map_leaf_open_err(err: Errno, rel_path: &str) -> DesignError {
    match err {
        Errno::LOOP | Errno::MLINK => path_outside(rel_path, "symlink target is forbidden"),
        Errno::ISDIR => path_outside(rel_path, "expected regular file, found directory"),
        Errno::NOENT => DesignError::NotFound(rel_path.to_string()),
        other => DesignError::Io(other.into()),
    }
}

fn dir_mode() -> Mode {
    Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH
}

pub(super) fn file_mode() -> Mode {
    Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH
}

pub(super) fn fsync_fd(fd: BorrowedFd<'_>) -> DesignResult<()> {
    retry_on_intr(|| fsync(fd)).map_err(io_err)
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(super) fn open_canonical_root(root: &Path) -> DesignResult<(String, OwnedFd)> {
    let canonical = std::fs::canonicalize(root)?;
    let root_display = canonical.display().to_string();
    let meta = std::fs::symlink_metadata(&canonical)?;
    if !meta.file_type().is_dir() {
        return Err(path_outside(&root_display, "root path is not a directory"));
    }
    let expected_dev = meta.dev();
    let expected_ino = meta.ino();

    let mut components = canonical.components();
    if components.next() != Some(Component::RootDir) {
        return Err(path_outside(
            &root_display,
            "canonical root path is not absolute",
        ));
    }
    let mut cur = retry_on_intr(|| {
        open(
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(io_err)?;
    for component in components {
        let Component::Normal(seg) = component else {
            return Err(path_outside(
                &root_display,
                "unexpected component in canonical root path",
            ));
        };
        let next = retry_on_intr(|| {
            openat(
                &cur,
                seg,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        })
        .map_err(|err| map_dir_open_err(err, &root_display))?;
        cur = next;
    }
    let st = fstat(&cur).map_err(io_err)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory
        || i128::from(st.st_dev) != i128::from(expected_dev)
        || i128::from(st.st_ino) != i128::from(expected_ino)
    {
        return Err(path_outside(
            &root_display,
            "root directory changed during acquisition",
        ));
    }
    Ok((root_display, cur))
}

pub(super) fn sanitize_target_path(rel_path: &str) -> DesignResult<Vec<&str>> {
    if rel_path.contains('\0') {
        return Err(path_outside(rel_path, "contains NUL byte"));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err(path_outside(rel_path, "absolute path is forbidden"));
    }
    if rel_path.contains('\\') {
        return Err(path_outside(rel_path, "backslash separator is forbidden"));
    }
    let bytes = rel_path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(path_outside(rel_path, "Windows drive prefix is forbidden"));
    }
    if rel_path.is_empty() {
        return Err(path_outside(rel_path, "empty relative path"));
    }
    let mut parts = Vec::new();
    for segment in rel_path.split('/') {
        if segment.is_empty() {
            return Err(path_outside(rel_path, "empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(path_outside(rel_path, "dot path segment is forbidden"));
        }
        parts.push(segment);
    }
    if parts.first() == Some(&AKORT_DIR) {
        return Err(path_outside(
            rel_path,
            "internal .akort directory is reserved",
        ));
    }
    Ok(parts)
}

pub(super) fn open_subdir_if_exists(
    parent: BorrowedFd<'_>,
    name: &str,
    display_path: &str,
) -> DesignResult<Option<OwnedFd>> {
    match retry_on_intr(|| {
        openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    }) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(map_dir_open_err(err, display_path)),
    }
}

pub(super) fn open_or_create_subdir(
    parent: BorrowedFd<'_>,
    name: &str,
    display_path: &str,
) -> DesignResult<OwnedFd> {
    match retry_on_intr(|| {
        openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    }) {
        Ok(fd) => Ok(fd),
        Err(Errno::NOENT) => {
            let mut created = false;
            match retry_on_intr(|| mkdirat(parent, name, dir_mode())) {
                Ok(()) => created = true,
                Err(Errno::EXIST) => {}
                Err(err) => return Err(map_dir_open_err(err, display_path)),
            }
            let fd = retry_on_intr(|| {
                openat(
                    parent,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            })
            .map_err(|err| map_dir_open_err(err, display_path))?;
            if created {
                fsync_fd(parent)?;
            }
            Ok(fd)
        }
        Err(err) => Err(map_dir_open_err(err, display_path)),
    }
}

pub(super) fn create_exclusive_subdir(
    parent: BorrowedFd<'_>,
    name: &str,
    display_path: &str,
) -> DesignResult<OwnedFd> {
    retry_on_intr(|| mkdirat(parent, name, dir_mode()))
        .map_err(|err| map_dir_open_err(err, display_path))?;
    let fd = retry_on_intr(|| {
        openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(|err| map_dir_open_err(err, display_path))?;
    fsync_fd(parent)?;
    Ok(fd)
}

pub(super) fn open_dir_components_if_exists<'a>(
    root: BorrowedFd<'a>,
    rel_path: &str,
    dirs: &[&str],
) -> DesignResult<Option<DirHandle<'a>>> {
    if dirs.is_empty() {
        return Ok(Some(DirHandle::Root(root)));
    }
    let mut current: Option<OwnedFd> = None;
    for &seg in dirs {
        let parent = current.as_ref().map_or(root, AsFd::as_fd);
        let Some(next) = open_subdir_if_exists(parent, seg, rel_path)? else {
            return Ok(None);
        };
        current = Some(next);
    }
    Ok(Some(match current {
        Some(fd) => DirHandle::Child(fd),
        None => DirHandle::Root(root),
    }))
}

pub(super) fn open_or_create_dir_components<'a>(
    root: BorrowedFd<'a>,
    rel_path: &str,
    dirs: &[&str],
) -> DesignResult<DirHandle<'a>> {
    if dirs.is_empty() {
        return Ok(DirHandle::Root(root));
    }
    let mut current: Option<OwnedFd> = None;
    for &seg in dirs {
        let parent = current.as_ref().map_or(root, AsFd::as_fd);
        let next = open_or_create_subdir(parent, seg, rel_path)?;
        current = Some(next);
    }
    Ok(match current {
        Some(fd) => DirHandle::Child(fd),
        None => DirHandle::Root(root),
    })
}

pub(super) fn open_or_create_dir_chain(
    root: BorrowedFd<'_>,
    rel_path: &str,
    dirs: &[&str],
) -> DesignResult<Vec<OwnedFd>> {
    let mut chain = Vec::with_capacity(dirs.len());
    for &seg in dirs {
        let parent = chain.last().map_or(root, AsFd::as_fd);
        let next = open_or_create_subdir(parent, seg, rel_path)?;
        chain.push(next);
    }
    Ok(chain)
}

pub(super) fn fsync_dir_chain(root: BorrowedFd<'_>, chain: &[OwnedFd]) -> DesignResult<()> {
    for dir_fd in chain.iter().rev() {
        fsync_fd(dir_fd.as_fd())?;
    }
    fsync_fd(root)
}

pub(super) fn open_regular_file_at(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
) -> DesignResult<(OwnedFd, Stat)> {
    let fd = retry_on_intr(|| {
        openat(
            dir_fd,
            leaf,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )
    })
    .map_err(|err| map_leaf_open_err(err, display_path))?;
    let st = fstat(&fd).map_err(io_err)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(path_outside(display_path, "target is not a regular file"));
    }
    Ok((fd, st))
}

pub(super) fn read_regular_fd_with_limit(
    fd: OwnedFd,
    st: &Stat,
    max_bytes: u64,
) -> DesignResult<Vec<u8>> {
    let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES as u64);
    if let Ok(size) = u64::try_from(st.st_size)
        && size > max_bytes
    {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: size,
            max: max_bytes,
        });
    }
    let file = std::fs::File::from(fd);
    let cap = max_bytes.saturating_add(1);
    let mut buf = Vec::new();
    file.take(cap).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: buf.len() as u64,
            max: max_bytes,
        });
    }
    Ok(buf)
}

pub(super) fn read_regular_file_at_with_limit(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
    max_bytes: u64,
) -> DesignResult<Vec<u8>> {
    let (fd, st) = open_regular_file_at(dir_fd, leaf, display_path)?;
    read_regular_fd_with_limit(fd, &st, max_bytes)
}

fn stream_sha256_fd_with_limit(fd: OwnedFd, st: &Stat, max_bytes: u64) -> DesignResult<String> {
    let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES as u64);
    if let Ok(size) = u64::try_from(st.st_size)
        && size > max_bytes
    {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: size,
            max: max_bytes,
        });
    }
    let mut file = std::fs::File::from(fd);
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; STREAM_BUF_LEN];
    let mut total_read = 0u64;
    loop {
        let to_read = max_bytes
            .saturating_sub(total_read)
            .saturating_add(1)
            .min(buf.len() as u64) as usize;
        let read_n = match file.read(&mut buf[..to_read]) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(DesignError::Io(err)),
        };
        if read_n == 0 {
            break;
        }
        total_read = total_read.saturating_add(read_n as u64);
        if total_read > max_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: total_read,
                max: max_bytes,
            });
        }
        hasher.update(&buf[..read_n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn stream_sha256_at_with_limit(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
    max_bytes: u64,
) -> DesignResult<String> {
    let (fd, st) = open_regular_file_at(dir_fd, leaf, display_path)?;
    stream_sha256_fd_with_limit(fd, &st, max_bytes)
}

pub(super) fn stream_sha256_at(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
) -> DesignResult<String> {
    stream_sha256_at_with_limit(
        dir_fd,
        leaf,
        display_path,
        HARD_MAX_PROJECT_TOTAL_BYTES as u64,
    )
}

pub(super) fn stream_sha256_at_if_exists_with_limit(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
    max_bytes: u64,
) -> DesignResult<Option<String>> {
    match retry_on_intr(|| {
        openat(
            dir_fd,
            leaf,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )
    }) {
        Ok(fd) => {
            let st = fstat(&fd).map_err(io_err)?;
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(path_outside(display_path, "target is not a regular file"));
            }
            Ok(Some(stream_sha256_fd_with_limit(fd, &st, max_bytes)?))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(map_leaf_open_err(err, display_path)),
    }
}

pub(super) fn stream_sha256_at_if_exists(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
) -> DesignResult<Option<String>> {
    stream_sha256_at_if_exists_with_limit(
        dir_fd,
        leaf,
        display_path,
        HARD_MAX_PROJECT_TOTAL_BYTES as u64,
    )
}

pub(super) fn stream_copy_fd_with_sha256_with_limit(
    src_fd: OwnedFd,
    dst_file: &mut std::fs::File,
    fail_mid_fp: Option<CommitFailpoint>,
    hooks: &CommitHooks,
    max_bytes: u64,
) -> Result<String, TxStepError> {
    let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES as u64);
    let st = fstat(&src_fd).map_err(io_err)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(TxStepError::Other(path_outside(
            "<fd>",
            "stream copy source is not a regular file",
        )));
    }
    if let Ok(size) = u64::try_from(st.st_size)
        && size > max_bytes
    {
        return Err(TxStepError::Other(DesignError::LimitExceeded {
            limit: "MAX_PROJECT_TOTAL_BYTES",
            actual: size,
            max: max_bytes,
        }));
    }
    let mut src_file = std::fs::File::from(src_fd);
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; STREAM_BUF_LEN];
    if let Some(fp) = fail_mid_fp.filter(|&fp| hooks.should_fail(fp)) {
        let to_read = max_bytes.saturating_add(1).min(buf.len() as u64) as usize;
        loop {
            match src_file.read(&mut buf[..to_read]) {
                Ok(read_n) => {
                    if read_n as u64 > max_bytes {
                        return Err(TxStepError::Other(DesignError::LimitExceeded {
                            limit: "MAX_PROJECT_TOTAL_BYTES",
                            actual: read_n as u64,
                            max: max_bytes,
                        }));
                    }
                    let prefix_len = if read_n > 1 { read_n / 2 } else { read_n };
                    if prefix_len > 0 {
                        dst_file.write_all(&buf[..prefix_len])?;
                        dst_file.flush()?;
                    }
                    return Err(TxStepError::Failpoint(fp));
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(TxStepError::Other(DesignError::Io(err))),
            }
        }
    }
    let mut total_read = 0u64;
    loop {
        let to_read = max_bytes
            .saturating_sub(total_read)
            .saturating_add(1)
            .min(buf.len() as u64) as usize;
        let read_n = match src_file.read(&mut buf[..to_read]) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(TxStepError::Other(DesignError::Io(err))),
        };
        if read_n == 0 {
            break;
        }
        total_read = total_read.saturating_add(read_n as u64);
        if total_read > max_bytes {
            return Err(TxStepError::Other(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: total_read,
                max: max_bytes,
            }));
        }
        let chunk = &buf[..read_n];
        dst_file.write_all(chunk)?;
        hasher.update(chunk);
    }
    dst_file.sync_all()?;
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn stream_copy_fd_with_sha256(
    src_fd: OwnedFd,
    dst_file: &mut std::fs::File,
    fail_mid_fp: Option<CommitFailpoint>,
    hooks: &CommitHooks,
) -> Result<String, TxStepError> {
    stream_copy_fd_with_sha256_with_limit(
        src_fd,
        dst_file,
        fail_mid_fp,
        hooks,
        HARD_MAX_PROJECT_TOTAL_BYTES as u64,
    )
}

pub(super) fn write_new_file_at(
    dir_fd: BorrowedFd<'_>,
    name: &str,
    bytes: &[u8],
) -> DesignResult<()> {
    let fd = retry_on_intr(|| {
        openat(
            dir_fd,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            file_mode(),
        )
    })
    .map_err(io_err)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn list_dir_names_sorted(dir_fd: BorrowedFd<'_>) -> DesignResult<Vec<String>> {
    let dir_iter = Dir::read_from(dir_fd).map_err(io_err)?;
    let mut names = Vec::new();
    for entry_res in dir_iter {
        let entry = entry_res.map_err(io_err)?;
        let raw_name = entry.file_name();
        let bytes = raw_name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        names.push(raw_name.to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

pub(super) fn list_dir_cstrings(dir_fd: BorrowedFd<'_>) -> DesignResult<Vec<CString>> {
    let dir_iter = Dir::read_from(dir_fd).map_err(io_err)?;
    let mut names = Vec::new();
    for entry_res in dir_iter {
        let entry = entry_res.map_err(io_err)?;
        let raw_name = entry.file_name();
        let bytes = raw_name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        names.push(raw_name.to_owned());
    }
    Ok(names)
}

pub(super) fn remove_entry_recursive_cstr(
    parent_fd: BorrowedFd<'_>,
    name: &CStr,
) -> DesignResult<()> {
    let st = match statat(parent_fd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Ok(()),
        Err(err) => return Err(io_err(err)),
    };
    if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
        let child_fd = match retry_on_intr(|| {
            openat(
                parent_fd,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        }) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(()),
            Err(err) => return Err(io_err(err)),
        };
        let children = list_dir_cstrings(child_fd.as_fd())?;
        for child in &children {
            remove_entry_recursive_cstr(child_fd.as_fd(), child.as_c_str())?;
        }
        drop(child_fd);
        match retry_on_intr(|| unlinkat(parent_fd, name, AtFlags::REMOVEDIR)) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(err) => Err(io_err(err)),
        }
    } else {
        match retry_on_intr(|| unlinkat(parent_fd, name, AtFlags::empty())) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(err) => Err(io_err(err)),
        }
    }
}

pub(super) fn remove_entry_recursive(parent_fd: BorrowedFd<'_>, name: &str) -> DesignResult<()> {
    let cstr = CString::new(name).map_err(|_| path_outside(name, "contains NUL byte"))?;
    remove_entry_recursive_cstr(parent_fd, cstr.as_c_str())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn rename_noreplace(
    old_dir: BorrowedFd<'_>,
    old_name: &str,
    new_dir: BorrowedFd<'_>,
    new_name: &str,
) -> Result<(), AtomicRenameError> {
    match retry_on_intr(|| {
        renameat_with(old_dir, old_name, new_dir, new_name, RenameFlags::NOREPLACE)
    }) {
        Ok(()) => Ok(()),
        Err(Errno::EXIST) => Err(AtomicRenameError::Exists),
        Err(Errno::NOENT) => Err(AtomicRenameError::NoEnt),
        Err(err @ (Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP)) => {
            Err(AtomicRenameError::UnsupportedAtomics(format!(
                "renameat_with(NOREPLACE) failed with {err}"
            )))
        }
        Err(err) => Err(AtomicRenameError::Io(err)),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn rename_noreplace(
    _old_dir: BorrowedFd<'_>,
    _old_name: &str,
    _new_dir: BorrowedFd<'_>,
    _new_name: &str,
) -> Result<(), AtomicRenameError> {
    Err(AtomicRenameError::UnsupportedAtomics(
        "RENAME_NOREPLACE is unavailable on this platform".to_string(),
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn rename_exchange(
    old_dir: BorrowedFd<'_>,
    old_name: &str,
    new_dir: BorrowedFd<'_>,
    new_name: &str,
) -> Result<(), AtomicRenameError> {
    match retry_on_intr(|| {
        renameat_with(old_dir, old_name, new_dir, new_name, RenameFlags::EXCHANGE)
    }) {
        Ok(()) => Ok(()),
        Err(Errno::NOENT) => Err(AtomicRenameError::NoEnt),
        Err(err @ (Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP)) => {
            Err(AtomicRenameError::UnsupportedAtomics(format!(
                "renameat_with(EXCHANGE) failed with {err}"
            )))
        }
        Err(err) => Err(AtomicRenameError::Io(err)),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn rename_exchange(
    _old_dir: BorrowedFd<'_>,
    _old_name: &str,
    _new_dir: BorrowedFd<'_>,
    _new_name: &str,
) -> Result<(), AtomicRenameError> {
    Err(AtomicRenameError::UnsupportedAtomics(
        "RENAME_EXCHANGE is unavailable on this platform".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn f93_f94_bounded_read_hash_and_copy_enforce_zero_and_stream_limits() {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("empty.bin"), b"").expect("write empty");
        std::fs::write(dir.path().join("one.bin"), b"x").expect("write one");
        std::fs::write(dir.path().join("ten.bin"), b"0123456789").expect("write ten");
        let (_, root_fd) = open_canonical_root(dir.path()).expect("open root");

        // max_bytes == 0: empty succeeds, 1-byte fails for read, hash, and copy.
        assert!(
            read_regular_file_at_with_limit(root_fd.as_fd(), "empty.bin", "empty.bin", 0)
                .expect("empty read at 0")
                .is_empty()
        );
        assert!(matches!(
            read_regular_file_at_with_limit(root_fd.as_fd(), "one.bin", "one.bin", 0),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: 1,
                max: 0,
            })
        ));
        assert_eq!(
            stream_sha256_at_with_limit(root_fd.as_fd(), "empty.bin", "empty.bin", 0)
                .expect("empty hash at 0"),
            sha256_hex(b"")
        );
        assert!(matches!(
            stream_sha256_at_if_exists_with_limit(root_fd.as_fd(), "one.bin", "one.bin", 0),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: 1,
                max: 0,
            })
        ));

        // Exact limit succeeds, limit - 1 fails on preflight.
        assert_eq!(
            stream_sha256_at_with_limit(root_fd.as_fd(), "ten.bin", "ten.bin", 10)
                .expect("exact hash"),
            sha256_hex(b"0123456789")
        );
        assert!(matches!(
            stream_sha256_at_with_limit(root_fd.as_fd(), "ten.bin", "ten.bin", 9),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: 10,
                max: 9,
            })
        ));

        // Bypass st_size preflight using empty_st to prove the streaming read loop also enforces max_bytes.
        let (_empty_fd, empty_st) =
            open_regular_file_at(root_fd.as_fd(), "empty.bin", "empty.bin").expect("empty stat");
        let (ten_fd, _ten_st) =
            open_regular_file_at(root_fd.as_fd(), "ten.bin", "ten.bin").expect("ten fd");
        assert!(matches!(
            stream_sha256_fd_with_limit(ten_fd, &empty_st, 4),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: 5,
                max: 4,
            })
        ));

        // stream_copy_fd_with_sha256_with_limit enforces exact ceiling and rejects > max_bytes.
        let (ten_fd2, _) =
            open_regular_file_at(root_fd.as_fd(), "ten.bin", "ten.bin").expect("ten fd2");
        let mut dst_ok = std::fs::File::create(dir.path().join("out_ok.bin")).expect("dst_ok");
        let copied_sha = stream_copy_fd_with_sha256_with_limit(
            ten_fd2,
            &mut dst_ok,
            None,
            &CommitHooks::none(),
            10,
        )
        .map_err(TxStepError::into_design_error)
        .expect("exact copy");
        assert_eq!(copied_sha, sha256_hex(b"0123456789"));

        let (ten_fd3, _) =
            open_regular_file_at(root_fd.as_fd(), "ten.bin", "ten.bin").expect("ten fd3");
        let mut dst_fail =
            std::fs::File::create(dir.path().join("out_fail.bin")).expect("dst_fail");
        let err = stream_copy_fd_with_sha256_with_limit(
            ten_fd3,
            &mut dst_fail,
            None,
            &CommitHooks::none(),
            9,
        )
        .expect_err("oversized copy must fail");
        assert!(matches!(
            err.into_design_error(),
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: 10,
                max: 9,
            }
        ));
    }
}
