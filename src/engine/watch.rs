use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::fs::{FileDigest, WorkspaceFs};
use crate::ir::CompiledFigArtifact;
use crate::limits::{DesignLimits, MAX_PROJECT_FILES};
use crate::source_path::{LEGACY_SOURCE_EXT, SOURCE_EXT};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const DEFAULT_WATCH_EXTENSIONS: &[&str] = &[
    SOURCE_EXT,
    LEGACY_SOURCE_EXT,
    ".toml",
    ".json",
    ".png",
    ".jpg",
    ".jpeg",
    ".webp",
];
const DEFAULT_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchConfig {
    pub entrypoint: String,
    pub poll_interval: Duration,
    pub max_files: usize,
    pub watch_extensions: Vec<String>,
    pub ignore_dirs: Vec<String>,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            entrypoint: String::new(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_files: MAX_PROJECT_FILES,
            watch_extensions: DEFAULT_WATCH_EXTENSIONS
                .iter()
                .map(|ext| (*ext).to_owned())
                .collect(),
            ignore_dirs: DEFAULT_IGNORE_DIRS
                .iter()
                .map(|dir| (*dir).to_owned())
                .collect(),
        }
    }
}

impl WatchConfig {
    pub fn new(entrypoint: impl Into<String>) -> Self {
        Self {
            entrypoint: entrypoint.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchChanges {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
}

impl WatchChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty()
    }

    pub fn all_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .added
            .iter()
            .chain(self.modified.iter())
            .chain(self.removed.iter())
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchTickResult {
    pub changes: WatchChanges,
    pub artifact: Option<CompiledFigArtifact>,
}

/// What one [`crate::engine::DesignEngine::watch_step`] found.
#[derive(Debug)]
pub enum WatchStep {
    /// Nothing to say: no change, or a failure that was already returned.
    Idle,
    /// The entrypoint was compiled; the tick holds its artifact.
    Recompiled(WatchTickResult),
    /// The workspace could not be read or compiled; later steps keep watching it.
    Failed(DesignError),
}

#[derive(Debug, Clone)]
pub struct WorkspaceWatcher {
    config: WatchConfig,
    limits: DesignLimits,
    snapshot: BTreeMap<String, FileDigest>,
    compile_pending: bool,
    last_failure: Option<String>,
}

impl WorkspaceWatcher {
    pub fn new(fs: &dyn WorkspaceFs, config: WatchConfig) -> DesignResult<Self> {
        Self::new_with_limits(fs, config, &DesignLimits::default())
    }

    pub fn new_with_limits(
        fs: &dyn WorkspaceFs,
        config: WatchConfig,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let clamped = limits.clamped_to_hard_ceilings();
        let snapshot = scan_workspace_for_config(fs, &config, &clamped)?;
        Ok(Self {
            config,
            limits: clamped,
            snapshot,
            compile_pending: false,
            last_failure: None,
        })
    }

    /// Creates a watcher that has not looked yet, so its first step always compiles; it cannot fail on a broken workspace.
    pub fn unscanned(config: WatchConfig, limits: &DesignLimits) -> Self {
        Self {
            config,
            limits: limits.clamped_to_hard_ceilings(),
            snapshot: BTreeMap::new(),
            compile_pending: true,
            last_failure: None,
        }
    }

    pub fn config(&self) -> &WatchConfig {
        &self.config
    }

    pub fn limits(&self) -> &DesignLimits {
        &self.limits
    }

    pub fn snapshot(&self) -> &BTreeMap<String, FileDigest> {
        &self.snapshot
    }

    fn scan_diff_with_limits(
        &self,
        fs: &dyn WorkspaceFs,
        limits: &DesignLimits,
    ) -> DesignResult<(WatchChanges, BTreeMap<String, FileDigest>)> {
        let next = scan_workspace_for_config(fs, &self.config, limits)?;
        let mut added = Vec::new();
        let mut modified = Vec::new();
        let mut removed = Vec::new();

        for (path, digest) in &next {
            match self.snapshot.get(path) {
                None => added.push(path.clone()),
                Some(prev) if prev != digest => modified.push(path.clone()),
                Some(_) => {}
            }
        }
        for path in self.snapshot.keys() {
            if !next.contains_key(path) {
                removed.push(path.clone());
            }
        }

        Ok((
            WatchChanges {
                added,
                modified,
                removed,
            },
            next,
        ))
    }

    pub fn poll_changes(&mut self, fs: &dyn WorkspaceFs) -> DesignResult<WatchChanges> {
        let limits = self.limits;
        self.poll_changes_with_limits(fs, &limits)
    }

    pub fn poll_changes_with_limits(
        &mut self,
        fs: &dyn WorkspaceFs,
        limits: &DesignLimits,
    ) -> DesignResult<WatchChanges> {
        let (changes, next) = self.scan_diff_with_limits(fs, limits)?;
        self.snapshot = next;
        Ok(changes)
    }

    /// Recompiles after a change and moves the snapshot on only if that succeeds.
    ///
    /// A caller that polls again after an error compiles the same broken source again;
    /// [`crate::engine::DesignEngine::watch_step`] reports it once instead.
    pub fn poll_and_recompile<F, C>(
        &mut self,
        fs: &dyn WorkspaceFs,
        compile_fn: F,
        on_recompile: Option<C>,
    ) -> DesignResult<WatchTickResult>
    where
        F: FnMut(&WatchChanges) -> DesignResult<CompiledFigArtifact>,
        C: FnMut(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>,
    {
        let limits = self.limits;
        self.poll_and_recompile_with_limits(fs, &limits, compile_fn, on_recompile)
    }

    pub fn poll_and_recompile_with_limits<F, C>(
        &mut self,
        fs: &dyn WorkspaceFs,
        limits: &DesignLimits,
        mut compile_fn: F,
        mut on_recompile: Option<C>,
    ) -> DesignResult<WatchTickResult>
    where
        F: FnMut(&WatchChanges) -> DesignResult<CompiledFigArtifact>,
        C: FnMut(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>,
    {
        let (changes, next) = self.scan_diff_with_limits(fs, limits)?;
        if self.compile_pending || !changes.is_empty() {
            let artifact = compile_fn(&changes)?;
            if let Some(cb) = on_recompile.as_mut() {
                cb(&changes, &artifact)?;
            }
            self.snapshot = next;
            self.compile_pending = false;
            self.last_failure = None;
            Ok(WatchTickResult {
                changes,
                artifact: Some(artifact),
            })
        } else {
            self.snapshot = next;
            Ok(WatchTickResult {
                changes,
                artifact: None,
            })
        }
    }

    /// Moves the snapshot on before compiling, so that a failure is final until the next save.
    pub(super) fn step<P>(
        &mut self,
        fs: &dyn WorkspaceFs,
        limits: &DesignLimits,
        manifest: DesignResult<P>,
        compile_fn: impl FnOnce(P) -> DesignResult<CompiledFigArtifact>,
    ) -> WatchStep {
        let manifest_failed = manifest.is_err();
        let (changes, next) = match self.scan_diff_with_limits(fs, limits) {
            Ok(found) => found,
            Err(err) => return self.look_failed(manifest.err().unwrap_or(err)),
        };
        self.snapshot = next;
        let changed = !changes.is_empty();
        if !changed && !self.compile_pending && !manifest_failed {
            return WatchStep::Idle;
        }
        match manifest.and_then(compile_fn) {
            Ok(artifact) => {
                self.compile_pending = false;
                self.last_failure = None;
                WatchStep::Recompiled(WatchTickResult {
                    changes,
                    artifact: Some(artifact),
                })
            }
            // The manifest is read before the scan, which may already have seen its next version.
            Err(err) if manifest_failed => self.failed(err, changed, true),
            Err(err) => {
                // A file that was away only while compiling leaves no change to see: try once more.
                let maybe_passing = matches!(err, DesignError::NotFound(_) | DesignError::Merge(_));
                let retry = maybe_passing && (changed || !self.is_last_failure(&err));
                self.failed(err, changed, retry)
            }
        }
    }

    /// Records that the workspace could not be read; the next step that can read it compiles.
    pub(super) fn look_failed(&mut self, err: DesignError) -> WatchStep {
        self.failed(err, false, true)
    }

    fn is_last_failure(&self, err: &DesignError) -> bool {
        self.last_failure.as_deref() == Some(err.to_string().as_str())
    }

    fn failed(&mut self, err: DesignError, changed: bool, retry: bool) -> WatchStep {
        self.compile_pending = retry;
        if !changed && self.is_last_failure(&err) {
            return WatchStep::Idle;
        }
        self.last_failure = Some(err.to_string());
        WatchStep::Failed(err)
    }

    /// Polls up to `max_ticks` times with [`Self::poll_and_recompile`] and ends at the first error.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn run_bounded<F, C>(
        &mut self,
        fs: &dyn WorkspaceFs,
        max_ticks: usize,
        mut compile_fn: F,
        mut on_recompile: Option<C>,
    ) -> DesignResult<Vec<WatchTickResult>>
    where
        F: FnMut(&WatchChanges) -> DesignResult<CompiledFigArtifact>,
        C: FnMut(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>,
    {
        let mut results = Vec::new();
        for tick in 0..max_ticks {
            let result = self.poll_and_recompile(fs, &mut compile_fn, on_recompile.as_mut())?;
            results.push(result);
            if tick + 1 < max_ticks && !self.config.poll_interval.is_zero() {
                std::thread::sleep(self.config.poll_interval);
            }
        }
        Ok(results)
    }
}

pub fn scan_workspace_with_limits(
    fs: &dyn WorkspaceFs,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<String, FileDigest>> {
    scan_workspace_for_config(fs, &WatchConfig::default(), limits)
}

fn should_ignore_dir(rel_path: &str, ignore_dirs: &[String]) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && ignore_dirs.iter().any(|ignored| ignored == seg))
}

fn matches_watch_extension(rel_path: &str, watch_extensions: &[String]) -> bool {
    if watch_extensions.is_empty() {
        return true;
    }
    let path_bytes = rel_path.as_bytes();
    watch_extensions.iter().any(|ext| {
        let ext_bytes = ext.as_bytes();
        path_bytes.len() >= ext_bytes.len()
            && path_bytes[path_bytes.len() - ext_bytes.len()..].eq_ignore_ascii_case(ext_bytes)
    })
}

fn scan_workspace_for_config(
    fs: &dyn WorkspaceFs,
    config: &WatchConfig,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<String, FileDigest>> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_max_files = if config.max_files == MAX_PROJECT_FILES {
        limits.max_project_files
    } else {
        config.max_files.min(limits.max_project_files)
    };
    let max_total_bytes = limits.max_project_total_bytes as u64;
    let mut snapshot = BTreeMap::new();
    let mut visited_dirs = BTreeSet::new();
    let mut stack = vec![String::new()];
    let mut total_bytes: u64 = 0;

    while let Some(dir) = stack.pop() {
        if !visited_dirs.insert(dir.clone()) {
            continue;
        }
        let entries = match fs.list_dir_with_limit(&dir, effective_max_files) {
            Ok(entries) => entries,
            Err(DesignError::NotFound(_)) if !dir.is_empty() => continue,
            Err(err) => return Err(err),
        };
        for entry in entries {
            if entry.is_dir {
                if !should_ignore_dir(&entry.rel_path, &config.ignore_dirs) {
                    stack.push(entry.rel_path);
                }
                continue;
            }
            if let Some((parent, _)) = entry.rel_path.rsplit_once('/')
                && should_ignore_dir(parent, &config.ignore_dirs)
            {
                continue;
            }
            if !matches_watch_extension(&entry.rel_path, &config.watch_extensions) {
                continue;
            }
            if snapshot.contains_key(&entry.rel_path) {
                continue;
            }
            if snapshot.len() >= effective_max_files {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_FILES",
                    actual: snapshot.len().saturating_add(1) as u64,
                    max: effective_max_files as u64,
                });
            }
            let remaining = max_total_bytes.saturating_sub(total_bytes) as usize;
            match fs.stat_digest_with_limit(&entry.rel_path, remaining) {
                Ok(digest) => {
                    let next_total = total_bytes.saturating_add(digest.len);
                    if next_total > max_total_bytes {
                        return Err(DesignError::LimitExceeded {
                            limit: "MAX_PROJECT_TOTAL_BYTES",
                            actual: next_total,
                            max: max_total_bytes,
                        });
                    }
                    total_bytes = next_total;
                    snapshot.insert(entry.rel_path, digest);
                }
                Err(DesignError::NotFound(_)) => continue,
                Err(DesignError::LimitExceeded {
                    limit: "MAX_PROJECT_TOTAL_BYTES",
                    actual,
                    ..
                }) => {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_PROJECT_TOTAL_BYTES",
                        actual: total_bytes.saturating_add(actual),
                        max: max_total_bytes,
                    });
                }
                Err(err) => return Err(err),
            }
        }
    }

    Ok(snapshot)
}
