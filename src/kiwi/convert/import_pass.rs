use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, ImportDiagnostics, NodeId,
    NodeRecord, PageMeta, PreservedFigData, RenderFacts, SharedPreservedFigData, SourceId,
    WireByteRange, WireGuid, WireNodeSlice, absent_records,
};
use crate::kiwi::render_scan::{RenderScope, ScopedMessage};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget, ReservationHandle};
use crate::split_io::populate_baseline_digests;

use super::AKORT_SEMANTIC_ID_KEY;
use super::absent_refs::AbsentRefs;
use super::blob_table::{
    BlobBytesLookup, CaptureMode, attach_derived_text_style_overrides, capture_preserved_fields,
    push_budgeted_vec,
};
use super::component_props::{
    PreservedPropDefs, collect_prop_def_canonical_map, resolve_prop_def_canonical_chains,
};
use super::documentation;
use super::import_media::{
    FigImportSource, ImportedMedia, ImportedMessage, read_message_and_media,
};
use super::import_resources::{ImportResources, ResourceCtx, ResourceSink};
use super::internal_components::{HiddenAliases, SceneCandidates, ScenePlan, SceneWire};
use super::layer_kinds::unused_in_slices;
use super::layout::extract_grid_track_guids;
use super::node_import::{NodeProjectionCtx, project_node_record_from_nc};
use super::older_import::thumbnail_names;
use super::override_paths::OverridePathIndex;
use super::paints::resolve_imported_image_hash;
use super::render_facts;
use super::scene_headers::{NodeDecoder, RecordSource};
use super::semantic_id::{
    INVALID_SEMANTIC_ID, INVALID_SEMANTIC_ID_MESSAGE, SemanticId, assign_semantic_id,
};
use super::text::links;
use super::unsaid;
use super::utf::{color_from_kiwi, guid_from_kiwi, plugin_data_from_nc, read_akort_plugin};
use super::{faded_colors, opacity_units};

const ABSENT_MESSAGE: &str = "a component, style or variable is not in the file; what uses it keeps the reference and shows what it states itself, and a build names each one";

/// Map slot and node overhead charged for every registered thumbnail.
const THUMBNAIL_ENTRY_BYTES: usize = std::mem::size_of::<(String, String)>() + 48;

pub fn import_fig(fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let budget = RequestMemoryBudget::default();
    import_fig_with_budget(fig_bytes, &budget)
}

pub fn import_fig_with_budget(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = DesignLimits::default();
    import_fig_inner(FigImportSource::Bytes(fig_bytes), None, budget, &limits)
}

pub fn import_fig_with_limits(
    fig_bytes: &[u8],
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    import_fig_inner(FigImportSource::Bytes(fig_bytes), None, &budget, &limits)
}

pub fn import_fig_with_budget_and_limits(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    import_fig_source_with_budget_and_limits(FigImportSource::Bytes(fig_bytes), budget, limits)
}

pub fn import_fig_source_with_budget_and_limits(
    source: FigImportSource<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    import_fig_inner(source, None, &effective_budget, &limits)
}

/// Whether the document may be edited and exported later, or is only drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportPurpose {
    Editable,
    RenderOnly,
}

/// Whether drawing `record` may read its wire record again; see `prepare_node_strokes`.
fn is_reread_by_recorder(record: &NodeRecord) -> bool {
    record.vector.as_ref().is_some_and(|vector| {
        vector.network_blob_index.is_some()
            || !vector.baked_stroke_paths.is_empty()
            || !vector.stroke_path_commands.is_empty()
    })
}

/// Registers the reduced image of every image paint of the nodeChange `nc` and of its override rows.
pub(super) fn capture_thumbnails(
    nc: &KiwiValue,
    wire_to_sha256: &BTreeMap<String, String>,
    assets: &mut AssetStore,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    for (image, thumbnail) in thumbnail_names(nc) {
        let [image, thumbnail] =
            [image, thumbnail].map(|name| resolve_imported_image_hash(&name, wire_to_sha256));
        if assets.thumbnail_of(&image).is_some() {
            continue;
        }
        let bytes = THUMBNAIL_ENTRY_BYTES + image.len() + thumbnail.len();
        reserve_additional(budget, reservation, bytes)?;
        assets.register_thumbnail(image, thumbnail);
    }
    Ok(())
}

/// An editable import when `scope` is `None`, or else what rendering `scope` needs.
pub(super) fn import_fig_inner(
    source: FigImportSource<'_>,
    scope: Option<RenderScope<'_>>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let _span = crate::perf::span(crate::perf::Stage::KiwiDecode);
    let purpose = match scope {
        Some(_) => ImportPurpose::RenderOnly,
        None => ImportPurpose::Editable,
    };
    let (message, media) = read_message_and_media(source, scope, budget, limits)?;
    let ImportedMedia {
        mut assets,
        wire_to_sha256: asset_wire_to_sha256,
        videos: preserved_videos,
        meta_file_name,
        reservation: mut media_reservation,
    } = media;

    let ImportedMessage {
        container_version,
        schema_raw,
        schema,
        schema_reservation,
        data_raw,
        mut container_reservation,
        store: mut wire_store,
        store_reservation: mut wire_store_res,
        file,
        layers_below,
    } = message;

    let records = match &wire_store.render_only {
        Some(message) => RecordSource::Retained(message.record_reader(budget)?),
        None => RecordSource::Whole(&data_raw),
    };
    let mut decoder = NodeDecoder::new(&schema, records, budget, limits)?;

    let mut preserved = PreservedFigData {
        schema_blob: schema_raw,
        container_version,
        preserved_videos,
        text_level: crate::ir::TEXT_LEVEL,
        ..Default::default()
    };
    let mut preserved_reservation = budget.try_reserve(0)?;

    // Keep only the terminal non-REMOVED record per GUID, ordered by original record_order.
    let mut active_slices: Vec<(WireGuid, WireNodeSlice)> = Vec::new();
    let mut active_slices_res = budget.try_reserve(0)?;
    for (&guid, slices) in &wire_store.node_slices {
        if let Some(&last) = slices.last()
            && !last.is_removed
        {
            push_budgeted_vec(
                &mut active_slices,
                (guid, last),
                budget,
                &mut active_slices_res,
            )?;
        }
    }
    active_slices.sort_unstable_by_key(|(_, slice)| slice.record_order);

    let mut doc = AkDesignDocument {
        name: meta_file_name.unwrap_or_else(|| "Untitled".to_owned()),
        version: 1,
        ..Default::default()
    };

    let mut internal_canvas_guids: BTreeSet<WireGuid> = BTreeSet::new();

    let capture = CaptureMode::from(purpose);
    let resource_ctx = ResourceCtx {
        schema: &schema,
        budget,
        wire_to_sha256: &asset_wire_to_sha256,
        capture,
    };
    let mut resources = ImportResources::new(purpose);
    let mut scene_candidates = SceneCandidates::default();
    let mut pass_slices_res = budget.try_reserve(0)?;

    // Pass 1: document metadata, variable collections, internal canvases, and slice partitioning.
    for (_, slice) in active_slices {
        let (nc, _nc_res) = decoder.for_partitioning(slice)?;
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        match ntype {
            "DOCUMENT" => {
                if let Some(name) = nc.field("name").and_then(KiwiValue::as_str)
                    && !name.is_empty()
                    && name != "Document"
                {
                    doc.name = name.to_owned();
                }
                let profile = match nc.field("documentColorProfile").and_then(KiwiValue::as_str) {
                    Some("DISPLAY_P3") => DocumentColorProfile::DisplayP3,
                    _ => DocumentColorProfile::Srgb,
                };
                doc.color_profile = profile;
                preserved.color_profile = profile;
                preserved.resource_guids.insert("document".to_owned(), guid);
                capture_preserved_fields(
                    &schema,
                    &nc,
                    guid,
                    capture,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            "CANVAS" if nc.field("internalOnly").and_then(KiwiValue::as_bool) == Some(true) => {
                internal_canvas_guids.insert(guid);
                preserved
                    .resource_guids
                    .insert("internal_canvas".to_owned(), guid);
                capture_preserved_fields(
                    &schema,
                    &nc,
                    guid,
                    capture,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            "VARIABLE_SET" => {
                let mut resource_sink = ResourceSink {
                    doc: &mut doc,
                    preserved: &mut preserved,
                    reservation: &mut preserved_reservation,
                    assets: &mut assets,
                    media_reservation: &mut media_reservation,
                };
                resources.add_collection((guid, slice), &nc, resource_ctx, &mut resource_sink)?;
            }
            "VARIABLE" => {
                resources.push_variable((guid, slice), budget, &mut pass_slices_res)?;
            }
            _ => {
                if nc
                    .field("styleType")
                    .and_then(KiwiValue::as_str)
                    .is_some_and(|st| matches!(st, "FILL" | "TEXT" | "EFFECT" | "GRID"))
                {
                    resources.push_style((guid, slice), budget, &mut pass_slices_res)?;
                } else {
                    scene_candidates.push(guid, slice, &nc, budget, &mut pass_slices_res)?;
                }
            }
        }
    }
    drop(active_slices_res);

    let asset_index = resources.asset_index(&decoder, budget)?;
    decoder.set_asset_index(asset_index);
    let mut resource_sink = ResourceSink {
        doc: &mut doc,
        preserved: &mut preserved,
        reservation: &mut preserved_reservation,
        assets: &mut assets,
        media_reservation: &mut media_reservation,
    };
    resources.import_variables_and_styles(&decoder, resource_ctx, &mut resource_sink)?;

    // Pass 4: assign NodeIds for canvases and scene nodes, and index hierarchy and grids.
    let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    let mut guid_to_source_id: BTreeMap<WireGuid, Option<SourceId>> = BTreeMap::new();
    let mut used_node_ids: BTreeSet<NodeId> = BTreeSet::new();
    let mut unsaid_fields = ImportDiagnostics::default();
    let mut canvas_entries: Vec<(String, WireGuid, NodeId, String, Option<ColorRgba>)> = Vec::new();
    let mut children_by_parent: BTreeMap<WireGuid, Vec<(String, WireGuid)>> = BTreeMap::new();
    let mut parent_stack_modes: BTreeMap<WireGuid, &'static str> = BTreeMap::new();
    let mut section_guids: BTreeSet<WireGuid> = BTreeSet::new();
    let mut grid_parent_row_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    let mut grid_parent_col_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    let mut scene_node_slices: Vec<(WireGuid, WireNodeSlice)> = Vec::new();
    let mut scene_slices_res = budget.try_reserve(0)?;
    let mut preserved_prop_defs = PreservedPropDefs::default();
    let mut prop_def_entries_seen: usize = 0;
    let max_prop_entries = limits.max_nodes.saturating_mul(16);
    let mut prop_defs_res = budget.try_reserve(0)?;
    let mut override_paths = OverridePathIndex::default();

    let ScenePlan {
        ordered,
        duplicates,
        reservation: scene_plan_res,
    } = scene_candidates.plan(&internal_canvas_guids, purpose, budget)?;
    for candidate in ordered {
        let (guid, slice, parent_guid) = (candidate.guid, candidate.slice, candidate.parent);
        let (nc, _nc_res) = decoder.for_scene_index(slice)?;
        collect_prop_def_canonical_map(
            &nc,
            guid,
            &mut preserved_prop_defs,
            &mut prop_def_entries_seen,
            max_prop_entries,
            budget,
            &mut prop_defs_res,
        )?;
        override_paths.record_node(&nc, guid, parent_guid, budget)?;
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");

        let semantic_id = match &file {
            // Already unique over the whole file, so the ids below equal those of a full import.
            Some(file) => file.semantic_ids.get(&guid).cloned(),
            None => {
                let plugins = plugin_data_from_nc(&nc);
                match read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY) {
                    Some(raw) => match SemanticId::parse(raw) {
                        Some(parsed) => Some(parsed),
                        None => {
                            if purpose == ImportPurpose::Editable {
                                unsaid_fields.record(
                                    INVALID_SEMANTIC_ID,
                                    INVALID_SEMANTIC_ID_MESSAGE,
                                    Some(&guid.to_string()),
                                );
                            }
                            None
                        }
                    },
                    None => None,
                }
            }
        };
        let (node_id, resolved_source_id) = match semantic_id {
            Some(sid) => {
                let (node_id, source_id) =
                    assign_semantic_id(&sid, guid, &mut used_node_ids).into_parts();
                (node_id, Some(source_id))
            }
            None => {
                let fallback = NodeId::new(guid.to_string());
                used_node_ids.insert(fallback.clone());
                (fallback, None)
            }
        };

        guid_to_node_id.insert(guid, node_id.clone());
        guid_to_source_id.insert(guid, resolved_source_id);
        preserved.source_to_wire.insert(node_id.clone(), guid);

        let stack_mode = nc.field("stackMode").and_then(KiwiValue::as_str);
        // An instance's children sit in the component's slots, whose axis the instance does not tell.
        if ntype != "INSTANCE"
            && let Some(sm) = match stack_mode {
                Some("HORIZONTAL") => Some("HORIZONTAL"),
                Some("VERTICAL") => Some("VERTICAL"),
                Some("GRID") => Some("GRID"),
                _ => None,
            }
        {
            parent_stack_modes.insert(guid, sm);
        }
        if ntype == "SECTION" {
            section_guids.insert(guid);
        }
        if stack_mode == Some("GRID")
            || nc.field("gridRows").is_some()
            || nc.field("gridColumns").is_some()
        {
            let rows = extract_grid_track_guids(&nc, "gridRows");
            if !rows.is_empty() {
                grid_parent_row_index.insert(
                    guid,
                    rows.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
            let cols = extract_grid_track_guids(&nc, "gridColumns");
            if !cols.is_empty() {
                grid_parent_col_index.insert(
                    guid,
                    cols.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
        }

        let order_key = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("position"))
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();

        if ntype == "CANVAS" {
            let name = nc
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("Page")
                .to_owned();
            let bg_enabled = nc
                .field("backgroundEnabled")
                .and_then(KiwiValue::as_bool)
                .unwrap_or(true);
            let background = if bg_enabled {
                nc.field("backgroundColor").and_then(color_from_kiwi)
            } else {
                None
            };
            canvas_entries.push((order_key, guid, node_id, name, background));
            if purpose == ImportPurpose::Editable {
                unsaid::report(&nc, guid, &mut unsaid_fields);
            }
            capture_preserved_fields(
                &schema,
                &nc,
                guid,
                capture,
                &mut preserved,
                budget,
                &mut preserved_reservation,
            )?;
        } else {
            if let Some(pg) = parent_guid {
                children_by_parent
                    .entry(pg)
                    .or_default()
                    .push((order_key, guid));
            }
            push_budgeted_vec(
                &mut scene_node_slices,
                (guid, slice),
                budget,
                &mut scene_slices_res,
            )?;
        }
    }
    drop(pass_slices_res);

    canvas_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for kids in children_by_parent.values_mut() {
        kids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }

    let canvas_guid_set: BTreeSet<WireGuid> = canvas_entries.iter().map(|(_, g, ..)| *g).collect();
    let mut page_ids: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    for (_, canvas_guid, canvas_id, name, background) in canvas_entries {
        page_ids.insert(canvas_guid, canvas_id.clone());
        let root_children = children_by_parent
            .get(&canvas_guid)
            .map(|kids| {
                kids.iter()
                    .filter_map(|(_, cg)| guid_to_node_id.get(cg).cloned())
                    .collect()
            })
            .unwrap_or_default();
        doc.pages.push(PageMeta {
            id: canvas_id,
            name,
            background,
            background_token: None,
            root_children,
        });
    }

    let mut hidden_prop_defs = PreservedPropDefs::default();
    let scene_wire = SceneWire {
        decoder: &decoder,
        store: &wire_store,
        children_by_parent: &children_by_parent,
        budget,
    };
    let hidden_aliases = HiddenAliases::build(&duplicates, &scene_wire, |nc, owner| {
        collect_prop_def_canonical_map(
            nc,
            owner,
            &mut hidden_prop_defs,
            &mut prop_def_entries_seen,
            max_prop_entries,
            budget,
            &mut prop_defs_res,
        )
    })?;
    drop((duplicates, scene_plan_res));
    hidden_aliases.alias_node_ids(&mut guid_to_node_id);
    hidden_aliases.alias_prop_defs(
        &hidden_prop_defs,
        &mut preserved_prop_defs,
        budget,
        &mut prop_defs_res,
    )?;
    drop(hidden_prop_defs);

    resolve_prop_def_canonical_chains(&mut preserved_prop_defs.def_to_canonical);

    // Pass 5: build NodeRecords for all non-canvas scene nodes one slice at a time.
    let absent_refs = AbsentRefs::new(purpose, file.as_ref().map(|file| &file.pruned_guids));
    let mut style_paints_res = budget.try_reserve(0)?;
    let style_paints = match purpose {
        ImportPurpose::Editable => BTreeMap::new(),
        ImportPurpose::RenderOnly => render_facts::style_paints(
            &doc.styles,
            &resources.names.styles,
            budget,
            &mut style_paints_res,
        )?,
    };
    let projection_diagnostics = RefCell::new(ImportDiagnostics::default());
    let proj_ctx = NodeProjectionCtx {
        schema: &schema,
        guid_to_node_id: &guid_to_node_id,
        col_guid_to_name: &resources.names.collections,
        mode_guid_to_id: &resources.names.modes,
        var_guid_to_token: &resources.names.tokens,
        style_guid_to_name: &resources.names.styles,
        wire_to_sha256: &asset_wire_to_sha256,
        grid_parent_row_index: &grid_parent_row_index,
        grid_parent_col_index: &grid_parent_col_index,
        prop_def_to_canonical: &preserved_prop_defs.def_to_canonical,
        max_prop_entries,
        max_nesting_depth: limits.max_instance_depth,
        cumulative_prop_entries: Cell::new(prop_def_entries_seen),
        override_paths: &override_paths,
        absent_refs: &absent_refs,
        purpose,
        style_paints: &style_paints,
        diagnostics: &projection_diagnostics,
    };
    let blob_slices = wire_store.blob_slices.as_slice();
    let blob_lookup = match &wire_store.render_only {
        Some(message) => BlobBytesLookup::Retained {
            message,
            blob_slices,
        },
        None => BlobBytesLookup::WireSlices {
            raw: &data_raw,
            blob_slices,
        },
    };
    let mut reread_records: Vec<WireByteRange> = Vec::new();
    let mut reread_res = budget.try_reserve(0)?;
    let mut facts = RenderFacts::default();
    let mut facts_res = budget.try_reserve(0)?;

    for (guid, slice) in scene_node_slices {
        let Some(node_id) = guid_to_node_id.get(&guid).cloned() else {
            continue;
        };
        let (nc, _nc_res) = decoder.whole(slice)?;
        let parent_guid = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi);
        let parent = parent_guid.and_then(|pg| guid_to_node_id.get(&pg).cloned());
        let order_key = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("position"))
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();
        let children = children_by_parent
            .get(&guid)
            .map(|kids| {
                kids.iter()
                    .filter_map(|(_, cg)| guid_to_node_id.get(cg).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let parent_stack_mode = parent_guid.and_then(|pg| parent_stack_modes.get(&pg).copied());
        let parent_is_canvas_or_section = parent_guid
            .is_some_and(|pg| canvas_guid_set.contains(&pg) || section_guids.contains(&pg));

        let mut record = project_node_record_from_nc(
            &nc,
            guid,
            node_id.clone(),
            parent,
            parent_guid,
            parent_stack_mode,
            parent_is_canvas_or_section,
            order_key,
            children,
            &proj_ctx,
            blob_lookup,
            budget,
            &mut preserved_reservation,
        )?;
        if purpose == ImportPurpose::Editable {
            unsaid::report(&nc, guid, &mut unsaid_fields);
            unsaid::report_kind(&nc, guid, &mut unsaid_fields);
        }
        if purpose == ImportPurpose::RenderOnly {
            render_facts::capture(&nc, guid, &mut facts, budget, &mut facts_res)?;
        }
        capture_thumbnails(
            &nc,
            &asset_wire_to_sha256,
            &mut assets,
            budget,
            &mut media_reservation,
        )?;
        if let Some(resolved_sid) = guid_to_source_id.get(&guid) {
            record.source_id = resolved_sid.clone();
        }
        if !hidden_aliases.is_empty() {
            hidden_aliases.alias_swap_defaults(&mut record);
        }
        if purpose == ImportPurpose::RenderOnly && is_reread_by_recorder(&record) {
            push_budgeted_vec(&mut reread_records, slice.range, budget, &mut reread_res)?;
        }
        doc.nodes.insert(node_id, record);
        capture_preserved_fields(
            &schema,
            &nc,
            guid,
            capture,
            &mut preserved,
            budget,
            &mut preserved_reservation,
        )?;
        attach_derived_text_style_overrides(
            &nc,
            guid,
            &proj_ctx,
            &mut preserved,
            budget,
            &mut preserved_reservation,
        )?;
    }
    drop(scene_slices_res);
    facts.instances.sort();
    if let Some((layers, charge)) = layers_below {
        facts.unloaded_layers = layers;
        facts_res.absorb(charge);
    }
    drop((style_paints, style_paints_res));
    drop((preserved_prop_defs, prop_defs_res));
    let asset_diagnostics = decoder.into_asset_diagnostics();
    drop(schema);
    drop(schema_reservation);

    let mut import_diagnostics = override_paths.finish(
        &mut preserved,
        &mut facts,
        &guid_to_node_id,
        budget,
        &mut preserved_reservation,
    )?;
    let plain_forms = std::mem::take(&mut resources.plain_forms);
    import_diagnostics.merge(resources.into_diagnostics());
    import_diagnostics.merge(asset_diagnostics);
    import_diagnostics.merge(absent_refs.into_diagnostics());
    import_diagnostics.merge(projection_diagnostics.into_inner());
    import_diagnostics.merge(unsaid_fields);
    if purpose == ImportPurpose::Editable {
        let report = |code: &str, message: &str, node: Option<&str>| {
            import_diagnostics.record(code, message, node);
        };
        links::name_targets(&mut doc, &guid_to_node_id, &page_ids, report);
        documentation::leave_out_repeated(&mut doc);
        for absent in absent_records(&doc) {
            let node = absent.node_id.as_deref();
            import_diagnostics.record(&absent.code, ABSENT_MESSAGE, node);
        }
        for unused in unused_in_slices(&doc) {
            let node = unused.node_id.as_deref();
            import_diagnostics.record(&unused.code, &unused.message, node);
        }
    }
    preserved.asset_wire_to_sha256 = asset_wire_to_sha256;
    let held = |(_, thumbnail): &(&String, &String)| assets.contains(thumbnail);
    for (image, thumbnail) in assets.thumbnails.iter().filter(held) {
        let bytes = THUMBNAIL_ENTRY_BYTES + image.len() + thumbnail.len();
        reserve_additional(budget, &mut media_reservation, bytes)?;
        let names = (image.clone(), thumbnail.clone());
        preserved.image_thumbnails.extend([names]);
    }
    if let Some(target) = file
        .as_ref()
        .and_then(|file| file.unplaced_target.as_deref())
    {
        import_diagnostics.record(
            "RenderTargetUnplaced",
            "a render target is not under a page root of the file, so the whole file was imported instead of the target alone",
            Some(target),
        );
    }
    drop(file);
    drop(data_raw);
    container_reservation.resize(preserved.schema_blob.len())?;
    if purpose == ImportPurpose::RenderOnly {
        ScopedMessage::retain_records(&mut wire_store, reread_records, &mut wire_store_res)?;
        let message = wire_store.render_only.as_mut().ok_or_else(|| {
            DesignError::Internal("a render-only import has no message for its facts".to_owned())
        })?;
        message.attach_render_facts(facts, facts_res, &mut wire_store_res)?;
    }
    drop(reread_res);
    preserved.wire_store = wire_store;
    preserved_reservation.absorb(container_reservation);
    preserved_reservation.absorb(wire_store_res);

    opacity_units::restore_fractions(&mut doc, &plain_forms);
    faded_colors::restore_faded(&mut doc, &mut preserved, &plain_forms);
    if purpose == ImportPurpose::Editable {
        populate_baseline_digests(&mut preserved, &doc);
    }
    let mut shared_preserved = SharedPreservedFigData::with_budget_guard(
        preserved,
        ReservationHandle::from_reservation(preserved_reservation),
    );
    shared_preserved.set_import_diagnostics(import_diagnostics);
    doc.preserved = Some(shared_preserved);
    assets.attach_reservation(media_reservation);
    Ok((doc, assets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
    }

    fn image(hash: &[u8]) -> KiwiValue {
        obj([("hash", KiwiValue::Bytes(hash.to_vec()))])
    }

    fn paints(image_hash: u8, thumbnail: &[u8]) -> KiwiValue {
        KiwiValue::Array(vec![obj([
            ("image", image(&[image_hash])),
            ("imageThumbnail", image(thumbnail)),
        ])])
    }

    #[test]
    fn thumbnails_of_nodes_and_override_rows_are_registered_and_charged_once() {
        let bare = KiwiValue::Array(vec![obj([("image", image(&[0x05]))])]);
        let rows = vec![
            obj([("fillPaints", paints(0x03, &[0xa3]))]),
            obj([("strokePaints", paints(0x01, &[0xff]))]),
            obj([("fillPaints", bare)]),
        ];
        let node = obj([
            ("fillPaints", paints(0x01, &[0xa1])),
            ("strokePaints", paints(0x04, &[])),
            (
                "symbolData",
                obj([("symbolOverrides", KiwiValue::Array(rows))]),
            ),
        ]);
        let wire_to_sha256 = BTreeMap::from([
            ("01".to_owned(), "sha-image".to_owned()),
            ("a1".to_owned(), "sha-thumbnail".to_owned()),
        ]);
        let budget = RequestMemoryBudget::default();
        let mut reservation = budget.try_reserve(0).expect("reservation");
        let mut assets = AssetStore::new();
        for _ in 0..2 {
            capture_thumbnails(
                &node,
                &wire_to_sha256,
                &mut assets,
                &budget,
                &mut reservation,
            )
            .expect("capture");
        }
        let expected = [("sha-image", "sha-thumbnail"), ("03", "a3")];
        let expected = expected.map(|(image, thumb)| (image.to_owned(), thumb.to_owned()));
        assert_eq!(assets.thumbnails, BTreeMap::from(expected));
        let text = "sha-imagesha-thumbnail03a3".len();
        assert_eq!(reservation.bytes(), 2 * THUMBNAIL_ENTRY_BYTES + text);
    }

    #[test]
    fn a_thumbnail_over_the_budget_is_not_registered() {
        let node = obj([("fillPaints", paints(0x01, &[0xa1]))]);
        let budget = RequestMemoryBudget::new(8);
        let mut reservation = budget.try_reserve(0).expect("reservation");
        let mut assets = AssetStore::new();
        let result = capture_thumbnails(
            &node,
            &BTreeMap::new(),
            &mut assets,
            &budget,
            &mut reservation,
        );
        assert!(matches!(result, Err(DesignError::LimitExceeded { .. })));
        assert!(assets.thumbnails.is_empty());
    }
}
