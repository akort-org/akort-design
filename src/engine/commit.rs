use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::EditPlan;

#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::path::Component;
#[cfg(unix)]
use std::sync::atomic::AtomicU64;
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use rustix::fs::{
    AtFlags, Dir, FileType, FlockOperation, Mode, OFlags, Stat, flock, fstat, fsync, mkdirat, open,
    openat, renameat, statat, unlinkat,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::fs::{RenameFlags, renameat_with};
#[cfg(unix)]
use rustix::io::{Errno, retry_on_intr};
#[cfg(unix)]
use sha2::{Digest, Sha256};

#[cfg(unix)]
use crate::fs::FileDigest;
#[cfg(unix)]
use crate::ir::FilePrecondition;
#[cfg(unix)]
use crate::limits::MAX_PROJECT_TOTAL_BYTES;

pub const AKORT_DIR: &str = ".akort";
pub const LOCK_FILE_REL: &str = ".akort/design.lock";
pub const TX_STAGING_DIR: &str = ".akort/tx/staging";
pub const TX_ACTIVE_DIR: &str = ".akort/tx/active";
pub const TX_RETIRED_DIR: &str = ".akort/tx/retired";
pub const CONFLICTS_DIR: &str = ".akort/conflicts";

#[cfg(unix)]
const LOCK_FILE_NAME: &str = "design.lock";
#[cfg(unix)]
const TX_DIR_NAME: &str = "tx";
#[cfg(unix)]
const STAGING_DIR_NAME: &str = "staging";
#[cfg(unix)]
const ACTIVE_DIR_NAME: &str = "active";
#[cfg(unix)]
const RETIRED_DIR_NAME: &str = "retired";
#[cfg(unix)]
const CONFLICTS_DIR_NAME: &str = "conflicts";
#[cfg(unix)]
const BACKUPS_DIR_NAME: &str = "backups";
#[cfg(unix)]
const STAGED_DIR_NAME: &str = "staged";
#[cfg(unix)]
const DELETED_DIR_NAME: &str = "deleted";
#[cfg(unix)]
const ROLLBACK_DIR_NAME: &str = "rollback";
#[cfg(unix)]
const MANIFEST_FILE_NAME: &str = "manifest.json";
#[cfg(unix)]
const CONFLICT_TMP_PREFIX: &str = ".akort-conflict-tmp.";
#[cfg(unix)]
const MAX_CONFLICT_LEAF_BYTES: usize = 255;
#[cfg(unix)]
const RESTORE_TMP_PREFIX: &str = ".akort-restore-tmp.";
#[cfg(unix)]
const STREAM_BUF_LEN: usize = 64 * 1024;

#[cfg(unix)]
static TX_COUNTER: AtomicU64 = AtomicU64::new(0);
#[cfg(unix)]
static TMP_NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    fn should_fail(&self, fp: CommitFailpoint) -> bool {
        self.fail_at.as_ref().is_some_and(|hook| hook(fp))
    }

    #[cfg(unix)]
    fn check_failpoint(&self, fp: CommitFailpoint) -> Result<(), TxStepError> {
        if self.should_fail(fp) {
            Err(TxStepError::Failpoint(fp))
        } else {
            Ok(())
        }
    }

    #[cfg(unix)]
    fn notify_before_publish(&self, idx: usize, rel_path: &str) {
        if let Some(hook) = &self.before_publish_op {
            hook(idx, rel_path);
        }
    }

    #[cfg(unix)]
    fn notify_before_rollback(&self, idx: usize, rel_path: &str) {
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
        self.commit_edit_plan_with_hooks(plan, &CommitHooks::none())
    }

    #[cfg(unix)]
    pub fn commit_edit_plan_with_hooks(
        &self,
        plan: &EditPlan,
        hooks: &CommitHooks,
    ) -> DesignResult<CommitReport> {
        let _lock = self.acquire_exclusive_lock()?;
        if let Some(tx_id) = self.first_active_tx_id()? {
            return Err(DesignError::InterruptedTransactionPending { tx_id });
        }
        let prepared = self.validate_and_prepare_ops(plan)?;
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
    pub fn commit_edit_plan_with_hooks(
        &self,
        _plan: &EditPlan,
        _hooks: &CommitHooks,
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
struct LockGuard {
    fd: OwnedFd,
}

#[cfg(unix)]
impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = flock(&self.fd, FlockOperation::Unlock);
    }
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
struct TxDirs {
    staging: OwnedFd,
    active: OwnedFd,
    retired: OwnedFd,
}

#[cfg(unix)]
struct ActiveTxHandle {
    staged: OwnedFd,
    backups: OwnedFd,
    deleted: OwnedFd,
    rollback: OwnedFd,
}

#[cfg(unix)]
struct LiveFileSnapshot {
    bytes: Vec<u8>,
    precondition: FilePrecondition,
    sha256: String,
}

#[cfg(unix)]
struct PreparedOp {
    op: TxManifestOp,
    backup_bytes: Option<Vec<u8>>,
    staged_bytes: Option<Vec<u8>>,
}

#[cfg(unix)]
struct PreparedPlan {
    ops: Vec<PreparedOp>,
    applied_writes: usize,
    applied_deletes: usize,
    elided_noops: usize,
}

#[cfg(unix)]
enum TxStepError {
    Failpoint(CommitFailpoint),
    Other(DesignError),
}

#[cfg(unix)]
impl TxStepError {
    fn into_design_error(self) -> DesignError {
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
enum AtomicRenameError {
    Exists,
    NoEnt,
    UnsupportedAtomics(String),
    Io(Errno),
}

#[cfg(unix)]
impl AtomicRenameError {
    fn into_design_error(self) -> DesignError {
        match self {
            Self::Exists => DesignError::Io(Errno::EXIST.into()),
            Self::NoEnt => DesignError::Io(Errno::NOENT.into()),
            Self::UnsupportedAtomics(msg) => DesignError::UnsupportedFilesystemAtomics(msg),
            Self::Io(err) => DesignError::Io(err.into()),
        }
    }
}

#[cfg(unix)]
enum Phase2Abort {
    UnsupportedAtomics(String),
    Conflict(String),
    Io(Errno),
}

#[cfg(unix)]
enum Phase2Error {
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

#[cfg(unix)]
fn failpoint_error(fp: CommitFailpoint) -> DesignError {
    DesignError::Internal(format!("commit failpoint triggered: {fp:?}"))
}

#[cfg(unix)]
fn io_err(err: Errno) -> DesignError {
    DesignError::Io(err.into())
}

#[cfg(unix)]
fn path_outside(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_string(),
        reason: reason.to_string(),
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

#[cfg(unix)]
fn dir_mode() -> Mode {
    Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH
}

#[cfg(unix)]
fn file_mode() -> Mode {
    Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH
}

#[cfg(unix)]
fn fsync_fd(fd: BorrowedFd<'_>) -> DesignResult<()> {
    retry_on_intr(|| fsync(fd)).map_err(io_err)
}

#[cfg(unix)]
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[cfg(unix)]
fn generate_tx_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let seq = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("tx-{nanos:020}-{pid}-{seq:06}")
}

#[cfg(unix)]
fn open_canonical_root(root: &Path) -> DesignResult<(String, OwnedFd)> {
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

#[cfg(unix)]
fn sanitize_target_path(rel_path: &str) -> DesignResult<Vec<&str>> {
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

#[cfg(unix)]
fn open_subdir_if_exists(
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

#[cfg(unix)]
fn open_or_create_subdir(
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

#[cfg(unix)]
fn create_exclusive_subdir(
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

#[cfg(unix)]
fn open_dir_components_if_exists<'a>(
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

#[cfg(unix)]
fn open_or_create_dir_components<'a>(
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

#[cfg(unix)]
fn open_or_create_dir_chain(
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

#[cfg(unix)]
fn fsync_dir_chain(root: BorrowedFd<'_>, chain: &[OwnedFd]) -> DesignResult<()> {
    for dir_fd in chain.iter().rev() {
        fsync_fd(dir_fd.as_fd())?;
    }
    fsync_fd(root)
}

#[cfg(unix)]
fn open_regular_file_at(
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

#[cfg(unix)]
fn read_regular_fd(fd: OwnedFd, st: &Stat) -> DesignResult<Vec<u8>> {
    let max_bytes = MAX_PROJECT_TOTAL_BYTES as u64;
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

#[cfg(unix)]
fn read_regular_file_at(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
) -> DesignResult<Vec<u8>> {
    let (fd, st) = open_regular_file_at(dir_fd, leaf, display_path)?;
    read_regular_fd(fd, &st)
}

#[cfg(unix)]
fn stream_sha256_fd(fd: OwnedFd) -> DesignResult<String> {
    let mut file = std::fs::File::from(fd);
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; STREAM_BUF_LEN];
    loop {
        let read_n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(DesignError::Io(err)),
        };
        if read_n == 0 {
            break;
        }
        hasher.update(&buf[..read_n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(unix)]
fn stream_sha256_at(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
) -> DesignResult<String> {
    let (fd, _st) = open_regular_file_at(dir_fd, leaf, display_path)?;
    stream_sha256_fd(fd)
}

#[cfg(unix)]
fn stream_sha256_at_if_exists(
    dir_fd: BorrowedFd<'_>,
    leaf: &str,
    display_path: &str,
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
            Ok(Some(stream_sha256_fd(fd)?))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(map_leaf_open_err(err, display_path)),
    }
}

#[cfg(unix)]
fn stream_copy_fd_with_sha256(
    src_fd: OwnedFd,
    dst_file: &mut std::fs::File,
    fail_mid_fp: Option<CommitFailpoint>,
    hooks: &CommitHooks,
) -> Result<String, TxStepError> {
    let mut src_file = std::fs::File::from(src_fd);
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; STREAM_BUF_LEN];
    if let Some(fp) = fail_mid_fp.filter(|&fp| hooks.should_fail(fp)) {
        loop {
            match src_file.read(&mut buf) {
                Ok(read_n) => {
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
    loop {
        let read_n = match src_file.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(TxStepError::Other(DesignError::Io(err))),
        };
        if read_n == 0 {
            break;
        }
        let chunk = &buf[..read_n];
        dst_file.write_all(chunk)?;
        hasher.update(chunk);
    }
    dst_file.sync_all()?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(unix)]
fn write_new_file_at(dir_fd: BorrowedFd<'_>, name: &str, bytes: &[u8]) -> DesignResult<()> {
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

#[cfg(unix)]
fn list_dir_names_sorted(dir_fd: BorrowedFd<'_>) -> DesignResult<Vec<String>> {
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

#[cfg(unix)]
fn list_dir_cstrings(dir_fd: BorrowedFd<'_>) -> DesignResult<Vec<CString>> {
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

#[cfg(unix)]
fn remove_entry_recursive_cstr(parent_fd: BorrowedFd<'_>, name: &CStr) -> DesignResult<()> {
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

#[cfg(unix)]
fn remove_entry_recursive(parent_fd: BorrowedFd<'_>, name: &str) -> DesignResult<()> {
    let cstr = CString::new(name).map_err(|_| path_outside(name, "contains NUL byte"))?;
    remove_entry_recursive_cstr(parent_fd, cstr.as_c_str())
}

#[cfg(unix)]
fn remove_retired_tx_dir(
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

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ConflictArchiveManifest<'a> {
    original_rel_path: &'a str,
    archived_rel_path: &'a str,
    sha256: &'a str,
}

#[cfg(unix)]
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

#[cfg(unix)]
fn conflict_archive_target(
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

#[cfg(unix)]
fn create_conflict_tmp(dir_fd: BorrowedFd<'_>) -> DesignResult<(String, OwnedFd)> {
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

#[cfg(unix)]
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

    match read_regular_file_at(tx_conflicts_fd, manifest_name, &manifest_rel_path) {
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
            let existing =
                read_regular_file_at(tx_conflicts_fd, manifest_name, &manifest_rel_path)?;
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_noreplace(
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

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn rename_noreplace(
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
fn rename_exchange(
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

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn rename_exchange(
    _old_dir: BorrowedFd<'_>,
    _old_name: &str,
    _new_dir: BorrowedFd<'_>,
    _new_name: &str,
) -> Result<(), AtomicRenameError> {
    Err(AtomicRenameError::UnsupportedAtomics(
        "RENAME_EXCHANGE is unavailable on this platform".to_string(),
    ))
}

#[cfg(unix)]
fn is_classified_hash(op: &TxManifestOp, sha256: &str) -> bool {
    op.pre_sha256.as_deref() == Some(sha256) || op.post_sha256.as_deref() == Some(sha256)
}

#[cfg(unix)]
fn parse_decimal_usize(name: &str) -> Option<usize> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse::<usize>().ok()
}

#[cfg(unix)]
fn parse_rollback_slot(name: &str) -> Option<(usize, u64)> {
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

#[cfg(unix)]
fn max_rollback_attempt(rollback_fd: BorrowedFd<'_>, op_idx: usize) -> DesignResult<u64> {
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

#[cfg(unix)]
fn write_restore_tmp_from_fd(
    src_dir: BorrowedFd<'_>,
    src_name: &str,
    display_path: &str,
    rollback_fd: BorrowedFd<'_>,
    op_idx: usize,
    hooks: &CommitHooks,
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

#[cfg(unix)]
fn publish_restore_tmp_to_slot(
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

#[cfg(unix)]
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

#[cfg(unix)]
fn push_unique_conflict(conflicts: &mut Vec<String>, path: String) {
    if !conflicts.contains(&path) {
        conflicts.push(path);
    }
}

#[cfg(unix)]
fn stage_and_activate_tx(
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

#[cfg(unix)]
fn retire_and_cleanup_tx(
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

#[cfg(unix)]
impl TxManager {
    fn try_acquire_shared_lock(&self) -> DesignResult<Option<LockGuard>> {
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

    fn acquire_exclusive_lock(&self) -> DesignResult<LockGuard> {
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

    fn first_active_tx_id(&self) -> DesignResult<Option<String>> {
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

    fn ensure_tx_dirs(&self) -> DesignResult<TxDirs> {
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

    fn sweep_conflict_tmps(&self) -> DesignResult<usize> {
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

    fn read_live_file_snapshot_if_exists(
        &self,
        rel_path: &str,
    ) -> DesignResult<Option<LiveFileSnapshot>> {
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
        let max_bytes = MAX_PROJECT_TOTAL_BYTES as u64;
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
            let read_n = match file.read(&mut chunk) {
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

    fn stream_live_file_sha256_if_exists(&self, rel_path: &str) -> DesignResult<Option<String>> {
        let parts = sanitize_target_path(rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(rel_path, "empty relative path"))?;
        let Some(parent_handle) =
            open_dir_components_if_exists(self.root_fd.as_fd(), rel_path, parents)?
        else {
            return Ok(None);
        };
        stream_sha256_at_if_exists(parent_handle.as_fd(), leaf, rel_path)
    }

    fn validate_and_prepare_ops(&self, plan: &EditPlan) -> DesignResult<PreparedPlan> {
        let max_bytes = MAX_PROJECT_TOTAL_BYTES as u64;
        let mut total_plan_bytes = 0u64;
        for write in &plan.writes {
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
                    let Some(live) = self.read_live_file_snapshot_if_exists(&write.rel_path)?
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
                    let Some(live) = self.read_live_file_snapshot_if_exists(&delete.rel_path)?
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

    fn run_phase2(
        &self,
        tx_dirs: &TxDirs,
        manifest: &TxManifest,
        hooks: &CommitHooks,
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
                                stream_sha256_at(staged_fd.as_fd(), &idx_name, &op.rel_path)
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
                                stream_sha256_at(deleted_fd.as_fd(), &idx_name, &op.rel_path)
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

    fn restore_from_fd_noreplace(
        &self,
        op: &TxManifestOp,
        src_dir: BorrowedFd<'_>,
        src_name: &str,
        rollback_fd: BorrowedFd<'_>,
        hooks: &CommitHooks,
    ) -> Result<(), TxStepError> {
        let parts = sanitize_target_path(&op.rel_path)?;
        let (&leaf, parents) = parts
            .split_last()
            .ok_or_else(|| path_outside(&op.rel_path, "empty relative path"))?;
        let (tmp_name, _sha) =
            write_restore_tmp_from_fd(src_dir, src_name, &op.rel_path, rollback_fd, op.idx, hooks)?;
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

    fn reconcile_and_rollback_active_tx(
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
        let manifest_bytes =
            read_regular_file_at(tx_fd.as_fd(), MANIFEST_FILE_NAME, TX_ACTIVE_DIR)?;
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
