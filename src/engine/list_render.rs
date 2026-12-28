//! Draws a request from a cached display list, or records and stores one.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::assets::{WorkspaceAssetStore, normalize_asset_hash};
use crate::error::{DesignError, DesignResult};
use crate::fs::FileSection;
use crate::ir::{
    AssetStore, CapabilityDiagnostic, CompiledFigArtifact, NodeCrumb, NodeId,
    ResolvedRenderBackend, SourceSpan, ThemeOverlay, extend_diagnostics_dedup,
};
use crate::kiwi::convert::{
    FigImportSource, RenderOnlyDocument, StoredImage, import_fig_for_render,
};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::linker::PeekedManifestSnapshot;
use crate::raster::RasterOptions;
use crate::raster::display_list::codec::{ListDecodeError, Writer, encode_list, encode_nodes};
use crate::raster::display_list::{DisplayList, MAX_FRAME_METADATA_BYTES, NodeNotes};
use crate::raster::exact::noise_field::has_test_override;
use crate::raster::frame::{FrameHead, FrameTap, render_frame};
use crate::text_icons::emoji::installed_emoji_fingerprint;
use crate::text_icons::shaper::FontState;

use super::cache::deps::{CanonicalCompile, Dependency, DependencyState, LoadedFigForRender};
use super::cache::list_entry::{EntryHead, FrameEntry, MAX_LIST_ENTRY_BYTES};
use super::cache::list_key::{ListKeyInput, build_identity, list_request_key};
use super::cache::list_store::{
    CacheHit, LookupOutcome, StoreOutcome, cache_corrupt_diag, cache_unavailable_diag,
    lookup_list_entry, store_list_entry,
};
use super::filter::{enforce_frame_surface_limits, validate_render_request};
use super::load::is_fig_path;
use super::{
    CompiledFig, DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};

pub(super) struct Drawn {
    pub(super) result: RenderResult,
    /// What was drawn, encoded; with `keep_entry` also where the cache is off.
    pub(super) entry: Option<FrameEntry>,
    /// Why `entry` is `None` when `keep_entry` was requested.
    pub(super) entry_error: Option<String>,
    pub(super) assets: WorkspaceAssetStore,
    pub(super) budget: RequestMemoryBudget,
}

struct CapturedFrame {
    frame: FrameHead,
    halo_pad: u32,
    outside: Vec<NodeCrumb>,
    list_bytes: Vec<u8>,
    nodes_bytes: Vec<u8>,
    _encode_reservation: MemoryReservation,
    images: Vec<StoredImage>,
    emoji_fonts: Option<String>,
}

impl CapturedFrame {
    fn assemble(
        self,
        key: [u8; 32],
        container: String,
        dependencies: Vec<Dependency>,
        drawn_by: ResolvedRenderBackend,
        artifact: CompiledFigArtifact,
        load_diagnostics: Vec<CapabilityDiagnostic>,
        metadata: &RequestMemoryBudget,
    ) -> Result<FrameEntry, String> {
        let head = EntryHead {
            key,
            dependencies,
            container,
            images: self.images,
            emoji_fonts: self.emoji_fonts,
            frame: self.frame,
            halo_pad: self.halo_pad,
            drawn_by,
            outside: self.outside,
            artifact,
            load_diagnostics,
        };
        FrameEntry::assemble(head, &self.list_bytes, &self.nodes_bytes, metadata)
            .map_err(|err| err.to_string())
    }
}

struct EntryTap<'a> {
    sources: Option<&'a BTreeMap<NodeId, SourceSpan>>,
    metadata: RequestMemoryBudget,
    assets: &'a AssetStore,
    captured: Option<Result<CapturedFrame, String>>,
}

impl FrameTap for EntryTap<'_> {
    fn notes(&self) -> NodeNotes<'_> {
        NodeNotes::Details {
            sources: self.sources,
        }
    }

    fn metadata(&self) -> &RequestMemoryBudget {
        &self.metadata
    }

    fn recorded(
        &mut self,
        frame: FrameHead,
        list: &DisplayList,
        halo_pad: u32,
        outside: Vec<NodeCrumb>,
    ) {
        self.captured = Some((|| {
            let mut list_bytes = Vec::new();
            let image_names = encode_list(
                list,
                &mut Writer::new(&mut list_bytes, MAX_LIST_ENTRY_BYTES),
            )
            .map_err(|err| err.to_string())?;
            let mut nodes_bytes = Vec::new();
            let remaining = MAX_LIST_ENTRY_BYTES.saturating_sub(list_bytes.len());
            encode_nodes(list, &mut Writer::new(&mut nodes_bytes, remaining))
                .map_err(|err| err.to_string())?;
            let encode_reservation = self
                .metadata
                .try_reserve(list_bytes.len().saturating_add(nodes_bytes.len()))
                .map_err(|err| err.to_string())?;
            let images = collect_stored_images(self.assets, image_names)?;
            let emoji_fonts = if list.uses_emoji_fonts() {
                Some(installed_emoji_fingerprint().map_err(|err| err.to_string())?)
            } else {
                None
            };
            Ok(CapturedFrame {
                frame,
                halo_pad,
                outside,
                list_bytes,
                nodes_bytes,
                _encode_reservation: encode_reservation,
                images,
                emoji_fonts,
            })
        })());
    }
}

fn collect_stored_images(
    assets: &AssetStore,
    image_names: BTreeSet<String>,
) -> Result<Vec<StoredImage>, String> {
    let mut pending: VecDeque<String> = image_names.into_iter().collect();
    let mut rows: BTreeMap<String, StoredImage> = BTreeMap::new();
    while let Some(raw_key) = pending.pop_front() {
        let key = if assets.contains(&raw_key) || assets.thumbnail_of(&raw_key).is_some() {
            raw_key
        } else if let Some(norm) = normalize_asset_hash(&raw_key)
            && (assets.contains(&norm) || assets.thumbnail_of(&norm).is_some())
        {
            norm
        } else {
            raw_key
        };
        if rows.contains_key(&key) {
            continue;
        }
        let thumbnail = assets.thumbnail_of(&key).map(str::to_owned);
        if let Some(thumb) = &thumbnail {
            pending.push_back(thumb.clone());
        }
        if assets.blobs.contains_key(&key) {
            return Err(format!("in-memory image blob `{key}` has no archive entry"));
        }
        let entry = match assets.lazy_sources.get(&key) {
            Some(source) => match source.archive_entry() {
                Ok(Some(archive)) => Some(archive),
                Ok(None) => return Err(format!("image `{key}` comes from a non-archive source")),
                Err(err) => return Err(format!("failed to read archive entry for `{key}`: {err}")),
            },
            None => None,
        };
        rows.insert(
            key.clone(),
            StoredImage {
                key,
                entry,
                thumbnail,
            },
        );
    }
    Ok(rows.into_values().collect())
}

enum StorePlan {
    Off,
    SkipUnavailable(CapabilityDiagnostic),
    Store {
        key: [u8; 32],
        font_state: FontState,
        prior_diag: Option<CapabilityDiagnostic>,
        is_rebuild: bool,
    },
}

impl StorePlan {
    fn wants_store(&self) -> bool {
        matches!(self, Self::Store { .. })
    }
}

struct ColdLoaded {
    limits: DesignLimits,
    budget: RequestMemoryBudget,
    source: ColdSource,
}

enum ColdSource {
    Fig {
        loaded: LoadedFigForRender,
        load_diagnostics: Vec<CapabilityDiagnostic>,
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        _gpu_prewarm: crate::raster::gpu::GpuPrewarm,
    },
    AkDesign {
        compiled: CompiledFig,
        section: FileSection,
        canonical: Option<Result<CanonicalCompile, String>>,
    },
}

enum ReadLockOutcome {
    Hit {
        hit: CacheHit,
        limits: DesignLimits,
        budget: RequestMemoryBudget,
        font_state: FontState,
    },
    Cold {
        loaded: ColdLoaded,
        plan: StorePlan,
    },
}

enum HitDrop {
    Corrupt(CapabilityDiagnostic),
    Unavailable(CapabilityDiagnostic),
}

struct ColdInputs {
    doc: RenderOnlyDocument,
    assets: AssetStore,
    overlay: Option<ThemeOverlay>,
    artifact: CompiledFigArtifact,
    load_diags: Vec<CapabilityDiagnostic>,
    section: FileSection,
    canonical: Result<CanonicalCompile, String>,
}

impl DesignEngine {
    /// `render` and `inspect_at` start here.
    pub(super) fn draw(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: Option<&RequestMemoryBudget>,
        keep_entry: bool,
    ) -> DesignResult<Drawn> {
        let cache_enabled = budget.is_none() && req.list_cache == ListCacheMode::ReadWrite;
        if !cache_enabled {
            let loaded = self.tx.with_read_lock(|| {
                let peeked = self.peek_manifest_under_fence()?;
                let limits = peeked.effective_limits.clamped_to_hard_ceilings();
                let eff_budget = Self::effective_budget(budget, &limits);
                validate_render_request(req)?;
                self.load_cold_under_read_lock(
                    file, node_id, req, &peeked, limits, eff_budget, keep_entry,
                )
            })?;
            return self.finish_cold_draw(loaded, node_id, req, StorePlan::Off, keep_entry);
        }

        let outcome = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let limits = peeked.effective_limits.clamped_to_hard_ceilings();
            let eff_budget = Self::effective_budget(None, &limits);
            validate_render_request(req)?;
            let plan = match self.prepare_request_key(
                file,
                node_id,
                req,
                &peeked,
                eff_budget.limit_bytes(),
            ) {
                Err(diag) => StorePlan::SkipUnavailable(diag),
                Ok((key, font_state)) => {
                    let fs = self.fs_for_limits(&limits)?;
                    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
                    match lookup_list_entry(&fs, &key, &eff_budget, &metadata) {
                        LookupOutcome::Hit(hit) => {
                            return Ok(ReadLockOutcome::Hit {
                                hit,
                                limits,
                                budget: eff_budget,
                                font_state,
                            });
                        }
                        LookupOutcome::Miss => StorePlan::Store {
                            key,
                            font_state,
                            prior_diag: None,
                            is_rebuild: false,
                        },
                        LookupOutcome::Stale(d) | LookupOutcome::Corrupt(d) => StorePlan::Store {
                            key,
                            font_state,
                            prior_diag: Some(d),
                            is_rebuild: true,
                        },
                        LookupOutcome::Unavailable(d) => StorePlan::SkipUnavailable(d),
                    }
                }
            };
            let need_trace = plan.wants_store() || keep_entry;
            let loaded = self.load_cold_under_read_lock(
                file, node_id, req, &peeked, limits, eff_budget, need_trace,
            )?;
            Ok(ReadLockOutcome::Cold { loaded, plan })
        })?;

        match outcome {
            ReadLockOutcome::Hit {
                hit,
                limits,
                budget,
                font_state,
            } => match self.try_replay_hit(hit, req, &limits, budget, &font_state, keep_entry) {
                Ok(drawn) => Ok(drawn),
                Err(drop_reason) => {
                    // Hit memory and its request budget are dropped before the cold fallback starts.
                    self.cold_fallback_after_hit_drop(file, node_id, req, drop_reason, keep_entry)
                }
            },
            ReadLockOutcome::Cold { loaded, plan } => {
                self.finish_cold_draw(loaded, node_id, req, plan, keep_entry)
            }
        }
    }

    fn prepare_request_key(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        peeked: &PeekedManifestSnapshot,
        budget_cap: usize,
    ) -> Result<([u8; 32], FontState), CapabilityDiagnostic> {
        if has_test_override() {
            return Err(cache_unavailable_diag(
                "noise or seed test override is active",
            ));
        }
        let program_identity = build_identity().map_err(cache_unavailable_diag)?;
        let font_state = self.shaper.font_state().map_err(cache_unavailable_diag)?;
        let input = ListKeyInput::from_peeked(
            &program_identity,
            file,
            node_id,
            req,
            peeked,
            budget_cap,
            &font_state,
        );
        Ok((list_request_key(&input), font_state))
    }

    #[allow(clippy::too_many_arguments)]
    fn load_cold_under_read_lock(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        peeked: &PeekedManifestSnapshot,
        limits: DesignLimits,
        budget: RequestMemoryBudget,
        need_trace: bool,
    ) -> DesignResult<ColdLoaded> {
        #[cfg(test)]
        test_hooks::count_cold_load();

        let source = if is_fig_path(file) {
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            let gpu_prewarm = crate::raster::gpu::prewarm(req.backend);
            let targets = node_id.as_ref().map(std::slice::from_ref);
            let scope =
                RenderScope::for_targets(targets, req.viewport.is_some(), req.known_scale());
            let loaded = self.load_fig_for_render_traced(
                file,
                req.overlay.as_ref(),
                scope,
                &budget,
                peeked,
            )?;
            ColdSource::Fig {
                loaded,
                load_diagnostics: peeked.raised_limits.clone().into_iter().collect(),
                #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                _gpu_prewarm: gpu_prewarm,
            }
        } else {
            let (compiled, origin) = if need_trace {
                let (c, o) = self.compile_fig_artifact_traced(
                    file,
                    req.overlay.as_ref(),
                    req.viewport.as_ref(),
                    &budget,
                    peeked,
                )?;
                (c, Some(o))
            } else {
                let c = self.compile_fig_artifact_with_peeked(
                    file,
                    req.overlay.as_ref(),
                    req.viewport.as_ref(),
                    &budget,
                    peeked,
                )?;
                (c, None)
            };
            let section = self.open_compiled_fig_section(&compiled.artifact, &limits)?;
            let canonical = origin.map(|origin| match origin {
                Ok(origin) => self
                    .canonical_compile(origin, &compiled.artifact, &budget)
                    .map_err(|err| format!("failed to finalize canonical compile state: {err}")),
                Err(incomplete) => Err(format!("incomplete dependency trace: {incomplete}")),
            });
            ColdSource::AkDesign {
                compiled,
                section,
                canonical,
            }
        };
        Ok(ColdLoaded {
            limits,
            budget,
            source,
        })
    }

    fn try_replay_hit(
        &self,
        hit: CacheHit,
        req: &RenderRequest,
        limits: &DesignLimits,
        budget: RequestMemoryBudget,
        key_font_state: &FontState,
        keep_entry: bool,
    ) -> Result<Drawn, HitDrop> {
        #[cfg(test)]
        test_hooks::run_before_hit_replay();

        let unavail = |msg: String| HitDrop::Unavailable(cache_unavailable_diag(msg));
        let head = hit.entry.head();
        enforce_frame_surface_limits(head.frame, req, limits)
            .map_err(|err| unavail(format!("cached frame failed request limits: {err}")))?;
        if !fonts_unchanged(&self.shaper, key_font_state) {
            return Err(unavail(
                "fonts changed before cached display-list replay".to_owned(),
            ));
        }

        #[cfg(test)]
        test_hooks::count_hit_replay();

        let assets = WorkspaceAssetStore::from_asset_store(hit.assets);
        let opts = RasterOptions {
            scale: req.scale,
            max_edge: req.max_edge,
            background: req.background,
            budget: budget.clone(),
            backend: req.backend,
            rounding: req.rounding,
            look: req.look,
        };
        let (mut decode_corrupt, mut decode_limit) = (None, None);
        let drawn = render_frame(
            head.frame,
            &opts,
            &assets,
            || {
                hit.entry.list(&opts.budget).map_err(|err| match err {
                    ListDecodeError::Limit(e) => {
                        decode_limit = Some(e);
                        DesignError::Render("cached display-list decode exceeded budget".to_owned())
                    }
                    other => {
                        decode_corrupt = Some(other.to_string());
                        DesignError::Codec(other.to_string())
                    }
                })
            },
            &|| head.halo_pad,
        )
        .map_err(|err| {
            if let Some(msg) = decode_corrupt {
                HitDrop::Corrupt(cache_corrupt_diag(msg))
            } else if let Some(limit_err) = decode_limit {
                unavail(limit_err.to_string())
            } else {
                unavail(format!("cached display-list replay failed: {err}"))
            }
        })?;

        if drawn.is_budget_bound {
            return Err(unavail(
                "cached display-list replay was memory-budget-bound".to_owned(),
            ));
        }
        if drawn.backend_used != head.drawn_by {
            return Err(unavail(format!(
                "cached display-list replay used {:?} instead of stored {:?}",
                drawn.backend_used, head.drawn_by
            )));
        }

        let mut output = drawn
            .into_output(&budget)
            .map_err(|err| unavail(format!("cached display-list PNG encoding failed: {err}")))?;
        if !fonts_unchanged(&self.shaper, key_font_state) {
            return Err(unavail(
                "fonts changed during cached display-list replay".to_owned(),
            ));
        }
        extend_diagnostics_dedup(
            &mut output.diagnostics,
            self.shaper.font_diagnostics().to_vec(),
        );
        extend_diagnostics_dedup(&mut output.diagnostics, head.load_diagnostics.clone());

        let artifact = head.artifact.clone();
        Ok(Drawn {
            result: RenderResult {
                artifact,
                output,
                list_cache: ListCacheStatus::Hit,
            },
            entry: keep_entry.then_some(hit.entry),
            entry_error: None,
            assets,
            budget,
        })
    }

    fn cold_fallback_after_hit_drop(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        drop_reason: HitDrop,
        keep_entry: bool,
    ) -> DesignResult<Drawn> {
        let (loaded, plan) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let limits = peeked.effective_limits.clamped_to_hard_ceilings();
            let budget = Self::effective_budget(None, &limits);
            validate_render_request(req)?;
            let plan = match &drop_reason {
                HitDrop::Corrupt(diag) => match self.prepare_request_key(
                    file,
                    node_id,
                    req,
                    &peeked,
                    budget.limit_bytes(),
                ) {
                    Ok((key, font_state)) => StorePlan::Store {
                        key,
                        font_state,
                        prior_diag: Some(diag.clone()),
                        is_rebuild: true,
                    },
                    Err(unavail) => StorePlan::SkipUnavailable(unavail),
                },
                HitDrop::Unavailable(diag) => StorePlan::SkipUnavailable(diag.clone()),
            };
            let need_trace = plan.wants_store() || keep_entry;
            let loaded = self.load_cold_under_read_lock(
                file, node_id, req, &peeked, limits, budget, need_trace,
            )?;
            Ok((loaded, plan))
        })?;
        self.finish_cold_draw(loaded, node_id, req, plan, keep_entry)
    }

    fn finish_cold_draw(
        &self,
        loaded: ColdLoaded,
        node_id: Option<&str>,
        req: &RenderRequest,
        plan: StorePlan,
        keep_entry: bool,
    ) -> DesignResult<Drawn> {
        let ColdLoaded {
            limits,
            budget,
            source,
        } = loaded;
        let inputs = unpack_cold_source(source, node_id, req, &budget, &limits)?;

        #[cfg(test)]
        test_hooks::count_layout_and_record();

        let target = node_id.or_else(|| inputs.doc.pages.first().map(|p| p.id.as_str()));
        let resolved = self.resolve_linked_view_scoped(
            &inputs.doc,
            inputs.overlay.as_ref(),
            req.viewport.as_ref(),
            &limits,
            target.as_ref().map(std::slice::from_ref),
        )?;
        let asset_store = WorkspaceAssetStore::from_asset_store(inputs.assets);
        let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
        let sources = inputs
            .canonical
            .as_ref()
            .ok()
            .filter(|c| !c.sources.is_empty())
            .map(|c| &c.sources);
        let mut tap = (plan.wants_store() || keep_entry).then(|| EntryTap {
            sources,
            metadata: metadata.clone(),
            assets: asset_store.as_asset_store(),
            captured: None,
        });
        let frame = self.draw_resolved_with_limits(
            &inputs.doc,
            &resolved,
            &asset_store,
            node_id,
            req,
            &budget,
            &limits,
            tap.as_mut().map(|t| t as &mut dyn FrameTap),
        )?;
        let mut output = frame.output;
        extend_diagnostics_dedup(&mut output.diagnostics, inputs.load_diags);

        if plan.wants_store() {
            #[cfg(test)]
            test_hooks::run_before_store();
        }

        let captured = tap.map(|t| {
            t.captured.unwrap_or_else(|| {
                Err("display list was not recorded for cache capture".to_owned())
            })
        });
        let (list_cache, cache_diags, entry, entry_error) = self.finalize_cold_cache(
            plan,
            captured,
            inputs.canonical,
            &inputs.section,
            &inputs.artifact,
            frame.is_budget_bound,
            output.backend_used,
            &limits,
            &metadata,
            keep_entry,
        );
        extend_diagnostics_dedup(&mut output.diagnostics, cache_diags);
        Ok(Drawn {
            result: RenderResult {
                artifact: inputs.artifact,
                output,
                list_cache,
            },
            entry,
            entry_error,
            assets: asset_store,
            budget,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_cold_cache(
        &self,
        plan: StorePlan,
        captured: Option<Result<CapturedFrame, String>>,
        canonical: Result<CanonicalCompile, String>,
        section: &FileSection,
        artifact: &CompiledFigArtifact,
        is_budget_bound: bool,
        drawn_by: ResolvedRenderBackend,
        limits: &DesignLimits,
        metadata: &RequestMemoryBudget,
        keep_entry: bool,
    ) -> (
        ListCacheStatus,
        Vec<CapabilityDiagnostic>,
        Option<FrameEntry>,
        Option<String>,
    ) {
        let keep_mem =
            |cap: Option<Result<CapturedFrame, String>>| -> (Option<FrameEntry>, Option<String>) {
                if !keep_entry {
                    return (None, None);
                }
                let dep = Dependency {
                    path: artifact.path.clone(),
                    state: DependencyState::Content {
                        len: artifact.bytes_len as u64,
                        sha256: artifact.sha256.clone(),
                    },
                };
                match cap
                    .unwrap_or_else(|| Err("display list was not captured".to_owned()))
                    .and_then(|f| {
                        f.assemble(
                            [0u8; 32],
                            artifact.path.clone(),
                            vec![dep],
                            drawn_by,
                            artifact.clone(),
                            Vec::new(),
                            metadata,
                        )
                    }) {
                    Ok(entry) => (Some(entry), None),
                    Err(reason) => (None, Some(reason)),
                }
            };

        let (key, font_state, prior_diag, is_rebuild) = match plan {
            StorePlan::Off => {
                let (e, err) = keep_mem(captured);
                return (ListCacheStatus::Off, Vec::new(), e, err);
            }
            StorePlan::SkipUnavailable(diag) => {
                let (e, err) = keep_mem(captured);
                return (ListCacheStatus::Unavailable, vec![diag], e, err);
            }
            StorePlan::Store {
                key,
                font_state,
                prior_diag,
                is_rebuild,
            } => (key, font_state, prior_diag, is_rebuild),
        };

        let mut diags: Vec<CapabilityDiagnostic> = prior_diag.into_iter().collect();
        let canonical = match check_store_safety(
            &self.shaper,
            &font_state,
            is_budget_bound,
            section,
            artifact,
        )
        .and(canonical)
        {
            Ok(c) => c,
            Err(reason) => {
                diags.push(cache_unavailable_diag(reason));
                let (e, err) = keep_mem(captured);
                return (ListCacheStatus::Unavailable, diags, e, err);
            }
        };
        let entry = match captured
            .unwrap_or_else(|| Err("display list was not captured".to_owned()))
            .and_then(|f| {
                f.assemble(
                    key,
                    artifact.path.clone(),
                    canonical.dependencies,
                    drawn_by,
                    canonical.artifact,
                    canonical.diagnostics,
                    metadata,
                )
            }) {
            Ok(entry) => entry,
            Err(reason) => {
                diags.push(cache_unavailable_diag(reason.clone()));
                return (
                    ListCacheStatus::Unavailable,
                    diags,
                    None,
                    keep_entry.then_some(reason),
                );
            }
        };

        let status = match self.fs_for_limits(limits) {
            Err(err) => {
                diags.push(cache_unavailable_diag(err));
                ListCacheStatus::Unavailable
            }
            Ok(fs) => match store_list_entry(&fs, &entry) {
                StoreOutcome::Stored { trim_warning, .. } => {
                    diags.extend(trim_warning);
                    if is_rebuild {
                        ListCacheStatus::Rebuilt
                    } else {
                        ListCacheStatus::Stored
                    }
                }
                StoreOutcome::Unavailable(diag) => {
                    diags.push(diag);
                    ListCacheStatus::Unavailable
                }
            },
        };
        (status, diags, keep_entry.then_some(entry), None)
    }
}

fn unpack_cold_source(
    source: ColdSource,
    node_id: Option<&str>,
    req: &RenderRequest,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<ColdInputs> {
    match source {
        ColdSource::Fig {
            loaded,
            load_diagnostics,
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                _gpu_prewarm: _prewarm,
        } => {
            let canonical = Ok(CanonicalCompile {
                artifact: loaded.artifact.clone(),
                diagnostics: load_diagnostics.clone(),
                dependencies: loaded.dependencies,
                sources: BTreeMap::new(),
            });
            Ok(ColdInputs {
                doc: loaded.doc,
                assets: loaded.assets,
                overlay: loaded.overlay,
                artifact: loaded.artifact,
                load_diags: load_diagnostics,
                section: loaded.section,
                canonical,
            })
        }
        ColdSource::AkDesign {
            compiled,
            section,
            canonical,
        } => {
            let targets = node_id.as_ref().map(std::slice::from_ref);
            let scope =
                RenderScope::for_targets(targets, req.viewport.is_some(), req.known_scale());
            let (mut doc, assets) =
                import_fig_for_render(FigImportSource::File(&section), scope, budget, limits)?;
            doc.mark_compiled_from_akdesign();
            Ok(ColdInputs {
                doc,
                assets,
                overlay: None,
                artifact: compiled.artifact,
                load_diags: compiled.diagnostics,
                section,
                canonical: canonical
                    .unwrap_or_else(|| Err("dependency trace was not requested".to_owned())),
            })
        }
    }
}

fn check_store_safety(
    shaper: &crate::text_icons::CosmicTextShaper,
    key_font_state: &FontState,
    is_budget_bound: bool,
    section: &FileSection,
    artifact: &CompiledFigArtifact,
) -> Result<(), String> {
    if is_budget_bound {
        return Err("render was memory-budget-bound".to_owned());
    }
    if !fonts_unchanged(shaper, key_font_state) {
        return Err("fonts changed during render".to_owned());
    }
    let rehash = section.digest().map_err(|err| {
        format!(
            "container `{}` could not be re-hashed before storing: {err}",
            artifact.path
        )
    })?;
    if rehash.len != artifact.bytes_len as u64 || rehash.sha256 != artifact.sha256 {
        return Err(format!(
            "container `{}` changed before cache store",
            artifact.path
        ));
    }
    Ok(())
}

fn fonts_unchanged(shaper: &crate::text_icons::CosmicTextShaper, expected: &FontState) -> bool {
    shaper.font_state().is_ok_and(|now| now == *expected)
}

#[cfg(test)]
mod test_hooks {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static COUNTS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
        static BEFORE_HIT: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
        static BEFORE_STORE: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct Counters {
        pub(super) cold_loads: usize,
        pub(super) layout_and_records: usize,
        pub(super) hit_replays: usize,
    }

    fn bump(idx: usize) {
        COUNTS.with(|c| {
            let mut v = c.get();
            v[idx] += 1;
            c.set(v);
        });
    }

    pub(super) fn reset_counters() {
        COUNTS.with(|c| c.set([0; 3]));
    }
    pub(super) fn counters() -> Counters {
        let [cold_loads, layout_and_records, hit_replays] = COUNTS.with(Cell::get);
        Counters {
            cold_loads,
            layout_and_records,
            hit_replays,
        }
    }
    pub(super) fn count_cold_load() {
        bump(0);
    }
    pub(super) fn count_layout_and_record() {
        bump(1);
    }
    pub(super) fn count_hit_replay() {
        bump(2);
    }
    pub(super) fn run_before_hit_replay() {
        BEFORE_HIT.with(|s| {
            if let Some(h) = s.borrow_mut().as_mut() {
                h();
            }
        });
    }
    pub(super) fn run_before_store() {
        BEFORE_STORE.with(|s| {
            if let Some(h) = s.borrow_mut().as_mut() {
                h();
            }
        });
    }

    pub(super) struct HookGuard(bool);
    impl Drop for HookGuard {
        fn drop(&mut self) {
            let slot = if self.0 { &BEFORE_HIT } else { &BEFORE_STORE };
            slot.with(|s| *s.borrow_mut() = None);
        }
    }
    pub(super) fn on_before_hit_replay(f: impl FnMut() + 'static) -> HookGuard {
        BEFORE_HIT.with(|s| *s.borrow_mut() = Some(Box::new(f)));
        HookGuard(true)
    }
    pub(super) fn on_before_store(f: impl FnMut() + 'static) -> HookGuard {
        BEFORE_STORE.with(|s| *s.borrow_mut() = Some(Box::new(f)));
        HookGuard(false)
    }
}

#[cfg(test)]
#[path = "list_render_tests.rs"]
mod tests;
