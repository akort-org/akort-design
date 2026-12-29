//! Listing and removing files of the design cache.

use crate::error::{DesignError, DesignResult};

use super::JailedFs;

#[cfg(unix)]
use rustix::fs::{AtFlags, Dir, FileType};
#[cfg(unix)]
use rustix::io::{Errno, retry_on_intr};

#[cfg(unix)]
use super::{map_leaf_open_err, path_outside, sanitize_rel_path, validated_file_size};

#[cfg(unix)]
const DESIGN_CACHE_COMPONENTS: [&str; 2] = [".akort", "design-cache"];

impl JailedFs {
    /// Lists direct regular files inside `dir` without the project file-count cap, returning `(rel_path, len, mtime_nanos)`.
    #[cfg(unix)]
    pub(crate) fn cache_files(&self, dir: &str) -> DesignResult<Vec<(String, u64, i128)>> {
        let components = sanitize_rel_path(dir, true)?;
        let dir_handle = self.open_dir_components(dir, &components)?;
        let dir_iter =
            Dir::read_from(dir_handle.as_fd()).map_err(|err| DesignError::Io(err.into()))?;
        let prefix = components.join("/");
        let mut files = Vec::new();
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
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                continue;
            }
            let Ok(name) = raw_name.to_str() else {
                continue;
            };
            let rel_path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let len = validated_file_size(&rel_path, &st)?;
            let mtime_nanos =
                i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec);
            files.push((rel_path, len, mtime_nanos));
        }
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(files)
    }

    /// Lists direct regular files inside `dir`; unavailable on non-Unix platforms.
    #[cfg(not(unix))]
    pub(crate) fn cache_files(&self, _dir: &str) -> DesignResult<Vec<(String, u64, i128)>> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    /// Removes a regular file strictly below `.akort/design-cache/`; returns `Ok(false)` if already absent.
    #[cfg(unix)]
    pub(crate) fn remove_cache_file(&self, rel_path: &str) -> DesignResult<bool> {
        let components = sanitize_rel_path(rel_path, false)?;
        if components.len() < 3 || components[..2] != DESIGN_CACHE_COMPONENTS {
            return Err(path_outside(
                rel_path,
                "cache file removal is restricted to .akort/design-cache/",
            ));
        }
        let (leaf, parents) = components
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let dir = match self.open_dir_components(rel_path, parents) {
            Ok(dir) => dir,
            Err(DesignError::NotFound(_)) => return Ok(false),
            Err(err) => return Err(err),
        };
        match rustix::fs::statat(dir.as_fd(), *leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                return Err(path_outside(
                    rel_path,
                    "cannot remove non-regular file or symlink from cache",
                ));
            }
            Ok(_) => {}
            Err(Errno::NOENT) => return Ok(false),
            Err(err) => return Err(map_leaf_open_err(err, rel_path)),
        }
        match retry_on_intr(|| rustix::fs::unlinkat(dir.as_fd(), *leaf, AtFlags::empty())) {
            Ok(()) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(err) => Err(DesignError::Io(err.into())),
        }
    }

    /// Removes a regular file strictly below `.akort/design-cache/`; unavailable on non-Unix platforms.
    #[cfg(not(unix))]
    pub(crate) fn remove_cache_file(&self, _rel_path: &str) -> DesignResult<bool> {
        Err(DesignError::UnsupportedPlatformJail)
    }
}

#[cfg(all(test, unix))]
#[path = "cache_files_tests.rs"]
mod tests;
