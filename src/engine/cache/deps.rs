//! The files a cached display list depends on.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::{DirEntryMeta, FileDigest, FileSection, JailedFs, WorkspaceFs};
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, NodeId, ParseMode,
    SourceSpan, ThemeOverlay,
};
use crate::kiwi::convert::RenderOnlyDocument;
use crate::lang::{AkDesignParser, parse_source_with_limits};
use crate::limits::{DesignLimits, HARD_MAX_PROJECT_FILES, RequestMemoryBudget};
use crate::linker::{
    PeekedManifestSnapshot, ProjectGraph, load_project_graph_with_limits, sha256_hex,
};
use crate::variables::merge_theme_overlays_for_doc;

use crate::engine::DesignEngine;
use crate::engine::cache::{MAX_CACHE_DIAG_BYTES, read_cached_diagnostics_with_dep};

const DIR_LISTING_DOMAIN: &[u8] = b"akort-design:dir-listing:v1\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DependencyState {
    /// An existence check and its answer.
    Exists(bool),
    Content {
        len: u64,
        sha256: String,
    },
    /// SHA-256 over the sorted names, with `/` behind a directory, and the cap it was listed with.
    Listing {
        sha256: String,
        cap: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dependency {
    pub(crate) path: String,
    pub(crate) state: DependencyState,
}

impl Dependency {
    pub(crate) fn content_sha256(&self) -> Option<String> {
        match &self.state {
            DependencyState::Content { sha256, .. } => Some(sha256.clone()),
            DependencyState::Exists(_) | DependencyState::Listing { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TraceIncomplete {
    pub(crate) reason: String,
}

impl fmt::Display for TraceIncomplete {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

#[derive(Default)]
struct TraceLog {
    entries: BTreeMap<String, DependencyState>,
    streamed: BTreeMap<String, u64>,
    incomplete: Option<String>,
}

impl TraceLog {
    fn mark_incomplete(&mut self, reason: String) {
        if self.incomplete.is_none() {
            self.incomplete = Some(reason);
        }
    }

    fn record(&mut self, path: &str, state: DependencyState) {
        if self.incomplete.is_some() {
            return;
        }
        match merge_state(path, self.entries.get(path), state) {
            Ok(merged) => {
                self.entries.insert(path.to_owned(), merged);
            }
            Err(err) => self.mark_incomplete(err.reason),
        }
    }

    fn record_streamed(&mut self, path: &str, len: u64) {
        if self.incomplete.is_some() {
            return;
        }
        match self.streamed.get(path) {
            Some(&prev) if prev != len => {
                self.mark_incomplete(format!(
                    "streamed file `{path}` changed length ({prev} -> {len}) during traced load"
                ));
            }
            Some(_) => {}
            None => {
                self.streamed.insert(path.to_owned(), len);
            }
        }
    }
}

pub(crate) struct TracedFs<'a> {
    inner: &'a dyn WorkspaceFs,
    default_dir_cap: usize,
    log: Mutex<TraceLog>,
}

impl<'a> TracedFs<'a> {
    pub(crate) fn new(inner: &'a dyn WorkspaceFs) -> Self {
        Self::with_dir_cap(inner, HARD_MAX_PROJECT_FILES)
    }

    pub(crate) fn with_dir_cap(inner: &'a dyn WorkspaceFs, default_dir_cap: usize) -> Self {
        Self {
            inner,
            default_dir_cap: default_dir_cap.min(HARD_MAX_PROJECT_FILES),
            log: Mutex::new(TraceLog::default()),
        }
    }

    /// Call it before the graph is linked; `None` if any read could not be logged.
    pub(crate) fn finish(self, graph: &ProjectGraph) -> Option<Vec<Dependency>> {
        self.finish_reported(graph).ok()
    }

    /// Same as [`Self::finish`], returning the reason when the trace is incomplete.
    pub(crate) fn finish_reported(
        self,
        graph: &ProjectGraph,
    ) -> Result<Vec<Dependency>, TraceIncomplete> {
        let mut log = match self.log.into_inner() {
            Ok(log) => log,
            Err(_) => {
                return Err(TraceIncomplete {
                    reason: "dependency trace log lock was poisoned".to_owned(),
                });
            }
        };
        if let Some(reason) = log.incomplete {
            return Err(TraceIncomplete { reason });
        }
        for (path, len) in log.streamed {
            let sidecar = graph.sidecar_digests.get(&path);
            let asset = graph.asset_digests.get(&path);
            if let (Some(a), Some(b)) = (sidecar, asset)
                && a != b
            {
                return Err(TraceIncomplete {
                    reason: format!("streamed file `{path}` has conflicting digests in graph"),
                });
            }
            let Some(sha256) = sidecar.or(asset) else {
                return Err(TraceIncomplete {
                    reason: format!("streamed file `{path}` has no recorded digest in graph"),
                });
            };
            let merged = merge_state(
                &path,
                log.entries.get(&path),
                DependencyState::Content {
                    len,
                    sha256: sha256.clone(),
                },
            )?;
            log.entries.insert(path, merged);
        }
        Ok(log
            .entries
            .into_iter()
            .map(|(path, state)| Dependency { path, state })
            .collect())
    }

    fn with_log(&self, f: impl FnOnce(&mut TraceLog)) {
        match self.log.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                guard.mark_incomplete("dependency trace log lock was poisoned".to_owned());
            }
        }
    }

    fn record_content_result(&self, rel_path: &str, bytes: &[u8]) {
        let state = DependencyState::Content {
            len: bytes.len() as u64,
            sha256: sha256_hex(bytes),
        };
        self.with_log(|log| log.record(rel_path, state));
    }

    fn record_error(&self, op: &str, rel_path: &str, err: &DesignError) {
        if matches!(err, DesignError::NotFound(_)) && !is_root_dir_path(rel_path) {
            self.with_log(|log| log.record(rel_path, DependencyState::Exists(false)));
        } else {
            self.with_log(|log| log.mark_incomplete(format!("{op} `{rel_path}` failed: {err}")));
        }
    }
}

impl WorkspaceFs for TracedFs<'_> {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        let result = self.inner.read_bytes(rel_path, max_bytes);
        match &result {
            Ok(bytes) => self.record_content_result(rel_path, bytes),
            Err(err) => self.record_error("read_bytes", rel_path, err),
        }
        result
    }

    fn read_bytes_fixed_cap(&self, rel_path: &str, cap: usize) -> DesignResult<Vec<u8>> {
        let result = self.inner.read_bytes_fixed_cap(rel_path, cap);
        match &result {
            Ok(bytes) => self.record_content_result(rel_path, bytes),
            Err(err) => self.record_error("read_bytes_fixed_cap", rel_path, err),
        }
        result
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        let result = self.inner.read_to_string(rel_path, max_bytes);
        match &result {
            Ok(text) => self.record_content_result(rel_path, text.as_bytes()),
            Err(err) => self.record_error("read_to_string", rel_path, err),
        }
        result
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        let result = self.inner.exists(rel_path);
        match &result {
            Ok(present) => {
                self.with_log(|log| log.record(rel_path, DependencyState::Exists(*present)));
            }
            Err(err) => self.with_log(|log| {
                log.mark_incomplete(format!("exists `{rel_path}` failed: {err}"));
            }),
        }
        result
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        let result = self.inner.list_dir(rel_path);
        match &result {
            Ok(entries) => {
                let state = DependencyState::Listing {
                    sha256: listing_digest(entries),
                    cap: self.default_dir_cap,
                };
                self.with_log(|log| log.record(rel_path, state));
            }
            Err(err) => self.record_error("list_dir", rel_path, err),
        }
        result
    }

    fn list_dir_with_limit(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        let result = self.inner.list_dir_with_limit(rel_path, max_entries);
        match &result {
            Ok(entries) => {
                let state = DependencyState::Listing {
                    sha256: listing_digest(entries),
                    cap: max_entries.min(HARD_MAX_PROJECT_FILES),
                };
                self.with_log(|log| log.record(rel_path, state));
            }
            Err(err) => self.record_error("list_dir_with_limit", rel_path, err),
        }
        result
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        let result = self.inner.open_stream(rel_path);
        match &result {
            Ok(Some(section)) => {
                let len = section.len();
                self.with_log(|log| log.record_streamed(rel_path, len));
            }
            Ok(None) => {}
            Err(err) => self.record_error("open_stream", rel_path, err),
        }
        result
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.with_log(|log| {
            log.mark_incomplete(format!("write_atomic `{rel_path}` ran during traced load"));
        });
        self.inner.write_atomic(rel_path, contents)
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        let result = self.inner.stat_digest(rel_path);
        match &result {
            Ok(digest) => {
                let state = DependencyState::Content {
                    len: digest.len,
                    sha256: digest.sha256.clone(),
                };
                self.with_log(|log| log.record(rel_path, state));
            }
            Err(err) => self.record_error("stat_digest", rel_path, err),
        }
        result
    }

    fn stat_digest_with_limit(&self, rel_path: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        let result = self.inner.stat_digest_with_limit(rel_path, max_bytes);
        match &result {
            Ok(digest) => {
                let state = DependencyState::Content {
                    len: digest.len,
                    sha256: digest.sha256.clone(),
                };
                self.with_log(|log| log.record(rel_path, state));
            }
            Err(err) => self.record_error("stat_digest_with_limit", rel_path, err),
        }
        result
    }
}

/// The path of the first difference. A length is compared before anything is hashed.
pub(crate) fn first_change(
    fs: &JailedFs,
    dependencies: &[Dependency],
) -> DesignResult<Option<String>> {
    for dep in dependencies {
        if dependency_changed(fs, dep)? {
            return Ok(Some(dep.path.clone()));
        }
    }
    Ok(None)
}

fn dependency_changed(fs: &JailedFs, dep: &Dependency) -> DesignResult<bool> {
    match &dep.state {
        DependencyState::Exists(expected) => match fs.exists(&dep.path) {
            Ok(actual) => Ok(actual != *expected),
            Err(DesignError::UnsupportedPlatformJail) => Err(DesignError::UnsupportedPlatformJail),
            Err(_) => Ok(true),
        },
        DependencyState::Content { len, sha256 } => {
            let section = match fs.open_section(&dep.path) {
                Ok(section) => section,
                Err(DesignError::UnsupportedPlatformJail) => {
                    return Err(DesignError::UnsupportedPlatformJail);
                }
                Err(_) => return Ok(true),
            };
            if section.len() != *len {
                return Ok(true);
            }
            match section.digest() {
                Ok(digest) => Ok(digest.len != *len || digest.sha256 != *sha256),
                Err(DesignError::UnsupportedPlatformJail) => {
                    Err(DesignError::UnsupportedPlatformJail)
                }
                Err(_) => Ok(true),
            }
        }
        DependencyState::Listing { sha256, cap } => match fs.list_dir_with_limit(&dep.path, *cap) {
            Ok(entries) => Ok(listing_digest(&entries) != *sha256),
            Err(DesignError::UnsupportedPlatformJail) => Err(DesignError::UnsupportedPlatformJail),
            Err(_) => Ok(true),
        },
    }
}

pub(crate) fn listing_digest(entries: &[DirEntryMeta]) -> String {
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| {
            if entry.is_dir {
                format!("{}/", entry.rel_path)
            } else {
                entry.rel_path.clone()
            }
        })
        .collect();
    names.sort();
    let mut hasher = Sha256::new();
    hasher.update(DIR_LISTING_DOMAIN);
    for name in &names {
        hasher.update(name.as_bytes());
        hasher.update([0_u8]);
    }
    hex::encode(hasher.finalize())
}

pub(crate) fn merge_dependency(
    deps: &mut Vec<Dependency>,
    dep: Dependency,
) -> Result<(), TraceIncomplete> {
    match deps.binary_search_by(|existing| existing.path.cmp(&dep.path)) {
        Ok(idx) => {
            let merged = merge_state(&dep.path, Some(&deps[idx].state), dep.state)?;
            deps[idx].state = merged;
        }
        Err(idx) => deps.insert(idx, dep),
    }
    Ok(())
}

pub(in crate::engine) fn resolve_overlay_with_dep(
    engine: &DesignEngine,
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    limits: &DesignLimits,
) -> DesignResult<(Option<ThemeOverlay>, Option<Dependency>)> {
    let Some(explicit) = overlay else {
        return Ok((None, None));
    };
    let limits = limits.clamped_to_hard_ceilings();
    let Some(rel_path) = explicit.theme_file.as_deref() else {
        if explicit.active_modes.is_empty() && explicit.token_overrides.is_empty() {
            return Ok((None, None));
        }
        let merged = merge_theme_overlays_for_doc(doc, std::slice::from_ref(explicit))?;
        return Ok((Some(merged), None));
    };
    if rel_path.trim().is_empty() {
        return Err(DesignError::Validation(
            "theme_file must not be empty".to_owned(),
        ));
    }
    let (raw_bytes, digest) =
        engine.read_snapshot_with_digest(rel_path, limits.max_source_bytes)?;
    let dep = Dependency {
        path: rel_path.to_owned(),
        state: DependencyState::Content {
            len: digest.len,
            sha256: digest.sha256,
        },
    };
    let raw = String::from_utf8(raw_bytes).map_err(|err| {
        DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })?;
    let parsed =
        parse_source_with_limits(&raw, Some(rel_path), ParseMode::LosslessImport, &limits)?;

    let mut file_overlay = ThemeOverlay::default();
    for (col_name, col) in &parsed.document.collections {
        for (var_name, var_def) in &col.variables {
            let chosen = var_def
                .values_by_mode
                .get(&col.default_mode)
                .or_else(|| var_def.values_by_mode.values().next());
            if let Some(val) = chosen {
                file_overlay
                    .token_overrides
                    .insert(format!("{col_name}.{var_name}"), val.clone());
            }
        }
    }

    let mut merged = merge_theme_overlays_for_doc(doc, &[file_overlay, explicit.clone()])?;
    merged.theme_file = Some(rel_path.to_owned());
    Ok((Some(merged), Some(dep)))
}

fn merge_state(
    path: &str,
    existing: Option<&DependencyState>,
    incoming: DependencyState,
) -> Result<DependencyState, TraceIncomplete> {
    let Some(current) = existing else {
        return Ok(incoming);
    };
    match (current, incoming) {
        (DependencyState::Exists(a), DependencyState::Exists(b)) if *a == b => {
            Ok(DependencyState::Exists(b))
        }
        (
            DependencyState::Exists(true),
            state @ (DependencyState::Content { .. } | DependencyState::Listing { .. }),
        ) => Ok(state),
        (
            state @ (DependencyState::Content { .. } | DependencyState::Listing { .. }),
            DependencyState::Exists(true),
        ) => Ok(state.clone()),
        (
            DependencyState::Content {
                len: l1,
                sha256: s1,
            },
            DependencyState::Content {
                len: l2,
                sha256: s2,
            },
        ) if *l1 == l2 && *s1 == s2 => Ok(DependencyState::Content {
            len: l2,
            sha256: s2,
        }),
        (
            DependencyState::Listing {
                sha256: s1,
                cap: c1,
            },
            DependencyState::Listing {
                sha256: s2,
                cap: c2,
            },
        ) if *s1 == s2 => Ok(DependencyState::Listing {
            sha256: s2,
            cap: (*c1).min(c2),
        }),
        _ => Err(TraceIncomplete {
            reason: format!("conflicting observations for `{path}` during traced load"),
        }),
    }
}

pub(in crate::engine) struct LoadedFigForRender {
    pub(in crate::engine) doc: RenderOnlyDocument,
    pub(in crate::engine) assets: AssetStore,
    pub(in crate::engine) overlay: Option<ThemeOverlay>,
    pub(in crate::engine) artifact: CompiledFigArtifact,
    pub(in crate::engine) section: FileSection,
    pub(in crate::engine) dependencies: Vec<Dependency>,
}

pub(in crate::engine) struct CompileOrigin {
    pub(in crate::engine) cache_key: String,
    pub(in crate::engine) dependencies: Vec<Dependency>,
    pub(in crate::engine) sources: BTreeMap<NodeId, SourceSpan>,
    /// `missing_ids`, then `raised_limits`: the ones that the compiler appended itself.
    pub(in crate::engine) appended: Vec<CapabilityDiagnostic>,
}

pub(in crate::engine) struct CanonicalCompile {
    pub(in crate::engine) artifact: CompiledFigArtifact,
    pub(in crate::engine) diagnostics: Vec<CapabilityDiagnostic>,
    pub(in crate::engine) dependencies: Vec<Dependency>,
    pub(in crate::engine) sources: BTreeMap<NodeId, SourceSpan>,
}

pub(in crate::engine) fn load_graph_maybe_traced(
    fs: &JailedFs,
    file: &str,
    parse_mode: ParseMode,
    budget: &RequestMemoryBudget,
    peeked: &PeekedManifestSnapshot,
    trace: bool,
) -> DesignResult<(
    ProjectGraph,
    Option<Result<Vec<Dependency>, TraceIncomplete>>,
)> {
    let parser = AkDesignParser::new();
    if !trace {
        let graph = load_project_graph_with_limits(
            fs,
            &parser,
            file,
            parse_mode,
            Some(budget),
            &peeked.effective_limits,
            Some(peeked.manifest_sha256.as_deref()),
        )?;
        return Ok((graph, None));
    }
    let traced_fs = TracedFs::with_dir_cap(fs, peeked.effective_limits.max_project_files);
    let graph = load_project_graph_with_limits(
        &traced_fs,
        &parser,
        file,
        parse_mode,
        Some(budget),
        &peeked.effective_limits,
        Some(peeked.manifest_sha256.as_deref()),
    )?;
    let traced = traced_fs.finish_reported(&graph);
    Ok((graph, Some(traced)))
}

pub(in crate::engine) fn fig_render_dependencies(
    file: &str,
    digest: FileDigest,
    theme_dep: Option<Dependency>,
) -> DesignResult<Vec<Dependency>> {
    let mut deps = vec![Dependency {
        path: file.to_owned(),
        state: DependencyState::Content {
            len: digest.len,
            sha256: digest.sha256,
        },
    }];
    if let Some(dep) = theme_dep {
        merge_dependency(&mut deps, dep).map_err(|err| DesignError::Merge(err.reason))?;
    }
    Ok(deps)
}

pub(in crate::engine) fn finalize_canonical_compile(
    engine: &DesignEngine,
    mut origin: CompileOrigin,
    artifact: &CompiledFigArtifact,
    budget: &RequestMemoryBudget,
) -> DesignResult<CanonicalCompile> {
    let mut fs_limits = engine.config().limits.clamped_to_hard_ceilings();
    if fs_limits.max_project_total_bytes < MAX_CACHE_DIAG_BYTES {
        fs_limits.max_project_total_bytes = MAX_CACHE_DIAG_BYTES;
    }
    let fs = engine.fs_for_limits(&fs_limits)?;
    let (mut diagnostics, diag_dep) =
        read_cached_diagnostics_with_dep(&fs, &origin.cache_key, budget)?;
    diagnostics.extend(origin.appended);

    let fig_dep = Dependency {
        path: artifact.path.clone(),
        state: DependencyState::Content {
            len: artifact.bytes_len as u64,
            sha256: artifact.sha256.clone(),
        },
    };
    merge_dependency(&mut origin.dependencies, fig_dep)
        .map_err(|err| DesignError::Merge(err.reason))?;
    merge_dependency(&mut origin.dependencies, diag_dep)
        .map_err(|err| DesignError::Merge(err.reason))?;

    let mut canonical_artifact = artifact.clone();
    canonical_artifact.cache_hit = true;
    Ok(CanonicalCompile {
        artifact: canonical_artifact,
        diagnostics,
        dependencies: origin.dependencies,
        sources: origin.sources,
    })
}

fn is_root_dir_path(rel_path: &str) -> bool {
    rel_path.is_empty() || rel_path == "."
}

#[cfg(test)]
#[path = "deps_tests.rs"]
mod tests;
