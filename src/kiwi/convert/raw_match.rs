use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, DocumentColorProfile, Effect, EffectKind,
    ImageScaleMode, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind,
    PreservedFigData, SharedStyle, SharedStyleKind, TextData, TextStyle, VariableCollection,
    VariableDef, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, encode_message, json_to_kiwi_for_type,
    property_to_kiwi_for_type,
};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{BlobTable, primary_raw_nc, push_budgeted_string_pair};
use super::geometry::decode_commands_blob_with_budget;
use super::paints::{effect_from_kiwi, paint_from_kiwi, resolve_imported_image_hash};
use super::text::{text_data_from_nc, text_style_from_nc};
use super::utf::{guid_from_kiwi, guid_to_kiwi, vector_from_kiwi};
use super::variables::import_variable_value;

pub(crate) type MatchedStrokeGeometry = (Vec<(String, u32)>, MemoryReservation);

pub(super) fn match_preserved_stroke_geometry(
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    blobs: &BlobTable,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some(raw_sg) = preserved
        .and_then(|p| p.raw_node_changes.get(&guid))
        .and_then(primary_raw_nc)
        .and_then(|raw| raw.get("strokeGeometry"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(None);
    };
    if raw_sg.is_empty() {
        return Ok(None);
    }
    let mut scratch_res = budget.try_reserve(0)?;
    let mut matched_res = budget.try_reserve(0)?;
    let mut matched: Vec<(String, u32)> = Vec::new();
    let mut decoded_idx = 0_usize;
    for entry in raw_sg {
        let Some(bidx) = entry
            .get("commandsBlob")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let Some(blob) = blobs.blobs.get(bidx as usize).filter(|b| !b.is_empty()) else {
            return Ok(None);
        };
        let decoded = decode_commands_blob_with_budget(blob, budget, &mut scratch_res)?;
        let Some(cmd) = decoded else {
            continue;
        };
        let same = stroke_path_commands
            .get(decoded_idx)
            .is_some_and(|expected| expected == &cmd);
        drop(cmd);
        scratch_res.resize(0)?;
        if !same {
            return Ok(None);
        }
        let rule = entry
            .get("windingRule")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("NONZERO");
        push_budgeted_string_pair(&mut matched, rule, bidx, budget, &mut matched_res)?;
        decoded_idx += 1;
    }
    if decoded_idx == stroke_path_commands.len() && !matched.is_empty() {
        Ok(Some((matched, matched_res)))
    } else {
        Ok(None)
    }
}

pub(crate) fn match_preserved_stroke_geometry_from_preserved(
    preserved: &PreservedFigData,
    guid: WireGuid,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some(raw_sg) = preserved
        .raw_node_changes
        .get(&guid)
        .and_then(primary_raw_nc)
        .and_then(|raw| raw.get("strokeGeometry"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(None);
    };
    if raw_sg.is_empty() {
        return Ok(None);
    }
    let mut scratch_res = budget.try_reserve(0)?;
    let mut matched_res = budget.try_reserve(0)?;
    let mut matched: Vec<(String, u32)> = Vec::new();
    let mut decoded_idx = 0_usize;
    for entry in raw_sg {
        let Some(bidx) = entry
            .get("commandsBlob")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let Some(raw_blob) = preserved.blobs.get(&bidx) else {
            return Ok(None);
        };
        let est_decoded = (raw_blob.bytes_b64.len() / 4)
            .saturating_mul(3)
            .saturating_add(3);
        let mut blob_res = budget.try_reserve(est_decoded)?;
        let Ok(blob) = BASE64_STANDARD.decode(&raw_blob.bytes_b64) else {
            return Ok(None);
        };
        if blob.capacity() > est_decoded {
            reserve_additional(budget, &mut blob_res, blob.capacity() - est_decoded)?;
        }
        if blob.is_empty() {
            return Ok(None);
        }
        let decoded = decode_commands_blob_with_budget(&blob, budget, &mut scratch_res)?;
        drop(blob);
        drop(blob_res);
        let Some(cmd) = decoded else {
            continue;
        };
        let same = stroke_path_commands
            .get(decoded_idx)
            .is_some_and(|expected| expected == &cmd);
        drop(cmd);
        scratch_res.resize(0)?;
        if !same {
            return Ok(None);
        }
        let rule = entry
            .get("windingRule")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("NONZERO");
        push_budgeted_string_pair(&mut matched, rule, bidx, budget, &mut matched_res)?;
        decoded_idx += 1;
    }
    if decoded_idx == stroke_path_commands.len() && !matched.is_empty() {
        Ok(Some((matched, matched_res)))
    } else {
        Ok(None)
    }
}

pub(super) fn raw_node_change_for(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
) -> Option<KiwiValue> {
    let raw = preserved?
        .raw_node_changes
        .get(&guid)
        .and_then(primary_raw_nc)?;
    json_to_kiwi_for_type(
        schema,
        &KiwiFieldType::Named("NodeChange".to_owned()),
        raw,
        0,
    )
    .ok()
}

pub(super) fn normalize_token_ref_for_match(
    tok: &str,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
) -> String {
    if let Some((vg, _)) = resolve_var_guid(tok)
        && let Some(canonical) = var_guid_to_token.get(&vg)
    {
        return canonical.clone();
    }
    tok.strip_prefix('$')
        .or_else(|| tok.strip_prefix('@'))
        .unwrap_or(tok)
        .to_owned()
}

fn normalize_effect_for_raw_match(effect: &mut Effect, schema: &KiwiSchema) {
    if let EffectKind::Exotic { raw, .. } = &mut effect.kind
        && raw.kiwi_bytes.is_empty()
        && let Some(meta) = &raw.metadata
        && let Ok(kv) =
            property_to_kiwi_for_type(schema, &KiwiFieldType::Named("Effect".to_owned()), meta, 0)
        && let Ok(bytes) = encode_message(schema, "Effect", &kv)
    {
        raw.kiwi_bytes = bytes;
        raw.metadata = None;
    }
}

pub(super) fn normalize_paint_for_raw_match(
    paint: &mut Paint,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => {
            if let Some(tok) = token_ref.as_mut() {
                *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_mut() {
                    *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
                }
            }
        }
        PaintKind::Image { asset_hash, .. } => {
            *asset_hash = resolve_imported_image_hash(asset_hash, wire_to_sha256);
        }
        PaintKind::Pattern { raw } | PaintKind::Custom { raw, .. } => {
            if raw.kiwi_bytes.is_empty()
                && let Some(meta) = &raw.metadata
                && let Ok(kv) = property_to_kiwi_for_type(
                    schema,
                    &KiwiFieldType::Named("Paint".to_owned()),
                    meta,
                    0,
                )
                && let Ok(bytes) = encode_message(schema, "Paint", &kv)
            {
                raw.kiwi_bytes = bytes;
                raw.metadata = None;
            }
        }
        PaintKind::Video { .. } => {}
    }
}

pub(super) fn canonicalize_node_for_raw_match(
    rec: &mut NodeRecord,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) {
    rec.id = NodeId::default();
    rec.wire_guid = None;
    rec.parent = None;
    rec.order_key.clear();
    rec.children.clear();
    rec.is_artboard = false;

    if rec.fills.is_empty()
        && let Some(t) = &rec.text
        && let Some(color) = t.default_style.color
    {
        rec.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color,
                token_ref: t.default_style.color_token.clone(),
            },
        });
    }
    if rec.fills.is_empty()
        && rec.kind == NodeKind::Image
        && let Some(asset_hash) = &rec.image_asset
    {
        rec.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: asset_hash.clone(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
            },
        });
    }

    for paint in &mut rec.fills {
        normalize_paint_for_raw_match(
            paint,
            schema,
            resolve_var_guid,
            var_guid_to_token,
            wire_to_sha256,
        );
    }
    for stroke in &mut rec.strokes {
        normalize_paint_for_raw_match(
            &mut stroke.paint,
            schema,
            resolve_var_guid,
            var_guid_to_token,
            wire_to_sha256,
        );
    }
    for effect in &mut rec.effects {
        normalize_effect_for_raw_match(effect, schema);
    }
    if let Some(text) = &mut rec.text {
        if let Some(tok) = text.default_style.color_token.as_mut() {
            *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
        }
        for run in &mut text.runs {
            if let Some(tok) = run.style.color_token.as_mut() {
                *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
            }
        }
    }
    for ov in &mut rec.instance_overrides {
        if let OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                normalize_paint_for_raw_match(
                    paint,
                    schema,
                    resolve_var_guid,
                    var_guid_to_token,
                    wire_to_sha256,
                );
            }
        }
    }
    for tok in rec.variable_bindings.fields.values_mut() {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    for sref in rec.style_refs.values_mut() {
        if let Some(clean) = sref.strip_prefix('@').or_else(|| sref.strip_prefix('$')) {
            *sref = clean.to_owned();
        }
    }
    if let Some(img) = rec.image_asset.as_mut() {
        *img = resolve_imported_image_hash(img, wire_to_sha256);
    }
    rec.normalize();
}

fn strip_text_colors_for_shaping(mut td: TextData) -> TextData {
    td.default_style.color = None;
    td.default_style.color_token = None;
    for run in &mut td.runs {
        run.style.color = None;
        run.style.color_token = None;
    }
    td.normalize();
    td
}

pub(super) fn text_shaping_matches_raw_nc(
    node: &NodeRecord,
    raw_nc: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> bool {
    let Some(cur_text) = &node.text else {
        return false;
    };
    let Some((raw_w, raw_h)) = raw_nc.field("size").and_then(vector_from_kiwi) else {
        return false;
    };
    if (raw_w - node.width).abs() > 1e-3 || (raw_h - node.height).abs() > 1e-3 {
        return false;
    }
    let raw_text = text_data_from_nc(raw_nc, schema, var_guid_to_token, wire_to_sha256);
    strip_text_colors_for_shaping(raw_text) == strip_text_colors_for_shaping(cur_text.clone())
}

pub(super) fn document_matches_raw_nc(doc: &AkDesignDocument, raw_nc: &serde_json::Value) -> bool {
    let Some(obj) = raw_nc.as_object() else {
        return false;
    };
    let raw_profile = match obj
        .get("documentColorProfile")
        .and_then(serde_json::Value::as_str)
    {
        Some("DISPLAY_P3") => DocumentColorProfile::DisplayP3,
        _ => DocumentColorProfile::Srgb,
    };
    if doc.color_profile != raw_profile {
        return false;
    }
    let raw_name = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Document");
    raw_name == "Document" || raw_name == doc.name
}

pub(super) fn page_matches_raw_nc(page: &PageMeta, raw_nc: &serde_json::Value) -> bool {
    let Some(obj) = raw_nc.as_object() else {
        return false;
    };
    let raw_name = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Page");
    if raw_name != page.name {
        return false;
    }
    let bg_enabled = obj
        .get("backgroundEnabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let raw_bg = if bg_enabled {
        obj.get("backgroundColor")
            .and_then(serde_json::Value::as_object)
            .and_then(|c| {
                Some(ColorRgba::new(
                    c.get("r")?.as_f64()? as f32,
                    c.get("g")?.as_f64()? as f32,
                    c.get("b")?.as_f64()? as f32,
                    c.get("a")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0) as f32,
                ))
            })
    } else {
        None
    };
    let mut norm_page_bg = page.background;
    if let Some(bg) = &mut norm_page_bg {
        bg.normalize();
    }
    match (raw_bg, norm_page_bg) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            (a.r - b.r).abs() < 1e-5
                && (a.g - b.g).abs() < 1e-5
                && (a.b - b.b).abs() < 1e-5
                && (a.a - b.a).abs() < 1e-5
        }
        _ => false,
    }
}

pub(super) fn collection_matches_raw_nc(col: &VariableCollection, raw_nc: &KiwiValue) -> bool {
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Variables");
    if raw_name != col.name {
        return false;
    }
    let mut raw_modes: Vec<(usize, String, String)> = Vec::new();
    if let Some(modes_arr) = raw_nc
        .field("variableSetModes")
        .and_then(KiwiValue::as_array)
    {
        for (idx, m) in modes_arr.iter().enumerate() {
            if m.field("id").and_then(guid_from_kiwi).is_none() {
                continue;
            }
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
            raw_modes.push((idx, sort_pos, mname));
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
    if raw_modes.len() != col.modes.len() {
        return false;
    }
    let raw_default = raw_modes
        .first()
        .map(|(_, _, n)| n.as_str())
        .unwrap_or("default");
    let current_default_matches = col
        .modes
        .iter()
        .find(|m| m.id == col.default_mode || m.name == col.default_mode)
        .map_or(col.default_mode.as_str(), |m| m.name.as_str())
        == raw_default;
    if !current_default_matches {
        return false;
    }
    raw_modes
        .iter()
        .zip(col.modes.iter())
        .all(|((_, _, rn), cm)| rn == &cm.name)
}

pub(super) fn variable_matches_raw_nc(
    var_def: &VariableDef,
    raw_nc: &KiwiValue,
    expected_col_guid: WireGuid,
    mode_guid_to_id: &BTreeMap<(WireGuid, WireGuid), String>,
    var_guid_to_pair: &BTreeMap<WireGuid, (String, String)>,
) -> bool {
    let raw_col_guid = raw_nc
        .field("variableSetID")
        .and_then(|vs| vs.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| {
            raw_nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi)
        });
    if raw_col_guid != Some(expected_col_guid) {
        return false;
    }
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("variable")
        .to_owned();
    let var_type = match raw_nc
        .field("variableResolvedType")
        .and_then(KiwiValue::as_str)
    {
        Some("FLOAT") => VariableType::Float,
        Some("STRING") => VariableType::String,
        Some("BOOLEAN") => VariableType::Boolean,
        _ => VariableType::Color,
    };
    let mut values_by_mode = BTreeMap::new();
    if let Some(entries) = raw_nc
        .field("variableDataValues")
        .and_then(|v| v.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let Some(mode_guid) = entry.field("modeID").and_then(guid_from_kiwi) else {
                continue;
            };
            let mode_key = mode_guid_to_id
                .get(&(expected_col_guid, mode_guid))
                .cloned()
                .unwrap_or_else(|| mode_guid.to_string());
            if let Some(vd) = entry.field("variableData")
                && let Some(val) = import_variable_value(vd, var_guid_to_pair)
            {
                values_by_mode.insert(mode_key, val);
            }
        }
    }
    let description = raw_nc
        .field("description")
        .and_then(KiwiValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut projected = VariableDef {
        name: raw_name,
        var_type,
        values_by_mode,
        description,
    };
    projected.normalize();
    let mut current = var_def.clone();
    current.normalize();
    projected == current
}

pub(super) fn style_matches_raw_nc(
    style: &SharedStyle,
    raw_nc: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
) -> bool {
    let Some(st) = raw_nc.field("styleType").and_then(KiwiValue::as_str) else {
        return false;
    };
    let kind = match st {
        "TEXT" => SharedStyleKind::Text,
        "EFFECT" => SharedStyleKind::Effect,
        "GRID" => SharedStyleKind::Grid,
        "FILL" => SharedStyleKind::Paint,
        _ => return false,
    };
    let name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Style")
        .to_owned();
    let paints = if kind == SharedStyleKind::Text {
        Vec::new()
    } else {
        raw_nc
            .field("fillPaints")
            .and_then(KiwiValue::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|p| paint_from_kiwi(p, schema, var_guid_to_token, wire_to_sha256))
                    .collect()
            })
            .unwrap_or_default()
    };
    let text_style = if kind == SharedStyleKind::Text {
        Some(text_style_from_nc(
            raw_nc,
            &TextStyle::default(),
            schema,
            var_guid_to_token,
            wire_to_sha256,
        ))
    } else {
        None
    };
    let effects = raw_nc
        .field("effects")
        .and_then(KiwiValue::as_array)
        .map(|arr| arr.iter().map(|e| effect_from_kiwi(e, schema)).collect())
        .unwrap_or_default();
    let mut projected = SharedStyle {
        name,
        kind,
        paints,
        text_style,
        effects,
    };
    for p in &mut projected.paints {
        normalize_paint_for_raw_match(
            p,
            schema,
            resolve_var_guid,
            var_guid_to_token,
            wire_to_sha256,
        );
    }
    for e in &mut projected.effects {
        normalize_effect_for_raw_match(e, schema);
    }
    if let Some(ts) = &mut projected.text_style
        && let Some(tok) = ts.color_token.as_mut()
    {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    projected.normalize();

    let mut current = style.clone();
    if current.kind == SharedStyleKind::Text {
        current.paints.clear();
    }
    for p in &mut current.paints {
        normalize_paint_for_raw_match(
            p,
            schema,
            resolve_var_guid,
            var_guid_to_token,
            wire_to_sha256,
        );
    }
    for e in &mut current.effects {
        normalize_effect_for_raw_match(e, schema);
    }
    if let Some(ts) = &mut current.text_style
        && let Some(tok) = ts.color_token.as_mut()
    {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    current.normalize();
    projected == current
}

fn raw_parent_guid_from_json(raw_nc: &serde_json::Value) -> Option<WireGuid> {
    let g = raw_nc.get("parentIndex")?.get("guid")?.as_object()?;
    let sid = u32::try_from(g.get("sessionID")?.as_u64()?).ok()?;
    let lid = u32::try_from(g.get("localID")?.as_u64()?).ok()?;
    Some(WireGuid::new(sid, lid))
}

pub(super) fn raw_parent_pos_from_json(raw_nc: &serde_json::Value) -> Option<&str> {
    raw_nc
        .get("parentIndex")?
        .get("position")?
        .as_str()
        .filter(|s| !s.is_empty())
}

pub(super) fn children_raw_positions_valid(
    child_ids: &[NodeId],
    expected_parent_guid: WireGuid,
    id_to_guid: &BTreeMap<NodeId, WireGuid>,
    preserved: Option<&PreservedFigData>,
) -> bool {
    let Some(p) = preserved else {
        return false;
    };
    let mut prev_pos: Option<&str> = None;
    for cid in child_ids {
        let Some(cguid) = id_to_guid.get(cid) else {
            return false;
        };
        let Some(raw) = p.raw_node_changes.get(cguid).and_then(primary_raw_nc) else {
            return false;
        };
        if raw_parent_guid_from_json(raw) != Some(expected_parent_guid) {
            return false;
        }
        let Some(pos) = raw_parent_pos_from_json(raw) else {
            return false;
        };
        if let Some(prev) = prev_pos
            && pos <= prev
        {
            return false;
        }
        prev_pos = Some(pos);
    }
    true
}

pub(super) fn pages_raw_positions_valid(
    pages: &[PageMeta],
    doc_guid: WireGuid,
    page_id_to_guid: &BTreeMap<NodeId, WireGuid>,
    preserved: Option<&PreservedFigData>,
) -> bool {
    let Some(p) = preserved else {
        return false;
    };
    let mut prev_pos: Option<&str> = None;
    for page in pages {
        let Some(pguid) = page_id_to_guid.get(&page.id) else {
            return false;
        };
        let Some(raw) = p.raw_node_changes.get(pguid).and_then(primary_raw_nc) else {
            return false;
        };
        if raw_parent_guid_from_json(raw) != Some(doc_guid) {
            return false;
        }
        let Some(pos) = raw_parent_pos_from_json(raw) else {
            return false;
        };
        if let Some(prev) = prev_pos
            && pos <= prev
        {
            return false;
        }
        prev_pos = Some(pos);
    }
    true
}

pub(super) fn set_parent_index_on_nc(nc: &mut KiwiValue, parent_guid: WireGuid, position: String) {
    if let KiwiValue::Object(map) = nc {
        let mut pi = BTreeMap::new();
        pi.insert("guid".to_owned(), guid_to_kiwi(parent_guid));
        pi.insert("position".to_owned(), KiwiValue::String(position));
        map.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
    }
}
