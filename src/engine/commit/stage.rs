use std::collections::BTreeSet;
use std::io::Read;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, flock, fstat, openat, renameat, statat,
};
use rustix::io::{Errno, retry_on_intr};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{EditPlan, FilePrecondition};
use crate::limits::{
    DesignLimits, HARD_MAX_PROJECT_FILES, HARD_MAX_PROJECT_TOTAL_BYTES, HARD_MAX_SOURCE_BYTES,
};
use crate::linker::MANIFEST_FILE;

use super::unix_ops::{
    create_exclusive_subdir, file_mode, fsync_fd, io_err, list_dir_names_sorted, map_leaf_open_err,
    open_dir_components_if_exists, open_or_create_subdir, open_subdir_if_exists, path_outside,
    sanitize_target_path, sha256_hex, write_new_file_at,
};
use super::{
    ACTIVE_DIR_NAME, AKORT_DIR, BACKUPS_DIR_NAME, CommitFailpoint, CommitHooks, DELETED_DIR_NAME,
    LOCK_FILE_NAME, LOCK_FILE_REL, LiveFileSnapshot, LockGuard, MANIFEST_FILE_NAME, PreparedOp,
    PreparedPlan, RETIRED_DIR_NAME, ROLLBACK_DIR_NAME, STAGED_DIR_NAME, STAGING_DIR_NAME,
    STREAM_BUF_LEN, TX_ACTIVE_DIR, TX_DIR_NAME, TX_RETIRED_DIR, TX_STAGING_DIR, TxDirs, TxManager,
    TxManifest, TxManifestOp, TxOpKind, TxStepError,
};

static TX_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn generate_tx_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let seq = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("tx-{nanos:020}-{pid}-{seq:06}")
}

fn verify_existing_precondition(
    rel_path: &str,
    live: &FilePrecondition,
    mtime_secs: i64,
    mtime_nanos: u32,
    sha256: &str,
) -> DesignResult<()> {
    let expected = FilePrecondition::Existing {
        mtime_secs,
        mtime_nanos,
        sha256: sha256.to_ascii_lowercase(),
    };
    if *live != expected {
        return Err(DesignError::Merge(format!(
            "precondition mismatch for {rel_path}: expected {expected:?}, found {live:?}"
        )));
    }
    Ok(())
}

pub(super) fn stage_and_activate_tx(
    tx_dirs: &TxDirs,
    manifest: &TxManifest,
    prepared_ops: &[PreparedOp],
    hooks: &CommitHooks,
) -> Result<(), TxStepError> {
    let tx_id = manifest.tx_id.as_str();
    let tx_fd = create_exclusive_subdir(tx_dirs.staging.as_fd(), tx_id, TX_STAGING_DIR)?;
    let backups_fd = create_exclusive_subdir(tx_fd.as_fd(), BACKUPS_DIR_NAME, TX_STAGING_DIR)?;
    let staged_fd = create_exclusive_subdir(tx_fd.as_fd(), STAGED_DIR_NAME, TX_STAGING_DIR)?;
    let deleted_fd = create_exclusive_subdir(tx_fd.as_fd(), DELETED_DIR_NAME, TX_STAGING_DIR)?;
    let rollback_fd = create_exclusive_subdir(tx_fd.as_fd(), ROLLBACK_DIR_NAME, TX_STAGING_DIR)?;

    for (pos, item) in prepared_ops.iter().enumerate() {
        let idx_name = item.op.idx.to_string();
        if let Some(backup_bytes) = &item.backup_bytes {
            write_new_file_at(backups_fd.as_fd(), &idx_name, backup_bytes)?;
        }
        if let Some(staged_bytes) = &item.staged_bytes {
            write_new_file_at(staged_fd.as_fd(), &idx_name, staged_bytes)?;
        }
        if pos == 0 {
            hooks.check_failpoint(CommitFailpoint::DuringStaging)?;
        }
    }
    fsync_fd(backups_fd.as_fd())?;
    fsync_fd(staged_fd.as_fd())?;
    fsync_fd(deleted_fd.as_fd())?;
    fsync_fd(rollback_fd.as_fd())?;

    let manifest_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| DesignError::Internal(format!("failed to serialize tx manifest: {err}")))?;
    write_new_file_at(tx_fd.as_fd(), MANIFEST_FILE_NAME, &manifest_bytes)?;
    fsync_fd(tx_fd.as_fd())?;

    retry_on_intr(|| {
        renameat(
            tx_dirs.staging.as_fd(),
            tx_id,
            tx_dirs.active.as_fd(),
            tx_id,
        )
    })
    .map_err(io_err)?;
    fsync_fd(tx_dirs.staging.as_fd())?;
    fsync_fd(tx_dirs.active.as_fd())?;

    hooks.check_failpoint(CommitFailpoint::AfterActivate)?;
    Ok(())
}

impl TxManager {
    pub(super) fn try_acquire_shared_lock(&self) -> DesignResult<Option<LockGuard>> {
        let Some(akort_fd) = open_subdir_if_exists(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?
        else {
            return Ok(None);
        };
        match retry_on_intr(|| {
            openat(
                akort_fd.as_fd(),
                LOCK_FILE_NAME,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
        }) {
            Ok(fd) => {
                let st = fstat(&fd).map_err(io_err)?;
                if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                    return Err(path_outside(
                        LOCK_FILE_REL,
                        "lock file is not a regular file",
                    ));
                }
                retry_on_intr(|| flock(&fd, FlockOperation::LockShared)).map_err(io_err)?;
                Ok(Some(LockGuard { fd }))
            }
            Err(Errno::NOENT) => Ok(None),
            Err(err) => Err(map_leaf_open_err(err, LOCK_FILE_REL)),
        }
    }

    pub(super) fn acquire_exclusive_lock(&self) -> DesignResult<LockGuard> {
        let akort_fd = open_or_create_subdir(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?;
        let fd = retry_on_intr(|| {
            openat(
                akort_fd.as_fd(),
                LOCK_FILE_NAME,
                OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                file_mode(),
            )
        })
        .map_err(|err| map_leaf_open_err(err, LOCK_FILE_REL))?;
        let st = fstat(&fd).map_err(io_err)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(path_outside(
                LOCK_FILE_REL,
                "lock file is not a regular file",
            ));
        }
        retry_on_intr(|| flock(&fd, FlockOperation::LockExclusive)).map_err(io_err)?;
        Ok(LockGuard { fd })
    }

    pub(super) fn first_active_tx_id(&self) -> DesignResult<Option<String>> {
        let Some(akort_fd) = open_subdir_if_exists(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?
        else {
            return Ok(None);
        };
        let Some(tx_fd) = open_subdir_if_exists(akort_fd.as_fd(), TX_DIR_NAME, ".akort/tx")? else {
            return Ok(None);
        };
        let Some(active_fd) = open_subdir_if_exists(tx_fd.as_fd(), ACTIVE_DIR_NAME, TX_ACTIVE_DIR)?
        else {
            return Ok(None);
        };
        let entries = list_dir_names_sorted(active_fd.as_fd())?;
        Ok(entries.into_iter().next())
    }

    pub(super) fn ensure_tx_dirs(&self) -> DesignResult<TxDirs> {
        let akort_fd = open_or_create_subdir(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?;
        let tx_fd = open_or_create_subdir(akort_fd.as_fd(), TX_DIR_NAME, ".akort/tx")?;
        let staging = open_or_create_subdir(tx_fd.as_fd(), STAGING_DIR_NAME, TX_STAGING_DIR)?;
        let active = open_or_create_subdir(tx_fd.as_fd(), ACTIVE_DIR_NAME, TX_ACTIVE_DIR)?;
        let retired = open_or_create_subdir(tx_fd.as_fd(), RETIRED_DIR_NAME, TX_RETIRED_DIR)?;
        Ok(TxDirs {
            staging,
            active,
            retired,
        })
    }

    fn ensure_live_file_absent(&self, rel_path: &str, context: &str) -> DesignResult<()> {
        let parts = sanitize_target_path(rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let Some(parent_handle) =
            open_dir_components_if_exists(self.root_fd.as_fd(), rel_path, parents)?
        else {
            return Ok(());
        };
        match statat(parent_handle.as_fd(), leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => match FileType::from_raw_mode(st.st_mode) {
                FileType::RegularFile => Err(DesignError::Merge(format!(
                    "precondition failed for {rel_path}: {context}"
                ))),
                FileType::Symlink => Err(path_outside(rel_path, "symlink target is forbidden")),
                FileType::Directory => Err(path_outside(
                    rel_path,
                    "expected regular file, found directory",
                )),
                _ => Err(path_outside(rel_path, "target is not a regular file")),
            },
            Err(Errno::NOENT) => Ok(()),
            Err(err) => Err(map_leaf_open_err(err, rel_path)),
        }
    }

    fn read_live_file_snapshot_if_exists_with_limit(
        &self,
        rel_path: &str,
        max_bytes: u64,
    ) -> DesignResult<Option<LiveFileSnapshot>> {
        let max_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES as u64);
        let parts = sanitize_target_path(rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let Some(parent_handle) =
            open_dir_components_if_exists(self.root_fd.as_fd(), rel_path, parents)?
        else {
            return Ok(None);
        };
        let fd = match retry_on_intr(|| {
            openat(
                parent_handle.as_fd(),
                leaf,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
        }) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(err) => return Err(map_leaf_open_err(err, rel_path)),
        };
        let st = fstat(&fd).map_err(io_err)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(path_outside(rel_path, "target is not a regular file"));
        }
        if let Ok(size) = u64::try_from(st.st_size)
            && size > max_bytes
        {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: size,
                max: max_bytes,
            });
        }
        let mtime_nanos = i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec);
        let mut file = std::fs::File::from(fd);
        let mut hasher = Sha256::new();
        let mut chunk = vec![0_u8; STREAM_BUF_LEN];
        let mut bytes = Vec::new();
        loop {
            let to_read = max_bytes
                .saturating_sub(bytes.len() as u64)
                .saturating_add(1)
                .min(chunk.len() as u64) as usize;
            let read_n = match file.read(&mut chunk[..to_read]) {
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(DesignError::Io(err)),
            };
            if read_n == 0 {
                break;
            }
            let next_len = (bytes.len() as u64).saturating_add(read_n as u64);
            if next_len > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: next_len,
                    max: max_bytes,
                });
            }
            let slice = &chunk[..read_n];
            hasher.update(slice);
            bytes.extend_from_slice(slice);
        }
        let sha256 = hex::encode(hasher.finalize());
        let live_digest = FileDigest {
            len: bytes.len() as u64,
            mtime_nanos,
            sha256: sha256.clone(),
        };
        let precondition = FilePrecondition::from_digest(&live_digest);
        Ok(Some(LiveFileSnapshot {
            bytes,
            precondition,
            sha256,
        }))
    }

    fn read_live_file_snapshot_under_budget(
        &self,
        rel_path: &str,
        total_live_bytes: &mut u64,
        max_bytes: u64,
    ) -> DesignResult<Option<LiveFileSnapshot>> {
        let remaining = max_bytes.saturating_sub(*total_live_bytes);
        let live = match self.read_live_file_snapshot_if_exists_with_limit(rel_path, remaining) {
            Ok(Some(live)) => live,
            Ok(None) => return Ok(None),
            Err(DesignError::LimitExceeded { actual, .. }) => {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: total_live_bytes.saturating_add(actual),
                    max: max_bytes,
                });
            }
            Err(err) => return Err(err),
        };
        *total_live_bytes = total_live_bytes.saturating_add(live.bytes.len() as u64);
        if *total_live_bytes > max_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual: *total_live_bytes,
                max: max_bytes,
            });
        }
        Ok(Some(live))
    }

    pub(super) fn revalidate_manifest_precondition(
        &self,
        precond: &FilePrecondition,
        limits: &DesignLimits,
    ) -> DesignResult<()> {
        match precond {
            FilePrecondition::Absent => {
                self.ensure_live_file_absent(
                    MANIFEST_FILE,
                    "manifest `akdesign.toml` appeared concurrently before commit",
                )?;
                Ok(())
            }
            FilePrecondition::Existing {
                mtime_secs,
                mtime_nanos,
                sha256,
            } => {
                let max_bytes = limits.max_source_bytes.min(HARD_MAX_SOURCE_BYTES) as u64;
                let live = match self
                    .read_live_file_snapshot_if_exists_with_limit(MANIFEST_FILE, max_bytes)
                {
                    Ok(Some(live)) => live,
                    Ok(None) => {
                        return Err(DesignError::Merge(format!(
                            "precondition failed for {MANIFEST_FILE}: expected existing manifest, found absent"
                        )));
                    }
                    Err(DesignError::LimitExceeded { .. }) => {
                        return Err(DesignError::Merge(format!(
                            "precondition failed for {MANIFEST_FILE}: manifest changed concurrently to oversized file"
                        )));
                    }
                    Err(err) => return Err(err),
                };
                verify_existing_precondition(
                    MANIFEST_FILE,
                    &live.precondition,
                    *mtime_secs,
                    *mtime_nanos,
                    sha256,
                )
            }
        }
    }

    pub(super) fn validate_and_prepare_ops_with_limit(
        &self,
        plan: &EditPlan,
        limits: &DesignLimits,
    ) -> DesignResult<PreparedPlan> {
        let max_files = limits.max_project_files.clamp(1, HARD_MAX_PROJECT_FILES);
        if plan.writes.len() > max_files {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PROJECT_FILES",
                actual: plan.writes.len() as u64,
                max: max_files as u64,
            });
        }
        let max_bytes =
            (limits.max_project_total_bytes as u64).min(HARD_MAX_PROJECT_TOTAL_BYTES as u64);
        let mut total_plan_bytes = 0u64;
        for write in &plan.writes {
            if write.stream_source.is_some() {
                return Err(DesignError::UnsupportedFeature(format!(
                    "streamed contents for planned write `{}` cannot be committed",
                    write.rel_path
                )));
            }
            let write_len = write.contents.len() as u64;
            if write_len > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: write_len,
                    max: max_bytes,
                });
            }
            total_plan_bytes = total_plan_bytes.saturating_add(write_len);
            if total_plan_bytes > max_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: total_plan_bytes,
                    max: max_bytes,
                });
            }
        }

        let mut seen_paths = BTreeSet::new();
        let mut ops = Vec::new();
        let mut applied_writes = 0usize;
        let mut applied_deletes = 0usize;
        let mut elided_noops = 0usize;
        let mut total_live_bytes = 0u64;

        for write in &plan.writes {
            let _ = sanitize_target_path(&write.rel_path)?;
            if !seen_paths.insert(write.rel_path.as_str()) {
                return Err(DesignError::InvalidParams(format!(
                    "duplicate target path in edit plan: {}",
                    write.rel_path
                )));
            }
            match &write.precondition {
                FilePrecondition::Absent => {
                    self.ensure_live_file_absent(
                        &write.rel_path,
                        "expected absent, found existing file",
                    )?;
                    let post_sha256 = sha256_hex(&write.contents);
                    let idx = ops.len();
                    ops.push(PreparedOp {
                        op: TxManifestOp {
                            idx,
                            kind: TxOpKind::WriteNew,
                            rel_path: write.rel_path.clone(),
                            pre_sha256: None,
                            post_sha256: Some(post_sha256),
                        },
                        backup_bytes: None,
                        staged_bytes: Some(write.contents.clone()),
                    });
                    applied_writes += 1;
                }
                FilePrecondition::Existing {
                    mtime_secs,
                    mtime_nanos,
                    sha256,
                } => {
                    let Some(live) = self.read_live_file_snapshot_under_budget(
                        &write.rel_path,
                        &mut total_live_bytes,
                        max_bytes,
                    )?
                    else {
                        return Err(DesignError::Merge(format!(
                            "precondition failed for {}: expected existing file, found absent",
                            write.rel_path
                        )));
                    };
                    verify_existing_precondition(
                        &write.rel_path,
                        &live.precondition,
                        *mtime_secs,
                        *mtime_nanos,
                        sha256,
                    )?;
                    let post_sha256 = sha256_hex(&write.contents);
                    if live.sha256 == post_sha256 {
                        elided_noops += 1;
                        continue;
                    }
                    let idx = ops.len();
                    ops.push(PreparedOp {
                        op: TxManifestOp {
                            idx,
                            kind: TxOpKind::WriteExisting,
                            rel_path: write.rel_path.clone(),
                            pre_sha256: Some(live.sha256),
                            post_sha256: Some(post_sha256),
                        },
                        backup_bytes: Some(live.bytes),
                        staged_bytes: Some(write.contents.clone()),
                    });
                    applied_writes += 1;
                }
            }
        }

        for delete in &plan.deletes {
            let _ = sanitize_target_path(&delete.rel_path)?;
            if !seen_paths.insert(delete.rel_path.as_str()) {
                return Err(DesignError::InvalidParams(format!(
                    "duplicate target path in edit plan: {}",
                    delete.rel_path
                )));
            }
            match &delete.precondition {
                FilePrecondition::Absent => {
                    self.ensure_live_file_absent(
                        &delete.rel_path,
                        "expected absent before delete, found existing file",
                    )?;
                    elided_noops += 1;
                }
                FilePrecondition::Existing {
                    mtime_secs,
                    mtime_nanos,
                    sha256,
                } => {
                    let Some(live) = self.read_live_file_snapshot_under_budget(
                        &delete.rel_path,
                        &mut total_live_bytes,
                        max_bytes,
                    )?
                    else {
                        return Err(DesignError::Merge(format!(
                            "precondition failed for {}: expected existing file to delete, found absent",
                            delete.rel_path
                        )));
                    };
                    verify_existing_precondition(
                        &delete.rel_path,
                        &live.precondition,
                        *mtime_secs,
                        *mtime_nanos,
                        sha256,
                    )?;
                    let idx = ops.len();
                    ops.push(PreparedOp {
                        op: TxManifestOp {
                            idx,
                            kind: TxOpKind::Delete,
                            rel_path: delete.rel_path.clone(),
                            pre_sha256: Some(live.sha256),
                            post_sha256: None,
                        },
                        backup_bytes: Some(live.bytes),
                        staged_bytes: None,
                    });
                    applied_deletes += 1;
                }
            }
        }

        Ok(PreparedPlan {
            ops,
            applied_writes,
            applied_deletes,
            elided_noops,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{JailedFs, WorkspaceFs};
    use crate::ir::{PlannedFileDelete, PlannedFileWrite, PlannedStreamSource};
    use tempfile::TempDir;

    fn precond(fs: &JailedFs, rel: &str) -> FilePrecondition {
        FilePrecondition::from_digest(&fs.stat_digest(rel).expect("stat digest"))
    }

    #[test]
    fn f93_cumulative_live_backup_cap_spans_writes_and_deletes_with_zero_remaining_boundary() {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("a.txt"), vec![b'a'; 60]).expect("write a");
        std::fs::write(dir.path().join("b.txt"), vec![b'b'; 40]).expect("write b");
        std::fs::write(dir.path().join("empty.txt"), b"").expect("write empty");
        std::fs::write(dir.path().join("one.txt"), b"x").expect("write one");

        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let limits = DesignLimits {
            max_project_total_bytes: 100,
            ..DesignLimits::default()
        };

        // 60 + 40 + 0 == 100 succeeds even when the final file sees remaining == 0.
        let exact_plan = EditPlan {
            description: "exact cumulative live bytes with empty tail".to_owned(),
            writes: vec![
                PlannedFileWrite {
                    rel_path: "a.txt".to_owned(),
                    contents: b"1".to_vec(),
                    precondition: precond(&fs, "a.txt"),
                    stream_source: None,
                },
                PlannedFileWrite {
                    rel_path: "b.txt".to_owned(),
                    contents: b"2".to_vec(),
                    precondition: precond(&fs, "b.txt"),
                    stream_source: None,
                },
            ],
            deletes: vec![PlannedFileDelete {
                rel_path: "empty.txt".to_owned(),
                precondition: precond(&fs, "empty.txt"),
            }],
        };
        let prepared = tx
            .validate_and_prepare_ops_with_limit(&exact_plan, &limits)
            .expect("exact 100-byte cumulative live backup with 0-byte delete must succeed");
        assert_eq!(prepared.ops.len(), 3);

        // 60 + 40 + 1 == 101 across writes + deletes fails with true cumulative actual=101, max=100.
        let over_delete_plan = EditPlan {
            description: "over cumulative live bytes on delete".to_owned(),
            writes: exact_plan.writes.clone(),
            deletes: vec![PlannedFileDelete {
                rel_path: "one.txt".to_owned(),
                precondition: precond(&fs, "one.txt"),
            }],
        };
        let err = tx
            .validate_and_prepare_ops_with_limit(&over_delete_plan, &limits)
            .err()
            .expect("cumulative live bytes across writes+deletes must fail");
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: 101,
                    max: 100,
                }
            ),
            "unexpected error: {err:?}"
        );

        // 60 + 60 == 120 across two writes fails with true cumulative actual=120, max=100.
        std::fs::write(dir.path().join("c.txt"), vec![b'c'; 60]).expect("write c");
        let over_writes_plan = EditPlan {
            description: "over cumulative live bytes across writes".to_owned(),
            writes: vec![
                PlannedFileWrite {
                    rel_path: "a.txt".to_owned(),
                    contents: b"1".to_vec(),
                    precondition: precond(&fs, "a.txt"),
                    stream_source: None,
                },
                PlannedFileWrite {
                    rel_path: "c.txt".to_owned(),
                    contents: b"2".to_vec(),
                    precondition: precond(&fs, "c.txt"),
                    stream_source: None,
                },
            ],
            deletes: Vec::new(),
        };
        let err = tx
            .validate_and_prepare_ops_with_limit(&over_writes_plan, &limits)
            .err()
            .expect("cumulative live bytes across two writes must fail");
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual: 120,
                    max: 100,
                }
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn streamed_write_is_rejected_without_creating_the_target() {
        let dir = TempDir::new().expect("tempdir");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let plan = EditPlan {
            description: "streamed write".to_owned(),
            writes: vec![PlannedFileWrite {
                rel_path: "streamed.bin".to_owned(),
                contents: Vec::new(),
                precondition: FilePrecondition::Absent,
                stream_source: Some(PlannedStreamSource {
                    sha256: sha256_hex(b"streamed"),
                    byte_len: 8,
                    source: None,
                }),
            }],
            deletes: Vec::new(),
        };
        let err = tx
            .commit_edit_plan(&plan)
            .expect_err("streamed write must be rejected");
        assert!(
            matches!(&err, DesignError::UnsupportedFeature(msg) if msg.contains("streamed.bin")),
            "unexpected error: {err:?}"
        );
        assert!(!dir.path().join("streamed.bin").exists());
    }

    fn write_sparse_oversized(path: &std::path::Path) -> u64 {
        let len = HARD_MAX_PROJECT_TOTAL_BYTES as u64 + 4096;
        let file = std::fs::File::create(path).expect("create sparse file");
        file.set_len(len).expect("set_len sparse file");
        len
    }

    #[test]
    fn f94_recovery_preserves_oversized_live_conflict_and_rejects_oversized_backup() {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("doc.txt"), b"pre-doc").expect("write pre");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let plan = EditPlan {
            description: "write existing".to_owned(),
            writes: vec![PlannedFileWrite {
                rel_path: "doc.txt".to_owned(),
                contents: b"post-doc".to_vec(),
                precondition: precond(&fs, "doc.txt"),
                stream_source: None,
            }],
            deletes: Vec::new(),
        };
        let _ = tx
            .commit_edit_plan_with_hooks(
                &plan,
                &CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)),
            )
            .expect_err("failpoint must leave active tx");
        let oversized_len = write_sparse_oversized(&dir.path().join("doc.txt"));

        let report = tx
            .recover_transactions()
            .expect("recovery must preserve oversized live edit as conflict");
        assert_eq!(report.rolled_back_active.len(), 1);
        assert_eq!(report.conflicts_archived.len(), 1);
        assert_eq!(
            std::fs::read(dir.path().join("doc.txt")).unwrap(),
            b"pre-doc"
        );
        assert_eq!(
            std::fs::metadata(dir.path().join(&report.conflicts_archived[0]))
                .expect("archived conflict metadata")
                .len(),
            oversized_len
        );
        tx.check_read_only_clean().expect("clean after recovery");

        let dir2 = TempDir::new().expect("tempdir2");
        std::fs::write(dir2.path().join("doc.txt"), b"pre-doc").expect("write pre2");
        let fs2 = JailedFs::new(dir2.path()).expect("jailed fs2");
        let tx2 = TxManager::new(dir2.path()).expect("tx manager2");
        let plan2 = EditPlan {
            description: "write existing bad backup".to_owned(),
            writes: vec![PlannedFileWrite {
                rel_path: "doc.txt".to_owned(),
                contents: b"post-doc".to_vec(),
                precondition: precond(&fs2, "doc.txt"),
                stream_source: None,
            }],
            deletes: Vec::new(),
        };
        let _ = tx2
            .commit_edit_plan_with_hooks(
                &plan2,
                &CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0)),
            )
            .expect_err("failpoint must leave active tx");
        let tx_id = tx2.first_active_tx_id().unwrap().expect("active tx id");
        let backup_path = dir2
            .path()
            .join(TX_ACTIVE_DIR)
            .join(&tx_id)
            .join(BACKUPS_DIR_NAME)
            .join("0");
        write_sparse_oversized(&backup_path);
        let err = tx2
            .recover_transactions()
            .expect_err("corrupted >256MiB backup must fail recovery with LimitExceeded");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                ..
            }
        ));
    }

    #[test]
    fn f94_recovery_preserves_oversized_write_new_live_file_and_rejects_oversized_staged_write_new()
    {
        let dir = TempDir::new().expect("tempdir");
        let tx = TxManager::new(dir.path()).expect("tx manager");
        let plan = EditPlan {
            description: "write new".to_owned(),
            writes: vec![PlannedFileWrite {
                rel_path: "fresh.txt".to_owned(),
                contents: b"post-new".to_vec(),
                precondition: FilePrecondition::Absent,
                stream_source: None,
            }],
            deletes: Vec::new(),
        };
        let _ = tx
            .commit_edit_plan_with_hooks(
                &plan,
                &CommitHooks::fail_once(CommitFailpoint::AfterPublishNew(0)),
            )
            .expect_err("failpoint must leave active tx");
        let oversized_len = write_sparse_oversized(&dir.path().join("fresh.txt"));

        let report = tx
            .recover_transactions()
            .expect("WriteNew recovery must preserve oversized live file");
        assert_eq!(report.rolled_back_active.len(), 1);
        assert_eq!(
            std::fs::metadata(dir.path().join("fresh.txt"))
                .expect("fresh.txt preserved")
                .len(),
            oversized_len
        );

        let dir2 = TempDir::new().expect("tempdir2");
        let tx2 = TxManager::new(dir2.path()).expect("tx manager2");
        let _ = tx2
            .commit_edit_plan_with_hooks(
                &plan,
                &CommitHooks::fail_once(CommitFailpoint::AfterActivate),
            )
            .expect_err("failpoint must leave active tx");
        let tx_id = tx2.first_active_tx_id().unwrap().expect("active tx id");
        let staged_path = dir2
            .path()
            .join(TX_ACTIVE_DIR)
            .join(&tx_id)
            .join(STAGED_DIR_NAME)
            .join("0");
        write_sparse_oversized(&staged_path);
        let err = tx2
            .recover_transactions()
            .expect_err("corrupted >256MiB staged WriteNew must fail recovery with LimitExceeded");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PROJECT_TOTAL_BYTES",
                actual,
                max,
            } if actual > max
        ));
    }
}
