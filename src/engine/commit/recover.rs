use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};

use rustix::fs::{AtFlags, FileType, statat, unlinkat};
use rustix::io::Errno;
use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::limits::{DesignLimits, HARD_MAX_PROJECT_TOTAL_BYTES};

use super::publish::{
    conflict_archive_target, create_conflict_tmp, is_classified_hash, max_rollback_attempt,
    parse_decimal_usize, parse_rollback_slot, publish_restore_tmp_to_slot, push_unique_conflict,
    retire_and_cleanup_tx, write_restore_tmp_from_fd,
};
use super::unix_ops::{
    fsync_dir_chain, fsync_fd, io_err, list_dir_names_sorted, open_dir_components_if_exists,
    open_or_create_dir_chain, open_or_create_dir_components, open_or_create_subdir,
    open_regular_file_at, open_subdir_if_exists, path_outside, read_regular_file_at_with_limit,
    rename_exchange, rename_noreplace, sanitize_target_path, stream_copy_fd_with_sha256,
    stream_sha256_at, stream_sha256_at_if_exists,
};
use super::{
    AKORT_DIR, ActiveTxHandle, AtomicRenameError, BACKUPS_DIR_NAME, CONFLICTS_DIR,
    CONFLICTS_DIR_NAME, CommitFailpoint, CommitHooks, DELETED_DIR_NAME, MANIFEST_FILE_NAME,
    ROLLBACK_DIR_NAME, STAGED_DIR_NAME, TX_ACTIVE_DIR, TxDirs, TxManager, TxManifest, TxManifestOp,
    TxOpKind, TxStepError,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ConflictArchiveManifest<'a> {
    original_rel_path: &'a str,
    archived_rel_path: &'a str,
    sha256: &'a str,
}

fn write_conflict_manifest_atomically(
    tx_conflicts_fd: BorrowedFd<'_>,
    tx_id: &str,
    manifest_name: &str,
    original_rel_path: &str,
    archived_rel_path: &str,
    sha256: &str,
) -> DesignResult<()> {
    let manifest_rel_path = format!("{CONFLICTS_DIR}/{tx_id}/{manifest_name}");
    let manifest = ConflictArchiveManifest {
        original_rel_path,
        archived_rel_path,
        sha256,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(|err| {
        DesignError::Internal(format!("failed to serialize conflict manifest: {err}"))
    })?;
    let max_bytes = HARD_MAX_PROJECT_TOTAL_BYTES as u64;

    match read_regular_file_at_with_limit(
        tx_conflicts_fd,
        manifest_name,
        &manifest_rel_path,
        max_bytes,
    ) {
        Ok(existing) => {
            if existing != bytes {
                return Err(DesignError::Internal(format!(
                    "existing conflict manifest {manifest_rel_path} does not match expected entry"
                )));
            }
            fsync_fd(tx_conflicts_fd)?;
            return Ok(());
        }
        Err(DesignError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }

    let (tmp_name, tmp_fd) = create_conflict_tmp(tx_conflicts_fd)?;
    let mut tmp_file = std::fs::File::from(tmp_fd);
    if let Err(err) = tmp_file
        .write_all(&bytes)
        .and_then(|()| tmp_file.sync_all())
    {
        drop(tmp_file);
        let _ = unlinkat(tx_conflicts_fd, tmp_name.as_str(), AtFlags::empty());
        return Err(DesignError::Io(err));
    }
    drop(tmp_file);

    match rename_noreplace(tx_conflicts_fd, &tmp_name, tx_conflicts_fd, manifest_name) {
        Ok(()) => {
            fsync_fd(tx_conflicts_fd)?;
            Ok(())
        }
        Err(AtomicRenameError::Exists) => {
            let _ = unlinkat(tx_conflicts_fd, tmp_name.as_str(), AtFlags::empty());
            let existing = read_regular_file_at_with_limit(
                tx_conflicts_fd,
                manifest_name,
                &manifest_rel_path,
                max_bytes,
            )?;
            if existing != bytes {
                fsync_fd(tx_conflicts_fd)?;
                return Err(DesignError::Internal(format!(
                    "conflict manifest {manifest_rel_path} mismatch after EEXIST"
                )));
            }
            fsync_fd(tx_conflicts_fd)?;
            Ok(())
        }
        Err(other) => {
            let _ = unlinkat(tx_conflicts_fd, tmp_name.as_str(), AtFlags::empty());
            Err(other.into_design_error())
        }
    }
}

impl TxManager {
    fn archive_conflict_atomically(
        &self,
        tx_id: &str,
        rel_path: &str,
        src_dir: BorrowedFd<'_>,
        src_name: &str,
        expected_sha256: &str,
        hooks: &CommitHooks,
    ) -> Result<String, TxStepError> {
        let parts = sanitize_target_path(rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let sha12 = expected_sha256.get(..12).ok_or_else(|| {
            DesignError::Internal("invalid sha256 digest length for conflict archive".to_string())
        })?;
        let (final_name, conflict_rel_path, manifest_name) =
            conflict_archive_target(tx_id, rel_path, parents, leaf, sha12);

        let akort_fd = open_or_create_subdir(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?;
        let conflicts_fd =
            open_or_create_subdir(akort_fd.as_fd(), CONFLICTS_DIR_NAME, CONFLICTS_DIR)?;
        let tx_conflicts_fd = open_or_create_subdir(conflicts_fd.as_fd(), tx_id, CONFLICTS_DIR)?;
        let conflict_chain =
            open_or_create_dir_chain(tx_conflicts_fd.as_fd(), &conflict_rel_path, parents)?;
        let conflict_parent_fd = conflict_chain
            .last()
            .map_or(tx_conflicts_fd.as_fd(), AsFd::as_fd);

        let existing_sha =
            stream_sha256_at_if_exists(conflict_parent_fd, &final_name, &conflict_rel_path)?;
        if let Some(existing_sha) = existing_sha {
            if existing_sha != expected_sha256 {
                return Err(TxStepError::Other(DesignError::Internal(format!(
                    "existing conflict archive {conflict_rel_path} failed sha256 verification"
                ))));
            }
        } else {
            let (src_fd, _src_st) = open_regular_file_at(src_dir, src_name, rel_path)?;
            let (tmp_name, tmp_fd) = create_conflict_tmp(conflict_parent_fd)?;

            let mut dst_file = std::fs::File::from(tmp_fd);
            let copied_sha = match stream_copy_fd_with_sha256(
                src_fd,
                &mut dst_file,
                Some(CommitFailpoint::MidConflictTmpWrite),
                hooks,
            ) {
                Ok(sha) => {
                    drop(dst_file);
                    sha
                }
                Err(TxStepError::Failpoint(fp)) => {
                    drop(dst_file);
                    return Err(TxStepError::Failpoint(fp));
                }
                Err(other) => {
                    drop(dst_file);
                    let _ = unlinkat(conflict_parent_fd, tmp_name.as_str(), AtFlags::empty());
                    return Err(other);
                }
            };
            if copied_sha != expected_sha256 {
                let _ = unlinkat(conflict_parent_fd, tmp_name.as_str(), AtFlags::empty());
                return Err(TxStepError::Other(DesignError::Internal(format!(
                    "streamed conflict copy for {conflict_rel_path} changed during archiving"
                ))));
            }

            match rename_noreplace(
                conflict_parent_fd,
                &tmp_name,
                conflict_parent_fd,
                &final_name,
            ) {
                Ok(()) => {}
                Err(AtomicRenameError::Exists) => {
                    let existing_sha =
                        stream_sha256_at(conflict_parent_fd, &final_name, &conflict_rel_path)?;
                    let _ = unlinkat(conflict_parent_fd, tmp_name.as_str(), AtFlags::empty());
                    if existing_sha != expected_sha256 {
                        fsync_fd(conflict_parent_fd)?;
                        return Err(TxStepError::Other(DesignError::Internal(format!(
                            "conflict archive {conflict_rel_path} failed sha256 verification after EEXIST"
                        ))));
                    }
                }
                Err(other) => {
                    let _ = unlinkat(conflict_parent_fd, tmp_name.as_str(), AtFlags::empty());
                    return Err(TxStepError::Other(other.into_design_error()));
                }
            }
        }

        fsync_dir_chain(tx_conflicts_fd.as_fd(), &conflict_chain)?;
        if let Some(manifest_name) = manifest_name.as_deref() {
            write_conflict_manifest_atomically(
                tx_conflicts_fd.as_fd(),
                tx_id,
                manifest_name,
                rel_path,
                &conflict_rel_path,
                expected_sha256,
            )?;
        }
        fsync_fd(conflicts_fd.as_fd())?;
        Ok(conflict_rel_path)
    }

    fn reconcile_capture_slots(
        &self,
        tx_id: &str,
        op_map: &BTreeMap<usize, &TxManifestOp>,
        active: &ActiveTxHandle,
        hooks: &CommitHooks,
        conflicts_archived: &mut Vec<String>,
    ) -> Result<(), TxStepError> {
        for name in list_dir_names_sorted(active.staged.as_fd())? {
            let Some(idx) = parse_decimal_usize(&name) else {
                continue;
            };
            let Some(op) = op_map.get(&idx) else {
                continue;
            };
            let sha = stream_sha256_at(active.staged.as_fd(), &name, &op.rel_path)?;
            if !is_classified_hash(op, &sha) {
                let path = self.archive_conflict_atomically(
                    tx_id,
                    &op.rel_path,
                    active.staged.as_fd(),
                    &name,
                    &sha,
                    hooks,
                )?;
                push_unique_conflict(conflicts_archived, path);
            }
        }

        for name in list_dir_names_sorted(active.deleted.as_fd())? {
            let Some(idx) = parse_decimal_usize(&name) else {
                continue;
            };
            let Some(op) = op_map.get(&idx) else {
                continue;
            };
            let sha = stream_sha256_at(active.deleted.as_fd(), &name, &op.rel_path)?;
            if !is_classified_hash(op, &sha) {
                let path = self.archive_conflict_atomically(
                    tx_id,
                    &op.rel_path,
                    active.deleted.as_fd(),
                    &name,
                    &sha,
                    hooks,
                )?;
                push_unique_conflict(conflicts_archived, path);
            }
        }

        for name in list_dir_names_sorted(active.rollback.as_fd())? {
            let Some((idx, _attempt)) = parse_rollback_slot(&name) else {
                continue;
            };
            let Some(op) = op_map.get(&idx) else {
                continue;
            };
            let sha = stream_sha256_at(active.rollback.as_fd(), &name, &op.rel_path)?;
            if !is_classified_hash(op, &sha) {
                let path = self.archive_conflict_atomically(
                    tx_id,
                    &op.rel_path,
                    active.rollback.as_fd(),
                    &name,
                    &sha,
                    hooks,
                )?;
                push_unique_conflict(conflicts_archived, path);
            }
        }

        Ok(())
    }

    fn rollback_write_existing(
        &self,
        tx_id: &str,
        op: &TxManifestOp,
        active: &ActiveTxHandle,
        hooks: &CommitHooks,
        conflicts_archived: &mut Vec<String>,
    ) -> Result<(), TxStepError> {
        let idx_name = op.idx.to_string();
        let pre_sha256 = op.pre_sha256.as_deref().ok_or_else(|| {
            DesignError::Internal(format!("WriteExisting op {} missing pre_sha256", op.idx))
        })?;
        let post_sha256 = op.post_sha256.as_deref().ok_or_else(|| {
            DesignError::Internal(format!("WriteExisting op {} missing post_sha256", op.idx))
        })?;

        if let Some(staged_sha) =
            stream_sha256_at_if_exists(active.staged.as_fd(), &idx_name, &op.rel_path)?
            && staged_sha == post_sha256
        {
            return Ok(());
        }

        if let Some(live_sha) = self.stream_live_file_sha256_if_exists(&op.rel_path)?
            && live_sha == pre_sha256
        {
            return Ok(());
        }

        hooks.notify_before_rollback(op.idx, &op.rel_path);

        let rollback_fd = active.rollback.as_fd();
        let (tmp_name, backup_sha) = write_restore_tmp_from_fd(
            active.backups.as_fd(),
            &idx_name,
            &op.rel_path,
            rollback_fd,
            op.idx,
            hooks,
        )?;
        if backup_sha != pre_sha256 {
            let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
            return Err(TxStepError::Other(DesignError::Internal(format!(
                "backup for WriteExisting op {} failed sha256 verification",
                op.idx
            ))));
        }

        let parts = sanitize_target_path(&op.rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(&op.rel_path, "empty relative path"))?;
        let target_dir =
            match open_or_create_dir_components(self.root_fd.as_fd(), &op.rel_path, parents) {
                Ok(dir) => dir,
                Err(err) => {
                    let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                    return Err(TxStepError::Other(err));
                }
            };

        match statat(target_dir.as_fd(), leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                return Err(TxStepError::Other(path_outside(
                    &op.rel_path,
                    "cannot rollback onto non-regular file or symlink",
                )));
            }
            Ok(_) | Err(Errno::NOENT) => {}
            Err(err) => {
                let _ = unlinkat(rollback_fd, tmp_name.as_str(), AtFlags::empty());
                return Err(TxStepError::Other(io_err(err)));
            }
        }

        let slot_name = publish_restore_tmp_to_slot(rollback_fd, op.idx, &tmp_name)?;

        match rename_exchange(rollback_fd, &slot_name, target_dir.as_fd(), leaf) {
            Ok(()) => {
                fsync_fd(rollback_fd)?;
                fsync_fd(target_dir.as_fd())?;
            }
            Err(AtomicRenameError::NoEnt) => {
                match rename_noreplace(rollback_fd, &slot_name, target_dir.as_fd(), leaf) {
                    Ok(()) => {
                        fsync_fd(rollback_fd)?;
                        fsync_fd(target_dir.as_fd())?;
                    }
                    Err(AtomicRenameError::Exists) => {
                        rename_exchange(rollback_fd, &slot_name, target_dir.as_fd(), leaf)
                            .map_err(|err| TxStepError::Other(err.into_design_error()))?;
                        fsync_fd(rollback_fd)?;
                        fsync_fd(target_dir.as_fd())?;
                    }
                    Err(err) => return Err(TxStepError::Other(err.into_design_error())),
                }
            }
            Err(err) => return Err(TxStepError::Other(err.into_design_error())),
        }

        hooks.check_failpoint(CommitFailpoint::AfterRollbackExchange(op.idx))?;

        if let Some(displaced_sha) =
            stream_sha256_at_if_exists(rollback_fd, &slot_name, &op.rel_path)?
            && !is_classified_hash(op, &displaced_sha)
        {
            let path = self.archive_conflict_atomically(
                tx_id,
                &op.rel_path,
                rollback_fd,
                &slot_name,
                &displaced_sha,
                hooks,
            )?;
            push_unique_conflict(conflicts_archived, path);
        }
        Ok(())
    }

    fn rollback_write_new(
        &self,
        tx_id: &str,
        op: &TxManifestOp,
        active: &ActiveTxHandle,
        hooks: &CommitHooks,
        conflicts_archived: &mut Vec<String>,
    ) -> Result<(), TxStepError> {
        let idx_name = op.idx.to_string();
        let post_sha256 = op.post_sha256.as_deref().ok_or_else(|| {
            DesignError::Internal(format!("WriteNew op {} missing post_sha256", op.idx))
        })?;

        match statat(
            active.staged.as_fd(),
            idx_name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(_) => return Ok(()),
            Err(Errno::NOENT) => {}
            Err(err) => return Err(TxStepError::Other(io_err(err))),
        }

        hooks.notify_before_rollback(op.idx, &op.rel_path);

        let rollback_fd = active.rollback.as_fd();
        let parts = sanitize_target_path(&op.rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(&op.rel_path, "empty relative path"))?;

        let mut captured_slot: Option<String> = None;
        if let Some(target_dir) =
            open_dir_components_if_exists(self.root_fd.as_fd(), &op.rel_path, parents)?
        {
            match statat(target_dir.as_fd(), leaf, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                    return Err(TxStepError::Other(path_outside(
                        &op.rel_path,
                        "cannot capture non-regular file or symlink during WriteNew rollback",
                    )));
                }
                Ok(_) => {
                    let mut attempt = max_rollback_attempt(rollback_fd, op.idx)?.saturating_add(1);
                    loop {
                        let slot_name = format!("{}.{attempt}", op.idx);
                        match rename_noreplace(target_dir.as_fd(), leaf, rollback_fd, &slot_name) {
                            Ok(()) => {
                                fsync_fd(target_dir.as_fd())?;
                                fsync_fd(rollback_fd)?;
                                captured_slot = Some(slot_name);
                                break;
                            }
                            Err(AtomicRenameError::Exists) => {
                                attempt = attempt.saturating_add(1);
                            }
                            Err(AtomicRenameError::NoEnt) => {
                                break;
                            }
                            Err(err) => return Err(TxStepError::Other(err.into_design_error())),
                        }
                    }
                }
                Err(Errno::NOENT) => {}
                Err(err) => return Err(TxStepError::Other(io_err(err))),
            }
        }

        if let Some(slot_name) = captured_slot {
            hooks.check_failpoint(CommitFailpoint::AfterRollbackWriteNewCapture(op.idx))?;
            let captured_sha = stream_sha256_at(rollback_fd, &slot_name, &op.rel_path)?;
            if captured_sha != post_sha256 {
                let path = self.archive_conflict_atomically(
                    tx_id,
                    &op.rel_path,
                    rollback_fd,
                    &slot_name,
                    &captured_sha,
                    hooks,
                )?;
                push_unique_conflict(conflicts_archived, path);
                self.restore_from_fd_noreplace(op, rollback_fd, &slot_name, rollback_fd, hooks)?;
            }
            return Ok(());
        }

        // Finding F1 recovery: target is absent after a crash post-capture, so scan rollback slots descending.
        let mut prior_slots: Vec<(u64, String)> = list_dir_names_sorted(rollback_fd)?
            .into_iter()
            .filter_map(|name| {
                let (idx, attempt) = parse_rollback_slot(&name)?;
                (idx == op.idx).then_some((attempt, name))
            })
            .collect();
        prior_slots.sort_by_key(|(attempt, _)| std::cmp::Reverse(*attempt));

        for (_attempt, slot_name) in prior_slots {
            let slot_sha = stream_sha256_at(rollback_fd, &slot_name, &op.rel_path)?;
            if slot_sha != post_sha256 {
                let path = self.archive_conflict_atomically(
                    tx_id,
                    &op.rel_path,
                    rollback_fd,
                    &slot_name,
                    &slot_sha,
                    hooks,
                )?;
                push_unique_conflict(conflicts_archived, path);
                self.restore_from_fd_noreplace(op, rollback_fd, &slot_name, rollback_fd, hooks)?;
                break;
            }
        }

        Ok(())
    }

    fn rollback_delete(
        &self,
        op: &TxManifestOp,
        active: &ActiveTxHandle,
        hooks: &CommitHooks,
    ) -> Result<(), TxStepError> {
        let idx_name = op.idx.to_string();
        match statat(
            active.deleted.as_fd(),
            idx_name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(st) if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile => {
                return Err(TxStepError::Other(path_outside(
                    &op.rel_path,
                    "deleted archive slot is not a regular file",
                )));
            }
            Ok(_) => {}
            Err(Errno::NOENT) => return Ok(()),
            Err(err) => return Err(TxStepError::Other(io_err(err))),
        }

        hooks.check_failpoint(CommitFailpoint::AfterDeleteConflictArchiveBeforeRestore(
            op.idx,
        ))?;
        hooks.notify_before_rollback(op.idx, &op.rel_path);

        self.restore_from_fd_noreplace(
            op,
            active.deleted.as_fd(),
            &idx_name,
            active.rollback.as_fd(),
            hooks,
        )
    }

    pub(super) fn reconcile_and_rollback_active_tx(
        &self,
        tx_dirs: &TxDirs,
        tx_id: &str,
        hooks: &CommitHooks,
        conflicts_archived: &mut Vec<String>,
    ) -> Result<(), TxStepError> {
        let tx_fd = open_subdir_if_exists(tx_dirs.active.as_fd(), tx_id, TX_ACTIVE_DIR)?
            .ok_or_else(|| {
                DesignError::Internal(format!("active transaction {tx_id} disappeared"))
            })?;
        let manifest_bytes = read_regular_file_at_with_limit(
            tx_fd.as_fd(),
            MANIFEST_FILE_NAME,
            TX_ACTIVE_DIR,
            DesignLimits::hard_max().max_project_total_bytes as u64,
        )?;
        let manifest: TxManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
            DesignError::Internal(format!(
                "corrupted manifest.json in active transaction {tx_id}: {err}"
            ))
        })?;

        let mut op_map = BTreeMap::new();
        for op in &manifest.ops {
            let _ = sanitize_target_path(&op.rel_path)?;
            if op_map.insert(op.idx, op).is_some() {
                return Err(TxStepError::Other(DesignError::Internal(format!(
                    "duplicate op index {} in active transaction {tx_id}",
                    op.idx
                ))));
            }
        }

        let active = ActiveTxHandle {
            staged: open_or_create_subdir(tx_fd.as_fd(), STAGED_DIR_NAME, TX_ACTIVE_DIR)?,
            backups: open_or_create_subdir(tx_fd.as_fd(), BACKUPS_DIR_NAME, TX_ACTIVE_DIR)?,
            deleted: open_or_create_subdir(tx_fd.as_fd(), DELETED_DIR_NAME, TX_ACTIVE_DIR)?,
            rollback: open_or_create_subdir(tx_fd.as_fd(), ROLLBACK_DIR_NAME, TX_ACTIVE_DIR)?,
        };

        // Pass 1: reconcile all existing capture slots before creating any new rollback slots.
        self.reconcile_capture_slots(tx_id, &op_map, &active, hooks, conflicts_archived)?;

        for op in manifest.ops.iter().rev() {
            match op.kind {
                TxOpKind::WriteExisting => {
                    self.rollback_write_existing(tx_id, op, &active, hooks, conflicts_archived)?;
                }
                TxOpKind::WriteNew => {
                    self.rollback_write_new(tx_id, op, &active, hooks, conflicts_archived)?;
                }
                TxOpKind::Delete => {
                    self.rollback_delete(op, &active, hooks)?;
                }
            }
        }

        // Pass 2: confirm every unclassified capture slot is verified in conflicts before retirement.
        self.reconcile_capture_slots(tx_id, &op_map, &active, hooks, conflicts_archived)?;

        drop(active);
        drop(tx_fd);

        retire_and_cleanup_tx(tx_dirs, tx_id, hooks)
    }
}
