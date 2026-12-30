//! Bounded file-section reads.

use std::fmt;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::kiwi::convert::MAX_VERIFIED_IMAGE_BYTES;
use crate::kiwi::wire::is_zip_archive;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

pub(crate) mod scratch;

use scratch::MemoryFile;

pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    len: u64,
    mtime_nanos: i128,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileIdentity {
    fn from_metadata(meta: &Metadata) -> io::Result<Self> {
        Ok(Self {
            len: meta.len(),
            mtime_nanos: mtime_nanos(meta)?,
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }

    /// Bytes in memory have no time and no inode.
    fn of_memory(len: u64) -> Self {
        Self {
            len,
            mtime_nanos: 0,
            #[cfg(unix)]
            dev: 0,
            #[cfg(unix)]
            ino: 0,
        }
    }
}

#[cfg(unix)]
fn mtime_nanos(meta: &Metadata) -> io::Result<i128> {
    Ok(i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()))
}

#[cfg(not(unix))]
fn mtime_nanos(meta: &Metadata) -> io::Result<i128> {
    let modified = meta.modified()?;
    Ok(match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    })
}

#[derive(Debug)]
struct SectionFile {
    label: String,
    identity: FileIdentity,
    content: SectionContent,
}

#[derive(Debug)]
enum SectionContent {
    Open(Mutex<File>),
    Copied(RangeCopy),
    Memory(MemoryFile),
}

/// A range of the file and where its bytes start in the copy.
#[derive(Debug, PartialEq, Eq)]
struct CopiedSpan {
    file: Range<u64>,
    start: usize,
}

/// The bytes of some ranges of a file, taken in file order.
struct RangeCopy {
    /// Ascending, not empty, neither overlapping nor touching.
    spans: Vec<CopiedSpan>,
    /// The first span that is not complete yet.
    next: usize,
    bytes: Vec<u8>,
    _reservation: MemoryReservation,
}

impl fmt::Debug for RangeCopy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeCopy")
            .field("spans", &self.spans)
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl RangeCopy {
    fn new(
        ranges: &[Range<u64>],
        file_len: u64,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let (spans, total) = plan_spans(ranges, file_len)?;
        let reservation = budget.try_reserve(total)?;
        Ok(Self {
            spans,
            next: 0,
            bytes: Vec::with_capacity(total),
            _reservation: reservation,
        })
    }

    /// Keeps what the ranges need of `chunk`, which lies at `offset` and follows the chunk before it.
    fn append(&mut self, offset: u64, chunk: &[u8]) {
        let chunk_end = offset + chunk.len() as u64;
        while let Some(CopiedSpan { file, .. }) = self.spans.get(self.next) {
            if file.start >= chunk_end {
                break;
            }
            let from = (file.start.max(offset) - offset) as usize;
            let to = (file.end.min(chunk_end) - offset) as usize;
            self.bytes.extend_from_slice(&chunk[from..to]);
            if file.end > chunk_end {
                break;
            }
            self.next += 1;
        }
    }

    /// `None` unless one span holds all of `offset..offset + len`.
    fn get(&self, offset: u64, len: u64) -> Option<&[u8]> {
        if len == 0 {
            return Some(&[]);
        }
        let end = offset.checked_add(len)?;
        let after = self.spans.partition_point(|span| span.file.start <= offset);
        let span = &self.spans[after.checked_sub(1)?];
        if end > span.file.end {
            return None;
        }
        let start = span.start + usize::try_from(offset - span.file.start).ok()?;
        self.bytes.get(start..start + usize::try_from(len).ok()?)
    }
}

/// Checks untrusted `ranges` and returns them sorted, with touching ones joined, and their total length.
fn plan_spans(ranges: &[Range<u64>], file_len: u64) -> DesignResult<(Vec<CopiedSpan>, usize)> {
    if let Some(bad) = ranges
        .iter()
        .find(|range| range.start > range.end || range.end > file_len)
    {
        return Err(DesignError::InvalidParams(format!(
            "range {bad:?} is reversed or outside a file of {file_len} bytes"
        )));
    }
    let mut sorted: Vec<_> = ranges.iter().filter(|range| !range.is_empty()).collect();
    sorted.sort_unstable_by_key(|range| range.start);
    if let Some(pair) = sorted.windows(2).find(|pair| pair[0].end > pair[1].start) {
        return Err(DesignError::InvalidParams(format!(
            "ranges {:?} and {:?} overlap",
            pair[0], pair[1]
        )));
    }
    // Disjoint ranges inside the file, so the sum cannot overflow.
    let total: u64 = sorted.iter().map(|range| range.end - range.start).sum();
    if total > MAX_VERIFIED_IMAGE_BYTES as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_VERIFIED_IMAGE_BYTES",
            actual: total,
            max: MAX_VERIFIED_IMAGE_BYTES as u64,
        });
    }
    let mut spans: Vec<CopiedSpan> = Vec::new();
    let mut start = 0_usize;
    for range in sorted {
        match spans.last_mut() {
            Some(last) if last.file.end == range.start => last.file.end = range.end,
            _ => spans.push(CopiedSpan {
                file: range.clone(),
                start,
            }),
        }
        start += (range.end - range.start) as usize;
    }
    Ok((spans, start))
}

/// Read-only handle on one regular file, pinned to the identity seen at open. Cheap to clone (Arc).
#[derive(Clone, Debug)]
pub struct FileSection {
    inner: Arc<SectionFile>,
}

impl FileSection {
    /// Captures len + mtime + (unix) dev/inode from the open handle; rejects non-regular files.
    pub fn from_file(file: File, label: impl Into<String>) -> DesignResult<Self> {
        let label = label.into();
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(not_regular_err(&label));
        }
        let identity = FileIdentity::from_metadata(&meta)?;
        let content = SectionContent::Open(Mutex::new(file));
        Ok(Self::with_content(label, identity, content))
    }

    fn with_content(label: String, identity: FileIdentity, content: SectionContent) -> Self {
        Self {
            inner: Arc::new(SectionFile {
                label,
                identity,
                content,
            }),
        }
    }

    /// External path: no symlink, no FIFO stall, regular file only.
    pub fn open_external(path: &Path) -> DesignResult<Self> {
        Self::from_file(open_external_file(path)?, path.display().to_string())
    }

    pub fn label(&self) -> &str {
        &self.inner.label
    }

    pub fn len(&self) -> u64 {
        self.inner.identity.len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Errors when the open file no longer has the identity seen at open.
    pub fn verify_unchanged(&self) -> DesignResult<()> {
        match &self.inner.content {
            SectionContent::Open(file) => self.check_identity(&lock_file(file)),
            SectionContent::Copied(_) | SectionContent::Memory(_) => Ok(()),
        }
    }

    /// Exact positional read; verifies identity after reading.
    pub fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> DesignResult<()> {
        self.reader(offset, buf.len() as u64)?
            .read_exact(buf)
            .map_err(design_from_io)
    }

    /// Owned bounded reader over `offset..offset+len`; errors if the range is outside the file.
    pub fn reader(&self, offset: u64, len: u64) -> DesignResult<SectionReader> {
        let end = offset
            .checked_add(len)
            .filter(|end| *end <= self.len())
            .ok_or_else(|| {
                DesignError::InvalidParams(format!(
                    "range at offset {offset} with length {len} is outside file `{}` ({} bytes)",
                    self.label(),
                    self.len()
                ))
            })?;
        if let SectionContent::Copied(copy) = &self.inner.content {
            self.copied(copy, offset, len)?;
        }
        Ok(SectionReader {
            section: self.clone(),
            pos: offset,
            end,
        })
    }

    /// Whole-file SHA-256 in STREAM_CHUNK_BYTES chunks.
    pub fn digest(&self) -> DesignResult<FileDigest> {
        let _span = crate::perf::span(crate::perf::Stage::FileRead);
        self.digest_chunks(|_, _| ())
    }

    /// Hashes the file and copies `ranges` from the same reads; the copy fails reads outside of them.
    pub(crate) fn digest_and_copy(
        &self,
        ranges: &[Range<u64>],
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(FileDigest, FileSection)> {
        let mut copy = RangeCopy::new(ranges, self.len(), budget)?;
        let digest = self.digest_chunks(|offset, chunk| copy.append(offset, chunk))?;
        Ok((digest, self.with_copy(copy)))
    }

    fn with_copy(&self, copy: RangeCopy) -> FileSection {
        let label = self.inner.label.clone();
        Self::with_content(label, self.inner.identity, SectionContent::Copied(copy))
    }

    /// Lends each chunk to `seen` with its offset, after it was hashed.
    fn digest_chunks(&self, mut seen: impl FnMut(u64, &[u8])) -> DesignResult<FileDigest> {
        let mut offset = 0_u64;
        let mut reader = self.reader(0, self.len())?;
        let mut hasher = Sha256::new();
        let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
        loop {
            let read_n = reader.read(&mut chunk).map_err(design_from_io)?;
            if read_n == 0 {
                break;
            }
            hasher.update(&chunk[..read_n]);
            seen(offset, &chunk[..read_n]);
            offset += read_n as u64;
        }
        Ok(FileDigest {
            len: self.len(),
            mtime_nanos: self.inner.identity.mtime_nanos,
            sha256: hex::encode(hasher.finalize()),
        })
    }

    /// `max_fig_container_bytes` when set; a file without ZIP magic is loaded whole, so it must also fit `max_fig_input_bytes`.
    pub fn preflight_fig(&self, limits: &DesignLimits) -> DesignResult<()> {
        let actual = self.len();
        if let Some(max) = limits.max_fig_container_bytes
            && actual > max
        {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_CONTAINER_BYTES",
                actual,
                max,
            });
        }
        let mut magic = [0u8; 4];
        let is_zip = if actual >= magic.len() as u64 {
            self.read_exact_at(0, &mut magic)?;
            is_zip_archive(&magic)
        } else {
            false
        };
        let max = limits.max_fig_input_bytes as u64;
        if !is_zip && actual > max {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual,
                max,
            });
        }
        Ok(())
    }

    fn copied<'a>(&self, copy: &'a RangeCopy, offset: u64, len: u64) -> DesignResult<&'a [u8]> {
        copy.get(offset, len).ok_or_else(|| {
            DesignError::InvalidParams(format!(
                "range at offset {offset} with length {len} was not copied from file `{}`",
                self.label()
            ))
        })
    }

    fn check_identity(&self, file: &File) -> DesignResult<()> {
        if FileIdentity::from_metadata(&file.metadata()?)? == self.inner.identity {
            return Ok(());
        }
        Err(DesignError::Merge(format!(
            "file `{}` changed while it was being read",
            self.label()
        )))
    }

    fn read_some_at(&self, offset: u64, buf: &mut [u8]) -> DesignResult<usize> {
        let mut file = match &self.inner.content {
            SectionContent::Open(file) => lock_file(file),
            SectionContent::Copied(copy) => {
                buf.copy_from_slice(self.copied(copy, offset, buf.len() as u64)?);
                return Ok(buf.len());
            }
            SectionContent::Memory(file) => {
                let piece = file.piece_at(offset);
                let read_n = piece.len().min(buf.len());
                buf[..read_n].copy_from_slice(&piece[..read_n]);
                return Ok(read_n);
            }
        };
        file.seek(SeekFrom::Start(offset))?;
        let read_n = loop {
            match file.read(buf) {
                Ok(n) => break n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(DesignError::Io(err)),
            }
        };
        self.check_identity(&file)?;
        Ok(read_n)
    }
}

fn lock_file(file: &Mutex<File>) -> MutexGuard<'_, File> {
    // Every read seeks first, so a lock poisoned by another thread leaves no state to repair.
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Unbuffered reader over one range of a [`FileSection`].
#[derive(Debug)]
pub struct SectionReader {
    section: FileSection,
    pos: u64,
    end: u64,
}

impl Read for SectionReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = usize::try_from(self.end - self.pos).unwrap_or(usize::MAX);
        let want = buf.len().min(remaining);
        if want == 0 {
            self.section.verify_unchanged().map_err(io_from_design)?;
            return Ok(0);
        }
        let read_n = self
            .section
            .read_some_at(self.pos, &mut buf[..want])
            .map_err(io_from_design)?;
        if read_n == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                format!(
                    "file `{}` ended at offset {}, expected data up to {}",
                    self.section.label(),
                    self.pos,
                    self.end
                ),
            ));
        }
        self.pos += read_n as u64;
        Ok(read_n)
    }
}

/// Wraps a DesignError in io::Error, and gets it back.
pub(crate) fn io_from_design(err: DesignError) -> io::Error {
    match err {
        DesignError::Io(inner) => inner,
        other => io::Error::other(other),
    }
}

/// Inverse of [`io_from_design`]; any other error becomes `DesignError::Io`.
pub(crate) fn design_from_io(err: io::Error) -> DesignError {
    err.downcast::<DesignError>()
        .unwrap_or_else(DesignError::Io)
}

fn not_regular_err(label: &str) -> DesignError {
    DesignError::InvalidParams(format!("`{label}` is not a regular file"))
}

#[cfg(unix)]
fn open_external_file(path: &Path) -> DesignResult<File> {
    use rustix::fs::{Mode, OFlags};
    use rustix::io::{Errno, retry_on_intr};

    let flags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
    let fd = retry_on_intr(|| rustix::fs::open(path, flags, Mode::empty())).map_err(
        |err| match err {
            Errno::NOENT => DesignError::NotFound(format!("file `{}` not found", path.display())),
            Errno::LOOP => {
                DesignError::InvalidParams(format!("refusing to open symlink `{}`", path.display()))
            }
            Errno::ISDIR | Errno::NXIO | Errno::OPNOTSUPP => {
                not_regular_err(&path.display().to_string())
            }
            other => DesignError::Io(other.into()),
        },
    )?;
    Ok(File::from(fd))
}

#[cfg(not(unix))]
fn open_external_file(path: &Path) -> DesignResult<File> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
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
        return Err(not_regular_err(&path.display().to_string()));
    }
    Ok(File::open(path)?)
}

#[cfg(test)]
mod verified_tests;

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use super::*;

    fn temp_file(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.fig");
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    fn assert_changed(err: DesignError, path: &Path) {
        let expected = format!("file `{}` changed while it was being read", path.display());
        assert!(
            matches!(&err, DesignError::Merge(msg) if *msg == expected),
            "{err:?}"
        );
    }

    #[test]
    fn ranges_are_bounded_and_readers_are_independent() {
        let (_dir, path) = temp_file(b"0123456789");
        let section = FileSection::open_external(&path).unwrap();
        assert_eq!(section.len(), 10);

        let mut buf = [0u8; 3];
        section.read_exact_at(7, &mut buf).unwrap();
        assert_eq!(&buf, b"789");
        section.read_exact_at(10, &mut []).unwrap();

        let mut left = section.reader(0, 5).unwrap();
        let mut right = section.reader(5, 5).unwrap();
        let mut pair = [0u8; 2];
        left.read_exact(&mut pair).unwrap();
        assert_eq!(&pair, b"01");
        right.read_exact(&mut pair).unwrap();
        assert_eq!(&pair, b"56");
        let mut rest = Vec::new();
        left.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"234");

        for (offset, len) in [(8, 3), (11, 0), (u64::MAX, 1)] {
            let err = section.reader(offset, len).unwrap_err();
            assert!(matches!(err, DesignError::InvalidParams(_)), "{err:?}");
        }
        let err = section.read_exact_at(8, &mut buf).unwrap_err();
        assert!(matches!(err, DesignError::InvalidParams(_)), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn digest_equals_stat_digest() {
        use crate::fs::{JailedFs, WorkspaceFs};

        let (dir, path) = temp_file(&b"akort".repeat(STREAM_CHUNK_BYTES / 2));
        std::fs::write(dir.path().join("empty.fig"), b"").unwrap();
        let jail = JailedFs::new(dir.path()).unwrap();
        for rel_path in ["a.fig", "empty.fig"] {
            assert_eq!(
                jail.stat_digest_streamed(rel_path).unwrap(),
                jail.stat_digest(rel_path).unwrap()
            );
        }

        set_mtime(&path, SystemTime::UNIX_EPOCH - Duration::from_millis(1500));
        let digest = jail.stat_digest_streamed("a.fig").unwrap();
        assert_eq!(digest.mtime_nanos, -1_500_000_000);
        assert_eq!(digest, jail.stat_digest("a.fig").unwrap());
    }

    #[test]
    fn length_change_fails_an_active_reader() {
        let (_dir, path) = temp_file(b"0123456789");
        let section = FileSection::open_external(&path).unwrap();
        let mut reader = section.reader(0, 10).unwrap();
        let mut buf = [0u8; 4];
        reader.read_exact(&mut buf).unwrap();

        let mut file = File::options().append(true).open(&path).unwrap();
        file.write_all(b"x").unwrap();
        drop(file);

        assert_changed(design_from_io(reader.read(&mut buf).unwrap_err()), &path);
        assert_changed(section.verify_unchanged().unwrap_err(), &path);
        assert_changed(section.digest().unwrap_err(), &path);
    }

    #[test]
    fn mtime_change_with_equal_length_is_detected() {
        let (_dir, path) = temp_file(b"0123456789");
        let section = FileSection::open_external(&path).unwrap();
        set_mtime(&path, SystemTime::UNIX_EPOCH + Duration::from_secs(1000));
        let mut buf = [0u8; 4];
        assert_changed(section.read_exact_at(0, &mut buf).unwrap_err(), &path);
    }

    #[cfg(unix)]
    #[test]
    fn rename_replacement_keeps_the_old_content_readable() {
        let (dir, path) = temp_file(b"old bytes");
        let section = FileSection::open_external(&path).unwrap();
        let next = dir.path().join("next.fig");
        std::fs::write(&next, b"new and longer bytes").unwrap();
        std::fs::rename(&next, &path).unwrap();

        let mut buf = [0u8; 9];
        section.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"old bytes");
        section.digest().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_directories_and_missing_files_are_rejected() {
        let (dir, path) = temp_file(b"0123456789");
        let link = dir.path().join("link.fig");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let err = FileSection::open_external(&link).unwrap_err();
        assert!(
            matches!(&err, DesignError::InvalidParams(msg) if msg.contains("symlink")),
            "{err:?}"
        );
        let err = FileSection::open_external(dir.path()).unwrap_err();
        assert!(
            matches!(&err, DesignError::InvalidParams(msg) if msg.contains("not a regular file")),
            "{err:?}"
        );
        let err = FileSection::open_external(&dir.path().join("none.fig")).unwrap_err();
        assert!(matches!(err, DesignError::NotFound(_)), "{err:?}");

        let jail = crate::fs::JailedFs::new(dir.path()).unwrap();
        let err = jail.open_section("link.fig").unwrap_err();
        assert!(
            matches!(err, DesignError::PathOutsideRoot { .. }),
            "{err:?}"
        );
        assert_eq!(jail.open_section("a.fig").unwrap().label(), "a.fig");
    }

    #[test]
    fn preflight_applies_the_input_cap_to_non_zip_files_only() {
        let limits = DesignLimits {
            max_fig_input_bytes: 8,
            ..DesignLimits::default()
        };
        let capped = DesignLimits {
            max_fig_container_bytes: Some(9),
            ..limits
        };
        let limit_of = |bytes: &[u8], limits: &DesignLimits| {
            let (_dir, path) = temp_file(bytes);
            let section = FileSection::open_external(&path).unwrap();
            match section.preflight_fig(limits) {
                Ok(()) => None,
                Err(DesignError::LimitExceeded { limit, .. }) => Some(limit),
                Err(other) => panic!("{other:?}"),
            }
        };
        assert_eq!(limit_of(b"PK\x03\x04567890", &limits), None);
        assert_eq!(
            limit_of(b"0123456789", &limits),
            Some("MAX_FIG_INPUT_BYTES")
        );
        assert_eq!(limit_of(b"012", &limits), None);
        assert_eq!(
            limit_of(b"PK\x03\x04567890", &capped),
            Some("MAX_FIG_CONTAINER_BYTES")
        );
    }
}
