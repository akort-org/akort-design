use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{
    AkDesignDocument, AssetStore, ColorRgba, DocumentColorProfile, NodeId, NodeKind, PageMeta,
    PreparedRenderData, Transform2D, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema_with_budget, default_fig_schema,
    encode_message, json_to_kiwi_for_type,
};
use crate::kiwi::wire::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, ZIP_EOCD_BYTES, ZipWriteEntry,
    encode_fig_container_with_budget, reserve_additional, write_zip_archive_with_budget_and_limit,
    zip_entry_framing_bytes,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::MINIMAL_THUMBNAIL_PNG;
use super::blob_table::{
    BlobTable, GuidAllocator, apply_preserved_unmodeled, emit_raw_records_for_guid,
    estimate_kiwi_encoded_bytes, primary_raw_nc, raw_nc_records,
};
use super::layout::extract_grid_track_guids_from_json;
use super::node_export::{
    ExportStackItem, NodeExportCtx, NodeExportState, export_page_subtree_nodes,
};
use super::node_import::NodeProjectionCtx;
use super::raw_match::{
    children_raw_positions_valid, document_matches_raw_nc, page_matches_raw_nc,
    pages_raw_positions_valid, raw_node_change_for, raw_parent_pos_from_json,
    set_parent_index_on_nc,
};
use super::utf::{
    color_to_kiwi, emit_plugin_and_shared_data, fractional_position, guid_to_kiwi, matrix_to_kiwi,
};
use super::variables::{InternalCanvasEmitCtx, emit_internal_canvas_resources};

#[derive(Serialize)]
struct FigMetaColor {
    a: f64,
    b: f64,
    g: f64,
    r: f64,
}

#[derive(Serialize)]
struct FigMetaRect {
    height: i32,
    width: i32,
    x: i32,
    y: i32,
}

#[derive(Serialize)]
struct FigMetaSize {
    height: u32,
    width: u32,
}

#[derive(Serialize)]
struct FigMetaClientMeta {
    background_color: FigMetaColor,
    render_coordinates: FigMetaRect,
    thumbnail_size: FigMetaSize,
}

#[derive(Serialize)]
struct FigMetaJson<'a> {
    client_meta: FigMetaClientMeta,
    developer_related_links: [(); 0],
    exported_at: &'static str,
    file_name: &'a str,
}

pub fn compile_fig(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
) -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    compile_fig_with_budget(doc, assets, prepared, &budget)
}

pub fn compile_fig_with_budget(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<u8>> {
    let limits = DesignLimits::default();
    compile_fig_inner(doc, assets, prepared, budget, &limits, false)
}

pub fn compile_fig_with_limits(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    let limits = limits.clamped_to_hard_ceilings();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    compile_fig_inner(doc, assets, prepared, &budget, &limits, true)
}

pub fn compile_fig_with_budget_and_limits(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    compile_fig_inner(doc, assets, prepared, &effective_budget, &limits, true)
}

fn compile_fig_inner(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    prepared: Option<&PreparedRenderData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    enforce_node_changes_limit: bool,
) -> DesignResult<Vec<u8>> {
    let preserved = doc.preserved.as_deref();

    let owned_schema: Option<(KiwiSchema, MemoryReservation)> = if let Some(p) = preserved
        && !p.schema_blob.is_empty()
    {
        Some(decode_binary_schema_with_budget(&p.schema_blob, budget)?)
    } else {
        None
    };
    let schema_raw_bytes: &[u8] = if let Some(p) = preserved
        && !p.schema_blob.is_empty()
    {
        p.schema_blob.as_slice()
    } else {
        KIWI_SCHEMA_BIN
    };
    let container_version = preserved
        .map(|p| p.container_version)
        .filter(|&v| v > 0)
        .unwrap_or(FIG_KIWI_DEFAULT_VERSION);

    let effective_pages: Vec<PageMeta> = if doc.pages.is_empty() {
        let root_children: Vec<NodeId> = doc
            .nodes
            .values()
            .filter(|n| {
                n.parent.is_none() && !matches!(n.kind, NodeKind::Document | NodeKind::Canvas)
            })
            .map(|n| n.id.clone())
            .collect();
        vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page 1".to_owned(),
            background: None,
            root_children,
        }]
    } else {
        doc.pages.clone()
    };

    let mut sha256_to_wire: BTreeMap<String, String> = BTreeMap::new();
    let mut sha256_to_wire_all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(p) = preserved {
        for (wire_key, sha) in &p.asset_wire_to_sha256 {
            let sha_lower = sha.to_ascii_lowercase();
            let wire_lower = wire_key.to_ascii_lowercase();
            sha256_to_wire
                .entry(sha_lower.clone())
                .or_insert_with(|| wire_lower.clone());
            sha256_to_wire_all
                .entry(sha_lower)
                .or_default()
                .push(wire_lower);
        }
    }

    let (data_raw, mut export_reservation): (Vec<u8>, MemoryReservation) = {
        let schema: &KiwiSchema = match owned_schema.as_ref() {
            Some((s, _)) => s,
            None => default_fig_schema(),
        };

        let mut alloc = GuidAllocator::new();
        let doc_guid = preserved
            .and_then(|p| p.resource_guids.get("document").copied())
            .unwrap_or_else(|| WireGuid::new(0, 0));
        alloc.reserve(doc_guid);

        // Reserve all known preserved and explicit GUIDs first to prevent collisions.
        if let Some(p) = preserved {
            for &g in p.resource_guids.values() {
                alloc.reserve(g);
            }
            for &g in p.source_to_wire.values() {
                alloc.reserve(g);
            }
        }
        for node in doc.nodes.values() {
            if let Some(g) = node.wire_guid {
                alloc.reserve(g);
            }
        }

        let mut node_id_to_guid: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
        for (nid, node) in &doc.nodes {
            let g = node
                .wire_guid
                .or_else(|| preserved.and_then(|p| p.source_to_wire.get(nid).copied()))
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("node:{}", nid.as_str()), 1));
            node_id_to_guid.insert(nid.clone(), g);
        }

        let mut page_id_to_guid: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
        for page in &effective_pages {
            let g = preserved
                .and_then(|p| p.source_to_wire.get(&page.id).copied())
                .or_else(|| doc.nodes.get(&page.id).and_then(|n| n.wire_guid))
                .unwrap_or_else(|| {
                    alloc.alloc_deterministic(&format!("page:{}", page.id.as_str()), 1)
                });
            page_id_to_guid.insert(page.id.clone(), g);
            node_id_to_guid.entry(page.id.clone()).or_insert(g);
        }

        let needs_internal_canvas = !doc.collections.is_empty()
            || !doc.styles.is_empty()
            || preserved.is_some_and(|p| p.resource_guids.contains_key("internal_canvas"));
        let internal_canvas_guid = preserved
            .and_then(|p| p.resource_guids.get("internal_canvas").copied())
            .unwrap_or_else(|| {
                let candidate = WireGuid::new(0, 1);
                let in_use = candidate == doc_guid
                    || preserved.is_some_and(|p| {
                        p.resource_guids.values().any(|&g| g == candidate)
                            || p.source_to_wire.values().any(|&g| g == candidate)
                    })
                    || node_id_to_guid.values().any(|&g| g == candidate)
                    || page_id_to_guid.values().any(|&g| g == candidate);
                if !in_use {
                    alloc.reserve(candidate);
                    candidate
                } else {
                    alloc.alloc_deterministic("internal_canvas", 0)
                }
            });

        let mut col_name_to_guid: BTreeMap<String, WireGuid> = BTreeMap::new();
        let mut mode_key_to_guid: BTreeMap<(String, String), WireGuid> = BTreeMap::new();
        let mut var_pair_to_guid: BTreeMap<(String, String), WireGuid> = BTreeMap::new();
        let mut var_token_to_info: BTreeMap<String, (WireGuid, VariableType)> = BTreeMap::new();
        let mut var_short_to_info: BTreeMap<String, Option<(WireGuid, VariableType)>> =
            BTreeMap::new();
        let mut style_name_to_guid: BTreeMap<String, WireGuid> = BTreeMap::new();

        let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
        let mut mode_guid_to_id: BTreeMap<(WireGuid, WireGuid), String> = BTreeMap::new();
        let mut var_guid_to_pair: BTreeMap<WireGuid, (String, String)> = BTreeMap::new();
        let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
        let mut style_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();

        for (col_name, col) in &doc.collections {
            let cg = preserved
                .and_then(|p| {
                    p.resource_guids
                        .get(&format!("collection:{col_name}"))
                        .copied()
                })
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("collection:{col_name}"), 2));
            col_name_to_guid.insert(col_name.clone(), cg);
            col_guid_to_name.insert(cg, col_name.clone());
            for mode in &col.modes {
                let mg = preserved
                    .and_then(|p| {
                        p.resource_guids
                            .get(&format!("mode:{col_name}:{}", mode.id))
                            .copied()
                    })
                    .unwrap_or_else(|| {
                        alloc.alloc_deterministic(&format!("mode:{col_name}:{}", mode.id), 2)
                    });
                mode_key_to_guid.insert((col_name.clone(), mode.id.clone()), mg);
                mode_key_to_guid
                    .entry((col_name.clone(), mode.name.clone()))
                    .or_insert(mg);
                mode_guid_to_id.insert((cg, mg), mode.id.clone());
            }
            for (var_name, var_def) in &col.variables {
                let vg = preserved
                    .and_then(|p| {
                        p.resource_guids
                            .get(&format!("variable:{col_name}:{var_name}"))
                            .copied()
                    })
                    .unwrap_or_else(|| {
                        alloc.alloc_deterministic(&format!("variable:{col_name}:{var_name}"), 2)
                    });
                var_pair_to_guid.insert((col_name.clone(), var_name.clone()), vg);
                var_guid_to_pair.insert(vg, (col_name.clone(), var_name.clone()));
                let canonical_tok = format!("{col_name}/{var_name}");
                var_guid_to_token.insert(vg, canonical_tok.clone());
                let info = (vg, var_def.var_type);
                var_token_to_info.insert(canonical_tok, info);
                var_token_to_info.insert(format!("{col_name}.{var_name}"), info);
                if var_name.contains('/') {
                    var_token_to_info
                        .entry(format!("{col_name}.{}", var_name.replace('/', ".")))
                        .or_insert(info);
                }
                var_short_to_info
                    .entry(var_name.clone())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(info));
            }
        }

        for style_name in doc.styles.keys() {
            let sg = preserved
                .and_then(|p| {
                    p.resource_guids
                        .get(&format!("style:{style_name}"))
                        .copied()
                })
                .unwrap_or_else(|| alloc.alloc_deterministic(&format!("style:{style_name}"), 2));
            style_name_to_guid.insert(style_name.clone(), sg);
            style_guid_to_name.insert(sg, style_name.clone());
        }

        let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
        for (nid, &g) in &node_id_to_guid {
            guid_to_node_id.entry(g).or_insert_with(|| nid.clone());
        }

        let mut raw_grid_parent_col_guids: BTreeMap<WireGuid, Vec<WireGuid>> = BTreeMap::new();
        let mut raw_grid_parent_row_guids: BTreeMap<WireGuid, Vec<WireGuid>> = BTreeMap::new();
        let mut raw_grid_parent_col_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> =
            BTreeMap::new();
        let mut raw_grid_parent_row_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> =
            BTreeMap::new();
        if let Some(p) = preserved {
            for (&raw_guid, raw_val) in &p.raw_node_changes {
                let Some(raw_json) = primary_raw_nc(raw_val) else {
                    continue;
                };
                let cols = extract_grid_track_guids_from_json(raw_json, "gridColumns");
                if !cols.is_empty() {
                    let idx_map: BTreeMap<WireGuid, u32> = cols
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| (g, (i + 1) as u32))
                        .collect();
                    raw_grid_parent_col_index.insert(raw_guid, idx_map);
                    raw_grid_parent_col_guids.insert(raw_guid, cols);
                }
                let rows = extract_grid_track_guids_from_json(raw_json, "gridRows");
                if !rows.is_empty() {
                    let idx_map: BTreeMap<WireGuid, u32> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| (g, (i + 1) as u32))
                        .collect();
                    raw_grid_parent_row_index.insert(raw_guid, idx_map);
                    raw_grid_parent_row_guids.insert(raw_guid, rows);
                }
            }
        }

        let empty_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
        let wire_to_sha256 = preserved.map_or(&empty_wire_to_sha256, |p| &p.asset_wire_to_sha256);

        let proj_ctx = NodeProjectionCtx {
            schema,
            guid_to_node_id: &guid_to_node_id,
            col_guid_to_name: &col_guid_to_name,
            mode_guid_to_id: &mode_guid_to_id,
            var_guid_to_token: &var_guid_to_token,
            style_guid_to_name: &style_guid_to_name,
            wire_to_sha256,
            grid_parent_row_index: &raw_grid_parent_row_index,
            grid_parent_col_index: &raw_grid_parent_col_index,
        };

        let resolve_var_guid = |tok: &str| -> Option<(WireGuid, VariableType)> {
            let trimmed = tok
                .strip_prefix('$')
                .or_else(|| tok.strip_prefix('@'))
                .unwrap_or(tok);
            if let Some(&info) = var_token_to_info.get(trimmed) {
                return Some(info);
            }
            if let Some((col, rest)) = trimmed.split_once('.')
                && let Some(&info) = var_token_to_info.get(&format!("{col}/{rest}"))
            {
                return Some(info);
            }
            if let Some(Some(info)) = var_short_to_info.get(trimmed) {
                return Some(*info);
            }
            if let Some((s, l)) = trimmed.split_once(':')
                && let (Ok(sid), Ok(lid)) = (s.parse::<u32>(), l.parse::<u32>())
            {
                return Some((WireGuid::new(sid, lid), VariableType::Float));
            }
            None
        };

        let (mut blobs, mut blobs_reservation) =
            BlobTable::new(preserved, budget, limits.max_node_changes)?;
        let mut node_changes: Vec<KiwiValue> = Vec::new();
        let mut emitted_guids: BTreeSet<WireGuid> = BTreeSet::new();
        let invalidated_set = prepared.map(|p| &p.invalidated_nodes);
        let empty_fonts = BTreeMap::new();
        let font_faces = prepared.map_or(&empty_fonts, |p| &p.font_faces);

        // 1. DOCUMENT NodeChange
        if let Some(p) = preserved
            && let Some(raw_json) = p.raw_node_changes.get(&doc_guid).and_then(primary_raw_nc)
            && document_matches_raw_nc(doc, raw_json)
            && let Some(raw_nc) = raw_node_change_for(schema, preserved, doc_guid)
        {
            emit_raw_records_for_guid(schema, preserved, doc_guid, raw_nc, &mut node_changes);
            emitted_guids.insert(doc_guid);
        } else {
            let mut nc = BTreeMap::new();
            nc.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
            nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
            nc.insert("type".to_owned(), KiwiValue::enum_named("DOCUMENT"));
            nc.insert(
                "name".to_owned(),
                KiwiValue::String(if doc.name.is_empty() {
                    "Document".to_owned()
                } else {
                    doc.name.clone()
                }),
            );
            nc.insert("visible".to_owned(), KiwiValue::Bool(true));
            nc.insert("opacity".to_owned(), KiwiValue::Float(1.0));
            nc.insert(
                "transform".to_owned(),
                matrix_to_kiwi(Transform2D::identity()),
            );
            nc.insert("strokeWeight".to_owned(), KiwiValue::Float(1.0));
            nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("CENTER"));
            nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
            nc.insert(
                "documentColorProfile".to_owned(),
                KiwiValue::enum_named(match doc.color_profile {
                    DocumentColorProfile::DisplayP3 => "DISPLAY_P3",
                    DocumentColorProfile::Srgb => "SRGB",
                }),
            );
            let doc_plugins = preserved
                .and_then(|p| p.plugin_data.get(&doc_guid))
                .cloned()
                .unwrap_or_default();
            emit_plugin_and_shared_data(
                &mut nc,
                doc_plugins,
                preserved.and_then(|p| p.shared_plugin_data.get(&doc_guid)),
                schema,
            );
            apply_preserved_unmodeled(&mut nc, preserved, doc_guid, false, schema);
            emit_raw_records_for_guid(
                schema,
                preserved,
                doc_guid,
                KiwiValue::Object(nc),
                &mut node_changes,
            );
            emitted_guids.insert(doc_guid);
        }

        // 2. Pages (CANVAS) and their scene subtrees.
        let keep_raw_page_positions =
            pages_raw_positions_valid(&effective_pages, doc_guid, &page_id_to_guid, preserved);
        let mut emitted_nodes: BTreeSet<NodeId> = BTreeSet::new();
        let mut grid_col_track_guids: BTreeMap<NodeId, Vec<WireGuid>> = BTreeMap::new();
        let mut grid_row_track_guids: BTreeMap<NodeId, Vec<WireGuid>> = BTreeMap::new();
        let export_ctx = NodeExportCtx {
            doc,
            prepared,
            preserved,
            schema,
            budget,
            invalidated_set,
            font_faces,
            node_id_to_guid: &node_id_to_guid,
            col_name_to_guid: &col_name_to_guid,
            mode_key_to_guid: &mode_key_to_guid,
            style_name_to_guid: &style_name_to_guid,
            var_guid_to_token: &var_guid_to_token,
            wire_to_sha256,
            sha256_to_wire: &sha256_to_wire,
            raw_grid_parent_col_guids: &raw_grid_parent_col_guids,
            raw_grid_parent_row_guids: &raw_grid_parent_row_guids,
            proj_ctx: &proj_ctx,
            resolve_var_guid: &resolve_var_guid,
        };
        for (page_idx, page) in effective_pages.iter().enumerate() {
            let page_guid = page_id_to_guid[&page.id];
            if let Some(p) = preserved
                && let Some(raw_json) = p.raw_node_changes.get(&page_guid).and_then(primary_raw_nc)
                && page_matches_raw_nc(page, raw_json)
                && let Some(mut raw_nc) = raw_node_change_for(schema, preserved, page_guid)
            {
                if !keep_raw_page_positions {
                    set_parent_index_on_nc(&mut raw_nc, doc_guid, fractional_position(page_idx));
                }
                emit_raw_records_for_guid(schema, preserved, page_guid, raw_nc, &mut node_changes);
                emitted_guids.insert(page_guid);
            } else {
                let mut nc = BTreeMap::new();
                nc.insert("guid".to_owned(), guid_to_kiwi(page_guid));
                nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));
                let page_pos = if keep_raw_page_positions
                    && let Some(raw_pos) = preserved
                        .and_then(|p| p.raw_node_changes.get(&page_guid))
                        .and_then(primary_raw_nc)
                        .and_then(raw_parent_pos_from_json)
                {
                    raw_pos.to_owned()
                } else {
                    fractional_position(page_idx)
                };
                let mut pi = BTreeMap::new();
                pi.insert("guid".to_owned(), guid_to_kiwi(doc_guid));
                pi.insert("position".to_owned(), KiwiValue::String(page_pos));
                nc.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
                nc.insert("type".to_owned(), KiwiValue::enum_named("CANVAS"));
                nc.insert("name".to_owned(), KiwiValue::String(page.name.clone()));
                nc.insert("visible".to_owned(), KiwiValue::Bool(true));
                nc.insert("opacity".to_owned(), KiwiValue::Float(1.0));
                nc.insert(
                    "transform".to_owned(),
                    matrix_to_kiwi(Transform2D::identity()),
                );
                nc.insert("strokeWeight".to_owned(), KiwiValue::Float(1.0));
                nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("CENTER"));
                nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
                if let Some(bg) = page.background {
                    nc.insert("backgroundColor".to_owned(), color_to_kiwi(bg));
                    nc.insert("backgroundOpacity".to_owned(), KiwiValue::Float(bg.a));
                    nc.insert("backgroundEnabled".to_owned(), KiwiValue::Bool(true));
                }
                let page_plugins = preserved
                    .and_then(|p| p.plugin_data.get(&page_guid))
                    .cloned()
                    .unwrap_or_default();
                emit_plugin_and_shared_data(
                    &mut nc,
                    page_plugins,
                    preserved.and_then(|p| p.shared_plugin_data.get(&page_guid)),
                    schema,
                );
                apply_preserved_unmodeled(&mut nc, preserved, page_guid, false, schema);
                if !nc.contains_key("pageType") {
                    nc.insert("pageType".to_owned(), KiwiValue::enum_named("DESIGN"));
                }
                emit_raw_records_for_guid(
                    schema,
                    preserved,
                    page_guid,
                    KiwiValue::Object(nc),
                    &mut node_changes,
                );
                emitted_guids.insert(page_guid);
            }

            let roots: Vec<NodeId> = if !page.root_children.is_empty() {
                page.root_children.clone()
            } else if let Some(page_rec) = doc.nodes.get(&page.id) {
                page_rec.children.clone()
            } else {
                Vec::new()
            };
            let keep_root_positions =
                children_raw_positions_valid(&roots, page_guid, &node_id_to_guid, preserved);

            let mut stack: Vec<ExportStackItem> = Vec::new();
            for (idx, child_id) in roots.iter().enumerate().rev() {
                stack.push(ExportStackItem {
                    nid: child_id.clone(),
                    parent_guid: page_guid,
                    parent_node_id: None,
                    parent_occ: None,
                    parent_world_origin: (0.0, 0.0),
                    parent_resized: (false, false),
                    sibling_idx: idx,
                    keep_raw_positions: keep_root_positions,
                });
            }

            let mut export_state = NodeExportState {
                alloc: &mut alloc,
                blobs: &mut blobs,
                blobs_reservation: &mut blobs_reservation,
                node_changes: &mut node_changes,
                emitted_guids: &mut emitted_guids,
                emitted_nodes: &mut emitted_nodes,
                grid_col_track_guids: &mut grid_col_track_guids,
                grid_row_track_guids: &mut grid_row_track_guids,
            };
            export_page_subtree_nodes(&mut stack, &export_ctx, &mut export_state)?;
        }

        // 3. Internal canvas for VariableCollections, Variables, and SharedStyles.
        if needs_internal_canvas {
            let ic_ctx = InternalCanvasEmitCtx {
                doc,
                preserved,
                schema,
                doc_guid,
                internal_canvas_guid,
                effective_page_count: effective_pages.len(),
                col_name_to_guid: &col_name_to_guid,
                mode_key_to_guid: &mode_key_to_guid,
                var_pair_to_guid: &var_pair_to_guid,
                style_name_to_guid: &style_name_to_guid,
                mode_guid_to_id: &mode_guid_to_id,
                var_guid_to_pair: &var_guid_to_pair,
                var_guid_to_token: &var_guid_to_token,
                wire_to_sha256,
                sha256_to_wire: &sha256_to_wire,
                resolve_var_guid: &resolve_var_guid,
            };
            emit_internal_canvas_resources(&ic_ctx, &mut node_changes, &mut emitted_guids)?;
        }

        // 4. Re-emit non-IR wire records (REMOVED tombstones & unrecognized internal-canvas records).
        if let Some(p) = preserved {
            let mut known_projected_guids: BTreeSet<WireGuid> = BTreeSet::new();
            known_projected_guids.extend(p.source_to_wire.values().copied());
            for (k, &g) in &p.resource_guids {
                if k == "document"
                    || k == "internal_canvas"
                    || k.starts_with("collection:")
                    || k.starts_with("variable:")
                    || k.starts_with("style:")
                {
                    known_projected_guids.insert(g);
                }
            }
            for (&raw_guid, raw_val) in &p.raw_node_changes {
                if emitted_guids.contains(&raw_guid) {
                    continue;
                }
                let mut pushed_any = false;
                for raw_json in raw_nc_records(raw_val) {
                    let is_removed = raw_json.get("phase").and_then(serde_json::Value::as_str)
                        == Some("REMOVED");
                    if !is_removed && known_projected_guids.contains(&raw_guid) {
                        continue;
                    }
                    if let Ok(raw_nc) = json_to_kiwi_for_type(
                        schema,
                        &KiwiFieldType::Named("NodeChange".to_owned()),
                        raw_json,
                        0,
                    ) {
                        node_changes.push(raw_nc);
                        pushed_any = true;
                    }
                }
                if pushed_any {
                    emitted_guids.insert(raw_guid);
                }
            }
        }

        if enforce_node_changes_limit && node_changes.len() > limits.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: node_changes.len() as u64,
                max: limits.max_node_changes as u64,
            });
        }

        let mut message = BTreeMap::new();
        message.insert("type".to_owned(), KiwiValue::enum_named("NODE_CHANGES"));
        message.insert("sessionID".to_owned(), KiwiValue::Uint(0));
        message.insert("ackID".to_owned(), KiwiValue::Uint(0));
        message.insert("nodeChanges".to_owned(), KiwiValue::Array(node_changes));
        if !blobs.blobs.is_empty() {
            message.insert("blobs".to_owned(), blobs.into_kiwi_array());
        }

        let message_val = KiwiValue::Object(message);
        let est_encoded = estimate_kiwi_encoded_bytes(&message_val);
        let mut export_res = budget.try_reserve(est_encoded)?;
        let encoded = encode_message(schema, "Message", &message_val)?;
        export_res.resize(encoded.len())?;
        drop(message_val);
        drop(blobs_reservation);
        (encoded, export_res)
    };
    drop(owned_schema);

    let canvas_fig = encode_fig_container_with_budget(
        FigContainerKind::Design,
        container_version,
        schema_raw_bytes,
        &data_raw,
        budget,
    )?;
    drop(data_raw);
    export_reservation.resize(canvas_fig.len())?;

    let bg = effective_pages
        .first()
        .and_then(|p| p.background)
        .unwrap_or_else(|| ColorRgba::new(0.96, 0.96, 0.96, 1.0));
    let meta_json = FigMetaJson {
        client_meta: FigMetaClientMeta {
            background_color: FigMetaColor {
                a: f64::from(bg.a),
                b: f64::from(bg.b),
                g: f64::from(bg.g),
                r: f64::from(bg.r),
            },
            render_coordinates: FigMetaRect {
                height: 0,
                width: 0,
                x: 0,
                y: 0,
            },
            thumbnail_size: FigMetaSize {
                height: 1,
                width: 1,
            },
        },
        developer_related_links: [],
        exported_at: "1980-01-01T00:00:00.000Z",
        file_name: if doc.name.is_empty() {
            "Untitled"
        } else {
            doc.name.as_str()
        },
    };
    let meta_bytes = serde_json::to_vec(&meta_json)
        .map_err(|err| DesignError::Codec(format!("failed to serialize meta.json: {err}")))?;
    reserve_additional(
        budget,
        &mut export_reservation,
        meta_bytes.len().saturating_add(MINIMAL_THUMBNAIL_PNG.len()),
    )?;

    let max_fig_bytes = limits.max_fig_input_bytes;
    let mut zip_entries = BTreeMap::new();
    let mut min_archive_bytes = ZIP_EOCD_BYTES;
    for (name, data, deflate) in [
        ("canvas.fig".to_owned(), canvas_fig, true),
        ("meta.json".to_owned(), meta_bytes, true),
        (
            "thumbnail.png".to_owned(),
            MINIMAL_THUMBNAIL_PNG.to_vec(),
            false,
        ),
    ] {
        min_archive_bytes = insert_zip_entry(
            min_archive_bytes,
            &mut zip_entries,
            name,
            data,
            deflate,
            max_fig_bytes,
        )?;
    }

    for (hash, data) in &assets.blobs {
        let lower = hash.to_ascii_lowercase();
        let fallback = [lower.clone()];
        let keys = sha256_to_wire_all
            .get(&lower)
            .map_or(&fallback[..], Vec::as_slice);
        for wire_key in keys {
            let entry_name = format!("images/{wire_key}");
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                &entry_name,
                data.len(),
                max_fig_bytes,
            )?;
            reserve_additional(budget, &mut export_reservation, data.len())?;
            zip_entries.insert(
                entry_name,
                ZipWriteEntry {
                    data: data.clone(),
                    deflate: false,
                },
            );
        }
    }
    if let Some(p) = preserved {
        for (video_path, bytes_b64) in &p.preserved_videos {
            let min_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_sub(2);
            let _ = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                min_decoded,
                max_fig_bytes,
            )?;
            let est_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_add(3);
            if est_decoded > budget.remaining_bytes() {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: budget.current_bytes().saturating_add(est_decoded) as u64,
                    max: budget.limit_bytes() as u64,
                });
            }
            let bytes = BASE64_STANDARD.decode(bytes_b64).map_err(|err| {
                DesignError::Codec(format!(
                    "invalid preserved video base64 for `{video_path}`: {err}"
                ))
            })?;
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                bytes.len(),
                max_fig_bytes,
            )?;
            reserve_additional(budget, &mut export_reservation, bytes.len())?;
            zip_entries.insert(
                video_path.clone(),
                ZipWriteEntry {
                    data: bytes,
                    deflate: false,
                },
            );
        }
    }
    debug_assert!(min_archive_bytes <= max_fig_bytes);

    let zip_out =
        write_zip_archive_with_budget_and_limit(&zip_entries, budget, Some(max_fig_bytes))?;
    drop(zip_entries);
    Ok(zip_out)
}

fn insert_zip_entry(
    current_min_bytes: usize,
    entries: &mut BTreeMap<String, ZipWriteEntry>,
    name: String,
    data: Vec<u8>,
    deflate: bool,
    max_fig_input_bytes: usize,
) -> DesignResult<usize> {
    let min_payload = if deflate { 0 } else { data.len() };
    let next = check_min_stored_zip_bytes(
        current_min_bytes,
        entries,
        &name,
        min_payload,
        max_fig_input_bytes,
    )?;
    entries.insert(name, ZipWriteEntry { data, deflate });
    Ok(next)
}

fn check_min_stored_zip_bytes(
    current_min_bytes: usize,
    entries: &BTreeMap<String, ZipWriteEntry>,
    name: &str,
    min_payload_len: usize,
    max_fig_input_bytes: usize,
) -> DesignResult<usize> {
    let framing = zip_entry_framing_bytes(name.len()).ok_or(DesignError::LimitExceeded {
        limit: "MAX_FIG_INPUT_BYTES",
        actual: u64::MAX,
        max: max_fig_input_bytes as u64,
    })?;
    let added = framing
        .checked_add(min_payload_len)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: max_fig_input_bytes as u64,
        })?;
    let existing = entries.get(name).map_or(0, |prev| {
        let prev_payload = if prev.deflate { 0 } else { prev.data.len() };
        framing.saturating_add(prev_payload)
    });
    let next = current_min_bytes
        .saturating_sub(existing)
        .checked_add(added)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: max_fig_input_bytes as u64,
        })?;
    if next > max_fig_input_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: next as u64,
            max: max_fig_input_bytes as u64,
        });
    }
    Ok(next)
}
