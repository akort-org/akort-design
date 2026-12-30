use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompactWireStore, DiagnosticList,
    DocumentColorProfile, ImportDiagnostics, LayoutMode, NodeId, PageMeta, PluginDataRecord,
    PreparedRenderData, PreservedFigData, Transform2D, VariableType, WireByteRange, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiSchema, KiwiValue, decode_binary_schema_with_limits, encode_field_with_budget,
    encode_message_with_budget, try_default_fig_schema,
};
use crate::kiwi::stream::{WireMessageSplicer, WireStoreReader};
use crate::kiwi::wire::ByteWriter;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::absent_refs::AbsentRefs;
use super::blob_table::{
    BlobTable, GuidAllocator, apply_preserved_unmodeled, apply_raw_unmodeled_fields,
    push_budgeted_vec,
};
use super::component_props::{ComponentPropIdMap, ScopedPropIdMapGuard};
use super::import_pass::ImportPurpose;
use super::internal_components::{
    collect_preserved_prop_defs, estimate_export_aux_maps_bytes, export_root_subtrees,
    in_stored_order, internal_canvas_guid, page_roots, place_components, splice_remaining,
    visible_export_pages,
};
use super::layout::extract_grid_track_guids;
use super::node_export::{NodeExportCtx, NodeExportState};
use super::node_import::NodeProjectionCtx;
use super::opacity_units;
use super::override_paths::OverridePathIndex;
use super::raw_match::{
    document_matches_raw_nc, page_matches_raw_nc, pages_raw_positions_valid, raw_parent_pos,
    scan_primary_parent_index, set_parent_index_on_nc,
};
use super::utf::{
    color_to_kiwi, emit_plugin_and_shared_data, fractional_position, guid_to_kiwi, matrix_to_kiwi,
    plugin_data_from_nc, read_akort_plugin,
};
use super::variables::{InternalCanvasEmitCtx, emit_internal_canvas_resources};
use super::wire_images::WireImages;
use super::zip_pack::{CompiledFigStream, CompiledMessage, pack_fig_to_vec, pack_fig_to_writer};
use super::{AKORT_PLUGIN_ID, AKORT_SEMANTIC_ID_KEY};

type GridMaps = (
    BTreeMap<WireGuid, Vec<WireGuid>>,
    BTreeMap<WireGuid, Vec<WireGuid>>,
    BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
);

fn kv<const N: usize>(entries: [(&str, KiwiValue); N]) -> BTreeMap<String, KiwiValue> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

pub(super) enum PendingNodePayload {
    RawSlice(WireByteRange),
    Encoded {
        bytes: Vec<u8>,
        _res: MemoryReservation,
    },
}

pub(super) struct PendingNodeRecord {
    pub(super) record_order: u32,
    pub(super) seq: usize,
    pub(super) payload: PendingNodePayload,
}

pub(super) struct PendingNodeEmissions<'a> {
    pub(super) records: Vec<PendingNodeRecord>,
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    max_node_changes: usize,
}

impl<'a> PendingNodeEmissions<'a> {
    pub(super) fn new(
        budget: &'a RequestMemoryBudget,
        max_node_changes: usize,
    ) -> DesignResult<Self> {
        Ok(Self {
            records: Vec::new(),
            budget,
            reservation: budget.try_reserve(0)?,
            max_node_changes,
        })
    }

    pub(super) fn check_cap(&self) -> DesignResult<()> {
        if self.records.len() >= self.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: (self.records.len() as u64).saturating_add(1),
                max: self.max_node_changes as u64,
            });
        }
        Ok(())
    }

    pub(super) fn push_raw(&mut self, record_order: u32, range: WireByteRange) -> DesignResult<()> {
        self.check_cap()?;
        let seq = self.records.len();
        push_budgeted_vec(
            &mut self.records,
            PendingNodeRecord {
                record_order,
                seq,
                payload: PendingNodePayload::RawSlice(range),
            },
            self.budget,
            &mut self.reservation,
        )
    }

    pub(super) fn push_encoded(
        &mut self,
        record_order: u32,
        schema: &KiwiSchema,
        nc: &KiwiValue,
    ) -> DesignResult<()> {
        self.check_cap()?;
        let (bytes, res) = encode_message_with_budget(schema, "NodeChange", nc, self.budget)?;
        let seq = self.records.len();
        push_budgeted_vec(
            &mut self.records,
            PendingNodeRecord {
                record_order,
                seq,
                payload: PendingNodePayload::Encoded { bytes, _res: res },
            },
            self.budget,
            &mut self.reservation,
        )
    }

    pub(super) fn flush_into(
        mut self,
        reader: Option<&WireStoreReader>,
        splicer: &mut WireMessageSplicer<'_>,
    ) -> DesignResult<()> {
        self.records
            .sort_unstable_by_key(|r| (r.record_order, r.seq));
        for rec in self.records.drain(..) {
            match rec.payload {
                PendingNodePayload::RawSlice(range) => {
                    let r = reader.ok_or_else(|| {
                        DesignError::Codec("missing WireStoreReader for raw node slice".to_owned())
                    })?;
                    splicer.push_node_change_raw(r.slice(range)?)?;
                }
                PendingNodePayload::Encoded { bytes, _res } => {
                    splicer.push_node_change_raw(&bytes)?;
                    drop((bytes, _res));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn splice_all_records_for_guid(
    store: &CompactWireStore,
    guid: WireGuid,
    pending: &mut PendingNodeEmissions<'_>,
) -> DesignResult<usize> {
    let slices = store.node_slices.get(&guid).map_or(&[][..], Vec::as_slice);
    for slice in slices {
        pending.push_raw(slice.record_order, slice.range)?;
    }
    Ok(slices.len())
}

pub(super) fn splice_primary_with_companions(
    reader: Option<&WireStoreReader>,
    store: Option<&CompactWireStore>,
    guid: WireGuid,
    primary_nc: &KiwiValue,
    schema: &KiwiSchema,
    pending: &mut PendingNodeEmissions<'_>,
) -> DesignResult<usize> {
    let Some(slices) = reader
        .zip(store.and_then(|s| s.node_slices.get(&guid)))
        .map(|(_, s)| s)
        .filter(|s| !s.is_empty())
    else {
        pending.push_encoded(u32::MAX, schema, primary_nc)?;
        return Ok(1);
    };
    let primary_idx = slices
        .iter()
        .rposition(|s| !s.is_removed)
        .unwrap_or(slices.len() - 1);
    for (idx, slice) in slices.iter().enumerate() {
        if idx == primary_idx {
            pending.push_encoded(slice.record_order, schema, primary_nc)?;
        } else {
            pending.push_raw(slice.record_order, slice.range)?;
        }
    }
    Ok(slices.len())
}

fn base_container_nc(guid: WireGuid, kind: &str, name: String) -> BTreeMap<String, KiwiValue> {
    let en = KiwiValue::enum_named;
    kv([
        ("guid", guid_to_kiwi(guid)),
        ("phase", en("CREATED")),
        ("type", en(kind)),
        ("name", KiwiValue::String(name)),
        ("visible", KiwiValue::Bool(true)),
        ("opacity", KiwiValue::Float(1.0)),
        ("transform", matrix_to_kiwi(Transform2D::identity())),
        ("strokeWeight", KiwiValue::Float(1.0)),
        ("strokeAlign", en("CENTER")),
        ("strokeJoin", en("MITER")),
    ])
}

pub(super) struct WireCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) preserved: Option<&'a PreservedFigData>,
    pub(super) reader: Option<&'a WireStoreReader>,
    pub(super) schema: &'a KiwiSchema,
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) limits: &'a DesignLimits,
}

impl<'a> WireCtx<'a> {
    pub(super) fn decode(
        &self,
        g: WireGuid,
    ) -> DesignResult<Option<(KiwiValue, MemoryReservation)>> {
        let Some((p, r)) = self.preserved.zip(self.reader) else {
            return Ok(None);
        };
        r.decode_primary_node_change(self.schema, &p.wire_store, g, self.budget, self.limits)
    }
    fn has_override(&self, g: WireGuid) -> bool {
        self.preserved
            .and_then(|p| p.node_unmodeled_fields.get(&g))
            .is_some_and(|m| !m.is_empty())
    }
    fn plugins_of(&self, g: WireGuid) -> Vec<PluginDataRecord> {
        let stored = self.preserved.and_then(|p| p.plugin_data.get(&g));
        stored.cloned().unwrap_or_default()
    }

    fn splice_container(
        &self,
        mut nc: BTreeMap<String, KiwiValue>,
        g: WireGuid,
        raw: Option<(KiwiValue, MemoryReservation)>,
        plugins: Vec<PluginDataRecord>,
        pending: &mut PendingNodeEmissions<'_>,
        emitted: &mut BTreeSet<WireGuid>,
    ) -> DesignResult<()> {
        let mut nc_res = self.budget.try_reserve(0)?;
        let raw_ref = raw.as_ref().map(|(v, _)| v);
        let p = self.preserved;
        emit_plugin_and_shared_data(
            &mut nc,
            plugins,
            p.and_then(|p| p.shared_plugin_data.get(&g)),
            raw_ref,
            self.schema,
            self.budget,
            &mut nc_res,
        )?;
        apply_preserved_unmodeled(
            self.schema,
            p,
            g,
            false,
            &mut nc,
            self.budget,
            self.limits,
            &mut nc_res,
        )?;
        apply_raw_unmodeled_fields(raw_ref, false, &mut nc, self.budget, &mut nc_res)?;
        drop(raw);
        let val = KiwiValue::Object(nc);
        let store = p.map(|p| &p.wire_store);
        splice_primary_with_companions(self.reader, store, g, &val, self.schema, pending)?;
        drop((val, nc_res));
        emitted.insert(g);
        Ok(())
    }
}

fn write_header_fields(c: &WireCtx<'_>, splicer: &mut WireMessageSplicer<'_>) -> DesignResult<()> {
    if let Some((p, r)) = c.preserved.zip(c.reader)
        && !p.wire_store.header_field_ranges.is_empty()
    {
        for &range in &p.wire_store.header_field_ranges {
            splicer.push_header_field_raw(r.slice(range)?)?;
        }
        return Ok(());
    }
    for (name, val) in [
        ("type", KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID", KiwiValue::Uint(0)),
        ("ackID", KiwiValue::Uint(0)),
    ] {
        let Some(f) = c.schema.field_of("Message", name) else {
            continue;
        };
        let (bytes, res) = encode_field_with_budget(c.schema, f, &val, c.budget)?;
        let mut raw = ByteWriter::with_capacity(bytes.len().saturating_add(5));
        raw.write_var_uint(f.value);
        raw.write_raw_bytes(&bytes);
        drop((bytes, res));
        splicer.push_header_field_raw(raw.as_slice())?;
    }
    Ok(())
}

fn collect_grid_parents(
    c: &WireCtx<'_>,
    id_to_g: &BTreeMap<NodeId, WireGuid>,
) -> DesignResult<GridMaps> {
    let (mut cols, mut rows) = (BTreeMap::new(), BTreeMap::new());
    let (mut cidx, mut ridx) = (BTreeMap::new(), BTreeMap::new());
    let Some((p, r)) = c.preserved.zip(c.reader) else {
        return Ok((cols, rows, cidx, ridx));
    };
    let mut cands = BTreeSet::new();
    for (nid, node) in &c.doc.nodes {
        let g = id_to_g[nid];
        if node
            .auto_layout
            .as_ref()
            .is_some_and(|a| a.mode == LayoutMode::Grid)
        {
            cands.insert(g);
        }
        if node.grid_placement.is_some() {
            if let Some(&pg) = node.parent.as_ref().and_then(|pid| id_to_g.get(pid)) {
                cands.insert(pg);
            }
            if let Some((pg, _)) = scan_primary_parent_index(c.schema, r, &p.wire_store, g) {
                cands.insert(pg);
            }
        }
    }
    for (&g, m) in &p.node_field_presence {
        if m.present_fields.contains("gridColumns") || m.present_fields.contains("gridRows") {
            cands.insert(g);
        }
    }
    for g in cands {
        let Some((nc, res)) = c.decode(g)? else {
            continue;
        };
        for (f, im, gm) in [
            ("gridColumns", &mut cidx, &mut cols),
            ("gridRows", &mut ridx, &mut rows),
        ] {
            let t = extract_grid_track_guids(&nc, f);
            if !t.is_empty() {
                let idx = t
                    .iter()
                    .enumerate()
                    .map(|(i, &x)| (x, (i + 1) as u32))
                    .collect();
                im.insert(g, idx);
                gm.insert(g, t);
            }
        }
        drop((nc, res));
    }
    Ok((cols, rows, cidx, ridx))
}

fn emit_doc_node(
    c: &WireCtx<'_>,
    doc_guid: WireGuid,
    pending: &mut PendingNodeEmissions<'_>,
    emitted: &mut BTreeSet<WireGuid>,
) -> DesignResult<()> {
    pending.check_cap()?;
    let raw = c.decode(doc_guid)?;
    if !c.has_override(doc_guid)
        && let (Some(p), Some(_), Some((nc, _))) = (c.preserved, c.reader, raw.as_ref())
        && document_matches_raw_nc(c.doc, nc)
    {
        drop(raw);
        splice_all_records_for_guid(&p.wire_store, doc_guid, pending)?;
        emitted.insert(doc_guid);
        return Ok(());
    }
    let name = if c.doc.name.is_empty() {
        "Document"
    } else {
        &c.doc.name
    };
    let mut nc = base_container_nc(doc_guid, "DOCUMENT", name.to_owned());
    let prof = match c.doc.color_profile {
        DocumentColorProfile::DisplayP3 => "DISPLAY_P3",
        DocumentColorProfile::Srgb => "SRGB",
    };
    nc.insert(
        "documentColorProfile".to_owned(),
        KiwiValue::enum_named(prof),
    );
    c.splice_container(nc, doc_guid, raw, c.plugins_of(doc_guid), pending, emitted)
}

#[allow(clippy::too_many_arguments)]
fn emit_page_node(
    c: &WireCtx<'_>,
    page: &PageMeta,
    idx: usize,
    pg: WireGuid,
    doc_guid: WireGuid,
    keep_pos: bool,
    pending: &mut PendingNodeEmissions<'_>,
    emitted: &mut BTreeSet<WireGuid>,
) -> DesignResult<()> {
    pending.check_cap()?;
    let mut raw = c.decode(pg)?;
    if !c.has_override(pg)
        && raw
            .as_ref()
            .is_some_and(|(nc, _)| page_matches_raw_nc(page, nc) && states_page_id(page, pg, nc))
        && let (Some(p), Some(r), Some((mut nc, res))) = (c.preserved, c.reader, raw.take())
    {
        if keep_pos {
            drop((nc, res));
            splice_all_records_for_guid(&p.wire_store, pg, pending)?;
        } else {
            set_parent_index_on_nc(&mut nc, doc_guid, fractional_position(idx));
            let s = Some(&p.wire_store);
            splice_primary_with_companions(Some(r), s, pg, &nc, c.schema, pending)?;
            drop((nc, res));
        }
        emitted.insert(pg);
        return Ok(());
    }
    let pos = if keep_pos
        && let Some((p, r)) = c.preserved.zip(c.reader)
        && let Some(rp) = raw_parent_pos(c.schema, r, &p.wire_store, pg)
    {
        rp
    } else {
        fractional_position(idx)
    };
    let mut nc = base_container_nc(pg, "CANVAS", page.name.clone());
    let pi = kv([
        ("guid", guid_to_kiwi(doc_guid)),
        ("position", KiwiValue::String(pos)),
    ]);
    nc.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
    if let Some(bg) = page.background {
        nc.insert("backgroundColor".to_owned(), color_to_kiwi(bg));
        nc.insert("backgroundOpacity".to_owned(), KiwiValue::Float(bg.a));
        nc.insert("backgroundEnabled".to_owned(), KiwiValue::Bool(true));
    }
    let has_pt = raw
        .as_ref()
        .is_some_and(|(r, _)| r.field("pageType").is_some())
        || c.preserved
            .and_then(|p| p.node_unmodeled_fields.get(&pg))
            .is_some_and(|m| m.contains_key("pageType"));
    if !has_pt {
        nc.insert("pageType".to_owned(), KiwiValue::enum_named("DESIGN"));
    }
    let raw_node = raw.as_ref().map(|(node, _)| node);
    let plugins = page_plugins(c, page, pg, raw_node);
    c.splice_container(nc, pg, raw, plugins, pending, emitted)
}

/// Whether an import of `raw` gives the page the id that it has.
fn states_page_id(page: &PageMeta, pg: WireGuid, raw: &KiwiValue) -> bool {
    let records = plugin_data_from_nc(raw);
    match read_akort_plugin(&records, AKORT_SEMANTIC_ID_KEY) {
        Some(id) => id == page.id.as_str(),
        None => pg.to_string() == page.id.as_str(),
    }
}

/// The plugin data of a page, with its id unless that is its GUID.
fn page_plugins(
    c: &WireCtx<'_>,
    page: &PageMeta,
    pg: WireGuid,
    raw: Option<&KiwiValue>,
) -> Vec<PluginDataRecord> {
    let mut plugins = c.plugins_of(pg);
    if raw.is_some_and(|raw| states_page_id(page, pg, raw)) {
        return plugins;
    }
    plugins.retain(|record| {
        record.plugin_id != AKORT_PLUGIN_ID || record.key != AKORT_SEMANTIC_ID_KEY
    });
    if pg.to_string() != page.id.as_str() {
        plugins.push(PluginDataRecord {
            plugin_id: AKORT_PLUGIN_ID.to_owned(),
            key: AKORT_SEMANTIC_ID_KEY.to_owned(),
            value: page.id.as_str().to_owned(),
        });
    }
    plugins
}

pub fn compile_fig(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
) -> DesignResult<Vec<u8>> {
    compile_fig_with_budget(doc, assets, prepared, &RequestMemoryBudget::default())
}

pub fn compile_fig_with_budget(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    compile_fig_inner(doc, assets, prepared, budget, &DesignLimits::default())
}

pub fn compile_fig_with_limits(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    let l = limits.clamped_to_hard_ceilings();
    let b = RequestMemoryBudget::new(l.max_peak_request_bytes);
    compile_fig_inner(doc, assets, prepared, &b, &l)
}

pub fn compile_fig_with_budget_and_limits(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    Ok(compile_fig_with_diagnostics(doc, assets, prepared, budget, limits)?.0)
}

pub(crate) fn compile_fig_with_diagnostics(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)> {
    let l = limits.clamped_to_hard_ceilings();
    let eff = budget.with_effective_cap(l.max_peak_request_bytes);
    let mut diagnostics = DiagnosticList::default();
    let message = compile_message(doc, assets, prepared, &eff, &l, &mut diagnostics)?;
    let bytes = pack_fig_to_vec(doc, assets, message, &eff, &l)?;
    Ok((bytes, diagnostics.into_vec()))
}

/// Writes the same archive as `compile_fig_with_budget_and_limits`, without holding media in memory.
pub fn compile_fig_to_writer_with_budget_and_limits(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    out: &mut dyn Write,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<CompiledFigStream> {
    Ok(compile_fig_to_writer_with_diagnostics(doc, assets, prepared, out, budget, limits)?.0)
}

pub(crate) fn compile_fig_to_writer_with_diagnostics(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    out: &mut dyn Write,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompiledFigStream, Vec<CapabilityDiagnostic>)> {
    let l = limits.clamped_to_hard_ceilings();
    let eff = budget.with_effective_cap(l.max_peak_request_bytes);
    let mut diagnostics = DiagnosticList::default();
    let message = compile_message(doc, assets, prepared, &eff, &l, &mut diagnostics)?;
    let stream = pack_fig_to_writer(doc, assets, message, out, &eff, &l)?;
    Ok((stream, diagnostics.into_vec()))
}

fn compile_fig_inner(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    let mut diagnostics = DiagnosticList::default();
    let message = compile_message(doc, assets, prepared, budget, limits, &mut diagnostics)?;
    pack_fig_to_vec(doc, assets, message, budget, limits)
}

/// Separate from packing so the wire reader, schema and export maps are freed before it starts.
fn compile_message(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<CompiledMessage> {
    let preserved = doc.preserved.as_deref();
    let owned_schema = preserved
        .filter(|p| !p.schema_blob.is_empty())
        .map(|p| decode_binary_schema_with_limits(&p.schema_blob, budget, limits))
        .transpose()?;
    let effective_pages = visible_export_pages(doc);
    let placement = place_components(doc, &effective_pages, budget)?;
    let sha256_to_wire = WireImages::collect(assets, preserved, budget)?;

    let schema = match owned_schema.as_ref() {
        Some((s, _)) => s,
        None => try_default_fig_schema()?,
    };
    if schema.defs.len() > limits.max_schema_defs {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SCHEMA_DEFS",
            actual: schema.defs.len() as u64,
            max: limits.max_schema_defs as u64,
        });
    }
    let wire_reader = preserved
        .filter(|p| !p.wire_store.is_empty())
        .map(|p| WireStoreReader::open(schema, &p.wire_store, budget, limits))
        .transpose()?;
    let was_percent = |id: &NodeId| {
        let Some((p, reader)) = preserved.zip(wire_reader.as_ref()) else {
            return Ok(false);
        };
        let own = doc.nodes.get(id).and_then(|node| node.wire_guid);
        let guid = own.or_else(|| p.source_to_wire.get(id).copied());
        let Some(guid) = guid.filter(|_| p.text_level < 13) else {
            return Ok(false);
        };
        let stored =
            reader.decode_primary_node_change(schema, &p.wire_store, guid, budget, limits)?;
        Ok(stored.is_some_and(|(record, _)| opacity_units::binds_opacity(&record)))
    };
    let in_percent = opacity_units::with_percent_variables(doc, budget, diagnostics, was_percent)?;
    let doc = in_percent.as_ref();
    let wctx = WireCtx {
        doc,
        preserved,
        reader: wire_reader.as_ref(),
        schema,
        budget,
        limits,
    };
    let mut splicer = WireMessageSplicer::new(budget)?;
    write_header_fields(&wctx, &mut splicer)?;
    let mut pending = PendingNodeEmissions::new(budget, limits.max_node_changes)?;

    let mut alloc = GuidAllocator::new();
    let res_g = |k: &str| preserved.and_then(|p| p.resource_guids.get(k).copied());
    let doc_guid = res_g("document").unwrap_or_else(|| WireGuid::new(0, 0));
    alloc.reserve(doc_guid);
    // Reserve all known preserved and explicit GUIDs first to prevent collisions.
    if let Some(p) = preserved {
        for &g in p.resource_guids.values().chain(p.source_to_wire.values()) {
            alloc.reserve(g);
        }
    }
    for g in doc.nodes.values().filter_map(|n| n.wire_guid) {
        alloc.reserve(g);
    }

    let mut id_to_g: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    for (nid, n) in &doc.nodes {
        let g = n
            .wire_guid
            .or_else(|| preserved.and_then(|p| p.source_to_wire.get(nid).copied()))
            .unwrap_or_else(|| alloc.alloc_named(nid.as_str(), &format!("node:{}", nid.as_str())));
        id_to_g.insert(nid.clone(), g);
    }
    let mut page_to_g = BTreeMap::new();
    for page in &effective_pages {
        let g = preserved
            .and_then(|p| p.source_to_wire.get(&page.id).copied())
            .or_else(|| doc.nodes.get(&page.id).and_then(|n| n.wire_guid))
            .unwrap_or_else(|| {
                alloc.alloc_named(page.id.as_str(), &format!("page:{}", page.id.as_str()))
            });
        page_to_g.insert(page.id.clone(), g);
        id_to_g.entry(page.id.clone()).or_insert(g);
    }

    let needs_ic = !doc.collections.is_empty()
        || !doc.styles.is_empty()
        || preserved.is_some_and(|p| p.resource_guids.contains_key("internal_canvas"))
        || !placement.unplaced_roots.is_empty();
    let ic_guid = internal_canvas_guid(preserved, doc_guid, &id_to_g, &page_to_g, &mut alloc);

    let (mut col_to_g, mut mode_to_g, mut var_to_g) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let (mut tok_info, mut short_info, mut style_to_g) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let (mut g_to_col, mut g_to_mode) = (BTreeMap::new(), BTreeMap::new());
    let (mut g_to_var_pair, mut g_to_var_tok, mut g_to_style) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());

    let mut alloc_res = |k: &str| res_g(k).unwrap_or_else(|| alloc.alloc_deterministic(k, 2));
    for (cn, col) in &doc.collections {
        let cg = alloc_res(&format!("collection:{cn}"));
        col_to_g.insert(cn.clone(), cg);
        g_to_col.insert(cg, cn.clone());
        for m in &col.modes {
            let mg = alloc_res(&format!("mode:{cn}:{}", m.id));
            mode_to_g.insert((cn.clone(), m.id.clone()), mg);
            mode_to_g.entry((cn.clone(), m.name.clone())).or_insert(mg);
            g_to_mode.insert((cg, mg), m.id.clone());
        }
        for (vn, vd) in &col.variables {
            let vg = alloc_res(&format!("variable:{cn}:{vn}"));
            var_to_g.insert((cn.clone(), vn.clone()), vg);
            g_to_var_pair.insert(vg, (cn.clone(), vn.clone()));
            let canon = format!("{cn}/{vn}");
            g_to_var_tok.insert(vg, canon.clone());
            let info = (vg, vd.var_type);
            tok_info.insert(canon, info);
            tok_info.insert(format!("{cn}.{vn}"), info);
            if vn.contains('/') {
                tok_info
                    .entry(format!("{cn}.{}", vn.replace('/', ".")))
                    .or_insert(info);
            }
            short_info
                .entry(vn.clone())
                .and_modify(|s: &mut Option<_>| *s = None)
                .or_insert(Some(info));
        }
    }
    for sn in doc.styles.keys() {
        let sg = alloc_res(&format!("style:{sn}"));
        style_to_g.insert(sn.clone(), sg);
        g_to_style.insert(sg, sn.clone());
    }
    let mut g_to_nid = BTreeMap::new();
    for (nid, &g) in &id_to_g {
        g_to_nid.entry(g).or_insert_with(|| nid.clone());
    }

    let (grid_cols, grid_rows, grid_col_idx, grid_row_idx) = collect_grid_parents(&wctx, &id_to_g)?;
    let (preserved_prop_defs, _prop_defs_res) = collect_preserved_prop_defs(&wctx, &id_to_g)?;
    let (prop_id_map, prop_id_res) =
        ComponentPropIdMap::build(doc, &id_to_g, &preserved_prop_defs, &mut alloc, budget)?;
    let _export_maps_res = budget.try_reserve(estimate_export_aux_maps_bytes(
        &id_to_g,
        &g_to_nid,
        &grid_cols,
        &grid_rows,
        &grid_col_idx,
        &grid_row_idx,
    ))?;
    let _prop_id_guard = ScopedPropIdMapGuard::install(prop_id_map, prop_id_res);
    let empty_w2s = BTreeMap::new();
    let wire_to_sha256 = preserved.map_or(&empty_w2s, |p| &p.asset_wire_to_sha256);
    let override_paths = OverridePathIndex::for_export(&wctx, &id_to_g)?;
    let absent_refs = AbsentRefs::inactive();
    let no_style_paints = BTreeMap::new();
    // Not reported: projecting raw nodes again for comparison only repeats what the import reported.
    let repeated_diagnostics = RefCell::new(ImportDiagnostics::default());
    let proj_ctx = NodeProjectionCtx {
        schema,
        guid_to_node_id: &g_to_nid,
        col_guid_to_name: &g_to_col,
        mode_guid_to_id: &g_to_mode,
        var_guid_to_token: &g_to_var_tok,
        style_guid_to_name: &g_to_style,
        wire_to_sha256,
        grid_parent_row_index: &grid_row_idx,
        grid_parent_col_index: &grid_col_idx,
        prop_def_to_canonical: &preserved_prop_defs.def_to_canonical,
        max_prop_entries: limits.max_nodes.saturating_mul(16),
        max_nesting_depth: limits.max_instance_depth,
        cumulative_prop_entries: Cell::new(0),
        override_paths: &override_paths,
        absent_refs: &absent_refs,
        purpose: ImportPurpose::Editable,
        style_paints: &no_style_paints,
        diagnostics: &repeated_diagnostics,
    };
    let resolve_var_guid = |tok: &str| -> Option<(WireGuid, VariableType)> {
        let t = tok.strip_prefix(['$', '@']).unwrap_or(tok);
        if let Some(&info) = tok_info.get(t) {
            return Some(info);
        }
        if let Some((c, r)) = t.split_once('.')
            && let Some(&info) = tok_info.get(&format!("{c}/{r}"))
        {
            return Some(info);
        }
        if let Some(Some(info)) = short_info.get(t) {
            return Some(*info);
        }
        let (s, l) = t.split_once(':')?;
        let g = WireGuid::new(s.parse().ok()?, l.parse().ok()?);
        Some((g, VariableType::Float))
    };

    let mut blobs = BlobTable::new(
        preserved,
        wire_reader.as_ref(),
        budget,
        limits.max_node_changes,
    )?;
    let (mut emitted_guids, mut emitted_nodes) = (BTreeSet::new(), BTreeSet::new());
    let (empty_fonts, mut grid_col_track_guids, mut grid_row_track_guids) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());

    emit_doc_node(&wctx, doc_guid, &mut pending, &mut emitted_guids)?;
    let keep_page_pos = preserved.zip(wire_reader.as_ref()).is_some_and(|(p, r)| {
        let s = &p.wire_store;
        pages_raw_positions_valid(schema, r, s, &effective_pages, doc_guid, &page_to_g)
    });
    let export_ctx = NodeExportCtx {
        doc,
        prepared,
        preserved,
        wire_reader: wire_reader.as_ref(),
        schema,
        budget,
        limits,
        invalidated_set: prepared.map(|p| &p.invalidated_nodes),
        font_faces: prepared.map_or(&empty_fonts, |p| &p.font_faces),
        node_id_to_guid: &id_to_g,
        page_id_to_guid: &page_to_g,
        col_name_to_guid: &col_to_g,
        mode_key_to_guid: &mode_to_g,
        style_name_to_guid: &style_to_g,
        var_guid_to_token: &g_to_var_tok,
        wire_to_sha256,
        sha256_to_wire: &sha256_to_wire,
        raw_grid_parent_col_guids: &grid_cols,
        raw_grid_parent_row_guids: &grid_rows,
        proj_ctx: &proj_ctx,
        related_props: &preserved_prop_defs.related,
        resolve_var_guid: &resolve_var_guid,
    };
    let mut state = NodeExportState {
        alloc: &mut alloc,
        blobs: &mut blobs,
        pending: &mut pending,
        emitted_guids: &mut emitted_guids,
        emitted_nodes: &mut emitted_nodes,
        grid_col_track_guids: &mut grid_col_track_guids,
        grid_row_track_guids: &mut grid_row_track_guids,
        diagnostics,
    };
    for (page_idx, page) in effective_pages.iter().enumerate() {
        let pg = page_to_g[&page.id];
        emit_page_node(
            &wctx,
            page,
            page_idx,
            pg,
            doc_guid,
            keep_page_pos,
            state.pending,
            state.emitted_guids,
        )?;
        export_root_subtrees(page_roots(doc, page), pg, 0, &export_ctx, &mut state)?;
    }

    if needs_ic {
        let ic_ctx = InternalCanvasEmitCtx {
            doc,
            preserved,
            schema,
            font_faces: prepared.map_or(&empty_fonts, |p| &p.font_faces),
            doc_guid,
            internal_canvas_guid: ic_guid,
            effective_page_count: effective_pages.len(),
            col_name_to_guid: &col_to_g,
            mode_key_to_guid: &mode_to_g,
            var_pair_to_guid: &var_to_g,
            style_name_to_guid: &style_to_g,
            mode_guid_to_id: &g_to_mode,
            var_guid_to_pair: &g_to_var_pair,
            var_guid_to_token: &g_to_var_tok,
            wire_to_sha256,
            sha256_to_wire: &sha256_to_wire,
            resolve_var_guid: &resolve_var_guid,
        };
        let next_idx = emit_internal_canvas_resources(
            &ic_ctx,
            wire_reader.as_ref(),
            state.pending,
            state.emitted_guids,
            budget,
            limits,
        )?;
        let roots = in_stored_order(&placement.unplaced_roots, ic_guid, &export_ctx);
        export_root_subtrees(&roots, ic_guid, next_idx, &export_ctx, &mut state)?;
    }
    splice_remaining(&wctx, &placement, &mut pending, &mut emitted_guids)?;
    drop(placement);

    pending.flush_into(wire_reader.as_ref(), &mut splicer)?;
    blobs.splice_into(schema, &mut splicer)?;
    drop(blobs);
    drop(wire_reader);
    let (data_raw, reservation) = splicer.finish_message_bytes(schema, limits)?;
    Ok(CompiledMessage {
        data_raw,
        reservation,
        background: effective_pages.first().and_then(|page| page.background),
        images: sha256_to_wire,
    })
}
