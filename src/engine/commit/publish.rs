use std::ffi::CString;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, renameat, statat, unlinkat};
use rustix::io::{Errno, retry_on_intr};

use crate::error::DesignResult;

use super::unix_ops::{
    file_mode, fsync_fd, io_err, list_dir_cstrings, list_dir_names_sorted,
    open_dir_components_if_exists, open_or_create_dir_components, open_or_create_subdir,
    open_regular_file_at, open_subdir_if_exists, path_outside, remove_entry_recursive_cstr,
    rename_exchange, rename_noreplace, sanitize_target_path, sha256_hex,
    stream_copy_fd_with_sha256, stream_sha256_at, stream_sha256_at_if_exists,
};
use super::{
    AKORT_DIR, AtomicRenameError, CONFLICT_TMP_PREFIX, CONFLICTS_DIR, CONFLICTS_DIR_NAME,
    CommitFailpoint, CommitHooks, DELETED_DIR_NAME, MAX_CONFLICT_LEAF_BYTES, Phase2Abort,
    Phase2Error, RESTORE_TMP_PREFIX, STAGED_DIR_NAME, StreamBuffer, TX_ACTIVE_DIR, TxDirs,
    TxManager, TxManifest, TxManifestOp, TxOpKind, TxStepError,
};

static TMP_NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn remove_retired_tx_dir(
    retired_fd: BorrowedFd<'_>,
    tx_id: &str,
    hooks: &CommitHooks,
) -> Result<(), TxStepError> {
    let tx_cstr = CString::new(tx_id).map_err(|_| path_outside(tx_id, "contains NUL byte"))?;
    let st = match statat(retired_fd, tx_cstr.as_c_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Ok(()),
        Err(err) => return Err(TxStepError::Other(io_err(err))),
    };
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
        match retry_on_intr(|| unlinkat(retired_fd, tx_cstr.as_c_str(), AtFlags::empty())) {
            Ok(()) | Err(Errno::NOENT) => return Ok(()),
            Err(err) => return Err(TxStepError::Other(io_err(err))),
        }
    }
    let tx_dir_fd = match retry_on_intr(|| {
        openat(
            retired_fd,
            tx_cstr.as_c_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    }) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(()),
        Err(err) => return Err(TxStepError::Other(io_err(err))),
    };
    let mut children = list_dir_cstrings(tx_dir_fd.as_fd())?;
    children.sort();
    if children.is_empty() {
        hooks.check_failpoint(CommitFailpoint::MidRetiredCleanup)?;
    } else {
        for (idx, child) in children.iter().enumerate() {
            remove_entry_recursive_cstr(tx_dir_fd.as_fd(), child.as_c_str())?;
            if idx == 0 {
                fsync_fd(tx_dir_fd.as_fd())?;
                hooks.check_failpoint(CommitFailpoint::MidRetiredCleanup)?;
            }
        }
    }
    drop(tx_dir_fd);
    match retry_on_intr(|| unlinkat(retired_fd, tx_cstr.as_c_str(), AtFlags::REMOVEDIR)) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(err) => Err(TxStepError::Other(io_err(err))),
    }
}

pub(super) fn retire_and_cleanup_tx(
    tx_dirs: &TxDirs,
    tx_id: &str,
    hooks: &CommitHooks,
) -> Result<(), TxStepError> {
    retry_on_intr(|| {
        renameat(
            tx_dirs.active.as_fd(),
            tx_id,
            tx_dirs.retired.as_fd(),
            tx_id,
        )
    })
    .map_err(io_err)?;
    fsync_fd(tx_dirs.active.as_fd())?;
    fsync_fd(tx_dirs.retired.as_fd())?;

    remove_retired_tx_dir(tx_dirs.retired.as_fd(), tx_id, hooks)?;
    fsync_fd(tx_dirs.retired.as_fd())?;
    Ok(())
}

fn utf8_prefix_at_most(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub(super) fn conflict_archive_target(
    tx_id: &str,
    rel_path: &str,
    parents: &[&str],
    leaf: &str,
    sha12: &str,
) -> (String, String, Option<String>) {
    if leaf.len().saturating_add(1).saturating_add(sha12.len()) <= MAX_CONFLICT_LEAF_BYTES {
        return (
            format!("{leaf}.{sha12}"),
            format!("{CONFLICTS_DIR}/{tx_id}/{rel_path}.{sha12}"),
            None,
        );
    }
    let rel_hash = sha256_hex(rel_path.as_bytes());
    let rel_hash12 = &rel_hash[..12];
    let max_prefix = MAX_CONFLICT_LEAF_BYTES.saturating_sub(1 + rel_hash12.len() + 1 + sha12.len());
    let prefix = utf8_prefix_at_most(leaf, max_prefix);
    let final_name = format!("{prefix}.{rel_hash12}.{sha12}");
    let conflict_rel_path = if parents.is_empty() {
        format!("{CONFLICTS_DIR}/{tx_id}/{final_name}")
    } else {
        format!("{CONFLICTS_DIR}/{tx_id}/{}/{final_name}", parents.join("/"))
    };
    let manifest_name = format!("manifest-{rel_hash12}-{sha12}.json");
    (final_name, conflict_rel_path, Some(manifest_name))
}

pub(super) fn create_conflict_tmp(dir_fd: BorrowedFd<'_>) -> DesignResult<(String, OwnedFd)> {
    let pid = std::process::id();
    loop {
        let seq = TMP_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("{CONFLICT_TMP_PREFIX}{pid}.{seq}");
        match retry_on_intr(|| {
            openat(
                dir_fd,
                candidate.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                file_mode(),
            )
        }) {
            Ok(fd) => return Ok((candidate, fd)),
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(io_err(err)),
        }
    }
}

fn is_conflict_tmp_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(CONFLICT_TMP_PREFIX) else {
        return false;
    };
    let Some((pid_part, nonce_part)) = rest.split_once('.') else {
        return false;
    };
    !pid_part.is_empty()
        && !nonce_part.is_empty()
        && pid_part.bytes().all(|b| b.is_ascii_digit())
        && nonce_part.bytes().all(|b| b.is_ascii_digit())
}

fn sweep_conflict_tmps_in_dir(dir_fd: BorrowedFd<'_>) -> DesignResult<usize> {
    let entries = list_dir_cstrings(dir_fd)?;
    let mut swept = 0usize;
    let mut removed_here = false;
    for entry in &entries {
        let name = entry.as_c_str();
        let st = match statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) => continue,
            Err(err) => return Err(io_err(err)),
        };
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Directory => {
                match retry_on_intr(|| {
                    openat(
                        dir_fd,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                }) {
                    Ok(sub_fd) => {
                        swept = swept.saturating_add(sweep_conflict_tmps_in_dir(sub_fd.as_fd())?);
                    }
                    Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {}
                    Err(err) => return Err(io_err(err)),
                }
            }
            FileType::RegularFile if name.to_str().is_ok_and(is_conflict_tmp_name) => {
                match retry_on_intr(|| unlinkat(dir_fd, name, AtFlags::empty())) {
                    Ok(()) => {
                        swept = swept.saturating_add(1);
                        removed_here = true;
                    }
                    Err(Errno::NOENT) => {}
                    Err(err) => return Err(io_err(err)),
                }
            }
            _ => {}
        }
    }
    if removed_here {
        fsync_fd(dir_fd)?;
    }
    Ok(swept)
}

pub(super) fn is_classified_hash(op: &TxManifestOp, sha256: &str) -> bool {
    op.pre_sha256.as_deref() == Some(sha256) || op.post_sha256.as_deref() == Some(sha256)
}

pub(super) fn parse_decimal_usize(name: &str) -> Option<usize> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse::<usize>().ok()
}

pub(super) fn parse_rollback_slot(name: &str) -> Option<(usize, u64)> {
    let (idx_str, attempt_str) = name.split_once('.')?;
    if idx_str.is_empty()
        || attempt_str.is_empty()
        || !idx_str.bytes().all(|b| b.is_ascii_digit())
        || !attempt_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let idx = idx_str.parse::<usize>().ok()?;
    let attempt = attempt_str.parse::<u64>().ok()?;
    Some((idx, attempt))
}

pub(super) fn max_rollback_attempt(
    rollback_fd: BorrowedFd<'_>,
    op_idx: usize,
) -> DesignResult<u64> {
    let mut max_attempt = 0u64;
    for name in list_dir_names_sorted(rollback_fd)? {
        if let Some((idx, attempt)) = parse_rollback_slot(&name)
            && idx == op_idx
            && attempt > max_attempt
        {
            max_attempt = attempt;
        }
    }
    Ok(max_attempt)
}

pub(super) fn write_restore_tmp_from_fd(
    src_dir: BorrowedFd<'_>,
    src_name: &str,
    display_path: &str,
    rollback_fd: BorrowedFd<'_>,
    op_idx: usize,
    hooks: &CommitHooks,
    buf: &mut StreamBuffer,
) -> Result<(String, String), TxStepError> {
    let (src_fd, _src_st) = open_regular_file_at(src_dir, src_name, display_path)?;
    let pid = std::process::id();
    let (tmp_name, tmp_fd) = loop {
        let seq = TMP_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("{RESTORE_TMP_PREFIX}{op_idx}.{pid}.{seq}");
        match retry_on_intr(|| {
            openat(
                rollback_fd,
                candidate.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                file_mode(),
            )
        }) {
            Ok(fd) => break (candidate, fd),
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(TxStepError::Other(io_err(err))),
        }
    };
    let mut dst_file = std::fs::File::from(tmp_fd);
    match stream_copy_fd_with_sha256(
        src_fd,
        &mut dst_file,
        Some(CommitFailpoint::MidRollbackRestoreCopy(op_idx)),
        hooks,
        buf,
    ) {
        Ok(sha) => {
            drop(dst_file);
            Ok((tmp_name, sha))
        }
        Err(TxStepError::Failpoint(fp)) => {
            drop(dst_file);
            Err(TxStepError::Failpoint(fp))
        }
        Err(other) => {
            drop(dst_file);
            let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
            Err(other)
        }
    }
}

pub(super) fn publish_restore_tmp_to_slot(
    rollback_fd: BorrowedFd<'_>,
    op_idx: usize,
    tmp_name: &str,
) -> DesignResult<String> {
    let mut attempt = max_rollback_attempt(rollback_fd, op_idx)?.saturating_add(1);
    loop {
        let slot_name = format!("{op_idx}.{attempt}");
        match rename_noreplace(rollback_fd, tmp_name, rollback_fd, &slot_name) {
            Ok(()) => {
                fsync_fd(rollback_fd)?;
                return Ok(slot_name);
            }
            Err(AtomicRenameError::Exists) => {
                attempt = attempt.saturating_add(1);
            }
            Err(err) => {
                let _ = unlinkat(rollback_fd, tmp_name, AtFlags::empty());
                return Err(err.into_design_error());
            }
        }
    }
}

pub(super) fn push_unique_conflict(conflicts: &mut Vec<String>, path: String) {
    if !conflicts.contains(&path) {
        conflicts.push(path);
    }
}

impl TxManager {
    pub(super) fn stream_live_file_sha256_if_exists(
        &self,
        rel_path: &str,
        buf: &mut StreamBuffer,
    ) -> DesignResult<Option<String>> {
        let parts = sanitize_target_path(rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let Some(parent_handle) =
            open_dir_components_if_exists(self.root_fd.as_fd(), rel_path, parents)?
        else {
            return Ok(None);
        };
        stream_sha256_at_if_exists(parent_handle.as_fd(), leaf, rel_path, buf)
    }

    pub(super) fn sweep_conflict_tmps(&self) -> DesignResult<usize> {
        let Some(akort_fd) = open_subdir_if_exists(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?
        else {
            return Ok(0);
        };
        let Some(conflicts_fd) =
            open_subdir_if_exists(akort_fd.as_fd(), CONFLICTS_DIR_NAME, CONFLICTS_DIR)?
        else {
            return Ok(0);
        };
        sweep_conflict_tmps_in_dir(conflicts_fd.as_fd())
    }

    pub(super) fn run_phase2(
        &self,
        tx_dirs: &TxDirs,
        manifest: &TxManifest,
        hooks: &CommitHooks,
        buf: &mut StreamBuffer,
    ) -> Result<(), Phase2Error> {
        let tx_fd = open_subdir_if_exists(tx_dirs.active.as_fd(), &manifest.tx_id, TX_ACTIVE_DIR)
            .map_err(TxStepError::from)?
            .ok_or_else(|| {
                Phase2Error::Abort(Phase2Abort::Conflict(format!(
                    "active transaction directory missing: {}",
                    manifest.tx_id
                )))
            })?;
        let staged_fd = open_subdir_if_exists(tx_fd.as_fd(), STAGED_DIR_NAME, TX_ACTIVE_DIR)
            .map_err(TxStepError::from)?
            .ok_or_else(|| {
                Phase2Error::Abort(Phase2Abort::Conflict(
                    "active transaction missing staged/ directory".to_string(),
                ))
            })?;
        let deleted_fd = open_or_create_subdir(tx_fd.as_fd(), DELETED_DIR_NAME, TX_ACTIVE_DIR)
            .map_err(TxStepError::from)?;

        for op in &manifest.ops {
            hooks.notify_before_publish(op.idx, &op.rel_path);
            let idx_name = op.idx.to_string();
            let parts = sanitize_target_path(&op.rel_path).map_err(TxStepError::from)?;
            let (&leaf, parents) = parts
                .split_last()
                .ok_or_else(|| TxStepError::from(path_outside(&op.rel_path, "empty path")))?;

            match op.kind {
                TxOpKind::WriteNew => {
                    let target_dir =
                        open_or_create_dir_components(self.root_fd.as_fd(), &op.rel_path, parents)
                            .map_err(TxStepError::from)?;
                    match rename_noreplace(staged_fd.as_fd(), &idx_name, target_dir.as_fd(), leaf) {
                        Ok(()) => {
                            fsync_fd(staged_fd.as_fd()).map_err(TxStepError::from)?;
                            fsync_fd(target_dir.as_fd()).map_err(TxStepError::from)?;
                            hooks.check_failpoint(CommitFailpoint::AfterPublishNew(op.idx))?;
                        }
                        Err(AtomicRenameError::Exists) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} already exists during WriteNew",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::UnsupportedAtomics(msg)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::UnsupportedAtomics(msg)));
                        }
                        Err(AtomicRenameError::NoEnt) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "staged file missing for WriteNew {}",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::Io(err)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Io(err)));
                        }
                    }
                }
                TxOpKind::WriteExisting => {
                    let Some(target_dir) =
                        open_dir_components_if_exists(self.root_fd.as_fd(), &op.rel_path, parents)
                            .map_err(TxStepError::from)?
                    else {
                        return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                            "parent directory missing for WriteExisting {}",
                            op.rel_path
                        ))));
                    };
                    match statat(target_dir.as_fd(), leaf, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} is not a regular file",
                                op.rel_path
                            ))));
                        }
                        Ok(_) => {}
                        Err(Errno::NOENT) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} vanished before WriteExisting",
                                op.rel_path
                            ))));
                        }
                        Err(err) => return Err(Phase2Error::Abort(Phase2Abort::Io(err))),
                    }
                    match rename_exchange(staged_fd.as_fd(), &idx_name, target_dir.as_fd(), leaf) {
                        Ok(()) => {
                            fsync_fd(staged_fd.as_fd()).map_err(TxStepError::from)?;
                            fsync_fd(target_dir.as_fd()).map_err(TxStepError::from)?;
                            hooks.check_failpoint(CommitFailpoint::AfterPublishExchange(op.idx))?;
                            let displaced_sha256 =
                                stream_sha256_at(staged_fd.as_fd(), &idx_name, &op.rel_path, buf)
                                    .map_err(TxStepError::from)?;
                            if op.pre_sha256.as_deref() != Some(displaced_sha256.as_str()) {
                                return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                    "concurrent external edit detected during WriteExisting on {}",
                                    op.rel_path
                                ))));
                            }
                        }
                        Err(AtomicRenameError::NoEnt) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} vanished during WriteExisting",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::UnsupportedAtomics(msg)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::UnsupportedAtomics(msg)));
                        }
                        Err(AtomicRenameError::Exists) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "unexpected EEXIST during WriteExisting on {}",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::Io(err)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Io(err)));
                        }
                    }
                }
                TxOpKind::Delete => {
                    let Some(target_dir) =
                        open_dir_components_if_exists(self.root_fd.as_fd(), &op.rel_path, parents)
                            .map_err(TxStepError::from)?
                    else {
                        return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                            "parent directory missing for Delete {}",
                            op.rel_path
                        ))));
                    };
                    match statat(target_dir.as_fd(), leaf, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} is not a regular file",
                                op.rel_path
                            ))));
                        }
                        Ok(_) => {}
                        Err(Errno::NOENT) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} vanished before Delete",
                                op.rel_path
                            ))));
                        }
                        Err(err) => return Err(Phase2Error::Abort(Phase2Abort::Io(err))),
                    }
                    match rename_noreplace(target_dir.as_fd(), leaf, deleted_fd.as_fd(), &idx_name)
                    {
                        Ok(()) => {
                            fsync_fd(target_dir.as_fd()).map_err(TxStepError::from)?;
                            fsync_fd(deleted_fd.as_fd()).map_err(TxStepError::from)?;
                            hooks.check_failpoint(CommitFailpoint::AfterDeleteArchive(op.idx))?;
                            let archived_sha256 =
                                stream_sha256_at(deleted_fd.as_fd(), &idx_name, &op.rel_path, buf)
                                    .map_err(TxStepError::from)?;
                            if op.pre_sha256.as_deref() != Some(archived_sha256.as_str()) {
                                return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                    "concurrent external edit detected during Delete on {}",
                                    op.rel_path
                                ))));
                            }
                        }
                        Err(AtomicRenameError::NoEnt) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "target {} vanished during Delete",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::UnsupportedAtomics(msg)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::UnsupportedAtomics(msg)));
                        }
                        Err(AtomicRenameError::Exists) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Conflict(format!(
                                "delete archive slot already exists for {}",
                                op.rel_path
                            ))));
                        }
                        Err(AtomicRenameError::Io(err)) => {
                            return Err(Phase2Error::Abort(Phase2Abort::Io(err)));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn restore_from_fd_noreplace(
        &self,
        op: &TxManifestOp,
        src_dir: BorrowedFd<'_>,
        src_name: &str,
        rollback_fd: BorrowedFd<'_>,
        hooks: &CommitHooks,
        buf: &mut StreamBuffer,
    ) -> Result<(), TxStepError> {
        let parts = sanitize_target_path(&op.rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(&op.rel_path, "empty relative path"))?;
        let (tmp_name, _sha) = write_restore_tmp_from_fd(
            src_dir,
            src_name,
            &op.rel_path,
            rollback_fd,
            op.idx,
            hooks,
            buf,
        )?;
        let target_dir =
            match open_or_create_dir_components(self.root_fd.as_fd(), &op.rel_path, parents) {
                Ok(dir) => dir,
                Err(err) => {
                    let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                    return Err(TxStepError::Other(err));
                }
            };
        match rename_noreplace(rollback_fd, &tmp_name, target_dir.as_fd(), leaf) {
            Ok(()) => {
                fsync_fd(target_dir.as_fd())?;
                fsync_fd(rollback_fd)?;
                Ok(())
            }
            Err(AtomicRenameError::Exists) => {
                let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                fsync_fd(rollback_fd)?;
                Ok(())
            }
            Err(err) => {
                let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                Err(TxStepError::Other(err.into_design_error()))
            }
        }
    }
}
