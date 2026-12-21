#[cfg(unix)]
mod publish;
#[cfg(unix)]
mod recover;
#[cfg(unix)]
mod stage;
#[cfg(unix)]
mod unix_ops;

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{EditPlan, FilePrecondition};
use crate::limits::DesignLimits;

#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

#[cfg(unix)]
use rustix::fs::{FileType, FlockOperation, flock, fstat};
#[cfg(unix)]
use rustix::io::Errno;

#[cfg(unix)]
use self::publish::{remove_retired_tx_dir, retire_and_cleanup_tx};
#[cfg(unix)]
use self::stage::{generate_tx_id, stage_and_activate_tx};
#[cfg(unix)]
use self::unix_ops::{
    failpoint_error, fsync_fd, io_err, list_dir_names_sorted, open_canonical_root,
    open_subdir_if_exists, path_outside, remove_entry_recursive,
};

pub const AKORT_DIR: &str = ".akort";
pub const LOCK_FILE_REL: &str = ".akort/design.lock";
pub const TX_STAGING_DIR: &str = ".akort/tx/staging";
pub const TX_ACTIVE_DIR: &str = ".akort/tx/active";
pub const TX_RETIRED_DIR: &str = ".akort/tx/retired";
pub const CONFLICTS_DIR: &str = ".akort/conflicts";

#[cfg(unix)]
pub(super) const LOCK_FILE_NAME: &str = "design.lock";
#[cfg(unix)]
pub(super) const TX_DIR_NAME: &str = "tx";
#[cfg(unix)]
pub(super) const STAGING_DIR_NAME: &str = "staging";
#[cfg(unix)]
pub(super) const ACTIVE_DIR_NAME: &str = "active";
#[cfg(unix)]
pub(super) const RETIRED_DIR_NAME: &str = "retired";
#[cfg(unix)]
pub(super) const CONFLICTS_DIR_NAME: &str = "conflicts";
#[cfg(unix)]
pub(super) const BACKUPS_DIR_NAME: &str = "backups";
#[cfg(unix)]
pub(super) const STAGED_DIR_NAME: &str = "staged";
#[cfg(unix)]
pub(super) const DELETED_DIR_NAME: &str = "deleted";
#[cfg(unix)]
pub(super) const ROLLBACK_DIR_NAME: &str = "rollback";
#[cfg(unix)]
pub(super) const MANIFEST_FILE_NAME: &str = "manifest.json";
#[cfg(unix)]
pub(super) const CONFLICT_TMP_PREFIX: &str = ".akort-conflict-tmp.";
#[cfg(unix)]
pub(super) const MAX_CONFLICT_LEAF_BYTES: usize = 255;
#[cfg(unix)]
pub(super) const RESTORE_TMP_PREFIX: &str = ".akort-restore-tmp.";
#[cfg(unix)]
pub(super) const STREAM_BUF_LEN: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommitFailpoint {
    DuringStaging,
    AfterActivate,
    AfterPublishExchange(usize),
    AfterPublishNew(usize),
    AfterDeleteArchive(usize),
    MidConflictTmpWrite,
    AfterDeleteConflictArchiveBeforeRestore(usize),
    AfterRollbackExchange(usize),
    AfterRollbackWriteNewCapture(usize),
    MidRollbackRestoreCopy(usize),
    MidRetiredCleanup,
}

pub type FailpointHook = Arc<dyn Fn(CommitFailpoint) -> bool + Send + Sync>;
pub type OpHook = Arc<dyn Fn(usize, &str) + Send + Sync>;

#[derive(Default, Clone)]
pub struct CommitHooks {
    pub fail_at: Option<FailpointHook>,
    pub before_publish_op: Option<OpHook>,
    pub before_rollback_op: Option<OpHook>,
}

impl fmt::Debug for CommitHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitHooks")
            .field("fail_at", &self.fail_at.is_some())
            .field("before_publish_op", &self.before_publish_op.is_some())
            .field("before_rollback_op", &self.before_rollback_op.is_some())
            .finish()
    }
}

impl CommitHooks {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn fail_once(fp: CommitFailpoint) -> Self {
        let fired = Arc::new(AtomicBool::new(false));
        Self {
            fail_at: Some(Arc::new(move |candidate| {
                candidate == fp && !fired.swap(true, Ordering::SeqCst)
            })),
            before_publish_op: None,
            before_rollback_op: None,
        }
    }

    pub fn fail_always(fp: CommitFailpoint) -> Self {
        Self {
            fail_at: Some(Arc::new(move |candidate| candidate == fp)),
            before_publish_op: None,
            before_rollback_op: None,
        }
    }

    #[cfg(unix)]
    pub(super) fn should_fail(&self, fp: CommitFailpoint) -> bool {
        self.fail_at.as_ref().is_some_and(|hook| hook(fp))
    }

    #[cfg(unix)]
    pub(super) fn check_failpoint(&self, fp: CommitFailpoint) -> Result<(), TxStepError> {
        if self.should_fail(fp) {
            Err(TxStepError::Failpoint(fp))
        } else {
            Ok(())
        }
    }

    #[cfg(unix)]
    pub(super) fn notify_before_publish(&self, idx: usize, rel_path: &str) {
        if let Some(hook) = &self.before_publish_op {
            hook(idx, rel_path);
        }
    }

    #[cfg(unix)]
    pub(super) fn notify_before_rollback(&self, idx: usize, rel_path: &str) {
        if let Some(hook) = &self.before_rollback_op {
            hook(idx, rel_path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TxOpKind {
    WriteNew,
    WriteExisting,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxManifestOp {
    pub idx: usize,
    pub kind: TxOpKind,
    pub rel_path: String,
    pub pre_sha256: Option<String>,
    pub post_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxManifest {
    pub tx_id: String,
    pub description: String,
    pub ops: Vec<TxManifestOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CommitReport {
    pub tx_id: Option<String>,
    pub applied_writes: usize,
    pub applied_deletes: usize,
    pub elided_noops: usize,
    pub conflicts_archived: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub cleaned_staging: Vec<String>,
    pub rolled_back_active: Vec<String>,
    pub cleaned_retired: Vec<String>,
    pub swept_conflict_tmps: usize,
    pub conflicts_archived: Vec<String>,
}

#[derive(Debug)]
pub struct TxManager {
    root_display: String,
    #[cfg(unix)]
    root_fd: OwnedFd,
}

impl TxManager {
    #[cfg(unix)]
    pub fn from_root_fd(root_fd: OwnedFd) -> DesignResult<Self> {
        Self::from_root_fd_with_display("<fd>".to_owned(), root_fd)
    }

    #[cfg(unix)]
    pub(crate) fn from_root_fd_with_display(
        root_display: String,
        root_fd: OwnedFd,
    ) -> DesignResult<Self> {
        let st = fstat(&root_fd).map_err(io_err)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(path_outside(
                &root_display,
                "root file descriptor is not a directory",
            ));
        }
        Ok(Self {
            root_display,
            root_fd,
        })
    }

    #[cfg(unix)]
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        let (root_display, root_fd) = open_canonical_root(root.as_ref())?;
        Ok(Self {
            root_display,
            root_fd,
        })
    }

    #[cfg(not(unix))]
    pub fn new(_root: impl AsRef<Path>) -> DesignResult<Self> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    pub fn root_display(&self) -> &str {
        &self.root_display
    }

    #[cfg(unix)]
    pub fn with_read_lock<T, F>(&self, mut f: F) -> DesignResult<T>
    where
        F: FnMut() -> DesignResult<T>,
    {
        if let Some(lock) = self.try_acquire_shared_lock()? {
            if let Some(tx_id) = self.first_active_tx_id()? {
                return Err(DesignError::InterruptedTransactionPending { tx_id });
            }
            let res = f();
            drop(lock);
            return res;
        }

        if let Some(tx_id) = self.first_active_tx_id()? {
            return Err(DesignError::InterruptedTransactionPending { tx_id });
        }
        let res = f();

        if let Some(lock) = self.try_acquire_shared_lock()? {
            drop(res);
            if let Some(tx_id) = self.first_active_tx_id()? {
                return Err(DesignError::InterruptedTransactionPending { tx_id });
            }
            let retry_res = f();
            drop(lock);
            return retry_res;
        }
        if let Some(tx_id) = self.first_active_tx_id()? {
            return Err(DesignError::InterruptedTransactionPending { tx_id });
        }
        res
    }

    #[cfg(not(unix))]
    pub fn with_read_lock<T, F>(&self, _f: F) -> DesignResult<T>
    where
        F: FnMut() -> DesignResult<T>,
    {
        Err(DesignError::UnsupportedPlatformJail)
    }

    pub fn check_read_only_clean(&self) -> DesignResult<()> {
        self.with_read_lock(|| Ok(()))
    }

    pub fn commit_edit_plan(&self, plan: &EditPlan) -> DesignResult<CommitReport> {
        self.commit_edit_plan_with_hooks_and_limits(
            plan,
            &CommitHooks::none(),
            &DesignLimits::default(),
            None,
        )
    }

    pub fn commit_edit_plan_with_hooks(
        &self,
        plan: &EditPlan,
        hooks: &CommitHooks,
    ) -> DesignResult<CommitReport> {
        self.commit_edit_plan_with_hooks_and_limits(plan, hooks, &DesignLimits::default(), None)
    }

    pub fn commit_edit_plan_with_limits(
        &self,
        plan: &EditPlan,
        limits: &DesignLimits,
        manifest_precondition: Option<&FilePrecondition>,
    ) -> DesignResult<CommitReport> {
        self.commit_edit_plan_with_hooks_and_limits(
            plan,
            &CommitHooks::none(),
            limits,
            manifest_precondition,
        )
    }

    #[cfg(unix)]
    pub fn commit_edit_plan_with_hooks_and_limits(
        &self,
        plan: &EditPlan,
        hooks: &CommitHooks,
        limits: &DesignLimits,
        manifest_precondition: Option<&FilePrecondition>,
    ) -> DesignResult<CommitReport> {
        let _lock = self.acquire_exclusive_lock()?;
        if let Some(tx_id) = self.first_active_tx_id()? {
            return Err(DesignError::InterruptedTransactionPending { tx_id });
        }
        let effective_limits = limits.clamped_to_hard_ceilings();
        if let Some(precond) = manifest_precondition {
            self.revalidate_manifest_precondition(precond, &effective_limits)?;
        }
        let prepared = self.validate_and_prepare_ops_with_limit(
            plan,
            effective_limits.max_project_total_bytes as u64,
        )?;
        if prepared.ops.is_empty() {
            return Ok(CommitReport {
                tx_id: None,
                applied_writes: 0,
                applied_deletes: 0,
                elided_noops: prepared.elided_noops,
                conflicts_archived: Vec::new(),
            });
        }
        let tx_id = generate_tx_id();
        let manifest = TxManifest {
            tx_id: tx_id.clone(),
            description: plan.description.clone(),
            ops: prepared.ops.iter().map(|item| item.op.clone()).collect(),
        };
        let tx_dirs = self.ensure_tx_dirs()?;
        stage_and_activate_tx(&tx_dirs, &manifest, &prepared.ops, hooks)
            .map_err(TxStepError::into_design_error)?;
        match self.run_phase2(&tx_dirs, &manifest, hooks) {
            Ok(()) => {
                retire_and_cleanup_tx(&tx_dirs, &tx_id, hooks)
                    .map_err(TxStepError::into_design_error)?;
                let _ = self.sweep_conflict_tmps()?;
                Ok(CommitReport {
                    tx_id: Some(tx_id),
                    applied_writes: prepared.applied_writes,
                    applied_deletes: prepared.applied_deletes,
                    elided_noops: prepared.elided_noops,
                    conflicts_archived: Vec::new(),
                })
            }
            Err(Phase2Error::Failpoint(fp)) => Err(failpoint_error(fp)),
            Err(Phase2Error::Abort(abort)) => {
                let mut conflicts = Vec::new();
                self.reconcile_and_rollback_active_tx(&tx_dirs, &tx_id, hooks, &mut conflicts)
                    .map_err(TxStepError::into_design_error)?;
                let _ = self.sweep_conflict_tmps()?;
                match abort {
                    Phase2Abort::UnsupportedAtomics(msg) => {
                        Err(DesignError::UnsupportedFilesystemAtomics(msg))
                    }
                    Phase2Abort::Conflict(reason) => {
                        if conflicts.is_empty() {
                            Err(DesignError::Merge(reason))
                        } else {
                            Err(DesignError::Merge(format!(
                                "{reason} (conflicts archived: {})",
                                conflicts.join(", ")
                            )))
                        }
                    }
                    Phase2Abort::Io(err) => {
                        Err(DesignError::Merge(format!("commit phase 2 failed: {err}")))
                    }
                }
            }
        }
    }

    #[cfg(not(unix))]
    pub fn commit_edit_plan_with_hooks_and_limits(
        &self,
        _plan: &EditPlan,
        _hooks: &CommitHooks,
        _limits: &DesignLimits,
        _manifest_precondition: Option<&FilePrecondition>,
    ) -> DesignResult<CommitReport> {
        Err(DesignError::UnsupportedPlatformJail)
    }

    pub fn recover_transactions(&self) -> DesignResult<RecoveryReport> {
        self.recover_transactions_with_hooks(&CommitHooks::none())
    }

    #[cfg(unix)]
    pub fn recover_transactions_with_hooks(
        &self,
        hooks: &CommitHooks,
    ) -> DesignResult<RecoveryReport> {
        let _lock = self.acquire_exclusive_lock()?;
        let mut report = RecoveryReport::default();
        let Some(akort_fd) = open_subdir_if_exists(self.root_fd.as_fd(), AKORT_DIR, AKORT_DIR)?
        else {
            return Ok(report);
        };
        if let Some(tx_fd) = open_subdir_if_exists(akort_fd.as_fd(), TX_DIR_NAME, ".akort/tx")? {
            if let Some(staging_fd) =
                open_subdir_if_exists(tx_fd.as_fd(), STAGING_DIR_NAME, TX_STAGING_DIR)?
            {
                let staging_entries = list_dir_names_sorted(staging_fd.as_fd())?;
                for name in staging_entries {
                    remove_entry_recursive(staging_fd.as_fd(), &name)?;
                    report.cleaned_staging.push(name);
                }
                if !report.cleaned_staging.is_empty() {
                    fsync_fd(staging_fd.as_fd())?;
                }
            }
            if let Some(active_fd) =
                open_subdir_if_exists(tx_fd.as_fd(), ACTIVE_DIR_NAME, TX_ACTIVE_DIR)?
            {
                let active_entries = list_dir_names_sorted(active_fd.as_fd())?;
                if !active_entries.is_empty() {
                    let tx_dirs = self.ensure_tx_dirs()?;
                    for tx_id in active_entries {
                        self.reconcile_and_rollback_active_tx(
                            &tx_dirs,
                            &tx_id,
                            hooks,
                            &mut report.conflicts_archived,
                        )
                        .map_err(TxStepError::into_design_error)?;
                        report.rolled_back_active.push(tx_id);
                    }
                }
            }
            if let Some(retired_fd) =
                open_subdir_if_exists(tx_fd.as_fd(), RETIRED_DIR_NAME, TX_RETIRED_DIR)?
            {
                let retired_entries = list_dir_names_sorted(retired_fd.as_fd())?;
                for name in retired_entries {
                    remove_retired_tx_dir(retired_fd.as_fd(), &name, hooks)
                        .map_err(TxStepError::into_design_error)?;
                    report.cleaned_retired.push(name);
                }
                if !report.cleaned_retired.is_empty() {
                    fsync_fd(retired_fd.as_fd())?;
                }
            }
        }
        report.swept_conflict_tmps = self.sweep_conflict_tmps()?;
        Ok(report)
    }

    #[cfg(not(unix))]
    pub fn recover_transactions_with_hooks(
        &self,
        _hooks: &CommitHooks,
    ) -> DesignResult<RecoveryReport> {
        Err(DesignError::UnsupportedPlatformJail)
    }
}

#[cfg(unix)]
pub(super) struct LockGuard {
    pub(super) fd: OwnedFd,
}

#[cfg(unix)]
impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = flock(&self.fd, FlockOperation::Unlock);
    }
}

#[cfg(unix)]
pub(super) enum DirHandle<'a> {
    Root(BorrowedFd<'a>),
    Child(OwnedFd),
}

#[cfg(unix)]
impl DirHandle<'_> {
    pub(super) fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Root(fd) => *fd,
            Self::Child(fd) => fd.as_fd(),
        }
    }
}

#[cfg(unix)]
pub(super) struct TxDirs {
    pub(super) staging: OwnedFd,
    pub(super) active: OwnedFd,
    pub(super) retired: OwnedFd,
}

#[cfg(unix)]
pub(super) struct ActiveTxHandle {
    pub(super) staged: OwnedFd,
    pub(super) backups: OwnedFd,
    pub(super) deleted: OwnedFd,
    pub(super) rollback: OwnedFd,
}

#[cfg(unix)]
pub(super) struct LiveFileSnapshot {
    pub(super) bytes: Vec<u8>,
    pub(super) precondition: FilePrecondition,
    pub(super) sha256: String,
}

#[cfg(unix)]
pub(super) struct PreparedOp {
    pub(super) op: TxManifestOp,
    pub(super) backup_bytes: Option<Vec<u8>>,
    pub(super) staged_bytes: Option<Vec<u8>>,
}

#[cfg(unix)]
pub(super) struct PreparedPlan {
    pub(super) ops: Vec<PreparedOp>,
    pub(super) applied_writes: usize,
    pub(super) applied_deletes: usize,
    pub(super) elided_noops: usize,
}

#[cfg(unix)]
pub(super) enum TxStepError {
    Failpoint(CommitFailpoint),
    Other(DesignError),
}

#[cfg(unix)]
impl TxStepError {
    pub(super) fn into_design_error(self) -> DesignError {
        match self {
            Self::Failpoint(fp) => failpoint_error(fp),
            Self::Other(err) => err,
        }
    }
}

#[cfg(unix)]
impl From<DesignError> for TxStepError {
    fn from(err: DesignError) -> Self {
        Self::Other(err)
    }
}

#[cfg(unix)]
impl From<std::io::Error> for TxStepError {
    fn from(err: std::io::Error) -> Self {
        Self::Other(DesignError::Io(err))
    }
}

#[cfg(unix)]
pub(super) enum AtomicRenameError {
    Exists,
    NoEnt,
    UnsupportedAtomics(String),
    Io(Errno),
}

#[cfg(unix)]
impl AtomicRenameError {
    pub(super) fn into_design_error(self) -> DesignError {
        match self {
            Self::Exists => DesignError::Io(Errno::EXIST.into()),
            Self::NoEnt => DesignError::Io(Errno::NOENT.into()),
            Self::UnsupportedAtomics(msg) => DesignError::UnsupportedFilesystemAtomics(msg),
            Self::Io(err) => DesignError::Io(err.into()),
        }
    }
}

#[cfg(unix)]
pub(super) enum Phase2Abort {
    UnsupportedAtomics(String),
    Conflict(String),
    Io(Errno),
}

#[cfg(unix)]
pub(super) enum Phase2Error {
    Failpoint(CommitFailpoint),
    Abort(Phase2Abort),
}

#[cfg(unix)]
impl From<TxStepError> for Phase2Error {
    fn from(err: TxStepError) -> Self {
        match err {
            TxStepError::Failpoint(fp) => Self::Failpoint(fp),
            TxStepError::Other(DesignError::UnsupportedFilesystemAtomics(msg)) => {
                Self::Abort(Phase2Abort::UnsupportedAtomics(msg))
            }
            TxStepError::Other(err) => Self::Abort(Phase2Abort::Conflict(err.to_string())),
        }
    }
}
