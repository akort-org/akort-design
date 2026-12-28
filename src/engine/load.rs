use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read as _};

use crate::assets::{ValidationMode, WorkspaceAssetStore};
use crate::error::{DesignError, DesignResult, ParseDiagnostic};
use crate::fs::is_uncapped_project_file;
use crate::fs::{FileDigest, FileSection, WorkspaceFs as _};
use crate::fs_section::design_from_io;
use crate::ir::{
    AkDesignDocument, AssetSourceHandle, AssetStore, AssetStream, CapabilityDiagnostic, ColorRgba,
    CompiledFigArtifact, FilePrecondition, NodeId, OccurrenceId, Paint, PaintKind, ParseMode,
    ProjectLimitsConfig, RenderBackend, ResolvedView, SplitProject, ThemeOverlay, VariableValue,
};
use crate::kiwi::convert::{
    FigImportSource, RenderOnlyDocument, import_fig_for_render,
    import_fig_source_with_budget_and_limits,
};
use crate::kiwi::render_scan::RenderScope;
use crate::lang::AkDesignParser;
use crate::layout::materialize_node_bindings;
use crate::limits::{
    DesignLimits, HARD_MAX_PROJECT_TOTAL_BYTES, HARD_MAX_SOURCE_BYTES, MAX_SOURCE_BYTES,
    MemoryReservation, RequestMemoryBudget,
};
use crate::linker::{
    LinkedProject, MANIFEST_FILE, PeekedManifestSnapshot, ProjectGraph, link_project_with_limits,
    load_project_graph_with_limits, parse_manifest_toml, sha256_hex,
};

use super::cache::artifact_bytes_len;
use super::cache::deps::{
    LoadedFigForRender, TraceIncomplete, TracedDeps, fig_render_dependencies,
    load_graph_maybe_traced, resolve_overlay_with_dep,
};
use super::{CompileFigOptions, DIGEST_IGNORE_DIRS, DesignEngine, LoadedDocAndPng, RenderRequest};

/// Mirrors `assets::store::ALLOWED_EXTENSIONS`, which is private to that module.
const STREAMED_ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

impl DesignEngine {
    /// Opens a workspace `.fig` for seekable reading after checking the container limits.
    ///
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::LimitExceeded`]
    /// if the file violates `limits`, [`DesignError::Codec`], or [`DesignError::Io`].
    pub fn open_fig_section(
        &self,
        rel_path: &str,
        limits: &DesignLimits,
    ) -> DesignResult<FileSection> {
        let section = self.fs.open_section(rel_path)?;
        section.preflight_fig(&limits.clamped_to_hard_ceilings())?;
        Ok(section)
    }

    /// Loads every lazy asset into `blobs`, charged to `budget`, for callers that only read blobs.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `budget` is exceeded, [`DesignError::Codec`] if a
    /// stream's actual byte length disagrees with its declared length, or [`DesignError::Io`].
    pub fn materialize_assets(
        mut assets: AssetStore,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<AssetStore> {
        while let Some((sha256, source)) = assets.lazy_sources.pop_first() {
            if assets.blobs.contains_key(&sha256) {
                continue;
            }
            let (bytes, reservation) = read_lazy_asset(&sha256, &source, budget)?;
            assets.blobs.insert(sha256, bytes);
            assets.attach_reservation(reservation);
        }
        Ok(assets)
    }

    pub(super) fn effective_budget(
        budget: Option<&RequestMemoryBudget>,
        limits: &DesignLimits,
    ) -> RequestMemoryBudget {
        let cap = limits.clamped_to_hard_ceilings().max_peak_request_bytes;
        match budget {
            Some(b) => b.with_effective_cap(cap),
            None => RequestMemoryBudget::new(cap),
        }
    }

    pub(super) fn peek_manifest_under_fence(&self) -> DesignResult<PeekedManifestSnapshot> {
        let peek_cap = if self.config.allow_manifest_limits
            && self.config.limits.max_source_bytes >= MAX_SOURCE_BYTES
        {
            HARD_MAX_SOURCE_BYTES
        } else {
            self.config
                .limits
                .max_source_bytes
                .clamp(1, HARD_MAX_SOURCE_BYTES)
        };

        let digest = match self.fs.stat_digest_with_limit(MANIFEST_FILE, peek_cap) {
            Ok(digest) => digest,
            Err(DesignError::NotFound(_)) => {
                return Ok(PeekedManifestSnapshot {
                    manifest_precondition: FilePrecondition::Absent,
                    manifest_sha256: None,
                    effective_limits: DesignLimits::resolve_with_manifest(
                        &self.config.limits,
                        self.config.allow_manifest_limits,
                        None,
                    ),
                    raised_limits: None,
                });
            }
            Err(DesignError::LimitExceeded { actual, max, .. }) => {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_SOURCE_BYTES",
                    actual,
                    max,
                });
            }
            Err(err) => return Err(err),
        };

        let bytes = match self.fs.read_bytes(MANIFEST_FILE, peek_cap) {
            Ok(bytes) => bytes,
            Err(DesignError::NotFound(_) | DesignError::LimitExceeded { .. }) => {
                return Err(DesignError::Merge(
                    "manifest `akdesign.toml` changed concurrently during limits peek".to_owned(),
                ));
            }
            Err(err) => return Err(err),
        };

        if sha256_hex(&bytes) != digest.sha256 {
            return Err(DesignError::Merge(
                "manifest `akdesign.toml` changed concurrently during limits peek".to_owned(),
            ));
        }

        let byte_len = bytes.len();
        let text = String::from_utf8(bytes).map_err(|err| {
            let valid_up_to = err.utf8_error().valid_up_to();
            DesignError::Parse(Box::new(ParseDiagnostic {
                file: Some(MANIFEST_FILE.to_owned()),
                line: 1,
                col: 1,
                span: (valid_up_to, valid_up_to),
                message: format!("invalid UTF-8 in {MANIFEST_FILE}: {err}"),
                hint: Some("ensure akdesign.toml is valid UTF-8".to_owned()),
            }))
        })?;
        let loaded = parse_manifest_toml(&text)?;
        let manifest_limits = loaded.validated_limits()?;
        let effective_limits = DesignLimits::resolve_with_manifest(
            &self.config.limits,
            self.config.allow_manifest_limits,
            manifest_limits.as_ref(),
        );
        if byte_len > effective_limits.max_source_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_SOURCE_BYTES",
                actual: byte_len as u64,
                max: effective_limits.max_source_bytes as u64,
            });
        }

        Ok(PeekedManifestSnapshot {
            manifest_precondition: FilePrecondition::from_digest(&digest),
            manifest_sha256: Some(digest.sha256),
            effective_limits,
            raised_limits: self.raised_limits(loaded.manifest.limits.as_ref()),
        })
    }

    fn raised_limits(&self, stated: Option<&ProjectLimitsConfig>) -> Option<CapabilityDiagnostic> {
        let stated = stated.filter(|_| self.config.allow_manifest_limits)?;
        let raised = stated.raised_by(&self.config.limits);
        (!raised.is_empty()).then(|| CapabilityDiagnostic {
            code: "ManifestLimitsRaised".to_owned(),
            node_id: None,
            message: format!(
                "the limits of this run are above those that {MANIFEST_FILE} states, which do not hold: {}",
                raised.join(", ")
            ),
        })
    }

    pub(super) fn verify_manifest_digest_against_peeked(
        existing_digests: &BTreeMap<String, FileDigest>,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<()> {
        if existing_digests
            .get(MANIFEST_FILE)
            .map(|d| d.sha256.as_str())
            != peeked.manifest_sha256.as_deref()
        {
            return Err(DesignError::Merge(
                "manifest `akdesign.toml` changed concurrently after limits peek".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn verify_graph_digests_with_peeked(
        graph: &ProjectGraph,
        existing_digests: &BTreeMap<String, FileDigest>,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<()> {
        Self::verify_manifest_digest_against_peeked(existing_digests, peeked)?;
        verify_graph_digests(graph, existing_digests)
    }

    pub(super) fn read_snapshot_with_digest(
        &self,
        rel_path: &str,
        max_bytes: usize,
    ) -> DesignResult<(Vec<u8>, FileDigest)> {
        let digest = match self.fs.stat_digest_with_limit(rel_path, max_bytes) {
            Ok(digest) => digest,
            Err(DesignError::LimitExceeded { actual, max, .. }) => {
                return Err(DesignError::LimitExceeded {
                    limit: "read_bytes",
                    actual,
                    max,
                });
            }
            Err(err) => return Err(err),
        };
        if digest.len > max_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual: digest.len,
                max: max_bytes as u64,
            });
        }
        let bytes = self.fs.read_bytes(rel_path, max_bytes)?;
        if sha256_hex(&bytes) != digest.sha256 {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
        Ok((bytes, digest))
    }

    pub(super) fn read_bytes_budgeted_with_limits(
        &self,
        rel_path: &str,
        max_bytes: usize,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        let mut fs_limits = limits.clamped_to_hard_ceilings();
        if max_bytes > fs_limits.max_project_total_bytes {
            fs_limits.max_project_total_bytes = max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES);
        }
        let fs = self.fs_for_limits(&fs_limits)?;
        crate::assets::png_budget::read_bytes_budgeted(&fs, rel_path, max_bytes, budget)
    }

    pub(super) fn load_fig_for_render_traced(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        scope: RenderScope<'_>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LoadedFigForRender> {
        let limits = &peeked.effective_limits;
        let eff_budget = Self::effective_budget(Some(budget), limits);
        let section = self.open_fig_section(file, limits)?;
        let digest = section.digest()?;
        let artifact = CompiledFigArtifact {
            path: file.to_owned(),
            sha256: digest.sha256.clone(),
            bytes_len: artifact_bytes_len(digest.len)?,
            cache_hit: false,
        };
        let (doc, assets) =
            import_fig_for_render(FigImportSource::File(&section), scope, &eff_budget, limits)?;
        let (overlay, theme_dep) = resolve_overlay_with_dep(self, &doc, overlay, limits)?;
        let dependencies = fig_render_dependencies(file, digest, theme_dep)?;
        Ok(LoadedFigForRender {
            doc,
            assets,
            overlay,
            artifact,
            section,
            dependencies,
        })
    }

    pub(super) fn load_fig_for_render_with_peeked(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        scope: RenderScope<'_>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<(
        RenderOnlyDocument,
        AssetStore,
        Option<ThemeOverlay>,
        CompiledFigArtifact,
    )> {
        let loaded = self.load_fig_for_render_traced(file, overlay, scope, budget, peeked)?;
        Ok((loaded.doc, loaded.assets, loaded.overlay, loaded.artifact))
    }

    pub(super) fn load_and_link_traced(
        &self,
        file: &str,
        parse_mode: ParseMode,
        budget: Option<&RequestMemoryBudget>,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<(LinkedProject, TracedDeps)> {
        let (linked, traced) = self.load_and_link_impl(file, parse_mode, budget, peeked, true)?;
        Ok((
            linked,
            traced.unwrap_or_else(|| {
                Err(TraceIncomplete {
                    reason: "traced load returned no dependency log".to_owned(),
                })
            }),
        ))
    }

    pub(super) fn load_and_link_with_peeked(
        &self,
        file: &str,
        parse_mode: ParseMode,
        budget: Option<&RequestMemoryBudget>,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LinkedProject> {
        Ok(self
            .load_and_link_impl(file, parse_mode, budget, peeked, false)?
            .0)
    }

    fn load_and_link_impl(
        &self,
        file: &str,
        parse_mode: ParseMode,
        budget: Option<&RequestMemoryBudget>,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
    ) -> DesignResult<(LinkedProject, Option<TracedDeps>)> {
        let existing_digests =
            self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
        Self::verify_manifest_digest_against_peeked(&existing_digests, peeked)?;
        let fs = self.fs_for_limits(&peeked.effective_limits)?;
        let eff_budget = Self::effective_budget(budget, &peeked.effective_limits);
        let (graph, traced) =
            load_graph_maybe_traced(&fs, file, parse_mode, &eff_budget, peeked, trace)?;
        Self::verify_graph_digests_with_peeked(&graph, &existing_digests, peeked)?;
        drop(existing_digests);
        Ok((
            link_project_with_limits(graph, &peeked.effective_limits)?,
            traced,
        ))
    }

    pub(super) fn resolve_diff_subtree_root_with_limits(
        &self,
        doc: &AkDesignDocument,
        raw_id: &str,
        limits: &DesignLimits,
    ) -> DesignResult<Option<NodeId>> {
        let direct = NodeId::new(raw_id);
        if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
            return Ok(Some(direct));
        }
        if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
            node.source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
        }) {
            return Ok(Some(id.clone()));
        }
        let resolved = self.resolve_linked_view_with_limits(doc, None, None, limits)?;
        if resolved.instances.contains_key(&OccurrenceId::new(raw_id))
            || resolved.instances.values().any(|inst| {
                inst.effective_node
                    .source_id
                    .as_ref()
                    .is_some_and(|sid| sid.as_str() == raw_id)
            })
        {
            return Err(DesignError::UnsupportedFeature(format!(
                "semantic diff targets authored nodes or component instances, not expanded instance occurrence `{raw_id}`"
            )));
        }
        Ok(None)
    }

    pub(super) fn load_split_project_verified_with_peeked(
        &self,
        load_assets: bool,
        existing_digests: &BTreeMap<String, FileDigest>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<SplitProject> {
        Self::verify_manifest_digest_against_peeked(existing_digests, peeked)?;
        if peeked.manifest_sha256.is_none() {
            return Err(DesignError::NotFound(format!(
                "{MANIFEST_FILE} not found in workspace"
            )));
        }
        let fs = self.fs_for_limits(&peeked.effective_limits)?;
        let eff_budget = Self::effective_budget(Some(budget), &peeked.effective_limits);
        let parser = AkDesignParser::new();
        let graph = load_project_graph_with_limits(
            &fs,
            &parser,
            MANIFEST_FILE,
            ParseMode::LosslessImport,
            Some(&eff_budget),
            &peeked.effective_limits,
            Some(peeked.manifest_sha256.as_deref()),
        )?;
        Self::verify_graph_digests_with_peeked(&graph, existing_digests, peeked)?;
        let modules = graph
            .modules
            .into_iter()
            .map(|(path, loaded)| (path, loaded.parsed))
            .collect();
        let assets = if load_assets {
            WorkspaceAssetStore::load_from_fs_with_budget(
                &fs,
                &peeked.effective_limits,
                &eff_budget,
            )?
            .into_inner()
        } else {
            AssetStore::new()
        };
        Ok(SplitProject {
            manifest: graph.manifest.manifest,
            modules,
            preservation: graph.preservation,
            assets,
        })
    }

    pub(super) fn collect_workspace_digests_with_limits(
        &self,
        limits: &DesignLimits,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        self.collect_workspace_census(limits, None)
    }

    pub(super) fn collect_workspace_census(
        &self,
        limits: &DesignLimits,
        overrides: Option<&BTreeMap<&str, u64>>,
    ) -> DesignResult<BTreeMap<String, FileDigest>> {
        let limits = limits.clamped_to_hard_ceilings();
        let (max_files, max_bytes) = (
            limits.max_project_files,
            limits.max_project_total_bytes as u64,
        );
        let (mut digests, mut visited_dirs) = (BTreeMap::new(), BTreeSet::new());
        let mut stack = vec![String::new()];
        let (mut total_files, mut total_bytes) = (0usize, 0u64);
        let check = |limit, actual, max| {
            (actual <= max)
                .then_some(())
                .ok_or(DesignError::LimitExceeded { limit, actual, max })
        };

        while let Some(dir) = stack.pop() {
            if !visited_dirs.insert(dir.clone()) {
                continue;
            }
            let entries = match self.fs.list_dir_with_limit(&dir, max_files) {
                Ok(entries) => entries,
                Err(DesignError::NotFound(_)) if !dir.is_empty() => continue,
                Err(err) => return Err(err),
            };
            for entry in entries {
                if entry.is_dir {
                    if !is_ignored_dir(&entry.rel_path) {
                        stack.push(entry.rel_path);
                    }
                    continue;
                }
                let p = entry.rel_path.as_str();
                if p.rsplit_once('/').is_some_and(|(d, _)| is_ignored_dir(d))
                    || is_uncapped_project_file(p, false)
                    || digests.contains_key(p)
                {
                    continue;
                }
                let next_files = total_files.saturating_add(1);
                check("MAX_PROJECT_FILES", next_files as u64, max_files as u64)?;
                let streamed = is_streamed_digest_path(p);
                let stat_res = if let Some(&len) = overrides.and_then(|ov| ov.get(p)) {
                    Ok(FileDigest {
                        len,
                        mtime_nanos: 0,
                        sha256: String::new(),
                    })
                } else if streamed {
                    self.fs.stat_digest_streamed(p)
                } else {
                    self.fs
                        .stat_digest_with_limit(p, max_bytes.saturating_sub(total_bytes) as usize)
                };
                match stat_res {
                    Ok(digest) => {
                        if !streamed {
                            total_bytes = total_bytes.saturating_add(digest.len);
                            check("MAX_PROJECT_TOTAL_BYTES", total_bytes, max_bytes)?;
                        }
                        total_files = next_files;
                        digests.insert(entry.rel_path, digest);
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
                            max: max_bytes,
                        });
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        for (&path, &len) in overrides.into_iter().flatten() {
            if is_ignored_digest_path(path)
                || is_uncapped_project_file(path, false)
                || digests.contains_key(path)
            {
                continue;
            }
            total_files = total_files.saturating_add(1);
            check("MAX_PROJECT_FILES", total_files as u64, max_files as u64)?;
            if !is_streamed_digest_path(path) {
                total_bytes = total_bytes.saturating_add(len);
                check("MAX_PROJECT_TOTAL_BYTES", total_bytes, max_bytes)?;
            }
        }
        Ok(digests)
    }

    pub(super) fn load_doc_and_optional_png_with_peeked(
        &self,
        file: &str,
        node_id: Option<&str>,
        render_backend: Option<RenderBackend>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LoadedDocAndPng> {
        let limits = &peeked.effective_limits;
        let eff_budget = Self::effective_budget(Some(budget), limits);
        if is_fig_path(file) {
            drop(self.collect_and_verify_workspace_digests(peeked)?);
            let section = self.open_fig_section(file, limits)?;
            let (doc, assets) = import_fig_source_with_budget_and_limits(
                FigImportSource::File(&section),
                &eff_budget,
                limits,
            )?;

            let png = if let Some(backend) = render_backend {
                let req = RenderRequest {
                    backend,
                    ..RenderRequest::default()
                };
                Some(self.render_doc_to_png_payload_with_limits(
                    &doc,
                    assets,
                    None,
                    node_id,
                    &req,
                    &eff_budget,
                    limits,
                )?)
            } else {
                drop(assets);
                None
            };
            Ok(LoadedDocAndPng { doc, png })
        } else {
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&eff_budget),
                peeked,
            )?;
            let png = if let Some(backend) = render_backend {
                let req = RenderRequest {
                    backend,
                    ..RenderRequest::default()
                };
                let compiled = self.compile_linked_to_fig_bytes_with_limits(
                    &linked,
                    CompileFigOptions {
                        eff_overlay: None,
                        theme_sha256: None,
                        viewport: None,
                        precomputed_resolved: None,
                        persist_cache: false,
                    },
                    &eff_budget,
                    limits,
                )?;
                let (_artifact, payload) = self.render_compiled_fig_to_png_payload_with_limits(
                    compiled,
                    node_id,
                    &req,
                    &eff_budget,
                    limits,
                )?;
                Some(payload)
            } else {
                None
            };
            Ok(LoadedDocAndPng {
                doc: linked.document,
                png,
            })
        }
    }
}

fn read_lazy_asset(
    sha256: &str,
    source: &AssetSourceHandle,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let AssetStream {
        byte_len,
        mut reader,
    } = source.open()?;
    let over_budget = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: byte_len,
        max: budget.limit_bytes() as u64,
    };
    let expected = usize::try_from(byte_len).map_err(|_| over_budget())?;
    let reservation = budget.try_reserve(expected)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(expected)
        .map_err(|_| over_budget())?;
    reader
        .by_ref()
        .take(byte_len)
        .read_to_end(&mut bytes)
        .map_err(design_from_io)?;
    let extra = io::copy(&mut reader.take(1), &mut io::sink()).map_err(design_from_io)?;
    if bytes.len() != expected || extra != 0 {
        return Err(DesignError::Codec(format!(
            "asset `{sha256}` does not match its declared length of {byte_len} bytes"
        )));
    }
    Ok((bytes, reservation))
}

/// `.fig` containers and workspace images are hashed by streaming, outside the project byte total.
fn is_streamed_digest_path(rel_path: &str) -> bool {
    if is_fig_path(rel_path) {
        return true;
    }
    rel_path
        .strip_prefix("assets/")
        .filter(|name| !name.contains('/'))
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            STREAMED_ASSET_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

fn is_ignored_digest_path(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|segment| DIGEST_IGNORE_DIRS.contains(&segment))
}

pub(super) fn verify_graph_digests(
    graph: &ProjectGraph,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<()> {
    for (rel_path, loaded) in &graph.modules {
        if is_ignored_digest_path(rel_path) {
            continue;
        }
        let matches = existing_digests
            .get(rel_path)
            .is_some_and(|digest| digest.sha256 == loaded.sha256);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
    }
    if let (Some(manifest_path), Some(manifest_sha)) = (
        graph.manifest.manifest_path.as_deref(),
        graph.manifest.manifest_sha256.as_deref(),
    ) {
        let matches = existing_digests
            .get(manifest_path)
            .is_some_and(|digest| digest.sha256 == manifest_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{manifest_path}` changed concurrently during snapshot read"
            )));
        }
    } else if graph.manifest.manifest_path.is_none() && existing_digests.contains_key(MANIFEST_FILE)
    {
        return Err(DesignError::Merge(format!(
            "file `{MANIFEST_FILE}` appeared concurrently during snapshot read"
        )));
    }
    for (sidecar_path, sidecar_sha) in &graph.sidecar_digests {
        if is_ignored_digest_path(sidecar_path) {
            continue;
        }
        let matches = existing_digests
            .get(sidecar_path)
            .is_some_and(|digest| digest.sha256 == *sidecar_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{sidecar_path}` changed concurrently during snapshot read"
            )));
        }
    }
    for (asset_path, asset_sha) in &graph.asset_digests {
        if is_ignored_digest_path(asset_path) {
            continue;
        }
        let matches = existing_digests
            .get(asset_path)
            .is_some_and(|digest| digest.sha256 == *asset_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{asset_path}` changed concurrently during snapshot read"
            )));
        }
    }
    Ok(())
}

fn find_matching_token_override<'a>(
    overrides: &'a BTreeMap<String, VariableValue>,
    col_key: &str,
    col_name: &str,
    var_name: &str,
) -> Option<&'a VariableValue> {
    let mut col_name_match: Option<&'a VariableValue> = None;
    let mut bare_match: Option<&'a VariableValue> = None;
    for (raw_key, value) in overrides {
        let trimmed = raw_key.trim().trim_start_matches('$');
        if let Some(rest) = trimmed.strip_prefix(col_key)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            return Some(value);
        }
        if col_name_match.is_none()
            && let Some(rest) = trimmed.strip_prefix(col_name)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            col_name_match = Some(value);
        }
        if bare_match.is_none() && trimmed == var_name {
            bare_match = Some(value);
        }
    }
    col_name_match.or(bare_match)
}

fn lookup_resolved_color(
    token_ref: &str,
    tokens: &BTreeMap<String, VariableValue>,
) -> Option<ColorRgba> {
    let trimmed = token_ref.trim().trim_start_matches('$');
    if let Some(VariableValue::Color(c)) = tokens.get(trimmed) {
        return Some(*c);
    }
    if let Some((col, rest)) = trimmed.split_once('/')
        && let Some(VariableValue::Color(c)) = tokens.get(&format!("{col}.{rest}"))
    {
        return Some(*c);
    }
    let suffix = format!(".{trimmed}");
    let mut matched = None;
    for (k, v) in tokens {
        if k.ends_with(&suffix)
            && let VariableValue::Color(c) = v
        {
            if matched.is_some() {
                return None;
            }
            matched = Some(*c);
        }
    }
    matched
}

fn materialize_paint_color_from_tokens(
    paint: &mut Paint,
    tokens: &BTreeMap<String, VariableValue>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } => {
            if let Some(resolved) = lookup_resolved_color(tok, tokens) {
                *color = resolved;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_deref()
                    && let Some(resolved) = lookup_resolved_color(tok, tokens)
                {
                    stop.color = resolved;
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

pub(super) fn apply_effective_theme_to_doc(
    doc: &mut AkDesignDocument,
    overlay: &ThemeOverlay,
    resolved: &ResolvedView,
) {
    for (col_key, col) in &mut doc.collections {
        let (prev_default_id, prev_default_name) = col
            .modes
            .iter()
            .find(|m| m.id == col.default_mode || m.name == col.default_mode)
            .map(|m| (m.id.clone(), Some(m.name.clone())))
            .unwrap_or_else(|| {
                if !col.default_mode.is_empty() {
                    (col.default_mode.clone(), None)
                } else if let Some(first) = col.modes.first() {
                    (first.id.clone(), Some(first.name.clone()))
                } else {
                    ("default".to_owned(), None)
                }
            });
        let requested_mode = overlay
            .active_modes
            .get(col_key)
            .or_else(|| overlay.active_modes.get(&col.name));
        if let Some(req) = requested_mode
            && let Some(matched) = col.modes.iter().find(|m| m.id == *req || m.name == *req)
        {
            let target_mode = matched.id.clone();
            if target_mode != prev_default_id {
                let all_modes: Vec<(String, String)> = col
                    .modes
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone()))
                    .collect();
                for var_def in col.variables.values_mut() {
                    let Some(fallback) = var_def
                        .values_by_mode
                        .get(&prev_default_id)
                        .or_else(|| {
                            prev_default_name
                                .as_deref()
                                .and_then(|name| var_def.values_by_mode.get(name))
                        })
                        .or_else(|| var_def.values_by_mode.get(&col.default_mode))
                        .cloned()
                    else {
                        continue;
                    };
                    // Materialize the previous default verbatim into every sparse mode before promoting a new default.
                    for (mode_id, mode_name) in &all_modes {
                        let has_explicit = (!mode_id.is_empty()
                            && var_def.values_by_mode.contains_key(mode_id))
                            || (!mode_name.is_empty()
                                && var_def.values_by_mode.contains_key(mode_name));
                        if !has_explicit {
                            let key = if !mode_id.is_empty() {
                                mode_id.clone()
                            } else {
                                mode_name.clone()
                            };
                            var_def.values_by_mode.insert(key, fallback.clone());
                        }
                    }
                }
            }
            col.default_mode = target_mode;
        }

        let active_mode_id = if !col.default_mode.is_empty() {
            col.default_mode.clone()
        } else if let Some(first) = col.modes.first() {
            first.id.clone()
        } else {
            "default".to_owned()
        };

        let col_name = col.name.clone();
        let mode_ids: Vec<String> = col.modes.iter().map(|m| m.id.clone()).collect();
        for (var_name, var_def) in &mut col.variables {
            if let Some(override_val) =
                find_matching_token_override(&overlay.token_overrides, col_key, &col_name, var_name)
            {
                if mode_ids.is_empty() {
                    var_def
                        .values_by_mode
                        .insert(active_mode_id.clone(), override_val.clone());
                } else {
                    for mid in &mode_ids {
                        var_def
                            .values_by_mode
                            .insert(mid.clone(), override_val.clone());
                    }
                }
            }
        }
    }

    for style in doc.styles.values_mut() {
        for paint in &mut style.paints {
            materialize_paint_color_from_tokens(paint, &resolved.tokens.values);
        }
    }

    let mut node_to_occ: BTreeMap<NodeId, OccurrenceId> = BTreeMap::new();
    let mut stack: Vec<(NodeId, OccurrenceId)> = Vec::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            let occ = OccurrenceId::new(root_id.as_str());
            if node_to_occ.insert(root_id.clone(), occ.clone()).is_none() {
                stack.push((root_id.clone(), occ));
            }
        }
    }
    while let Some((nid, occ)) = stack.pop() {
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                let child_occ = occ.child(cid.as_str());
                if node_to_occ.insert(cid.clone(), child_occ.clone()).is_none() {
                    stack.push((cid.clone(), child_occ));
                }
            }
        }
    }

    for (nid, node) in &mut doc.nodes {
        let occ_id = node_to_occ
            .get(nid)
            .cloned()
            .unwrap_or_else(|| OccurrenceId::new(nid.as_str()));
        let materialized = materialize_node_bindings(node, &occ_id, Some(nid), resolved);
        if let Cow::Owned(updated) = materialized {
            *node = updated;
        }
    }
}

pub(super) fn parse_mode_for_validation(mode: ValidationMode) -> ParseMode {
    match mode {
        ValidationMode::StrictAuthoring => ParseMode::Strict,
        ValidationMode::LosslessImport => ParseMode::LosslessImport,
    }
}

fn is_ignored_dir(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && DIGEST_IGNORE_DIRS.contains(&seg))
}

pub(super) fn is_fig_path(rel_path: &str) -> bool {
    let bytes = rel_path.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".fig")
}
