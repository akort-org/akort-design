//! Where a file that no cache folder can hold is written and read back: a file without a name, or memory.

use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

use super::{FileIdentity, FileSection, STREAM_CHUNK_BYTES, SectionContent, io_from_design};
use crate::error::DesignResult;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Opens a new file in `dir` that only this process can reach: it has mode 0600 and no name, and is gone once closed.
#[cfg(unix)]
pub(crate) fn unnamed_file_in(dir: &std::path::Path) -> io::Result<File> {
    #[cfg(test)]
    if dir == std::path::Path::new(test_folder::FULL) {
        return File::options().read(true).write(true).open(dir);
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{Mode, OFlags};

        // Not every file system has this flag, and a real fault of the folder also fails the way with a name.
        let flags = OFlags::TMPFILE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC;
        let opened =
            rustix::io::retry_on_intr(|| rustix::fs::open(dir, flags, Mode::RUSR | Mode::WUSR));
        if let Ok(fd) = opened {
            return Ok(File::from(fd));
        }
    }
    unlinked_file_in(dir)
}

#[cfg(windows)]
pub(crate) fn unnamed_file_in(dir: &std::path::Path) -> io::Result<File> {
    unlinked_file_in(dir)
}

/// Creates a file under a new name and removes the name at once.
#[cfg(any(unix, windows))]
fn unlinked_file_in(dir: &std::path::Path) -> io::Result<File> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const MAX_NAMES: usize = 64;

    let mut options = File::options();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut taken = None;
    for _ in 0..MAX_NAMES {
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let name = format!(".akort-tmp-{}-{count}-{nanos:08x}", std::process::id());
        let path = dir.join(name);
        match options.open(&path) {
            Ok(file) => {
                std::fs::remove_file(&path).map_err(|err| {
                    io::Error::new(
                        err.kind(),
                        format!("`{}` stays there: {err}", path.display()),
                    )
                })?;
                return Ok(file);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => taken = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(taken.unwrap_or_else(|| io::ErrorKind::AlreadyExists.into()))
}

/// The folder for temporary files, or why there is none.
pub(crate) fn temp_folder() -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = test_folder::current() {
        return Ok(dir);
    }
    #[cfg(any(unix, windows))]
    return Ok(std::env::temp_dir());
    #[cfg(not(any(unix, windows)))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn unnamed_file_in(_dir: &std::path::Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Written bytes in pieces of [`STREAM_CHUNK_BYTES`], so that growing copies nothing; each piece is charged before it is made.
pub(crate) struct MemoryFile {
    chunks: Vec<Vec<u8>>,
    len: u64,
    reservation: MemoryReservation,
}

impl MemoryFile {
    pub(crate) fn new(budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            chunks: Vec::new(),
            len: 0,
            reservation: budget.try_reserve(0)?,
        })
    }

    /// The bytes from `offset` to the end of their piece; empty at the end of the file.
    pub(super) fn piece_at(&self, offset: u64) -> &[u8] {
        let chunk = STREAM_CHUNK_BYTES as u64;
        usize::try_from(offset / chunk)
            .ok()
            .and_then(|index| self.chunks.get(index))
            .and_then(|piece| piece.get((offset % chunk) as usize..))
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for MemoryFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryFile")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl Write for MemoryFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let is_full = |piece: &Vec<u8>| piece.len() == STREAM_CHUNK_BYTES;
        if self.chunks.last().is_none_or(is_full) {
            let charged = self.reservation.bytes().saturating_add(STREAM_CHUNK_BYTES);
            self.reservation.resize(charged).map_err(io_from_design)?;
            self.chunks.push(Vec::with_capacity(STREAM_CHUNK_BYTES));
        }
        let Some(piece) = self.chunks.last_mut() else {
            return Ok(0);
        };
        let taken = buf.len().min(STREAM_CHUNK_BYTES - piece.len());
        piece.extend_from_slice(&buf[..taken]);
        self.len += taken as u64;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl FileSection {
    /// The same interface over bytes in memory, which nothing can change any more.
    pub(crate) fn from_memory(file: MemoryFile, label: impl Into<String>) -> Self {
        let identity = FileIdentity::of_memory(file.len);
        Self::with_content(label.into(), identity, SectionContent::Memory(file))
    }
}

/// Lets a test choose the folder, because changing the environment is unsafe.
#[cfg(test)]
pub(crate) mod test_folder {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static FOLDER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// As the folder, it stands for one that takes a new file but no bytes.
    pub(crate) const FULL: &str = "/dev/full";

    pub(super) fn current() -> Option<PathBuf> {
        FOLDER.with_borrow(Clone::clone)
    }

    pub(crate) fn with_temp_folder<T>(dir: &Path, run: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FOLDER.set(None);
            }
        }
        FOLDER.set(Some(dir.to_owned()));
        let _reset = Reset;
        run()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;
    use crate::error::DesignError;

    fn names_in(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[cfg(unix)]
    #[test]
    fn a_file_without_a_name_is_private_and_leaves_nothing() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        for make in [unnamed_file_in, unlinked_file_in] {
            let mut file = make(dir.path()).unwrap();
            assert_eq!(names_in(dir.path()), 0);
            file.write_all(b"0123456789").unwrap();
            let meta = file.metadata().unwrap();
            assert_eq!((meta.mode() & 0o777, meta.nlink()), (0o600, 0));
            let section = FileSection::from_file(file, "x").unwrap();
            let mut out = [0_u8; 4];
            section.read_exact_at(6, &mut out).unwrap();
            assert_eq!(&out, b"6789");
            drop(section);
            assert_eq!(names_in(dir.path()), 0);
        }
        let missing = dir.path().join("none");
        let err = unnamed_file_in(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn memory_reads_like_a_file_and_is_charged_until_the_section_goes() {
        let bytes: Vec<u8> = (0..2 * STREAM_CHUNK_BYTES + 17)
            .map(|i| (i * 31 + i / 251) as u8)
            .collect();
        let budget = RequestMemoryBudget::new(3 * STREAM_CHUNK_BYTES);
        let mut file = MemoryFile::new(&budget).unwrap();
        // Pieces of odd size, so that writes cross the borders.
        for part in bytes.chunks(1000) {
            file.write_all(part).unwrap();
        }
        let section = FileSection::from_memory(file, "m");
        assert_eq!(budget.current_bytes(), 3 * STREAM_CHUNK_BYTES);
        assert_eq!(section.len(), bytes.len() as u64);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, &bytes).unwrap();
        let on_disk = FileSection::open_external(&path).unwrap();
        assert_eq!(
            section.digest().unwrap().sha256,
            on_disk.digest().unwrap().sha256
        );
        let mut out = Vec::new();
        let start = STREAM_CHUNK_BYTES as u64 - 5;
        section
            .reader(start, 20)
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, bytes[start as usize..start as usize + 20]);
        assert!(section.reader(bytes.len() as u64, 1).is_err());
        section.verify_unchanged().unwrap();
        drop(section);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn memory_over_the_limit_is_the_limit_error() {
        let budget = RequestMemoryBudget::new(STREAM_CHUNK_BYTES);
        let mut file = MemoryFile::new(&budget).unwrap();
        let err = file
            .write_all(&vec![1; STREAM_CHUNK_BYTES + 1])
            .unwrap_err();
        assert!(matches!(
            super::super::design_from_io(err),
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ));
    }
}
