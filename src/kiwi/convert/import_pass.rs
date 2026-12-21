use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, DocumentColorProfile, NodeId, PageMeta,
    PreservedFigData, RawBlobRef, SharedPreservedFigData, SharedStyle, SharedStyleKind, SourceId,
    TextStyle, VariableCollection, VariableDef, VariableMode, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiValue, decode_binary_schema_with_budget, decode_message_with_budget, kiwi_to_json,
};
use crate::kiwi::wire::{
    FigContainer, FigContainerKind, decode_fig_container_with_budget, is_zip_archive,
    read_zip_archive_with_budget, reserve_additional,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};
use crate::split_io::populate_baseline_digests;

use super::AKORT_SEMANTIC_ID_KEY;
use super::blob_table::{
    BlobBytesLookup, capture_preserved_fields, estimate_json_bytes, estimate_kiwi_json_bytes,
    push_raw_node_change,
};
use super::layout::extract_grid_track_guids;
use super::node_import::{NodeProjectionCtx, project_node_record_from_nc};
use super::paints::{effect_from_kiwi, paint_from_kiwi};
use super::text::text_style_from_nc;
use super::utf::{
    color_from_kiwi, detect_image_ext, disambiguate_source_id, find_canvas_entry_name,
    guid_from_kiwi, plugin_data_from_nc, read_akort_plugin, sha256_hex,
};
use super::variables::import_variable_value;

pub fn import_fig(fig_bytes: &[u8]) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let budget = RequestMemoryBudget::default();
    import_fig_with_budget(fig_bytes, &budget)
}

pub fn import_fig_with_budget(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = DesignLimits::default();
    import_fig_inner(fig_bytes, budget, &limits)
}

pub fn import_fig_with_limits(
    fig_bytes: &[u8],
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    import_fig_inner(fig_bytes, &budget, &limits)
}

pub fn import_fig_with_budget_and_limits(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    let limits = limits.clamped_to_hard_ceilings();
    let effective_budget = budget.with_effective_cap(limits.max_peak_request_bytes);
    import_fig_inner(fig_bytes, &effective_budget, &limits)
}

fn import_fig_inner(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(AkDesignDocument, AssetStore)> {
    if fig_bytes.len() > limits.max_fig_input_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: fig_bytes.len() as u64,
            max: limits.max_fig_input_bytes as u64,
        });
    }

    let mut assets = AssetStore::new();
    let mut asset_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
    let mut preserved_videos: BTreeMap<String, String> = BTreeMap::new();
    let mut meta_file_name: Option<String> = None;

    let (container, mut container_reservation, media_reservation) = if is_zip_archive(fig_bytes) {
        let (mut entries, mut zip_reservation) = read_zip_archive_with_budget(fig_bytes, budget)?;
        let canvas_name = find_canvas_entry_name(&entries).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
        let canvas_owned = entries.remove(&canvas_name).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
        let mut video_b64_reservation = budget.try_reserve(0)?;
        for (name, data) in entries {
            if name == "meta.json" {
                if let Ok(meta_json) = serde_json::from_slice::<serde_json::Value>(&data) {
                    meta_file_name = meta_json
                        .get("file_name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                }
            } else if let Some(hash_key) = name.strip_prefix("images/")
                && !hash_key.is_empty()
            {
                let wire_key = hash_key.to_ascii_lowercase();
                let canonical_sha = sha256_hex(&data);
                let snapshot = AssetSnapshot {
                    sha256: canonical_sha.clone(),
                    ext: detect_image_ext(&data).to_owned(),
                    width: None,
                    height: None,
                    byte_len: data.len(),
                };
                asset_wire_to_sha256.insert(wire_key, canonical_sha.clone());
                assets.insert(canonical_sha, data, snapshot);
            } else if name.starts_with("videos/") && name.len() > "videos/".len() {
                let est_b64 = data.len().div_ceil(3).saturating_mul(4);
                reserve_additional(budget, &mut video_b64_reservation, est_b64)?;
                preserved_videos.insert(name, BASE64_STANDARD.encode(&data));
            }
        }
        let kept_media_bytes: usize = assets
            .blobs
            .values()
            .map(Vec::len)
            .fold(0_usize, usize::saturating_add)
            .saturating_add(
                preserved_videos
                    .values()
                    .map(String::len)
                    .fold(0_usize, usize::saturating_add),
            );
        drop(video_b64_reservation);
        zip_reservation.resize(canvas_owned.len().saturating_add(kept_media_bytes))?;
        let (container, container_res) = decode_fig_container_with_budget(&canvas_owned, budget)?;
        drop(canvas_owned);
        zip_reservation.resize(kept_media_bytes)?;
        (container, container_res, zip_reservation)
    } else if FigContainerKind::from_magic(fig_bytes).is_some() {
        let (container, container_res) = decode_fig_container_with_budget(fig_bytes, budget)?;
        let empty_res = budget.try_reserve(0)?;
        (container, container_res, empty_res)
    } else {
        return Err(DesignError::Codec(
            "input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned(),
        ));
    };

    let FigContainer {
        version: container_version,
        schema_deflated,
        schema_raw,
        data_raw,
        extra_chunks,
        ..
    } = container;
    drop(schema_deflated);
    drop(extra_chunks);
    container_reservation.resize(schema_raw.len().saturating_add(data_raw.len()))?;

    let (schema, schema_reservation) = decode_binary_schema_with_budget(&schema_raw, budget)?;
    let (message, _message_reservation) =
        decode_message_with_budget(&schema, "Message", &data_raw, budget)?;
    drop(data_raw);
    container_reservation.resize(schema_raw.len())?;

    let mut preserved = PreservedFigData {
        schema_blob: schema_raw,
        container_version,
        preserved_videos,
        asset_wire_to_sha256,
        ..Default::default()
    };
    let mut preserved_reservation = budget.try_reserve(0)?;

    let mut raw_blobs: Vec<&[u8]> = Vec::new();
    if let Some(blobs_arr) = message.field("blobs").and_then(KiwiValue::as_array) {
        if blobs_arr.len() > limits.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: blobs_arr.len() as u64,
                max: limits.max_node_changes as u64,
            });
        }
        for (idx, blob_val) in blobs_arr.iter().enumerate() {
            let bytes = blob_val
                .field("bytes")
                .and_then(KiwiValue::as_bytes)
                .unwrap_or(&[]);
            let u32_idx = u32::try_from(idx)
                .map_err(|_| DesignError::Codec("blob index exceeds u32::MAX".to_owned()))?;
            let est_b64 = bytes.len().div_ceil(3).saturating_mul(4).saturating_add(64);
            reserve_additional(budget, &mut preserved_reservation, est_b64)?;
            preserved.blobs.insert(
                u32_idx,
                RawBlobRef {
                    index: u32_idx,
                    sha256: sha256_hex(bytes),
                    bytes_b64: BASE64_STANDARD.encode(bytes),
                },
            );
            raw_blobs.push(bytes);
        }
    }

    let node_changes = message
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .ok_or_else(|| DesignError::Codec("Kiwi Message missing `nodeChanges` array".to_owned()))?;
    if node_changes.len() > limits.max_node_changes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            actual: node_changes.len() as u64,
            max: limits.max_node_changes as u64,
        });
    }

    // Capture every wire NodeChange (including REMOVED, duplicate GUIDs & unrecognized internal-canvas records).
    for nc in node_changes {
        if let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) {
            let pre_est = estimate_kiwi_json_bytes(nc);
            reserve_additional(budget, &mut preserved_reservation, pre_est)?;
            let raw_json = kiwi_to_json(nc);
            let actual = estimate_json_bytes(&raw_json);
            if actual > pre_est {
                reserve_additional(budget, &mut preserved_reservation, actual - pre_est)?;
            }
            push_raw_node_change(&mut preserved.raw_node_changes, guid, raw_json);
        }
    }

    let mut last_idx_by_guid: BTreeMap<WireGuid, usize> = BTreeMap::new();
    for (idx, nc) in node_changes.iter().enumerate() {
        if let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) {
            last_idx_by_guid.insert(guid, idx);
        }
    }
    let active_ncs: Vec<&KiwiValue> = node_changes
        .iter()
        .enumerate()
        .filter(|(idx, nc)| {
            nc.field("phase").and_then(KiwiValue::as_str) != Some("REMOVED")
                && nc
                    .field("guid")
                    .and_then(guid_from_kiwi)
                    .is_none_or(|g| last_idx_by_guid.get(&g) == Some(idx))
        })
        .map(|(_, nc)| nc)
        .collect();

    let mut doc = AkDesignDocument {
        name: meta_file_name.unwrap_or_else(|| "Untitled".to_owned()),
        version: 1,
        ..Default::default()
    };

    let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut mode_guid_to_id: BTreeMap<(WireGuid, WireGuid), String> = BTreeMap::new();
    let mut var_guid_to_pair: BTreeMap<WireGuid, (String, String)> = BTreeMap::new();
    let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut style_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
    let mut internal_canvas_guids: BTreeSet<WireGuid> = BTreeSet::new();

    // Pass 1: document metadata, variable collections, variable index, and internal canvases.
    for &nc in &active_ncs {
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
                    nc,
                    guid,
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
                    nc,
                    guid,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            "VARIABLE_SET" => {
                let name = nc
                    .field("name")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("Variables")
                    .to_owned();
                let mut raw_modes: Vec<(usize, String, WireGuid, String)> = Vec::new();
                if let Some(modes_arr) = nc.field("variableSetModes").and_then(KiwiValue::as_array)
                {
                    for (idx, m) in modes_arr.iter().enumerate() {
                        let Some(mid) = m.field("id").and_then(guid_from_kiwi) else {
                            continue;
                        };
                        let mname = m
                            .field("name")
                            .and_then(KiwiValue::as_str)
                            .unwrap_or("Mode")
                            .to_owned();
                        let sort_pos = m
                            .field("sortPosition")
                            .and_then(KiwiValue::as_str)
                            .unwrap_or("")
                            .to_owned();
                        raw_modes.push((idx, sort_pos, mid, mname));
                    }
                }
                raw_modes.sort_by(|a, b| {
                    let a_empty = a.1.is_empty();
                    let b_empty = b.1.is_empty();
                    a_empty
                        .cmp(&b_empty)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.0.cmp(&b.0))
                });
                let mut modes = Vec::with_capacity(raw_modes.len());
                let mut mode_ids = Vec::with_capacity(raw_modes.len());
                for (_, _, mid, mname) in raw_modes {
                    let id_str = mname.clone();
                    mode_guid_to_id.insert((guid, mid), id_str.clone());
                    preserved
                        .resource_guids
                        .insert(format!("mode:{name}:{id_str}"), mid);
                    mode_ids.push(id_str.clone());
                    modes.push(VariableMode {
                        id: id_str,
                        name: mname,
                    });
                }
                let default_mode = modes
                    .first()
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| "default".to_owned());
                preserved.mode_order.insert(name.clone(), mode_ids);
                preserved
                    .resource_guids
                    .insert(format!("collection:{name}"), guid);
                col_guid_to_name.insert(guid, name.clone());
                doc.collections.insert(
                    name.clone(),
                    VariableCollection {
                        name,
                        default_mode,
                        modes,
                        variables: BTreeMap::new(),
                    },
                );
                capture_preserved_fields(
                    nc,
                    guid,
                    &mut preserved,
                    budget,
                    &mut preserved_reservation,
                )?;
            }
            _ => {}
        }
    }

    // Pass 2: index VARIABLE GUIDs so aliases resolve regardless of declaration order.
    for &nc in &active_ncs {
        if nc.field("type").and_then(KiwiValue::as_str) != Some("VARIABLE") {
            continue;
        }
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let col_guid = nc
            .field("variableSetID")
            .and_then(|vs| vs.field("guid"))
            .and_then(guid_from_kiwi)
            .or_else(|| {
                nc.field("parentIndex")
                    .and_then(|pi| pi.field("guid"))
                    .and_then(guid_from_kiwi)
            });
        let Some(col_name) = col_guid.and_then(|cg| col_guid_to_name.get(&cg)).cloned() else {
            continue;
        };
        let name = nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("variable")
            .to_owned();
        let token = format!("{col_name}/{name}");
        preserved
            .resource_guids
            .insert(format!("variable:{col_name}:{name}"), guid);
        var_guid_to_pair.insert(guid, (col_name, name));
        var_guid_to_token.insert(guid, token);
    }

    // Pass 3: materialize VARIABLE values and shared styles.
    for &nc in &active_ncs {
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        if ntype == "VARIABLE" {
            let Some((col_name, var_name)) = var_guid_to_pair.get(&guid).cloned() else {
                continue;
            };
            let col_guid = nc
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
                .or_else(|| {
                    nc.field("parentIndex")
                        .and_then(|pi| pi.field("guid"))
                        .and_then(guid_from_kiwi)
                });
            let var_type = match nc.field("variableResolvedType").and_then(KiwiValue::as_str) {
                Some("FLOAT") => VariableType::Float,
                Some("STRING") => VariableType::String,
                Some("BOOLEAN") => VariableType::Boolean,
                _ => VariableType::Color,
            };
            let mut values_by_mode = BTreeMap::new();
            if let Some(entries) = nc
                .field("variableDataValues")
                .and_then(|v| v.field("entries"))
                .and_then(KiwiValue::as_array)
            {
                for entry in entries {
                    let Some(mode_guid) = entry.field("modeID").and_then(guid_from_kiwi) else {
                        continue;
                    };
                    let mode_key = col_guid
                        .and_then(|cg| mode_guid_to_id.get(&(cg, mode_guid)).cloned())
                        .unwrap_or_else(|| mode_guid.to_string());
                    if let Some(vd) = entry.field("variableData")
                        && let Some(val) = import_variable_value(vd, &var_guid_to_pair)
                    {
                        values_by_mode.insert(mode_key, val);
                    }
                }
            }
            let description = nc
                .field("description")
                .and_then(KiwiValue::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(col) = doc.collections.get_mut(&col_name) {
                col.variables.insert(
                    var_name.clone(),
                    VariableDef {
                        name: var_name,
                        var_type,
                        values_by_mode,
                        description,
                    },
                );
            }
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
            continue;
        }
        if let Some(st) = nc.field("styleType").and_then(KiwiValue::as_str)
            && matches!(st, "FILL" | "TEXT" | "EFFECT" | "GRID")
        {
            let name = nc
                .field("name")
                .and_then(KiwiValue::as_str)
                .unwrap_or("Style")
                .to_owned();
            let kind = match st {
                "TEXT" => SharedStyleKind::Text,
                "EFFECT" => SharedStyleKind::Effect,
                "GRID" => SharedStyleKind::Grid,
                _ => SharedStyleKind::Paint,
            };
            let paints = if kind == SharedStyleKind::Text {
                Vec::new()
            } else {
                nc.field("fillPaints")
                    .and_then(KiwiValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|p| {
                                paint_from_kiwi(
                                    p,
                                    &schema,
                                    &var_guid_to_token,
                                    &preserved.asset_wire_to_sha256,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let text_style = if kind == SharedStyleKind::Text {
                Some(text_style_from_nc(
                    nc,
                    &TextStyle::default(),
                    &schema,
                    &var_guid_to_token,
                    &preserved.asset_wire_to_sha256,
                ))
            } else {
                None
            };
            let effects = nc
                .field("effects")
                .and_then(KiwiValue::as_array)
                .map(|arr| arr.iter().map(|e| effect_from_kiwi(e, &schema)).collect())
                .unwrap_or_default();
            preserved
                .resource_guids
                .insert(format!("style:{name}"), guid);
            style_guid_to_name.insert(guid, name.clone());
            doc.styles.insert(
                name.clone(),
                SharedStyle {
                    name,
                    kind,
                    paints,
                    text_style,
                    effects,
                },
            );
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
        }
    }

    // Pass 4: assign NodeIds for canvases and scene nodes, and index parent->children ordering.
    let mut guid_to_node_id: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    let mut guid_to_source_id: BTreeMap<WireGuid, Option<SourceId>> = BTreeMap::new();
    let mut guid_to_nc: BTreeMap<WireGuid, &KiwiValue> = BTreeMap::new();
    let mut used_node_ids: BTreeSet<NodeId> = BTreeSet::new();
    let mut used_source_ids: BTreeSet<SourceId> = BTreeSet::new();
    let mut canvas_entries: Vec<(String, WireGuid, NodeId)> = Vec::new();
    let mut children_by_parent: BTreeMap<WireGuid, Vec<(String, WireGuid)>> = BTreeMap::new();

    for &nc in &active_ncs {
        let Some(guid) = nc.field("guid").and_then(guid_from_kiwi) else {
            continue;
        };
        let ntype = nc.field("type").and_then(KiwiValue::as_str).unwrap_or("");
        if matches!(ntype, "DOCUMENT" | "VARIABLE_SET" | "VARIABLE")
            || internal_canvas_guids.contains(&guid)
            || style_guid_to_name.contains_key(&guid)
        {
            continue;
        }
        if let Some(parent_guid) = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
            && internal_canvas_guids.contains(&parent_guid)
        {
            continue;
        }

        let plugins = plugin_data_from_nc(nc);
        let semantic_id =
            read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY).and_then(|s| SourceId::new(s).ok());
        let (node_id, resolved_source_id) = match semantic_id {
            Some(sid) => {
                let candidate_id = NodeId::from(sid.clone());
                if !used_source_ids.contains(&sid) && !used_node_ids.contains(&candidate_id) {
                    used_source_ids.insert(sid.clone());
                    used_node_ids.insert(candidate_id.clone());
                    (candidate_id, Some(sid))
                } else {
                    let disambiguated_sid =
                        disambiguate_source_id(&sid, guid, &used_source_ids, &used_node_ids);
                    let fallback_id = NodeId::from(disambiguated_sid.clone());
                    used_source_ids.insert(disambiguated_sid.clone());
                    used_node_ids.insert(fallback_id.clone());
                    (fallback_id, Some(disambiguated_sid))
                }
            }
            None => {
                let fallback = NodeId::new(guid.to_string());
                used_node_ids.insert(fallback.clone());
                (fallback, None)
            }
        };

        guid_to_node_id.insert(guid, node_id.clone());
        guid_to_source_id.insert(guid, resolved_source_id);
        guid_to_nc.insert(guid, nc);
        preserved.source_to_wire.insert(node_id.clone(), guid);

        let order_key = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("position"))
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned();

        if ntype == "CANVAS" {
            canvas_entries.push((order_key, guid, node_id));
            capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
        } else if let Some(parent_guid) = nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
        {
            children_by_parent
                .entry(parent_guid)
                .or_default()
                .push((order_key, guid));
        }
    }

    canvas_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for kids in children_by_parent.values_mut() {
        kids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }

    let canvas_guid_set: BTreeSet<WireGuid> = canvas_entries.iter().map(|(_, g, _)| *g).collect();

    for (_, canvas_guid, canvas_id) in &canvas_entries {
        let Some(&nc) = guid_to_nc.get(canvas_guid) else {
            continue;
        };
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
        let root_children = children_by_parent
            .get(canvas_guid)
            .map(|kids| {
                kids.iter()
                    .filter_map(|(_, cg)| guid_to_node_id.get(cg).cloned())
                    .collect()
            })
            .unwrap_or_default();
        doc.pages.push(PageMeta {
            id: canvas_id.clone(),
            name,
            background,
            root_children,
        });
    }

    // Pre-index grid tracks once per grid parent so anchored children do O(log n) lookups.
    let mut grid_parent_row_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    let mut grid_parent_col_index: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>> = BTreeMap::new();
    for (&g, &nc) in &guid_to_nc {
        if nc.field("stackMode").and_then(KiwiValue::as_str) == Some("GRID")
            || nc.field("gridRows").is_some()
            || nc.field("gridColumns").is_some()
        {
            let rows = extract_grid_track_guids(nc, "gridRows");
            if !rows.is_empty() {
                grid_parent_row_index.insert(
                    g,
                    rows.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
            let cols = extract_grid_track_guids(nc, "gridColumns");
            if !cols.is_empty() {
                grid_parent_col_index.insert(
                    g,
                    cols.into_iter()
                        .enumerate()
                        .map(|(i, tg)| (tg, (i + 1) as u32))
                        .collect(),
                );
            }
        }
    }

    // Pass 5: build NodeRecords for all non-canvas scene nodes.
    let proj_ctx = NodeProjectionCtx {
        schema: &schema,
        guid_to_node_id: &guid_to_node_id,
        col_guid_to_name: &col_guid_to_name,
        mode_guid_to_id: &mode_guid_to_id,
        var_guid_to_token: &var_guid_to_token,
        style_guid_to_name: &style_guid_to_name,
        wire_to_sha256: &preserved.asset_wire_to_sha256,
        grid_parent_row_index: &grid_parent_row_index,
        grid_parent_col_index: &grid_parent_col_index,
    };
    let blob_lookup = BlobBytesLookup::Raw(&raw_blobs);
    let mut pending_preserved_captures: Vec<(WireGuid, &KiwiValue)> = Vec::new();
    for (&guid, &nc) in &guid_to_nc {
        if canvas_guid_set.contains(&guid) {
            continue;
        }
        let Some(node_id) = guid_to_node_id.get(&guid).cloned() else {
            continue;
        };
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
        let parent_nc = parent_guid.and_then(|pg| guid_to_nc.get(&pg).copied());
        let parent_stack_mode = parent_nc
            .and_then(|pnc| pnc.field("stackMode"))
            .and_then(KiwiValue::as_str);
        let parent_is_canvas_or_section = parent_guid.is_some_and(|pg| {
            canvas_guid_set.contains(&pg)
                || parent_nc
                    .and_then(|pnc| pnc.field("type"))
                    .and_then(KiwiValue::as_str)
                    == Some("SECTION")
        });

        let mut record = project_node_record_from_nc(
            nc,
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
        if let Some(resolved_sid) = guid_to_source_id.get(&guid) {
            record.source_id = resolved_sid.clone();
        }
        doc.nodes.insert(node_id, record);
        pending_preserved_captures.push((guid, nc));
    }
    for (guid, nc) in pending_preserved_captures {
        capture_preserved_fields(nc, guid, &mut preserved, budget, &mut preserved_reservation)?;
    }
    drop(schema);
    drop(schema_reservation);

    populate_baseline_digests(&mut preserved, &doc);
    doc.preserved = Some(SharedPreservedFigData::with_budget_guard(
        preserved,
        ReservationHandle::from_reservation(preserved_reservation),
    ));
    assets.attach_reservation(media_reservation);
    Ok((doc, assets))
}
