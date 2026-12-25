use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, BlendMode, CompactWireStore, DocumentColorProfile, Effect, EffectKind,
    ImageScaleMode, LayoutGuide, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint,
    PaintKind, PreservedFigData, SharedStyle, SharedStyleKind, TextData, TextStyle,
    VariableCollection, VariableDef, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, encode_message, property_to_kiwi_for_type,
};
use crate::kiwi::stream::{WireStoreReader, scan_parent_index};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::blob_table::{BlobBytesLookup, push_budgeted_string_pair};
use super::documentation::{from_style, usage_from_kiwi};
use super::geometry::{corner_radii_from_kiwi, decode_commands_blob_with_budget};
use super::guides::layout_guides;
use super::paints::{effect_from_kiwi, paint_from_kiwi, resolve_imported_image_hash};
use super::text::{text_data_from_nc, text_style_from_nc};
use super::utf::{
    color_from_kiwi, guid_from_kiwi, guid_to_kiwi, stroke_align_from_wire, stroke_cap_from_wire,
    stroke_join_from_wire, vector_from_kiwi,
};
use super::variables::import_variable_value;
use super::wire_names::matches_wire_name;

pub(crate) type MatchedStrokeGeometry = (Vec<(String, u32)>, MemoryReservation);

pub(super) fn match_preserved_stroke_geometry(
    raw_nc: Option<&KiwiValue>,
    blobs: BlobBytesLookup<'_>,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some(raw_sg) = raw_nc
        .and_then(|raw| raw.field("strokeGeometry"))
        .and_then(KiwiValue::as_array)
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
        let Some(bidx) = entry.field("commandsBlob").and_then(KiwiValue::as_u32) else {
            continue;
        };
        let Some((blob, blob_res)) = blobs.get_payload(bidx, budget)? else {
            return Ok(None);
        };
        if blob.is_empty() {
            drop((blob, blob_res));
            return Ok(None);
        }
        let decoded = decode_commands_blob_with_budget(&blob, budget, &mut scratch_res)?;
        drop((blob, blob_res));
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
            .field("windingRule")
            .and_then(KiwiValue::as_str)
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

pub(crate) fn match_preserved_stroke_geometry_with_reader(
    reader: &WireStoreReader,
    schema: &KiwiSchema,
    preserved: &PreservedFigData,
    guid: WireGuid,
    stroke_path_commands: &[String],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<MatchedStrokeGeometry>> {
    let Some((raw_nc, _nc_res)) =
        reader.decode_primary_node_change(schema, &preserved.wire_store, guid, budget, limits)?
    else {
        return Ok(None);
    };
    match_preserved_stroke_geometry(
        Some(&raw_nc),
        BlobBytesLookup::Reader {
            reader: Some(reader),
            preserved,
        },
        stroke_path_commands,
        budget,
    )
}

fn approx_stroke_f32(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-3
}

pub(super) fn raw_nc_matches_non_vector_stroke_geometry(
    raw_nc: &KiwiValue,
    node: &NodeRecord,
    w: f32,
    h: f32,
) -> bool {
    let raw_type = raw_nc.field("type").and_then(KiwiValue::as_str);
    let kind_matches = match node.kind {
        NodeKind::Ellipse => raw_type == Some("ELLIPSE"),
        NodeKind::Line => raw_type == Some("LINE"),
        NodeKind::Polygon => raw_type == Some("REGULAR_POLYGON"),
        NodeKind::Star => raw_type == Some("STAR"),
        NodeKind::Frame
        | NodeKind::Section
        | NodeKind::Rectangle
        | NodeKind::RoundedRectangle
        | NodeKind::Component
        | NodeKind::ComponentSet
        | NodeKind::Instance
        | NodeKind::Image => matches!(
            raw_type,
            Some("FRAME" | "SECTION" | "RECTANGLE" | "ROUNDED_RECTANGLE" | "SYMBOL" | "INSTANCE")
                | None
        ),
        _ => false,
    };
    let Some((raw_w, raw_h)) = raw_nc.field("size").and_then(vector_from_kiwi) else {
        return false;
    };
    if !kind_matches || !approx_stroke_f32(raw_w, w) || !approx_stroke_f32(raw_h, h) {
        return false;
    }

    let f32_or = |key: &str, default: f32| {
        raw_nc
            .field(key)
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    };
    let raw_radii = corner_radii_from_kiwi(raw_nc);
    let radii = node.corner_radii;
    if !approx_stroke_f32(raw_radii.top_left, radii.top_left)
        || !approx_stroke_f32(raw_radii.top_right, radii.top_right)
        || !approx_stroke_f32(raw_radii.bottom_right, radii.bottom_right)
        || !approx_stroke_f32(raw_radii.bottom_left, radii.bottom_left)
        || !approx_stroke_f32(f32_or("cornerSmoothing", 0.0), node.corner_smoothing)
    {
        return false;
    }

    match node.kind {
        NodeKind::Ellipse => {
            let (rs, re, ri) =
                raw_nc
                    .field("arcData")
                    .map_or((0.0, std::f32::consts::TAU, 0.0), |ad| {
                        (
                            ad.field("startingAngle")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(0.0),
                            ad.field("endingAngle")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(std::f32::consts::TAU),
                            ad.field("innerRadius")
                                .and_then(KiwiValue::as_f32)
                                .unwrap_or(0.0),
                        )
                    });
            let (ns, ne, ni) = node
                .ellipse_arc
                .map_or((0.0, std::f32::consts::TAU, 0.0), |a| {
                    (a.start_angle, a.end_angle, a.inner_radius)
                });
            if !approx_stroke_f32(rs, ns)
                || !approx_stroke_f32(re, ne)
                || !approx_stroke_f32(ri, ni)
            {
                return false;
            }
        }
        NodeKind::Polygon => {
            if raw_nc.field("count").and_then(KiwiValue::as_u32) != node.polygon_sides {
                return false;
            }
        }
        NodeKind::Star => {
            let raw_inner = raw_nc
                .field("starInnerScale")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite());
            let inner_ok = match (raw_inner, node.star_inner_radius) {
                (None, None) => true,
                (Some(a), Some(b)) => approx_stroke_f32(a, b),
                _ => false,
            };
            if raw_nc.field("count").and_then(KiwiValue::as_u32) != node.polygon_sides || !inner_ok
            {
                return false;
            }
        }
        _ => {}
    }

    let raw_indep_weights = raw_nc
        .field("borderStrokeWeightsIndependent")
        .and_then(KiwiValue::as_bool)
        == Some(true);
    let weights_ok = match (raw_indep_weights, node.stroke_weights) {
        (false, None) => true,
        (true, Some(b)) => {
            let raw_bw = |k: &str| raw_nc.field(k).and_then(KiwiValue::as_f32).unwrap_or(0.0);
            approx_stroke_f32(raw_bw("borderTopWeight"), b.top)
                && approx_stroke_f32(raw_bw("borderRightWeight"), b.right)
                && approx_stroke_f32(raw_bw("borderBottomWeight"), b.bottom)
                && approx_stroke_f32(raw_bw("borderLeftWeight"), b.left)
        }
        _ => false,
    };
    if !weights_ok {
        return false;
    }

    let raw_weight = f32_or("strokeWeight", 1.0);
    let raw_align = stroke_align_from_wire(raw_nc.field("strokeAlign").and_then(KiwiValue::as_str));
    let raw_cap = stroke_cap_from_wire(raw_nc.field("strokeCap").and_then(KiwiValue::as_str));
    let raw_join = stroke_join_from_wire(raw_nc.field("strokeJoin").and_then(KiwiValue::as_str));
    let raw_miter = f32_or("miterLimit", 4.0);
    let raw_dash: Vec<f32> = raw_nc
        .field("dashPattern")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .collect()
        })
        .unwrap_or_default();

    let mut has_active = false;
    for stroke in &node.strokes {
        if stroke.paint.visible && stroke.paint.opacity.is_finite() && stroke.paint.opacity > 0.0 {
            has_active = true;
        }
        if !approx_stroke_f32(stroke.weight, raw_weight)
            || stroke.align != raw_align
            || stroke.cap != raw_cap
            || stroke.join != raw_join
            || !approx_stroke_f32(stroke.miter_limit, raw_miter)
            || stroke.dash_pattern.len() != raw_dash.len()
            || !stroke
                .dash_pattern
                .iter()
                .zip(raw_dash.iter())
                .all(|(&a, &b)| approx_stroke_f32(a, b))
        {
            return false;
        }
    }
    has_active
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn non_vector_baked_stroke_matches_wire_with_reader(
    reader: &WireStoreReader,
    schema: &KiwiSchema,
    preserved: &PreservedFigData,
    guid: WireGuid,
    node: &NodeRecord,
    w: f32,
    h: f32,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    let Some((raw_nc, _nc_res)) =
        reader.decode_primary_node_change(schema, &preserved.wire_store, guid, budget, limits)?
    else {
        return Ok(false);
    };
    Ok(raw_nc_matches_non_vector_stroke_geometry(
        &raw_nc, node, w, h,
    ))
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

fn normalize_guides_for_match(
    guides: &mut [LayoutGuide],
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
) {
    let tokens = guides
        .iter_mut()
        .flat_map(|guide| guide.tokens.values_mut());
    for token in tokens {
        *token = normalize_token_ref_for_match(token, resolve_var_guid, var_guid_to_token);
    }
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
    node_id_to_guid: &BTreeMap<NodeId, WireGuid>,
    style_name_to_guid: &BTreeMap<String, WireGuid>,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) {
    rec.id = NodeId::default();
    rec.source_id = None;
    rec.wire_guid = None;
    rec.parent = None;
    rec.order_key.clear();
    rec.children.clear();
    rec.is_artboard = false;

    if let Some(guides) = &mut rec.guides {
        normalize_guides_for_match(&mut guides.layout, resolve_var_guid, var_guid_to_token);
    }
    let canon_node_ref = |raw: &str| -> String {
        if let Some(g) = node_id_to_guid.get(&NodeId::new(raw)) {
            return g.to_string();
        }
        raw.to_owned()
    };
    if let Some(cid) = rec.component_id.as_mut() {
        *cid = NodeId::new(canon_node_ref(cid.as_str()));
    }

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
                rotation: 0.0,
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
        if !ov.target_path.is_empty() {
            ov.target_path = ov
                .target_path
                .split('/')
                .map(|seg| {
                    if seg.starts_with("@prop:") {
                        seg.to_owned()
                    } else {
                        canon_node_ref(seg)
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
        }
        match &mut ov.value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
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
            OverrideValue::ComponentSwap(id) => {
                *id = NodeId::new(canon_node_ref(id.as_str()));
            }
            OverrideValue::ImageAsset(img) => {
                *img = resolve_imported_image_hash(img, wire_to_sha256);
            }
            _ => {}
        }
    }
    for tok in rec.variable_bindings.fields.values_mut() {
        *tok = normalize_token_ref_for_match(tok, resolve_var_guid, var_guid_to_token);
    }
    for sref in rec.style_refs.values_mut() {
        let clean = sref
            .strip_prefix('@')
            .or_else(|| sref.strip_prefix('$'))
            .unwrap_or(sref.as_str());
        if let Some(g) = style_name_to_guid.get(clean) {
            *sref = g.to_string();
        } else {
            *sref = clean.to_owned();
        }
    }
    if let Some(img) = rec.image_asset.as_mut() {
        *img = resolve_imported_image_hash(img, wire_to_sha256);
    }
    rec.explicit_layout = Default::default();
    rec.normalize();
}

fn strip_text_colors_for_shaping(mut td: TextData) -> TextData {
    td.no_fill = false;
    td.default_style.color = None;
    td.default_style.color_token = None;
    td.default_style.decoration_look.color = None;
    for run in &mut td.runs {
        run.style.color = None;
        run.style.color_token = None;
        run.style.decoration_look.color = None;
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

pub(super) fn document_matches_raw_nc(doc: &AkDesignDocument, raw_nc: &KiwiValue) -> bool {
    if raw_nc.as_object().is_none() {
        return false;
    }
    let raw_profile = match raw_nc
        .field("documentColorProfile")
        .and_then(KiwiValue::as_str)
    {
        Some("DISPLAY_P3") => DocumentColorProfile::DisplayP3,
        _ => DocumentColorProfile::Srgb,
    };
    if doc.color_profile != raw_profile {
        return false;
    }
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Document");
    raw_name == "Document" || raw_name == doc.name
}

pub(super) fn page_matches_raw_nc(page: &PageMeta, raw_nc: &KiwiValue) -> bool {
    if raw_nc.as_object().is_none() {
        return false;
    }
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Page");
    if raw_name != page.name {
        return false;
    }
    let bg_enabled = raw_nc
        .field("backgroundEnabled")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(true);
    let raw_bg = if bg_enabled {
        raw_nc.field("backgroundColor").and_then(color_from_kiwi)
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
    if !matches_wire_name(&col.name, raw_nc, raw_name) {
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
        .unwrap_or("variable");
    let name = if matches_wire_name(&var_def.name, raw_nc, raw_name) {
        var_def.name.clone()
    } else {
        raw_name.to_owned()
    };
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
        name,
        var_type,
        values_by_mode,
        description,
        semantic: None,
        usage: usage_from_kiwi(raw_nc),
    };
    projected.normalize();
    let mut current = var_def.clone();
    // `semantic` has no Kiwi wire field, so it must never invalidate raw-match splicing.
    current.semantic = None;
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
    let raw_name = raw_nc
        .field("name")
        .and_then(KiwiValue::as_str)
        .unwrap_or("Style");
    let name = if matches_wire_name(&style.name, raw_nc, raw_name) {
        style.name.clone()
    } else {
        raw_name.to_owned()
    };
    let paints = if kind != SharedStyleKind::Paint {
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
        documentation: from_style(raw_nc),
        guides: layout_guides(raw_nc, var_guid_to_token).unwrap_or_default(),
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
    normalize_guides_for_match(&mut projected.guides, resolve_var_guid, var_guid_to_token);
    projected.normalize();

    let mut current = style.clone();
    if current.kind != SharedStyleKind::Paint {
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
    normalize_guides_for_match(&mut current.guides, resolve_var_guid, var_guid_to_token);
    current.normalize();
    projected == current
}

pub(super) fn scan_primary_parent_index(
    schema: &KiwiSchema,
    reader: &WireStoreReader,
    store: &CompactWireStore,
    guid: WireGuid,
) -> Option<(WireGuid, String)> {
    let slice_bytes = reader.primary_node_slice_bytes(store, guid).ok()??;
    scan_parent_index(schema, slice_bytes).ok()?
}

pub(super) fn raw_parent_pos(
    schema: &KiwiSchema,
    reader: &WireStoreReader,
    store: &CompactWireStore,
    guid: WireGuid,
) -> Option<String> {
    let (_, pos) = scan_primary_parent_index(schema, reader, store, guid)?;
    (!pos.is_empty()).then_some(pos)
}

fn validate_raw_positions(
    schema: &KiwiSchema,
    reader: &WireStoreReader,
    store: &CompactWireStore,
    expected_parent_guid: WireGuid,
    guids: impl Iterator<Item = Option<WireGuid>>,
) -> bool {
    let mut prev_pos: Option<String> = None;
    for guid_opt in guids {
        let Some(guid) = guid_opt else {
            return false;
        };
        let Some((parent_guid, pos)) = scan_primary_parent_index(schema, reader, store, guid)
        else {
            return false;
        };
        if parent_guid != expected_parent_guid || pos.is_empty() {
            return false;
        }
        if let Some(prev) = prev_pos.as_deref()
            && pos.as_str() <= prev
        {
            return false;
        }
        prev_pos = Some(pos);
    }
    true
}

pub(super) fn children_raw_positions_valid(
    schema: &KiwiSchema,
    reader: &WireStoreReader,
    store: &CompactWireStore,
    child_ids: &[NodeId],
    expected_parent_guid: WireGuid,
    id_to_guid: &BTreeMap<NodeId, WireGuid>,
) -> bool {
    validate_raw_positions(
        schema,
        reader,
        store,
        expected_parent_guid,
        child_ids.iter().map(|cid| id_to_guid.get(cid).copied()),
    )
}

pub(super) fn pages_raw_positions_valid(
    schema: &KiwiSchema,
    reader: &WireStoreReader,
    store: &CompactWireStore,
    pages: &[PageMeta],
    doc_guid: WireGuid,
    page_id_to_guid: &BTreeMap<NodeId, WireGuid>,
) -> bool {
    validate_raw_positions(
        schema,
        reader,
        store,
        doc_guid,
        pages
            .iter()
            .map(|page| page_id_to_guid.get(&page.id).copied()),
    )
}

pub(super) fn set_parent_index_on_nc(nc: &mut KiwiValue, parent_guid: WireGuid, position: String) {
    if let KiwiValue::Object(map) = nc {
        let mut pi = BTreeMap::new();
        pi.insert("guid".to_owned(), guid_to_kiwi(parent_guid));
        pi.insert("position".to_owned(), KiwiValue::String(position));
        map.insert("parentIndex".to_owned(), KiwiValue::Object(pi));
    }
}
