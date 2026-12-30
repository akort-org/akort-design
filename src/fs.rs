//! Workspace filesystem abstraction and Unix descriptor-jailed implementation.
//!
//! Defines [`WorkspaceFs`] and its concrete [`JailedFs`] backend along with [`FileDigest`],
//! [`DirEntryMeta`], [`FileSection`], and [`SectionReader`]. All paths must be workspace-relative
//! with `/` separators; absolute paths, `\`, drive prefixes, NUL bytes, `.`/`..` segments, and
//! symlinks are rejected with [`DesignError::PathOutsideRoot`]. On non-Unix targets [`JailedFs`]
//! fails with [`DesignError::UnsupportedPlatformJail`]. No public in-memory backend is provided;
//! callers needing custom storage implement [`WorkspaceFs`].

mod cache_files;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::limits::{DesignLimits, HARD_MAX_PROJECT_FILES, HARD_MAX_PROJECT_TOTAL_BYTES};

pub use crate::fs_section::{FileSection, SectionReader};

#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::Component;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat};
#[cfg(unix)]
use rustix::io::{Errno, retry_on_intr};
#[cfg(unix)]
use sha2::{Digest, Sha256};

#[cfg(unix)]
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Content digest and metadata snapshot of a workspace regular file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDigest {
    /// File length in bytes.
    pub len: u64,
    /// Last modification timestamp in nanoseconds since the Unix epoch.
    pub mtime_nanos: i128,
    /// Lowercase hex SHA-256 digest of the file contents.
    pub sha256: String,
}

/// Single regular file or directory entry returned by [`WorkspaceFs::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DirEntryMeta {
    /// Workspace-relative POSIX path (`/`-separated) of the entry.
    pub rel_path: String,
    /// `true` for a directory, `false` for a regular file.
    pub is_dir: bool,
}

/// Returns `true` for the root `.gitignore` file, which belongs to the user's repository and does not consume a project file-cap slot.
pub(crate) fn is_uncapped_project_file(rel_path: &str, is_dir: bool) -> bool {
    !is_dir && rel_path == crate::split_io::PROJECT_GITIGNORE
}

/// Jailed workspace filesystem interface used by the linker, asset store, and engine.
pub trait WorkspaceFs: Send + Sync {
    /// Human-readable display path of the workspace root.
    fn root_display(&self) -> String;
    /// Reads `rel_path` up to `max_bytes`.
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::LimitExceeded`], or [`DesignError::Io`].
    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>>;
    /// Preflights `stat_digest(rel_path).len <= cap` before reading and enforces `bytes.len() <= cap` and `bytes.capacity() <= cap`; custom backends over untrusted or concurrently growing files MUST override this with a single pre-allocated non-growing buffer (as `JailedFs` does) so transient growth cannot exceed `cap` before `read_bytes_budgeted` accounts for `bytes.capacity()`.
    fn read_bytes_fixed_cap(&self, rel_path: &str, cap: usize) -> DesignResult<Vec<u8>> {
        let digest = self.stat_digest(rel_path)?;
        if digest.len > cap as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes_fixed_cap",
                actual: digest.len,
                max: cap as u64,
            });
        }
        let mut bytes = self.read_bytes(rel_path, cap)?;
        if bytes.len() > cap {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes_fixed_cap",
                actual: bytes.len() as u64,
                max: cap as u64,
            });
        }
        if bytes.capacity() > cap {
            bytes.shrink_to(cap);
            if bytes.capacity() > cap {
                return Err(DesignError::LimitExceeded {
                    limit: "read_bytes_fixed_cap",
                    actual: bytes.capacity() as u64,
                    max: cap as u64,
                });
            }
        }
        Ok(bytes)
    }
    /// Reads `rel_path` as UTF-8 up to `max_bytes`; fails with [`DesignError::Io`] on invalid UTF-8.
    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String>;
    /// Returns whether `rel_path` exists as a regular file or directory inside the workspace.
    fn exists(&self, rel_path: &str) -> DesignResult<bool>;
    /// Lists direct regular-file and directory children of `rel_path` (`""` or `"."` for root), sorted lexicographically.
    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>>;
    /// Post-operation fallback that clamps `max_entries` to `HARD_MAX_PROJECT_FILES` and checks counted entries after delegating to `self.list_dir`; custom external backends over untrusted or large directories SHOULD override this with streaming/preflight enforcement (as `JailedFs` does) so memory and I/O remain bounded prior to full enumeration.
    fn list_dir_with_limit(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        let max_entries = max_entries.min(HARD_MAX_PROJECT_FILES);
        let entries = self.list_dir(rel_path)?;
        let counted = entries
            .iter()
            .filter(|e| !is_uncapped_project_file(&e.rel_path, e.is_dir))
            .count();
        if counted > max_entries {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_FILES",
                actual: counted as u64,
                max: max_entries as u64,
            });
        }
        Ok(entries)
    }
    /// Opens a file for bounded streaming; `Ok(None)` means the backend cannot stream, so the caller must read into memory under its budget.
    fn open_stream(&self, _rel_path: &str) -> DesignResult<Option<FileSection>> {
        Ok(None)
    }
    /// Atomically creates or replaces regular file `rel_path`, creating missing parent directories.
    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()>;
    /// Computes [`FileDigest`] for `rel_path` under the backend's default project byte limit.
    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest>;
    /// Post-operation fallback that clamps `max_bytes` to `HARD_MAX_PROJECT_TOTAL_BYTES` and checks `digest.len` after delegating to `self.stat_digest`; custom external backends over untrusted or large files SHOULD override this with streaming/preflight enforcement (as `JailedFs` does) so memory and I/O remain bounded prior to full hashing.
    fn stat_digest_with_limit(&self, rel_path: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES);
        let digest = self.stat_digest(rel_path)?;
        if digest.len > max_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: digest.len,
                max: max_bytes as u64,
            });
        }
        Ok(digest)
    }
}

/// Descriptor-jailed [`WorkspaceFs`] enforcing no-symlink traversal (`O_NOFOLLOW`) and atomic writes on Unix.
///
/// Always rejects non-Unix platforms with [`DesignError::UnsupportedPlatformJail`].
#[derive(Debug)]
pub struct JailedFs {
    root_display: String,
    limits: DesignLimits,
    #[cfg(unix)]
    root_fd: OwnedFd,
}

#[cfg(unix)]
fn path_outside(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

#[cfg(unix)]
fn sanitize_rel_path(rel_path: &str, allow_root: bool) -> DesignResult<Vec<&str>> {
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
    if allow_root && (rel_path.is_empty() || rel_path == ".") {
        return Ok(Vec::new());
    }
    if rel_path.is_empty() {
        return Err(path_outside(rel_path, "empty relative path"));
    }
    let trimmed = if allow_root {
        rel_path.strip_suffix('/').unwrap_or(rel_path)
    } else {
        rel_path
    };
    let mut parts = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err(path_outside(rel_path, "empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(path_outside(rel_path, "dot path segment is forbidden"));
        }
        parts.push(segment);
    }
    Ok(parts)
}

#[cfg(unix)]
enum DirHandle<'a> {
    Root(BorrowedFd<'a>),
    Child(OwnedFd),
}

#[cfg(unix)]
impl DirHandle<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Root(fd) => *fd,
            Self::Child(fd) => fd.as_fd(),
        }
    }
}

#[cfg(unix)]
fn map_dir_open_err(err: Errno, rel_path: &str) -> DesignError {
    match err {
        Errno::LOOP | Errno::MLINK => path_outside(rel_path, "symlink traversal is forbidden"),
        Errno::NOTDIR => path_outside(rel_path, "non-directory or symlink component in path"),
        Errno::NOENT => DesignError::NotFound(rel_path.to_string()),
        other => DesignError::Io(other.into()),
    }
}

#[cfg(unix)]
fn map_leaf_open_err(err: Errno, rel_path: &str) -> DesignError {
    match err {
        Errno::LOOP | Errno::MLINK => path_outside(rel_path, "symlink target is forbidden"),
        Errno::ISDIR => path_outside(rel_path, "expected regular file, found directory"),
        Errno::NOENT => DesignError::NotFound(rel_path.to_string()),
        other => DesignError::Io(other.into()),
    }
}

impl JailedFs {
    /// Wraps a verified directory `OwnedFd` with default [`DesignLimits`].
    #[cfg(unix)]
    pub fn from_root_fd(root_display: String, root_fd: OwnedFd) -> DesignResult<Self> {
        Self::from_dir_fd(root_fd, root_display)
    }

    /// Duplicates the underlying root directory file descriptor.
    #[cfg(unix)]
    pub fn clone_root_fd(&self) -> DesignResult<OwnedFd> {
        self.root_fd.try_clone().map_err(DesignError::Io)
    }

    /// Wraps `root_fd` after verifying via `fstat` that it refers to a directory.
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`] if `root_fd` is not a directory, or [`DesignError::Io`].
    #[cfg(unix)]
    pub fn from_dir_fd(
        root_fd: rustix::fd::OwnedFd,
        root_display: impl Into<String>,
    ) -> DesignResult<Self> {
        let root_display = root_display.into();
        let st = rustix::fs::fstat(&root_fd).map_err(|err| DesignError::Io(err.into()))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(path_outside(
                &root_display,
                "root file descriptor is not a directory",
            ));
        }
        Ok(Self {
            root_display,
            limits: DesignLimits::default(),
            root_fd,
        })
    }

    /// Opens `root` as a jailed workspace directory using component-wise `O_NOFOLLOW` traversal and default [`DesignLimits`].
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`] if `root` is not a directory, traverses a symlink, or changes during open, [`DesignError::Io`], or [`DesignError::UnsupportedPlatformJail`] on non-Unix.
    #[cfg(unix)]
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        let canonical = std::fs::canonicalize(root.as_ref())?;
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
            rustix::fs::open(
                "/",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
        })
        .map_err(|err| DesignError::Io(err.into()))?;
        for component in components {
            let Component::Normal(seg) = component else {
                return Err(path_outside(
                    &root_display,
                    "unexpected component in canonical root path",
                ));
            };
            let next = retry_on_intr(|| {
                rustix::fs::openat(
                    &cur,
                    seg,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            })
            .map_err(|err| map_dir_open_err(err, &root_display))?;
            cur = next;
        }
        let st = rustix::fs::fstat(&cur).map_err(|err| DesignError::Io(err.into()))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory
            || i128::from(st.st_dev) != i128::from(expected_dev)
            || i128::from(st.st_ino) != i128::from(expected_ino)
        {
            return Err(path_outside(
                &root_display,
                "root directory changed during acquisition",
            ));
        }
        Ok(Self {
            root_display,
            limits: DesignLimits::default(),
            root_fd: cur,
        })
    }

    #[cfg(not(unix))]
    pub fn new(_root: impl AsRef<Path>) -> DesignResult<Self> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    /// Replaces this jail's [`DesignLimits`], clamping every field to hard ceilings.
    pub fn with_limits(mut self, limits: DesignLimits) -> Self {
        self.limits = limits.clamped_to_hard_ceilings();
        self
    }

    /// Opens `root` as a jailed workspace directory with `limits` clamped to hard ceilings.
    pub fn new_with_limits(root: impl AsRef<Path>, limits: DesignLimits) -> DesignResult<Self> {
        Self::new(root).map(|fs| fs.with_limits(limits))
    }

    /// Returns a copy of the active [`DesignLimits`] applied to `list_dir` and `stat_digest`.
    pub fn limits(&self) -> DesignLimits {
        self.limits
    }

    #[cfg(unix)]
    fn open_dir_components<'a>(
        &'a self,
        rel_path: &str,
        dirs: &[&str],
    ) -> DesignResult<DirHandle<'a>> {
        if dirs.is_empty() {
            return Ok(DirHandle::Root(self.root_fd.as_fd()));
        }
        let mut current: Option<OwnedFd> = None;
        for &seg in dirs {
            let parent = current
                .as_ref()
                .map_or_else(|| self.root_fd.as_fd(), AsFd::as_fd);
            let next = retry_on_intr(|| {
                rustix::fs::openat(
                    parent,
                    seg,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            })
            .map_err(|err| map_dir_open_err(err, rel_path))?;
            current = Some(next);
        }
        Ok(match current {
            Some(fd) => DirHandle::Child(fd),
            None => DirHandle::Root(self.root_fd.as_fd()),
        })
    }

    #[cfg(unix)]
    fn open_regular_file(&self, rel_path: &str) -> DesignResult<(OwnedFd, Stat)> {
        let components = sanitize_rel_path(rel_path, false)?;
        let (leaf, parents) = components
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let dir = self.open_dir_components(rel_path, parents)?;
        let fd = retry_on_intr(|| {
            rustix::fs::openat(
                dir.as_fd(),
                *leaf,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
        })
        .map_err(|err| map_leaf_open_err(err, rel_path))?;
        let st = rustix::fs::fstat(&fd).map_err(|err| DesignError::Io(err.into()))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(path_outside(rel_path, "target is not a regular file"));
        }
        Ok((fd, st))
    }

    /// Opens a workspace file of any size for seekable reads pinned to its current identity.
    #[cfg(unix)]
    pub fn open_section(&self, rel_path: &str) -> DesignResult<FileSection> {
        let (fd, _) = self.open_regular_file(rel_path)?;
        FileSection::from_file(std::fs::File::from(fd), rel_path)
    }

    #[cfg(not(unix))]
    pub fn open_section(&self, _rel_path: &str) -> DesignResult<FileSection> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    /// Atomically replaces `rel_path` with what `write` produces. `write` runs once; if it or any later step before the rename fails, the target keeps its old content.
    #[cfg(unix)]
    pub fn write_atomic_stream(
        &self,
        rel_path: &str,
        write: &mut dyn FnMut(&mut std::fs::File) -> DesignResult<()>,
    ) -> DesignResult<()> {
        let components = sanitize_rel_path(rel_path, false)?;
        let (leaf, parents) = components
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let dir_mode = Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH;
        let mut current: Option<OwnedFd> = None;
        for &seg in parents {
            let parent = current
                .as_ref()
                .map_or_else(|| self.root_fd.as_fd(), AsFd::as_fd);
            match retry_on_intr(|| {
                rustix::fs::openat(
                    parent,
                    seg,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            }) {
                Ok(next) => current = Some(next),
                Err(Errno::NOENT) => {
                    match retry_on_intr(|| rustix::fs::mkdirat(parent, seg, dir_mode)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(err) => return Err(map_dir_open_err(err, rel_path)),
                    }
                    let next = retry_on_intr(|| {
                        rustix::fs::openat(
                            parent,
                            seg,
                            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                            Mode::empty(),
                        )
                    })
                    .map_err(|err| map_dir_open_err(err, rel_path))?;
                    current = Some(next);
                }
                Err(err) => return Err(map_dir_open_err(err, rel_path)),
            }
        }
        let target_dir = current
            .as_ref()
            .map_or_else(|| self.root_fd.as_fd(), AsFd::as_fd);
        match rustix::fs::statat(target_dir, *leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                return Err(path_outside(
                    rel_path,
                    "cannot overwrite non-regular file or symlink",
                ));
            }
            Ok(_) | Err(Errno::NOENT) => {}
            Err(err) => return Err(map_leaf_open_err(err, rel_path)),
        }
        let pid = std::process::id();
        let mut tmp_pair: Option<(String, OwnedFd)> = None;
        for _ in 0..64 {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = format!(".akort-tmp-{pid}-{seq}");
            match retry_on_intr(|| {
                rustix::fs::openat(
                    target_dir,
                    candidate.as_str(),
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH,
                )
            }) {
                Ok(fd) => {
                    tmp_pair = Some((candidate, fd));
                    break;
                }
                Err(Errno::EXIST) => continue,
                Err(err) => return Err(DesignError::Io(err.into())),
            }
        }
        let (tmp_name, tmp_fd) = tmp_pair.ok_or_else(|| {
            DesignError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "failed to create unique temporary file",
            ))
        })?;
        let mut file = std::fs::File::from(tmp_fd);
        let write_result = write(&mut file).and_then(|()| Ok(file.sync_all()?));
        drop(file);
        if let Err(err) = write_result {
            let _ = rustix::fs::unlinkat(target_dir, tmp_name.as_str(), AtFlags::empty());
            return Err(err);
        }
        if let Err(err) =
            retry_on_intr(|| rustix::fs::renameat(target_dir, tmp_name.as_str(), target_dir, *leaf))
        {
            let _ = rustix::fs::unlinkat(target_dir, tmp_name.as_str(), AtFlags::empty());
            return Err(DesignError::Io(err.into()));
        }
        retry_on_intr(|| rustix::fs::fsync(target_dir))
            .map_err(|err| DesignError::Io(err.into()))?;
        Ok(())
    }

    #[cfg(not(unix))]
    pub fn write_atomic_stream(
        &self,
        _rel_path: &str,
        _write: &mut dyn FnMut(&mut std::fs::File) -> DesignResult<()>,
    ) -> DesignResult<()> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    /// Same digest as `stat_digest`, without a size limit; fails if the file changes while it is hashed.
    pub fn stat_digest_streamed(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.open_section(rel_path)?.digest()
    }
}

#[cfg(unix)]
fn validated_file_size(rel_path: &str, st: &Stat) -> DesignResult<u64> {
    u64::try_from(st.st_size).map_err(|_| {
        DesignError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("negative file size for `{rel_path}`: {}", st.st_size),
        ))
    })
}

#[cfg(unix)]
fn read_probe_byte(file: &mut std::fs::File) -> std::io::Result<Option<u8>> {
    let mut probe = [0u8; 1];
    loop {
        match file.read(&mut probe) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(probe[0])),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
impl WorkspaceFs for JailedFs {
    fn root_display(&self) -> String {
        self.root_display.clone()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        let _span = crate::perf::span(crate::perf::Stage::FileRead);
        let (fd, st) = self.open_regular_file(rel_path)?;
        let size = validated_file_size(rel_path, &st)?;
        if size > max_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual: size,
                max: max_bytes as u64,
            });
        }
        let expected = usize::try_from(size).map_err(|_| DesignError::LimitExceeded {
            limit: "read_bytes",
            actual: size,
            max: max_bytes as u64,
        })?;
        let mut file = std::fs::File::from(fd);
        let mut buf = vec![0u8; expected];
        let mut filled = 0usize;
        while filled < expected {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        buf.truncate(filled);
        if filled == expected
            && let Some(first_extra) = read_probe_byte(&mut file)?
        {
            if expected >= max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "read_bytes",
                    actual: (max_bytes as u64).saturating_add(1),
                    max: max_bytes as u64,
                });
            }
            buf.push(first_extra);
            let mut chunk = [0u8; 8192];
            while buf.len() < max_bytes {
                let want = (max_bytes - buf.len()).min(chunk.len());
                match file.read(&mut chunk[..want]) {
                    Ok(0) => return Ok(buf),
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err.into()),
                }
            }
            if read_probe_byte(&mut file)?.is_some() {
                return Err(DesignError::LimitExceeded {
                    limit: "read_bytes",
                    actual: (max_bytes as u64).saturating_add(1),
                    max: max_bytes as u64,
                });
            }
        }
        Ok(buf)
    }

    fn read_bytes_fixed_cap(&self, rel_path: &str, cap: usize) -> DesignResult<Vec<u8>> {
        let _span = crate::perf::span(crate::perf::Stage::FileRead);
        let (fd, st) = self.open_regular_file(rel_path)?;
        let size = validated_file_size(rel_path, &st)?;
        if size > cap as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes_fixed_cap",
                actual: size,
                max: cap as u64,
            });
        }
        let mut file = std::fs::File::from(fd);
        // Single upfront allocation so concurrent growth can never trigger reallocation past the reservation.
        let mut buf = vec![0; cap];
        let mut filled = 0usize;
        while filled < cap {
            match file.read(&mut buf[filled..cap]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        buf.truncate(filled);
        if filled == cap && read_probe_byte(&mut file)?.is_some() {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes_fixed_cap",
                actual: (cap as u64).saturating_add(1),
                max: cap as u64,
            });
        }
        Ok(buf)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        let bytes = self.read_bytes(rel_path, max_bytes)?;
        String::from_utf8(bytes).map_err(|err| {
            DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
        })
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        let components = sanitize_rel_path(rel_path, false)?;
        let (leaf, parents) = components
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let mut current: Option<OwnedFd> = None;
        for &seg in parents {
            let parent = current
                .as_ref()
                .map_or_else(|| self.root_fd.as_fd(), AsFd::as_fd);
            match retry_on_intr(|| {
                rustix::fs::openat(
                    parent,
                    seg,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            }) {
                Ok(next) => current = Some(next),
                Err(Errno::NOENT) => return Ok(false),
                Err(err) => return Err(map_dir_open_err(err, rel_path)),
            }
        }
        let dir_fd = current
            .as_ref()
            .map_or_else(|| self.root_fd.as_fd(), AsFd::as_fd);
        match rustix::fs::statat(dir_fd, *leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => match FileType::from_raw_mode(st.st_mode) {
                FileType::RegularFile | FileType::Directory => Ok(true),
                FileType::Symlink => Err(path_outside(rel_path, "symlink target is forbidden")),
                _ => Err(path_outside(rel_path, "unsupported file type inside jail")),
            },
            Err(Errno::NOENT) => Ok(false),
            Err(err) => Err(map_dir_open_err(err, rel_path)),
        }
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.list_dir_with_limit(rel_path, self.limits.max_project_files)
    }

    fn list_dir_with_limit(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        let max_entries = max_entries.min(HARD_MAX_PROJECT_FILES);
        let components = sanitize_rel_path(rel_path, true)?;
        let dir_handle = self.open_dir_components(rel_path, &components)?;
        let dir_iter =
            Dir::read_from(dir_handle.as_fd()).map_err(|err| DesignError::Io(err.into()))?;
        let prefix = components.join("/");
        let mut entries = Vec::new();
        let mut counted = 0usize;
        for entry_res in dir_iter {
            let entry = entry_res.map_err(|err| DesignError::Io(err.into()))?;
            let raw_name = entry.file_name();
            let name_bytes = raw_name.to_bytes();
            if name_bytes == b"." || name_bytes == b".." {
                continue;
            }
            let st =
                match rustix::fs::statat(dir_handle.as_fd(), raw_name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(st) => st,
                    Err(Errno::NOENT) => continue,
                    Err(err) => return Err(DesignError::Io(err.into())),
                };
            let is_dir = match FileType::from_raw_mode(st.st_mode) {
                FileType::RegularFile => false,
                FileType::Directory => true,
                _ => continue,
            };
            let Ok(name) = raw_name.to_str() else {
                continue;
            };
            let entry_rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if !is_uncapped_project_file(&entry_rel, is_dir) {
                if counted >= max_entries {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_PROJECT_FILES",
                        actual: (counted + 1) as u64,
                        max: max_entries as u64,
                    });
                }
                counted += 1;
            }
            entries.push(DirEntryMeta {
                rel_path: entry_rel,
                is_dir,
            });
        }
        entries.sort();
        Ok(entries)
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        self.open_section(rel_path).map(Some)
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.write_atomic_stream(rel_path, &mut |file| Ok(file.write_all(contents)?))
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.stat_digest_with_limit(rel_path, self.limits.max_project_total_bytes)
    }

    fn stat_digest_with_limit(&self, rel_path: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        let (fd, st) = self.open_regular_file(rel_path)?;
        let mtime_nanos = i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec);
        let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES) as u64;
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
        let mut buf = [0_u8; 16 * 1024];
        let mut total_len: u64 = 0;
        loop {
            let read_n = match file.read(&mut buf) {
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(DesignError::Io(err)),
            };
            if read_n == 0 {
                break;
            }
            total_len = total_len.saturating_add(read_n as u64);
            if total_len > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: total_len,
                    max: max_bytes,
                });
            }
            hasher.update(&buf[..read_n]);
        }
        Ok(FileDigest {
            len: total_len,
            mtime_nanos,
            sha256: hex::encode(hasher.finalize()),
        })
    }
}

#[cfg(not(unix))]
impl WorkspaceFs for JailedFs {
    fn root_display(&self) -> String {
        self.root_display.clone()
    }

    fn read_bytes(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<Vec<u8>> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn read_bytes_fixed_cap(&self, _rel_path: &str, _cap: usize) -> DesignResult<Vec<u8>> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn read_to_string(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<String> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn exists(&self, _rel_path: &str) -> DesignResult<bool> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn list_dir(&self, _rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn list_dir_with_limit(
        &self,
        _rel_path: &str,
        _max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        self.open_section(rel_path).map(Some)
    }

    fn write_atomic(&self, _rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn stat_digest(&self, _rel_path: &str) -> DesignResult<FileDigest> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    fn stat_digest_with_limit(
        &self,
        _rel_path: &str,
        _max_bytes: usize,
    ) -> DesignResult<FileDigest> {
        Err(DesignError::UnsupportedPlatformJail)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn jail_with_target() -> (tempfile::TempDir, JailedFs) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("out")).unwrap();
        std::fs::write(dir.path().join("out/a.fig"), b"old content").unwrap();
        let jail = JailedFs::new(dir.path()).unwrap();
        (dir, jail)
    }

    fn assert_only_target(jail: &JailedFs) {
        let entries = jail.list_dir("out").unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.rel_path.as_str()).collect();
        assert_eq!(names, ["out/a.fig"]);
    }

    #[test]
    fn write_atomic_stream_replaces_the_target() {
        let (_dir, jail) = jail_with_target();
        let mut calls = 0;
        jail.write_atomic_stream("out/a.fig", &mut |file| {
            calls += 1;
            file.write_all(b"new ")?;
            file.write_all(b"bytes")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(jail.read_bytes("out/a.fig", 64).unwrap(), b"new bytes");
        assert_only_target(&jail);

        jail.write_atomic("out/a.fig", b"plain").unwrap();
        assert_eq!(jail.read_bytes("out/a.fig", 64).unwrap(), b"plain");
        assert_only_target(&jail);
    }

    #[test]
    fn write_atomic_stream_error_keeps_the_target_and_removes_the_temp_file() {
        let (_dir, jail) = jail_with_target();
        let err = jail
            .write_atomic_stream("out/a.fig", &mut |file| {
                file.write_all(b"partial")?;
                Err(DesignError::Codec("encoder failed".to_owned()))
            })
            .unwrap_err();
        assert!(
            matches!(&err, DesignError::Codec(msg) if msg == "encoder failed"),
            "{err:?}"
        );
        assert_eq!(jail.read_bytes("out/a.fig", 64).unwrap(), b"old content");
        assert_only_target(&jail);
    }

    #[test]
    fn open_stream_yields_the_jailed_file() {
        let (_dir, jail) = jail_with_target();
        let section = jail.open_stream("out/a.fig").unwrap().unwrap();
        assert_eq!(
            section.digest().unwrap(),
            jail.stat_digest("out/a.fig").unwrap()
        );
        let err = jail.open_stream("../a.fig").unwrap_err();
        assert!(
            matches!(err, DesignError::PathOutsideRoot { .. }),
            "{err:?}"
        );
    }
}
