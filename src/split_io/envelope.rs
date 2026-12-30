use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde::Serialize;

use super::baselines::{
    BaselineDigests, Charged, HeapMeter, OldNodeIndices, ReconciledBaselines, SourceBaselines,
    build_old_node_indices, claimed_wire_guids, compute_charged_baseline_digests,
    has_any_baselines, initial_baselines, reconcile_preserved_baselines,
};
use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{
    AkDesignDocument, CompactWireStore, DerivedSymbolText, DerivedTextData, DocumentColorProfile,
    FieldPresenceMask, ModuleKind, NodeId, ParsedModule, PluginDataRecord, PreservedFigData,
    RawBlobRef, RawWireField, SavedLayoutGeometry, SplitProject, WireGuid,
};
use crate::kiwi::convert::STATED_LOOK_LEVEL;
use crate::kiwi::{WireStoreReader, decode_binary_schema_with_limits, try_default_fig_schema};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::linker::{LoadedManifest, LoadedModule, MANIFEST_FILE, ProjectGraph, link_project};
use crate::split_io::declared_pages;

/// Serializes the fig envelope sidecar; the reservation covers exactly the returned bytes.
pub fn serialize_fig_envelope_sidecar(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let reconciled = if has_any_baselines(preserved) {
        let tracked = collect_tracked_wire_guids(preserved, budget)?;
        let indices = build_old_node_indices(preserved, None, budget)?;
        reconcile_preserved_baselines(
            preserved,
            doc,
            None,
            &SourceBaselines::from_preserved(preserved),
            &indices.value,
            &tracked.value,
            budget,
        )?
    } else {
        initial_baselines(preserved, doc, budget)?
    };
    encode_fig_envelope_sidecar(preserved, &reconciled.value, budget)
}

/// Sync-back variant of [`serialize_fig_envelope_sidecar`]; `None` when nothing is preserved.
pub fn serialize_sync_back_fig_envelope_sidecar(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Vec<u8>, MemoryReservation)>> {
    let Some(base_preserved) = edited_doc
        .preserved
        .as_deref()
        .or(project.preservation.as_deref())
    else {
        return Ok(None);
    };
    let reconciled = reconcile_sync_back_baselines(base_preserved, edited_doc, project, budget)?;
    encode_fig_envelope_sidecar(base_preserved, &reconciled.value, budget).map(Some)
}

fn reconcile_sync_back_baselines(
    base_preserved: &PreservedFigData,
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<ReconciledBaselines<'static>>> {
    let indices = build_old_node_indices(base_preserved, Some(project), budget)?;
    let mut tracked = collect_tracked_wire_guids(base_preserved, budget)?;

    let computed;
    let source_baselines = if has_any_baselines(base_preserved) {
        SourceBaselines::from_preserved(base_preserved)
    } else {
        let project_preserved = project.preservation.as_deref();
        if tracked.value.is_empty()
            && let Some(project_preserved) = project_preserved
        {
            tracked = collect_tracked_wire_guids(project_preserved, budget)?;
        }
        computed = match project_preserved {
            Some(project_preserved)
                if edited_doc.preserved.is_some() && has_any_baselines(project_preserved) =>
            {
                carry_over_project_baselines(
                    base_preserved,
                    project_preserved,
                    &indices.value,
                    budget,
                )?
            }
            _ => compute_retained_pre_edit_baselines(
                base_preserved,
                edited_doc,
                project,
                &indices.value,
                &tracked.value,
                budget,
            )?,
        };
        SourceBaselines::from_digests(&computed.value)
    };

    reconcile_preserved_baselines(
        base_preserved,
        edited_doc,
        Some(project),
        &source_baselines,
        &indices.value,
        &tracked.value,
        budget,
    )
}

fn collect_tracked_wire_guids(
    preserved: &PreservedFigData,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BTreeSet<WireGuid>>> {
    let mut meter = HeapMeter::new(budget)?;
    meter.charge_map::<WireGuid, ()>(preserved.source_to_wire.len())?;
    Ok(meter.finish(preserved.source_to_wire.values().copied().collect()))
}

/// Field-for-field mirror of [`PreservedFigData`] that borrows everything it writes.
#[derive(Serialize)]
struct FigEnvelopeView<'a> {
    #[serde(with = "crate::ir::wire_types::bytes_b64")]
    schema_blob: &'a [u8],
    container_version: u32,
    color_profile: DocumentColorProfile,
    wire_store: &'a CompactWireStore,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    node_unmodeled_fields: &'a BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    node_field_presence: &'a BTreeMap<WireGuid, FieldPresenceMask>,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    derived_text: &'a BTreeMap<WireGuid, DerivedTextData>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    derived_symbol_text: &'a BTreeMap<String, DerivedSymbolText>,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    saved_geometry: &'a BTreeMap<WireGuid, SavedLayoutGeometry>,
    extra_blobs: &'a BTreeMap<u32, RawBlobRef>,
    resource_guids: &'a BTreeMap<String, WireGuid>,
    mode_order: &'a BTreeMap<String, Vec<String>>,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    plugin_data: &'a BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    #[serde(with = "crate::ir::wire_types::wire_guid_map")]
    shared_plugin_data: &'a BTreeMap<WireGuid, BTreeMap<String, BTreeMap<String, String>>>,
    preserved_videos: &'a BTreeMap<String, String>,
    asset_wire_to_sha256: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    image_thumbnails: &'a BTreeMap<String, String>,
    source_to_wire: &'a BTreeMap<NodeId, WireGuid>,
    baseline_node_digests: &'a BTreeMap<NodeId, String>,
    baseline_collection_digests: &'a BTreeMap<String, String>,
    baseline_variable_digests: &'a BTreeMap<String, String>,
    baseline_style_digests: &'a BTreeMap<String, String>,
    text_level: u32,
}

impl<'a> FigEnvelopeView<'a> {
    fn new(preserved: &'a PreservedFigData, reconciled: &'a ReconciledBaselines<'_>) -> Self {
        // No `..`: a new PreservedFigData field must fail the build here, not vanish from the file.
        let PreservedFigData {
            schema_blob,
            container_version,
            color_profile: _,
            wire_store,
            node_unmodeled_fields,
            node_field_presence,
            derived_text,
            derived_symbol_text,
            saved_geometry,
            extra_blobs,
            resource_guids,
            mode_order,
            plugin_data,
            shared_plugin_data,
            preserved_videos,
            asset_wire_to_sha256,
            image_thumbnails,
            source_to_wire: _,
            baseline_node_digests: _,
            baseline_collection_digests: _,
            baseline_variable_digests: _,
            baseline_style_digests: _,
            text_level,
        } = preserved;
        Self {
            schema_blob,
            container_version: *container_version,
            color_profile: reconciled.color_profile,
            wire_store,
            node_unmodeled_fields,
            node_field_presence,
            derived_text,
            derived_symbol_text,
            saved_geometry,
            extra_blobs,
            resource_guids,
            mode_order,
            plugin_data,
            shared_plugin_data,
            preserved_videos,
            asset_wire_to_sha256,
            image_thumbnails,
            source_to_wire: &reconciled.source_to_wire,
            baseline_node_digests: &reconciled.digests.nodes,
            baseline_collection_digests: &reconciled.digests.collections,
            baseline_variable_digests: &reconciled.digests.variables,
            baseline_style_digests: &reconciled.digests.styles,
            text_level: *text_level,
        }
    }
}

#[derive(Default)]
struct ByteCounter {
    len: usize,
}

impl io::Write for ByteCounter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.len = self.len.saturating_add(data.len());
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Appends into preallocated space and refuses to grow past `limit`.
struct ExactWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl io::Write for ExactWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other(format!(
                "second pass exceeds the {} bytes counted by the first",
                self.limit
            )));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_fig_envelope_sidecar(
    preserved: &PreservedFigData,
    reconciled: &ReconciledBaselines<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let codec_error = |err: serde_json::Error| {
        DesignError::Codec(format!("failed to serialize fig envelope sidecar: {err}"))
    };
    let view = FigEnvelopeView::new(preserved, reconciled);
    let mut counter = ByteCounter::default();
    serde_json::to_writer_pretty(&mut counter, &view).map_err(codec_error)?;
    let expected = counter.len;

    let reservation = budget.try_reserve(expected)?;
    let mut out = ExactWriter {
        bytes: Vec::new(),
        limit: expected,
    };
    out.bytes
        .try_reserve_exact(expected)
        .map_err(|_| DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: expected as u64,
            max: budget.limit_bytes() as u64,
        })?;
    serde_json::to_writer_pretty(&mut out, &view).map_err(codec_error)?;
    if out.bytes.len() != expected {
        return Err(DesignError::Codec(format!(
            "fig envelope sidecar passes disagree in length: counted {expected}, wrote {}",
            out.bytes.len()
        )));
    }
    Ok((out.bytes, reservation))
}

pub(super) fn has_retained_wire_record(preserved: &PreservedFigData, wg: WireGuid) -> bool {
    preserved.has_wire_node(wg)
        || preserved.node_unmodeled_fields.contains_key(&wg)
        || preserved.node_field_presence.contains_key(&wg)
        || preserved.derived_text.contains_key(&wg)
        || preserved.saved_geometry.contains_key(&wg)
        || preserved.plugin_data.contains_key(&wg)
        || preserved.shared_plugin_data.contains_key(&wg)
}

fn effective_schema_bytes(preserved: &PreservedFigData) -> &[u8] {
    if preserved.schema_blob.is_empty() {
        KIWI_SCHEMA_BIN
    } else {
        &preserved.schema_blob
    }
}

struct WireRecordComparer<'a> {
    a: &'a PreservedFigData,
    b: &'a PreservedFigData,
    budget: &'a RequestMemoryBudget,
    a_reader: Option<Option<WireStoreReader>>,
    b_reader: Option<Option<WireStoreReader>>,
}

impl<'a> WireRecordComparer<'a> {
    fn new(
        a: &'a PreservedFigData,
        b: &'a PreservedFigData,
        budget: &'a RequestMemoryBudget,
    ) -> Self {
        Self {
            a,
            b,
            budget,
            a_reader: None,
            b_reader: None,
        }
    }

    fn open_reader(
        preserved: &PreservedFigData,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<WireStoreReader> {
        // The caller already admitted this store; only its request budget may still reject it.
        let limits = DesignLimits::hard_max();
        let decoded = if preserved.schema_blob.is_empty() {
            None
        } else {
            Some(decode_binary_schema_with_limits(
                &preserved.schema_blob,
                budget,
                &limits,
            )?)
        };
        let schema = match decoded.as_ref() {
            Some((schema, _)) => schema,
            None => try_default_fig_schema()?,
        };
        WireStoreReader::open(schema, &preserved.wire_store, budget, &limits)
    }

    /// `None` means the store is undecodable, so its records count as different.
    fn cached_reader<'r>(
        slot: &'r mut Option<Option<WireStoreReader>>,
        preserved: &PreservedFigData,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Option<&'r WireStoreReader>> {
        if slot.is_none() {
            *slot = Some(match Self::open_reader(preserved, budget) {
                Ok(reader) => Some(reader),
                Err(err @ DesignError::LimitExceeded { .. }) => return Err(err),
                Err(_) => None,
            });
        }
        Ok(slot.as_ref().and_then(Option::as_ref))
    }

    fn same_wire_node_slices(&mut self, wg: WireGuid) -> DesignResult<bool> {
        let a_slices = self
            .a
            .wire_store
            .node_slices
            .get(&wg)
            .map_or(&[][..], Vec::as_slice);
        let b_slices = self
            .b
            .wire_store
            .node_slices
            .get(&wg)
            .map_or(&[][..], Vec::as_slice);
        if a_slices.is_empty() && b_slices.is_empty() {
            return Ok(true);
        }
        if a_slices.len() != b_slices.len()
            || !a_slices
                .iter()
                .zip(b_slices)
                .all(|(x, y)| x.is_removed == y.is_removed && x.range.len == y.range.len)
        {
            return Ok(false);
        }
        if !self.a.wire_store.data_sha256.is_empty()
            && self.a.wire_store.data_sha256 == self.b.wire_store.data_sha256
            && a_slices == b_slices
        {
            return Ok(true);
        }
        let Some(a_reader) = Self::cached_reader(&mut self.a_reader, self.a, self.budget)? else {
            return Ok(false);
        };
        let Some(b_reader) = Self::cached_reader(&mut self.b_reader, self.b, self.budget)? else {
            return Ok(false);
        };
        let a_iter = a_reader.node_slice_bytes(&self.a.wire_store, wg);
        let b_iter = b_reader.node_slice_bytes(&self.b.wire_store, wg);
        Ok(a_iter.len() == b_iter.len()
            && a_iter.zip(b_iter).all(|(x, y)| match (x, y) {
                (Ok(xb), Ok(yb)) => xb == yb,
                _ => false,
            }))
    }

    fn same_retained_wire_record(&mut self, wg: WireGuid) -> DesignResult<bool> {
        if self.a.node_unmodeled_fields.get(&wg) != self.b.node_unmodeled_fields.get(&wg)
            || self.a.node_field_presence.get(&wg) != self.b.node_field_presence.get(&wg)
            || self.a.derived_text.get(&wg) != self.b.derived_text.get(&wg)
            || self.a.saved_geometry.get(&wg) != self.b.saved_geometry.get(&wg)
            || self.a.plugin_data.get(&wg) != self.b.plugin_data.get(&wg)
            || self.a.shared_plugin_data.get(&wg) != self.b.shared_plugin_data.get(&wg)
        {
            return Ok(false);
        }
        let has_kiwi_payload = self.a.has_wire_node(wg)
            || self
                .a
                .node_unmodeled_fields
                .get(&wg)
                .is_some_and(|fields| fields.values().any(|f| !f.is_empty()))
            || self
                .a
                .derived_text
                .get(&wg)
                .is_some_and(|dt| !dt.raw_kiwi_bytes.is_empty());
        if has_kiwi_payload && effective_schema_bytes(self.a) != effective_schema_bytes(self.b) {
            return Ok(false);
        }
        self.same_wire_node_slices(wg)
    }
}

pub(super) fn has_retained_node_record(
    preserved: &PreservedFigData,
    wg: WireGuid,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
) -> bool {
    if has_retained_wire_record(preserved, wg) {
        return true;
    }
    if preserved.has_any_wire_records() {
        return false;
    }
    tracked_source_to_wire_guids.contains(&wg)
}

pub(super) fn has_retained_collection_record(
    preserved: &PreservedFigData,
    col_key: &str,
    col_name: &str,
) -> bool {
    let check = |key: &str| {
        let guid_key = format!("collection:{key}");
        if let Some(&wg) = preserved.resource_guids.get(&guid_key) {
            return !preserved.has_any_wire_records() || has_retained_wire_record(preserved, wg);
        }
        preserved.mode_order.contains_key(key)
    };
    check(col_key) || (!col_name.is_empty() && col_name != col_key && check(col_name))
}

pub(super) fn has_retained_variable_record(
    preserved: &PreservedFigData,
    col_key: &str,
    col_name: &str,
    var_key: &str,
    var_name: &str,
) -> bool {
    let check = |col: &str, var: &str| {
        let guid_key = format!("variable:{col}:{var}");
        preserved.resource_guids.get(&guid_key).is_some_and(|&wg| {
            !preserved.has_any_wire_records() || has_retained_wire_record(preserved, wg)
        })
    };
    if check(col_key, var_key) {
        return true;
    }
    if !var_name.is_empty() && var_name != var_key && check(col_key, var_name) {
        return true;
    }
    if !col_name.is_empty() && col_name != col_key {
        if check(col_name, var_key) {
            return true;
        }
        if !var_name.is_empty() && var_name != var_key && check(col_name, var_name) {
            return true;
        }
    }
    false
}

pub(super) fn has_retained_style_record(
    preserved: &PreservedFigData,
    style_key: &str,
    style_name: &str,
) -> bool {
    let check = |key: &str| {
        let guid_key = format!("style:{key}");
        preserved.resource_guids.get(&guid_key).is_some_and(|&wg| {
            !preserved.has_any_wire_records() || has_retained_wire_record(preserved, wg)
        })
    };
    check(style_key) || (!style_name.is_empty() && style_name != style_key && check(style_name))
}

fn find_variable_resource_guid(
    preserved: &PreservedFigData,
    composite_key: &str,
) -> Option<WireGuid> {
    for (idx, _) in composite_key.match_indices('.') {
        let col = &composite_key[..idx];
        let var = &composite_key[idx + 1..];
        if let Some(&wg) = preserved
            .resource_guids
            .get(&format!("variable:{col}:{var}"))
        {
            return Some(wg);
        }
    }
    None
}

fn carry_over_project_baselines(
    out: &PreservedFigData,
    project_preserved: &PreservedFigData,
    indices: &OldNodeIndices<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BaselineDigests>> {
    let envelope_matches = out.schema_blob == project_preserved.schema_blob
        && out.container_version == project_preserved.container_version;
    let mut comparer = WireRecordComparer::new(out, project_preserved, budget);
    let mut meter = HeapMeter::new(budget)?;
    let mut carried = BaselineDigests::default();

    for (old_id, digest) in &project_preserved.baseline_node_digests {
        let wg = out
            .source_to_wire
            .get(old_id)
            .or_else(|| project_preserved.source_to_wire.get(old_id))
            .or_else(|| indices.old_id_to_wg.get(old_id))
            .copied();
        let matches = match wg {
            Some(g) => comparer.same_retained_wire_record(g)?,
            None => envelope_matches,
        };
        if matches {
            meter.charge_insert(&carried.nodes, old_id.as_str().len() + digest.len())?;
            carried.nodes.insert(old_id.clone(), digest.clone());
        }
    }

    for (col_key, digest) in &project_preserved.baseline_collection_digests {
        let guid_key = format!("collection:{col_key}");
        let out_wg = out.resource_guids.get(&guid_key).copied();
        let proj_wg = project_preserved.resource_guids.get(&guid_key).copied();
        let matches = out_wg == proj_wg
            && out.mode_order.get(col_key) == project_preserved.mode_order.get(col_key)
            && match out_wg {
                Some(g) => comparer.same_retained_wire_record(g)?,
                None => envelope_matches,
            };
        if matches {
            meter.charge_insert(&carried.collections, col_key.len() + digest.len())?;
            carried.collections.insert(col_key.clone(), digest.clone());
        }
    }

    for (composite_key, digest) in &project_preserved.baseline_variable_digests {
        let out_wg = find_variable_resource_guid(out, composite_key);
        let proj_wg = find_variable_resource_guid(project_preserved, composite_key);
        let matches = out_wg == proj_wg
            && match out_wg {
                Some(g) => comparer.same_retained_wire_record(g)?,
                None => envelope_matches,
            };
        if matches {
            meter.charge_insert(&carried.variables, composite_key.len() + digest.len())?;
            carried
                .variables
                .insert(composite_key.clone(), digest.clone());
        }
    }

    for (style_key, digest) in &project_preserved.baseline_style_digests {
        let guid_key = format!("style:{style_key}");
        let out_wg = out.resource_guids.get(&guid_key).copied();
        let proj_wg = project_preserved.resource_guids.get(&guid_key).copied();
        let matches = out_wg == proj_wg
            && match out_wg {
                Some(g) => comparer.same_retained_wire_record(g)?,
                None => envelope_matches,
            };
        if matches {
            meter.charge_insert(&carried.styles, style_key.len() + digest.len())?;
            carried.styles.insert(style_key.clone(), digest.clone());
        }
    }

    Ok(meter.finish(carried))
}

fn topo_sort_project_modules(modules: &BTreeMap<String, ParsedModule>) -> Vec<String> {
    fn dfs<'a>(
        rel_path: &'a str,
        modules: &'a BTreeMap<String, ParsedModule>,
        state: &mut BTreeMap<&'a str, u8>,
        order: &mut Vec<String>,
    ) {
        state.insert(rel_path, 1);
        if let Some(module) = modules.get(rel_path) {
            let mut deps: Vec<&str> = module.uses.iter().map(|u| u.module_path.as_str()).collect();
            deps.sort_unstable();
            deps.dedup();
            for dep in deps {
                if let Some((dep_key, dep_mod)) = modules.get_key_value(dep)
                    && dep_mod.kind != ModuleKind::Theme
                    && state.get(dep_key.as_str()).copied().unwrap_or(0) == 0
                {
                    dfs(dep_key.as_str(), modules, state, order);
                }
            }
        }
        state.insert(rel_path, 2);
        order.push(rel_path.to_owned());
    }

    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut order = Vec::new();
    for (rel_path, module) in modules {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if state.get(rel_path.as_str()).copied().unwrap_or(0) == 0 {
            dfs(rel_path.as_str(), modules, &mut state, &mut order);
        }
    }
    order
}

fn reconstruct_pre_edit_document(project: &SplitProject) -> AkDesignDocument {
    let mut loaded_modules: BTreeMap<String, LoadedModule> = BTreeMap::new();
    let mut single_file_entry: Option<String> = None;
    for (rel_path, module) in &project.modules {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if module.kind == ModuleKind::SingleFile && single_file_entry.is_none() {
            single_file_entry = Some(rel_path.clone());
        }
        loaded_modules.insert(
            rel_path.clone(),
            LoadedModule {
                rel_path: rel_path.clone(),
                kind: module.kind,
                sha256: String::new(),
                byte_len: 0,
                parsed: module.clone(),
            },
        );
    }

    let is_single_file = single_file_entry.is_some() && loaded_modules.len() == 1;
    let entrypoint = if is_single_file {
        single_file_entry.unwrap_or_else(|| MANIFEST_FILE.to_owned())
    } else {
        MANIFEST_FILE.to_owned()
    };
    let topo_order = topo_sort_project_modules(&project.modules);
    let total_files = loaded_modules.len();
    let level = project.preservation.as_ref().map(|p| p.text_level);
    let older_texts = match level {
        Some(level) if level < STATED_LOOK_LEVEL => project.modules.keys().cloned().collect(),
        _ => BTreeSet::new(),
    };
    let graph = ProjectGraph {
        manifest: LoadedManifest {
            manifest: project.manifest.clone(),
            max_artboards_per_screen: project.manifest.rules.max_artboards_per_screen,
            require_tokens: project.manifest.rules.require_tokens,
            manifest_path: (!is_single_file).then(|| MANIFEST_FILE.to_owned()),
            manifest_sha256: None,
            is_single_file,
        },
        entrypoint,
        modules: loaded_modules,
        topo_order,
        preservation: project.preservation.clone(),
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files,
        total_bytes: 0,
        older_texts,
    };
    if let Ok(linked) = link_project(graph) {
        return linked.document;
    }

    let mut fallback = AkDesignDocument {
        name: project.manifest.name.clone(),
        version: 1,
        color_profile: project.manifest.color_profile.unwrap_or_default(),
        ..Default::default()
    };
    for module in project.modules.values() {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if module.document.version > fallback.version {
            fallback.version = module.document.version;
        }
        if module.document.color_profile == DocumentColorProfile::DisplayP3 {
            fallback.color_profile = DocumentColorProfile::DisplayP3;
        }
        fallback.pages.extend(declared_pages(module).cloned());
        for (id, node) in &module.document.nodes {
            fallback.nodes.insert(id.clone(), node.clone());
        }
        for (name, col) in &module.document.collections {
            fallback.collections.insert(name.clone(), col.clone());
        }
        for (name, style) in &module.document.styles {
            fallback.styles.insert(name.clone(), style.clone());
        }
    }
    fallback
}

fn compute_retained_pre_edit_baselines(
    out: &PreservedFigData,
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    indices: &OldNodeIndices<'_>,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BaselineDigests>> {
    let pre_edit_doc = reconstruct_pre_edit_document(project);
    let mut retained = compute_charged_baseline_digests(&pre_edit_doc, budget)?;
    let explicitly_claimed_wgs = claimed_wire_guids(edited_doc, budget)?;
    let digests = &mut retained.value;

    digests.nodes.retain(|old_id, _| {
        let old_wg = out
            .source_to_wire
            .get(old_id)
            .copied()
            .or_else(|| {
                project
                    .preservation
                    .as_deref()
                    .and_then(|pp| pp.source_to_wire.get(old_id).copied())
            })
            .or_else(|| indices.old_id_to_wg.get(old_id).copied())
            .or_else(|| pre_edit_doc.nodes.get(old_id).and_then(|n| n.wire_guid))
            .or_else(|| {
                edited_doc
                    .nodes
                    .get(old_id)
                    .and_then(|n| n.wire_guid)
                    .filter(|wg| {
                        explicitly_claimed_wgs
                            .value
                            .get(wg)
                            .is_none_or(|&owner| owner == old_id)
                    })
            });
        old_wg.is_some_and(|wg| has_retained_node_record(out, wg, tracked_source_to_wire_guids))
    });

    digests.collections.retain(|col_key, _| {
        pre_edit_doc
            .collections
            .get(col_key)
            .is_some_and(|col| has_retained_collection_record(out, col_key, &col.name))
    });

    let mut variables = std::mem::take(&mut digests.variables);
    for (col_key, col) in &pre_edit_doc.collections {
        for (var_key, var_def) in &col.variables {
            if has_retained_variable_record(out, col_key, &col.name, var_key, &var_def.name)
                && let Some((composite, digest)) =
                    variables.remove_entry(&format!("{col_key}.{var_key}"))
            {
                digests.variables.insert(composite, digest);
            }
        }
    }

    digests.styles.retain(|style_key, _| {
        pre_edit_doc
            .styles
            .get(style_key)
            .is_some_and(|style| has_retained_style_record(out, style_key, &style.name))
    });

    Ok(retained)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;
    use crate::ir::{DerivedTextGlyph, NodeRecord, WireByteRange, WireNodeSlice};
    use crate::split_io::populate_baseline_digests;

    const PEAK_LIMIT: &str = "MAX_PEAK_REQUEST_BYTES";

    fn one<K: Ord, V>(key: K, value: V) -> BTreeMap<K, V> {
        BTreeMap::from([(key, value)])
    }

    fn text(value: &str) -> String {
        value.to_owned()
    }

    fn full_preserved() -> PreservedFigData {
        let wg = WireGuid::new(1, 1);
        PreservedFigData {
            schema_blob: (0..=255).cycle().take(4_000).collect(),
            container_version: 7,
            color_profile: DocumentColorProfile::Srgb,
            wire_store: CompactWireStore {
                message_deflated: vec![0xff; 100],
                message_uncompressed_len: 4,
                data_sha256: text("aa"),
                node_slices: one(
                    wg,
                    vec![WireNodeSlice {
                        range: WireByteRange::new(0, 4),
                        ..WireNodeSlice::default()
                    }],
                ),
                blob_slices: vec![Default::default()],
                header_field_ranges: vec![WireByteRange::new(1, 2)],
                render_only: None,
            },
            node_unmodeled_fields: one(
                wg,
                one(
                    text("f"),
                    RawWireField {
                        kiwi_bytes: vec![1, 2],
                    },
                ),
            ),
            node_field_presence: one(
                wg,
                FieldPresenceMask {
                    present_fields: BTreeSet::from([text("a")]),
                    omitted_fields: BTreeSet::from([text("b")]),
                },
            ),
            derived_text: one(
                wg,
                DerivedTextData {
                    glyphs: vec![DerivedTextGlyph::default()],
                    glyph_blobs: vec![1],
                    raw_kiwi_bytes: vec![9; 2_000],
                    truncation_start_index: Some(3),
                    is_blank_layout: false,
                    style_overrides: BTreeMap::new(),
                },
            ),
            derived_symbol_text: one(text("1:1/2:2"), DerivedSymbolText::default()),
            saved_geometry: one(wg, SavedLayoutGeometry::default()),
            extra_blobs: one(3, RawBlobRef::default()),
            resource_guids: one(text("style:s"), wg),
            mode_order: one(text("c"), vec![text("m\"1\"")]),
            plugin_data: one(wg, vec![PluginDataRecord::default()]),
            shared_plugin_data: one(wg, one(text("ns"), one(text("k"), text("v")))),
            preserved_videos: one(text("v"), text("AAAA")),
            asset_wire_to_sha256: one(text("w"), text("bb")),
            image_thumbnails: one(text("bb"), text("cc")),
            source_to_wire: one(NodeId::new("n1"), wg),
            baseline_node_digests: one(NodeId::new("n1"), text("d1")),
            baseline_collection_digests: one(text("c"), text("d2")),
            baseline_variable_digests: one(text("c.v"), text("d3")),
            baseline_style_digests: one(text("s"), text("d4")),
            text_level: 1,
        }
    }

    fn doc_with_node() -> AkDesignDocument {
        let id = NodeId::new("n1");
        let node = NodeRecord {
            id: id.clone(),
            wire_guid: Some(WireGuid::new(1, 1)),
            ..NodeRecord::default()
        };
        AkDesignDocument {
            color_profile: DocumentColorProfile::DisplayP3,
            nodes: one(id, node),
            ..AkDesignDocument::default()
        }
    }

    #[test]
    fn view_matches_preserved_struct_bytes_with_every_field_populated() {
        let preserved = full_preserved();
        let mut expected = preserved.clone();
        expected.color_profile = DocumentColorProfile::DisplayP3;
        expected.source_to_wire = one(NodeId::new("n2"), WireGuid::new(2, 2));
        expected.baseline_node_digests = one(NodeId::new("n2"), text("e1"));
        expected.baseline_collection_digests = one(text("c2"), text("e2"));
        expected.baseline_variable_digests = one(text("c2.v"), text("e3"));
        expected.baseline_style_digests = one(text("s2"), text("e4"));
        let reconciled = ReconciledBaselines {
            color_profile: expected.color_profile,
            source_to_wire: Cow::Borrowed(&expected.source_to_wire),
            digests: BaselineDigests {
                nodes: expected.baseline_node_digests.clone(),
                collections: expected.baseline_collection_digests.clone(),
                variables: expected.baseline_variable_digests.clone(),
                styles: expected.baseline_style_digests.clone(),
            },
        };
        let budget = RequestMemoryBudget::default();
        let (bytes, reservation) =
            encode_fig_envelope_sidecar(&preserved, &reconciled, &budget).unwrap();
        assert_eq!(bytes, serde_json::to_vec_pretty(&expected).unwrap());
        assert_eq!(reservation.bytes(), bytes.len());
    }

    #[test]
    fn sidecar_reconciles_or_populates_and_charges_only_its_output() {
        let doc = doc_with_node();
        let with_baselines = full_preserved();
        let mut reconciled = with_baselines.clone();
        reconciled.color_profile = DocumentColorProfile::DisplayP3;
        reconciled.baseline_collection_digests.clear();
        reconciled.baseline_variable_digests.clear();
        reconciled.baseline_style_digests.clear();

        let mut without_baselines = reconciled.clone();
        without_baselines.color_profile = DocumentColorProfile::Srgb;
        without_baselines.baseline_node_digests.clear();
        let mut populated = without_baselines.clone();
        populate_baseline_digests(&mut populated, &doc);

        for (input, expected) in [
            (&with_baselines, &reconciled),
            (&without_baselines, &populated),
        ] {
            let budget = RequestMemoryBudget::default();
            let (bytes, reservation) =
                serialize_fig_envelope_sidecar(input, &doc, &budget).unwrap();
            assert_eq!(bytes, serde_json::to_vec_pretty(expected).unwrap());
            assert_eq!(budget.current_bytes(), bytes.len());
            drop(reservation);

            let short = RequestMemoryBudget::new(budget.peak_bytes() - 1);
            let err = serialize_fig_envelope_sidecar(input, &doc, &short).unwrap_err();
            assert!(matches!(err, DesignError::LimitExceeded { limit, .. } if limit == PEAK_LIMIT));
            assert_eq!(short.current_bytes(), 0);
        }
    }

    #[test]
    fn comparer_reports_budget_errors_but_treats_undecodable_stores_as_different() {
        let mut a = full_preserved();
        a.schema_blob.clear();
        let mut b = a.clone();
        b.wire_store.data_sha256 = text("cc");
        let wg = WireGuid::new(1, 1);

        let ample = RequestMemoryBudget::default();
        let mut comparer = WireRecordComparer::new(&a, &b, &ample);
        assert!(!comparer.same_retained_wire_record(wg).unwrap());

        let tiny = RequestMemoryBudget::new(1);
        let mut comparer = WireRecordComparer::new(&a, &b, &tiny);
        let err = comparer.same_retained_wire_record(wg).unwrap_err();
        assert!(matches!(err, DesignError::LimitExceeded { limit, .. } if limit == PEAK_LIMIT));
    }
}
