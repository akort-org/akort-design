//! Draws a request from a cached display list, or records and stores one.

use std::collections::BTreeMap;

use crate::assets::WorkspaceAssetStore;
use crate::error::{DesignError, DesignResult};
use crate::fs::FileSection;
use crate::ir::{
    AssetStore, CapabilityDiagnostic, CompiledFigArtifact, EmojiSource, NodeId,
    ResolvedRenderBackend, SourceSpan, ThemeOverlay, extend_diagnostics_dedup, without_file_only,
};
use crate::kiwi::convert::{FigImportSource, RenderOnlyDocument, import_fig_for_render};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::PeekedManifestSnapshot;
use crate::raster::RasterOptions;
use crate::raster::display_list::MAX_FRAME_METADATA_BYTES;
use crate::raster::display_list::codec::ListDecodeError;
use crate::raster::exact::noise_field::has_test_override;
use crate::raster::frame::{FrameTap, render_frame};
use crate::text_icons::emoji::emoji_fingerprint;
use crate::text_icons::shaper::FontState;

use super::cache::DESIGN_CACHE_DIR;
use super::cache::deps::{CanonicalCompile, Dependency, DependencyState, LoadedFigForRender};
use super::cache::fig_write::UnkeptFig;
use super::cache::list_entry::FrameEntry;
use super::cache::list_key::{ListKeyInput, build_identity, list_request_key};
use super::cache::list_store::{
    CacheHit, LookupOutcome, StoreOutcome, cache_corrupt_diag, cache_stale_diag,
    cache_unavailable_diag, lookup_list_entry, store_list_entry,
};
use super::compile::CompiledForRender;
use super::filter::{
    enforce_frame_surface_limits, resolve_authored_target_input, validate_render_request,
};
use super::load::is_fig_path;
use super::render::check_compiled_fig;
use super::{
    CompiledFig, DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};

mod capture;

/// The render worked without the cache of compiled files, and the display-list cache was not asked for.
const DIAG_FIG_CACHE_UNAVAILABLE: &str = "CompiledFigCacheUnavailable";

pub(super) use capture::EntryCaptureError;
use capture::{CapturedFrame, EntryMeta, EntryTap};

pub(super) struct Drawn {
    pub(super) result: RenderResult,
    /// What was drawn, encoded; with `keep_entry` also where the cache is off.
    pub(super) entry: Option<FrameEntry>,
    /// Why `entry` is `None` when `keep_entry` was requested.
    pub(super) entry_error: Option<EntryCaptureError>,
    pub(super) assets: WorkspaceAssetStore,
    pub(super) budget: RequestMemoryBudget,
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

struct ColdFigSource {
    loaded: LoadedFigForRender,
    load_diagnostics: Vec<CapabilityDiagnostic>,
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    _gpu_prewarm: crate::raster::gpu::GpuPrewarm,
}

struct ColdAkDesignSource {
    compiled: CompiledFig,
    section: FileSection,
    canonical: Option<Result<CanonicalCompile, String>>,
    unkept: Option<UnkeptSource>,
    resolved_node_id: Option<String>,
    sources: BTreeMap<NodeId, SourceSpan>,
}

/// About a compiled file that the design cache could not take.
struct UnkeptSource {
    reason: String,
    sources: BTreeMap<NodeId, SourceSpan>,
}

enum ColdSource {
    Fig(Box<ColdFigSource>),
    AkDesign(Box<ColdAkDesignSource>),
}

struct HitRead {
    hit: Box<CacheHit>,
    limits: DesignLimits,
    budget: RequestMemoryBudget,
    font_state: FontState,
}

enum ReadLockOutcome {
    Hit(Box<HitRead>),
    Cold {
        loaded: Box<ColdLoaded>,
        plan: StorePlan,
    },
}

enum HitDrop {
    /// The entry is of no use any more and is written again.
    Replace(CapabilityDiagnostic),
    Unavailable(CapabilityDiagnostic),
}

struct ColdInputs {
    doc: RenderOnlyDocument,
    assets: AssetStore,
    overlay: Option<ThemeOverlay>,
    artifact: CompiledFigArtifact,
    load_diags: Vec<CapabilityDiagnostic>,
    section: FileSection,
    sources: BTreeMap<NodeId, SourceSpan>,
    canonical: Result<CanonicalCompile, String>,
    unkept_reason: Option<String>,
    resolved_node_id: Option<String>,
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

        // Creating a device takes longer than checking an entry, so both run at once. Held until the frame is drawn.
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        let mut _gpu_prewarm = None;
        let outcome = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let limits = peeked.effective_limits.clamped_to_hard_ceilings();
            let eff_budget = Self::effective_budget(None, &limits);
            validate_render_request(req)?;
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            {
                _gpu_prewarm = Some(crate::raster::gpu::prewarm(req.backend));
            }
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
                    match lookup_list_entry(&fs, &key, &eff_budget, &metadata, || {
                        emoji_fingerprint(
                            self.emoji_source(req),
                            &self.config.font_dirs,
                            &eff_budget,
                        )
                    }) {
                        LookupOutcome::Hit(hit) => {
                            return Ok(ReadLockOutcome::Hit(Box::new(HitRead {
                                hit,
                                limits,
                                budget: eff_budget,
                                font_state,
                            })));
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
            Ok(ReadLockOutcome::Cold {
                loaded: Box::new(loaded),
                plan,
            })
        })?;

        match outcome {
            ReadLockOutcome::Hit(hit_read) => {
                let HitRead {
                    hit,
                    limits,
                    budget,
                    font_state,
                } = *hit_read;
                match self.try_replay_hit(*hit, req, &limits, budget, &font_state, keep_entry) {
                    Ok(drawn) => Ok(drawn),
                    Err(drop_reason) => {
                        // Hit memory and its request budget are dropped before the cold fallback starts.
                        self.cold_fallback_after_hit_drop(
                            file,
                            node_id,
                            req,
                            drop_reason,
                            keep_entry,
                        )
                    }
                }
            }
            ReadLockOutcome::Cold { loaded, plan } => {
                self.finish_cold_draw(*loaded, node_id, req, plan, keep_entry)
            }
        }
    }

    /// The emoji fonts that `req` asks for, or else those of the engine.
    pub(super) fn emoji_source<'r>(&'r self, req: &'r RenderRequest) -> &'r EmojiSource {
        req.emoji.as_ref().unwrap_or(&self.config.emoji)
    }

    fn prepare_request_key(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        peeked: &PeekedManifestSnapshot,
        budget_cap: usize,
    ) -> Result<([u8; 32], FontState), CapabilityDiagnostic> {
        let _span = crate::perf::span(crate::perf::Stage::CacheKeyHash);
        if has_test_override() {
            return Err(cache_unavailable_diag("noise test override is active"));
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
            &self.config,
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
            ColdSource::Fig(Box::new(ColdFigSource {
                loaded,
                load_diagnostics: peeked.raised_limits.clone().into_iter().collect(),
                #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                _gpu_prewarm: gpu_prewarm,
            }))
        } else {
            let CompiledForRender {
                compiled,
                origin,
                unkept,
                resolved_node_id,
                sources,
            } = self.compile_fig_artifact_for_render(
                file,
                node_id,
                req.overlay.as_ref(),
                req.viewport.as_ref(),
                &budget,
                peeked,
                need_trace,
            )?;
            ColdSource::AkDesign(Box::new(match unkept {
                None => {
                    let section = self.open_compiled_fig_section(&compiled.artifact, &limits)?;
                    let canonical = origin.map(|origin| match origin {
                        Ok(origin) => self
                            .canonical_compile(origin, &compiled.artifact, &budget, &limits)
                            .map_err(|err| {
                                format!("failed to finalize canonical compile state: {err}")
                            }),
                        Err(incomplete) => {
                            Err(format!("incomplete dependency trace: {incomplete}"))
                        }
                    });
                    ColdAkDesignSource {
                        compiled,
                        section,
                        canonical,
                        unkept: None,
                        resolved_node_id,
                        sources,
                    }
                }
                Some(UnkeptFig { section, reason }) => {
                    section.preflight_fig(&limits)?;
                    check_compiled_fig(&section, &compiled.artifact)?;
                    ColdAkDesignSource {
                        compiled,
                        section,
                        canonical: None,
                        unkept: Some(UnkeptSource { reason, sources }),
                        resolved_node_id,
                        sources: BTreeMap::new(),
                    }
                }
            }))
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
            emoji: self.emoji_source(req).clone(),
            font_dirs: self.config.font_dirs.clone(),
        };
        let (mut decode_corrupt, mut decode_limit, mut list_commands) = (None, None, 0u64);
        let drawn = render_frame(
            head.frame,
            &opts,
            &assets,
            || {
                let _span = crate::perf::span(crate::perf::Stage::CacheDlRead);
                let list = hit.entry.list(&opts.budget).map_err(|err| match err {
                    ListDecodeError::Limit(e) => {
                        decode_limit = Some(e);
                        DesignError::Render("cached display-list decode exceeded budget".to_owned())
                    }
                    other => {
                        decode_corrupt = Some(other.to_string());
                        DesignError::Codec(other.to_string())
                    }
                })?;
                list_commands = list.commands.len() as u64;
                Ok(list)
            },
            &|| head.halo_pad,
        )
        .map_err(|err| {
            if let Some(msg) = decode_corrupt {
                HitDrop::Replace(cache_corrupt_diag(msg))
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
            // Else each further call would draw twice for as long as the stored backend is away.
            let detail = format!(
                "drawn by {:?}, but {:?} is what draws now",
                head.drawn_by, drawn.backend_used
            );
            return Err(HitDrop::Replace(cache_stale_diag("backend", Some(&detail))));
        }

        let mut output = drawn
            .into_output(&budget, self.png_compression())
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

        crate::perf::count(crate::perf::Counter::DisplayListCommands, list_commands);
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
                HitDrop::Replace(diag) => match self.prepare_request_key(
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

        let effective_node = match inputs.resolved_node_id {
            Some(resolved_id) => Some(resolved_id),
            None => node_id
                .map(|raw| resolve_authored_target_input(&inputs.doc, raw))
                .transpose()?,
        };
        let target = effective_node
            .as_deref()
            .or_else(|| inputs.doc.pages.first().map(|p| p.id.as_str()));
        let resolved = self.resolve_linked_view_scoped(
            &inputs.doc,
            inputs.overlay.as_ref(),
            req.viewport.as_ref(),
            &limits,
            target.as_ref().map(std::slice::from_ref),
        )?;
        let asset_store = WorkspaceAssetStore::from_asset_store(inputs.assets);
        let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
        let sources = (!inputs.sources.is_empty()).then_some(&inputs.sources);
        let can_store = plan.wants_store() && inputs.unkept_reason.is_none();
        let mut tap = (can_store || keep_entry).then(|| EntryTap {
            sources,
            metadata: metadata.clone(),
            assets: asset_store.as_asset_store(),
            collect_images: can_store,
            emoji: self.emoji_source(req),
            font_dirs: &self.config.font_dirs,
            budget: &budget,
            captured: None,
        });
        let frame = self.draw_resolved_with_limits(
            &inputs.doc,
            &resolved,
            &asset_store,
            effective_node.as_deref(),
            req,
            &budget,
            &limits,
            tap.as_mut().map(|t| t as &mut dyn FrameTap),
        )?;
        let mut output = frame.output;
        extend_diagnostics_dedup(&mut output.diagnostics, inputs.load_diags);

        if can_store {
            #[cfg(test)]
            test_hooks::run_before_store();
        }

        let captured = tap.map(|t| t.captured.unwrap_or(Err(EntryCaptureError::NotRecorded)));
        let (list_cache, cache_diags, entry, entry_error) = self.finalize_cold_cache(
            plan,
            captured,
            inputs.canonical,
            &inputs.section,
            inputs.unkept_reason,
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
        captured: Option<Result<CapturedFrame, EntryCaptureError>>,
        canonical: Result<CanonicalCompile, String>,
        section: &FileSection,
        unkept_reason: Option<String>,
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
        Option<EntryCaptureError>,
    ) {
        let keep_mem = |cap: Option<Result<CapturedFrame, EntryCaptureError>>| -> (
            Option<FrameEntry>,
            Option<EntryCaptureError>,
        ) {
            if !keep_entry {
                return (None, None);
            }
            let container = if artifact.path.is_empty() {
                "<not kept>".to_owned()
            } else {
                artifact.path.clone()
            };
            let dep = Dependency {
                path: container.clone(),
                state: DependencyState::Content {
                    len: artifact.bytes_len as u64,
                    sha256: artifact.sha256.clone(),
                },
            };
            match cap
                .unwrap_or(Err(EntryCaptureError::NotCaptured))
                .and_then(|f| {
                    f.assemble(EntryMeta {
                        key: [0u8; 32],
                        container,
                        dependencies: vec![dep],
                        drawn_by,
                        artifact: artifact.clone(),
                        load_diagnostics: Vec::new(),
                        metadata,
                    })
                }) {
                Ok(entry) => (Some(entry), None),
                Err(reason) => (None, Some(reason)),
            }
        };

        if let Some(reason) = unkept_reason {
            let (e, err) = keep_mem(captured);
            let (status, diags) = report_unkept(plan, &reason);
            return (status, diags, e, err);
        }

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
            .unwrap_or(Err(EntryCaptureError::NotCaptured))
            .and_then(|f| {
                f.assemble(EntryMeta {
                    key,
                    container: artifact.path.clone(),
                    dependencies: canonical.dependencies,
                    drawn_by,
                    artifact: canonical.artifact,
                    load_diagnostics: without_file_only(canonical.diagnostics),
                    metadata,
                })
            }) {
            Ok(entry) => entry,
            Err(reason) => {
                diags.push(cache_unavailable_diag(&reason));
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
        ColdSource::Fig(fig) => {
            let ColdFigSource {
                loaded,
                load_diagnostics,
                #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                    _gpu_prewarm: _prewarm,
            } = *fig;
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
                sources: BTreeMap::new(),
                canonical,
                unkept_reason: None,
                resolved_node_id: None,
            })
        }
        ColdSource::AkDesign(ak) => {
            let ColdAkDesignSource {
                compiled,
                section,
                canonical,
                unkept,
                resolved_node_id,
                sources: compiled_sources,
            } = *ak;
            let scope_target = resolved_node_id.as_deref().or(node_id);
            let targets = scope_target.as_ref().map(std::slice::from_ref);
            let scope =
                RenderScope::for_targets(targets, req.viewport.is_some(), req.known_scale());
            let (mut doc, assets) =
                import_fig_for_render(FigImportSource::File(&section), scope, budget, limits)?;
            doc.mark_compiled_from_akdesign();
            let canonical =
                canonical.unwrap_or_else(|| Err("dependency trace was not requested".to_owned()));
            let (sources, unkept_reason) = match (unkept, &canonical) {
                (Some(unkept), _) => (unkept.sources, Some(unkept.reason)),
                (None, Ok(canonical)) => (canonical.sources.clone(), None),
                (None, Err(_)) => (compiled_sources, None),
            };
            Ok(ColdInputs {
                doc,
                assets,
                overlay: None,
                artifact: compiled.artifact,
                load_diags: without_file_only(compiled.diagnostics),
                section,
                sources,
                canonical,
                unkept_reason,
                resolved_node_id,
            })
        }
    }
}

/// Status and diagnostics of a render whose compiled file the design cache could not take, for `reason`.
fn report_unkept(plan: StorePlan, reason: &str) -> (ListCacheStatus, Vec<CapabilityDiagnostic>) {
    let message =
        format!("the compiled `.fig` could not be kept in `{DESIGN_CACHE_DIR}`: {reason}");
    let (prior, unavailable) = match plan {
        StorePlan::Off => {
            let diag = CapabilityDiagnostic {
                code: DIAG_FIG_CACHE_UNAVAILABLE.to_owned(),
                node_id: None,
                message,
            };
            return (ListCacheStatus::Off, vec![diag]);
        }
        StorePlan::SkipUnavailable(mut diag) => {
            diag.message = format!("{}; {message}", diag.message);
            (None, diag)
        }
        StorePlan::Store { prior_diag, .. } => (prior_diag, cache_unavailable_diag(message)),
    };
    let diags = prior.into_iter().chain([unavailable]).collect();
    (ListCacheStatus::Unavailable, diags)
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
mod test_hooks;

#[cfg(test)]
mod readonly_tests;

#[cfg(test)]
mod unkept_tests;

#[cfg(test)]
#[path = "list_render_tests.rs"]
mod tests;
