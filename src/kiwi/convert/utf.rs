use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::ir::{
    BlendMode, ColorRgba, MaskKind, NodeId, NodeKind, NodeRecord, PluginDataRecord,
    PreservedFigData, SourceId, StrokeAlign, StrokeCap, StrokeJoin, Transform2D, WireGuid,
};
use crate::kiwi::schema_table::{KiwiFieldType, KiwiSchema, KiwiValue};

use super::paints::resolve_export_image_wire_key;
use super::{
    AKORT_FLIP_KEY, AKORT_ICON_NAME_KEY, AKORT_IMAGE_ASSET_KEY, AKORT_NODE_KIND_KEY,
    AKORT_OVERRIDES_KEY, AKORT_PLUGIN_ID, AKORT_SEMANTIC_ID_KEY, AKORT_SLOT_NAME_KEY,
    SHARED_PLUGIN_DATA_PREFIX,
};

pub fn utf8_offset_to_utf16(text: &str, utf8_byte: usize) -> usize {
    let clamped = utf8_byte.min(text.len());
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in text.char_indices() {
        if byte_idx >= clamped {
            break;
        }
        u16_pos += ch.len_utf16();
    }
    u16_pos
}

pub fn utf16_offset_to_utf8(text: &str, utf16_unit: usize) -> usize {
    let mut u16_pos = 0_usize;
    for (byte_idx, ch) in text.char_indices() {
        if u16_pos >= utf16_unit {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    text.len()
}

pub(super) fn fractional_position(index: usize) -> String {
    const BASE: usize = 93;
    const FIRST: u8 = b'!';
    if index < BASE {
        return ((FIRST + index as u8) as char).to_string();
    }
    let idx2 = index - BASE;
    if idx2 < BASE * BASE {
        let hi = (FIRST + (idx2 / BASE) as u8) as char;
        let lo = (FIRST + (idx2 % BASE) as u8) as char;
        return format!("~{hi}{lo}");
    }
    let idx3 = idx2 - BASE * BASE;
    let d0 = (FIRST + ((idx3 / (BASE * BASE)) % BASE) as u8) as char;
    let d1 = (FIRST + ((idx3 / BASE) % BASE) as u8) as char;
    let d2 = (FIRST + (idx3 % BASE) as u8) as char;
    format!("~~{d0}{d1}{d2}")
}

pub(super) fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        "png"
    } else if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        "gif"
    } else {
        "bin"
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn guid_from_kiwi(val: &KiwiValue) -> Option<WireGuid> {
    let session_id = val.field("sessionID")?.as_u32()?;
    let local_id = val.field("localID")?.as_u32()?;
    Some(WireGuid {
        session_id,
        local_id,
    })
}

pub(super) fn guid_to_kiwi(guid: WireGuid) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("sessionID".to_owned(), KiwiValue::Uint(guid.session_id));
    map.insert("localID".to_owned(), KiwiValue::Uint(guid.local_id));
    KiwiValue::Object(map)
}

pub(super) fn is_unset_guid(guid: WireGuid) -> bool {
    guid.session_id == u32::MAX && guid.local_id == u32::MAX
}

pub(super) fn color_from_kiwi(val: &KiwiValue) -> Option<ColorRgba> {
    Some(ColorRgba::new(
        val.field("r")?.as_f32()?,
        val.field("g")?.as_f32()?,
        val.field("b")?.as_f32()?,
        val.field("a").and_then(KiwiValue::as_f32).unwrap_or(1.0),
    ))
}

pub(super) fn color_to_kiwi(c: ColorRgba) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("r".to_owned(), KiwiValue::Float(c.r));
    map.insert("g".to_owned(), KiwiValue::Float(c.g));
    map.insert("b".to_owned(), KiwiValue::Float(c.b));
    map.insert("a".to_owned(), KiwiValue::Float(c.a));
    KiwiValue::Object(map)
}

pub(super) fn vector_from_kiwi(val: &KiwiValue) -> Option<(f32, f32)> {
    Some((val.field("x")?.as_f32()?, val.field("y")?.as_f32()?))
}

pub(super) fn vector_to_kiwi(x: f32, y: f32) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("x".to_owned(), KiwiValue::Float(x));
    map.insert("y".to_owned(), KiwiValue::Float(y));
    KiwiValue::Object(map)
}

pub(super) fn matrix_from_kiwi(val: &KiwiValue) -> Option<Transform2D> {
    Some(Transform2D {
        m00: val.field("m00")?.as_f32()?,
        m01: val.field("m01")?.as_f32()?,
        m02: val.field("m02")?.as_f32()?,
        m10: val.field("m10")?.as_f32()?,
        m11: val.field("m11")?.as_f32()?,
        m12: val.field("m12")?.as_f32()?,
    })
}

pub(super) fn matrix_to_kiwi(t: Transform2D) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("m00".to_owned(), KiwiValue::Float(t.m00));
    map.insert("m01".to_owned(), KiwiValue::Float(t.m01));
    map.insert("m02".to_owned(), KiwiValue::Float(t.m02));
    map.insert("m10".to_owned(), KiwiValue::Float(t.m10));
    map.insert("m11".to_owned(), KiwiValue::Float(t.m11));
    map.insert("m12".to_owned(), KiwiValue::Float(t.m12));
    KiwiValue::Object(map)
}

pub(super) fn blend_mode_from_wire(s: &str) -> BlendMode {
    match s {
        "NORMAL" => BlendMode::Normal,
        "DARKEN" => BlendMode::Darken,
        "MULTIPLY" => BlendMode::Multiply,
        "LINEAR_BURN" => BlendMode::LinearBurn,
        "COLOR_BURN" => BlendMode::ColorBurn,
        "LIGHTEN" => BlendMode::Lighten,
        "SCREEN" => BlendMode::Screen,
        "LINEAR_DODGE" => BlendMode::LinearDodge,
        "COLOR_DODGE" => BlendMode::ColorDodge,
        "OVERLAY" => BlendMode::Overlay,
        "SOFT_LIGHT" => BlendMode::SoftLight,
        "HARD_LIGHT" => BlendMode::HardLight,
        "DIFFERENCE" => BlendMode::Difference,
        "EXCLUSION" => BlendMode::Exclusion,
        "HUE" => BlendMode::Hue,
        "SATURATION" => BlendMode::Saturation,
        "COLOR" => BlendMode::Color,
        "LUMINOSITY" => BlendMode::Luminosity,
        _ => BlendMode::PassThrough,
    }
}

pub(super) fn blend_mode_to_wire(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::PassThrough => "PASS_THROUGH",
        BlendMode::Normal => "NORMAL",
        BlendMode::Darken => "DARKEN",
        BlendMode::Multiply => "MULTIPLY",
        BlendMode::LinearBurn => "LINEAR_BURN",
        BlendMode::ColorBurn => "COLOR_BURN",
        BlendMode::Lighten => "LIGHTEN",
        BlendMode::Screen => "SCREEN",
        BlendMode::LinearDodge => "LINEAR_DODGE",
        BlendMode::ColorDodge => "COLOR_DODGE",
        BlendMode::Overlay => "OVERLAY",
        BlendMode::SoftLight => "SOFT_LIGHT",
        BlendMode::HardLight => "HARD_LIGHT",
        BlendMode::Difference => "DIFFERENCE",
        BlendMode::Exclusion => "EXCLUSION",
        BlendMode::Hue => "HUE",
        BlendMode::Saturation => "SATURATION",
        BlendMode::Color => "COLOR",
        BlendMode::Luminosity => "LUMINOSITY",
    }
}

pub(super) fn stroke_align_from_wire(s: Option<&str>) -> StrokeAlign {
    match s {
        Some("INSIDE") => StrokeAlign::Inside,
        Some("OUTSIDE") => StrokeAlign::Outside,
        _ => StrokeAlign::Center,
    }
}

pub(super) fn stroke_align_to_wire(a: StrokeAlign) -> &'static str {
    match a {
        StrokeAlign::Inside => "INSIDE",
        StrokeAlign::Center => "CENTER",
        StrokeAlign::Outside => "OUTSIDE",
    }
}

pub(super) fn stroke_cap_from_wire(s: Option<&str>) -> StrokeCap {
    match s {
        Some("ROUND") => StrokeCap::Round,
        Some("SQUARE") => StrokeCap::Square,
        Some("ARROW_LINES") => StrokeCap::LineArrow,
        Some("ARROW_EQUILATERAL") => StrokeCap::TriangleArrow,
        _ => StrokeCap::None,
    }
}

pub(super) fn stroke_cap_to_wire(c: StrokeCap) -> &'static str {
    match c {
        StrokeCap::None => "NONE",
        StrokeCap::Round => "ROUND",
        StrokeCap::Square => "SQUARE",
        StrokeCap::LineArrow => "ARROW_LINES",
        StrokeCap::TriangleArrow => "ARROW_EQUILATERAL",
    }
}

pub(super) fn stroke_join_from_wire(s: Option<&str>) -> StrokeJoin {
    match s {
        Some("BEVEL") => StrokeJoin::Bevel,
        Some("ROUND") => StrokeJoin::Round,
        _ => StrokeJoin::Miter,
    }
}

pub(super) fn stroke_join_to_wire(j: StrokeJoin) -> &'static str {
    match j {
        StrokeJoin::Miter => "MITER",
        StrokeJoin::Bevel => "BEVEL",
        StrokeJoin::Round => "ROUND",
    }
}

pub(super) fn hex_or_utf8_bytes(s: &str) -> Vec<u8> {
    if let Ok(decoded) = hex::decode(s)
        && !decoded.is_empty()
    {
        return decoded;
    }
    s.as_bytes().to_vec()
}

pub(super) fn guid_from_json(val: &serde_json::Value) -> Option<WireGuid> {
    let s = val
        .get("sessionID")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    let l = val
        .get("localID")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    Some(WireGuid::new(s, l))
}

pub(super) fn find_canvas_entry_name(entries: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    if entries.contains_key("canvas.fig") {
        return Some("canvas.fig".to_owned());
    }
    if entries.contains_key("canvas") {
        return Some("canvas".to_owned());
    }
    entries
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            !lower.ends_with(".png")
                && !lower.ends_with(".jpg")
                && !lower.ends_with(".jpeg")
                && !lower.ends_with(".webp")
                && !lower.ends_with(".json")
                && !lower.starts_with("images/")
                && !lower.starts_with("videos/")
        })
        .max_by_key(|(_, data)| data.len())
        .map(|(name, _)| name.clone())
}

pub(super) fn should_omit_default(
    preserved: Option<&PreservedFigData>,
    guid: WireGuid,
    invalidated: bool,
    field: &str,
) -> bool {
    if invalidated {
        return false;
    }
    preserved
        .and_then(|p| p.node_field_presence.get(&guid))
        .is_some_and(|mask| mask.omitted_fields.contains(field))
}

pub(super) fn disambiguate_source_id(
    base: &SourceId,
    guid: WireGuid,
    used_source_ids: &BTreeSet<SourceId>,
    used_node_ids: &BTreeSet<NodeId>,
) -> SourceId {
    let stem = format!("{}-g{}-{}", base.as_str(), guid.session_id, guid.local_id);
    let mut candidate = SourceId::new_unchecked(stem.clone());
    let mut suffix = 2_u32;
    while used_source_ids.contains(&candidate)
        || used_node_ids.contains(&NodeId::from(candidate.clone()))
    {
        candidate = SourceId::new_unchecked(format!("{stem}-{suffix}"));
        suffix = suffix.saturating_add(1);
    }
    candidate
}

pub(super) fn plugin_data_from_nc(nc: &KiwiValue) -> Vec<PluginDataRecord> {
    let mut plugins = Vec::new();
    if let Some(items) = nc.field("pluginData").and_then(KiwiValue::as_array) {
        for item in items {
            let plugin_id = item
                .field("pluginID")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            let key = item
                .field("key")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            let value = item
                .field("value")
                .and_then(KiwiValue::as_str)
                .unwrap_or("")
                .to_owned();
            plugins.push(PluginDataRecord {
                plugin_id,
                key,
                value,
            });
        }
    }
    plugins
}

pub(super) fn extract_plugin_and_shared_data(
    nc: &KiwiValue,
) -> (
    Vec<PluginDataRecord>,
    BTreeMap<String, BTreeMap<String, String>>,
) {
    let plugins = plugin_data_from_nc(nc);
    let mut shared: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    if let Some(spd) = nc.field("sharedPluginData") {
        if let Some(items) = spd.as_array() {
            for item in items {
                let ns = item
                    .field("namespace")
                    .or_else(|| item.field("pluginID"))
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let key = item
                    .field("key")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let value = item
                    .field("value")
                    .and_then(KiwiValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !ns.is_empty() {
                    shared.entry(ns).or_default().insert(key, value);
                }
            }
        } else if let Some(obj) = spd.as_object() {
            if let Some(entries) = obj.get("entries").and_then(KiwiValue::as_array) {
                for item in entries {
                    let ns = item
                        .field("namespace")
                        .or_else(|| item.field("pluginID"))
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let key = item
                        .field("key")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let value = item
                        .field("value")
                        .and_then(KiwiValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if !ns.is_empty() {
                        shared.entry(ns).or_default().insert(key, value);
                    }
                }
            } else {
                for (ns, kv_val) in obj {
                    if let Some(kv_map) = kv_val.as_object() {
                        let ns_entry = shared.entry(ns.clone()).or_default();
                        for (k, v) in kv_map {
                            if let Some(s) = v.as_str() {
                                ns_entry.insert(k.clone(), s.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }

    (plugins, shared)
}

pub(super) fn plugin_data_to_kiwi(records: &[PluginDataRecord]) -> KiwiValue {
    let items = records
        .iter()
        .map(|r| {
            let mut m = BTreeMap::new();
            m.insert(
                "pluginID".to_owned(),
                KiwiValue::String(r.plugin_id.clone()),
            );
            m.insert("key".to_owned(), KiwiValue::String(r.key.clone()));
            m.insert("value".to_owned(), KiwiValue::String(r.value.clone()));
            KiwiValue::Object(m)
        })
        .collect();
    KiwiValue::Array(items)
}

pub(super) fn shared_plugin_data_entries_to_kiwi(
    shared: &BTreeMap<String, BTreeMap<String, String>>,
    ns_field_name: &str,
) -> Vec<KiwiValue> {
    let mut items = Vec::new();
    for (ns, kv) in shared {
        for (k, v) in kv {
            let mut m = BTreeMap::new();
            m.insert(ns_field_name.to_owned(), KiwiValue::String(ns.clone()));
            m.insert("key".to_owned(), KiwiValue::String(k.clone()));
            m.insert("value".to_owned(), KiwiValue::String(v.clone()));
            items.push(KiwiValue::Object(m));
        }
    }
    items
}

pub(super) fn shared_plugin_data_for_schema(
    shared: &BTreeMap<String, BTreeMap<String, String>>,
    schema: &KiwiSchema,
) -> Option<KiwiValue> {
    let field = schema.field_of("NodeChange", "sharedPluginData")?;
    let KiwiFieldType::Named(target_name) = field.field_type.as_ref()? else {
        return None;
    };
    let target_def = schema.definition(target_name).ok()?;
    if field.is_array {
        let ns_field = if target_def.fields_by_name.contains_key("namespace") {
            "namespace"
        } else if target_def.fields_by_name.contains_key("pluginID") {
            "pluginID"
        } else {
            return None;
        };
        if !target_def.fields_by_name.contains_key("key")
            || !target_def.fields_by_name.contains_key("value")
        {
            return None;
        }
        return Some(KiwiValue::Array(shared_plugin_data_entries_to_kiwi(
            shared, ns_field,
        )));
    }
    if let Some(&entries_idx) = target_def.fields_by_name.get("entries") {
        let entries_field = &target_def.fields[entries_idx];
        if entries_field.is_array
            && let Some(KiwiFieldType::Named(elem_name)) = entries_field.field_type.as_ref()
            && let Ok(elem_def) = schema.definition(elem_name)
        {
            let ns_field = if elem_def.fields_by_name.contains_key("namespace") {
                "namespace"
            } else if elem_def.fields_by_name.contains_key("pluginID") {
                "pluginID"
            } else {
                return None;
            };
            if elem_def.fields_by_name.contains_key("key")
                && elem_def.fields_by_name.contains_key("value")
            {
                let mut wrapper = BTreeMap::new();
                wrapper.insert(
                    "entries".to_owned(),
                    KiwiValue::Array(shared_plugin_data_entries_to_kiwi(shared, ns_field)),
                );
                return Some(KiwiValue::Object(wrapper));
            }
        }
    }
    None
}

pub(super) fn emit_plugin_and_shared_data(
    nc: &mut BTreeMap<String, KiwiValue>,
    mut plugins: Vec<PluginDataRecord>,
    shared: Option<&BTreeMap<String, BTreeMap<String, String>>>,
    schema: &KiwiSchema,
) {
    if let Some(shared_map) = shared
        && !shared_map.is_empty()
    {
        if let Some(val) = shared_plugin_data_for_schema(shared_map, schema) {
            nc.insert("sharedPluginData".to_owned(), val);
        } else {
            for (ns, kv) in shared_map {
                let encoded_id = format!("{SHARED_PLUGIN_DATA_PREFIX}{ns}");
                for (k, v) in kv {
                    if !plugins
                        .iter()
                        .any(|r| r.plugin_id == encoded_id && r.key == *k)
                    {
                        plugins.push(PluginDataRecord {
                            plugin_id: encoded_id.clone(),
                            key: k.clone(),
                            value: v.clone(),
                        });
                    }
                }
            }
        }
    }
    if !plugins.is_empty() {
        nc.insert("pluginData".to_owned(), plugin_data_to_kiwi(&plugins));
    }
}

pub(super) fn read_akort_plugin<'a>(records: &'a [PluginDataRecord], key: &str) -> Option<&'a str> {
    records
        .iter()
        .find(|r| r.plugin_id == AKORT_PLUGIN_ID && r.key == key)
        .map(|r| r.value.as_str())
}

pub(super) fn upsert_akort_plugin(records: &mut Vec<PluginDataRecord>, key: &str, value: String) {
    if let Some(existing) = records
        .iter_mut()
        .find(|r| r.plugin_id == AKORT_PLUGIN_ID && r.key == key)
    {
        existing.value = value;
    } else {
        records.push(PluginDataRecord {
            plugin_id: AKORT_PLUGIN_ID.to_owned(),
            key: key.to_owned(),
            value,
        });
    }
}

pub(super) fn export_node_base_props(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    guid: WireGuid,
    is_invalidated: bool,
    preserved: Option<&PreservedFigData>,
) {
    let wire_type = match node.kind {
        NodeKind::Document => "DOCUMENT",
        NodeKind::Canvas => "CANVAS",
        NodeKind::Section => "SECTION",
        NodeKind::Frame | NodeKind::Group | NodeKind::ComponentSet => "FRAME",
        NodeKind::Rectangle | NodeKind::Image => "RECTANGLE",
        NodeKind::RoundedRectangle => "ROUNDED_RECTANGLE",
        NodeKind::Ellipse => "ELLIPSE",
        NodeKind::Line => "LINE",
        NodeKind::Polygon => "REGULAR_POLYGON",
        NodeKind::Star => "STAR",
        NodeKind::Vector | NodeKind::Icon => "VECTOR",
        NodeKind::BooleanOperation => "BOOLEAN_OPERATION",
        NodeKind::Text => "TEXT",
        NodeKind::TextPath => "TEXT_PATH",
        NodeKind::Component => "SYMBOL",
        NodeKind::Instance => "INSTANCE",
    };
    nc.insert("type".to_owned(), KiwiValue::enum_named(wire_type));
    if node.kind == NodeKind::Group {
        nc.insert("resizeToFit".to_owned(), KiwiValue::Bool(true));
    }
    if node.kind == NodeKind::ComponentSet {
        nc.insert("isStateGroup".to_owned(), KiwiValue::Bool(true));
    }

    nc.insert("name".to_owned(), KiwiValue::String(node.name.clone()));
    if !node.visible || !should_omit_default(preserved, guid, is_invalidated, "visible") {
        nc.insert("visible".to_owned(), KiwiValue::Bool(node.visible));
    }
    if node.locked
        || (!is_invalidated
            && preserved
                .and_then(|p| p.node_field_presence.get(&guid))
                .is_some_and(|m| m.present_fields.contains("locked")))
    {
        nc.insert("locked".to_owned(), KiwiValue::Bool(node.locked));
    }
    if (node.opacity - 1.0).abs() > 1e-6
        || !should_omit_default(preserved, guid, is_invalidated, "opacity")
    {
        nc.insert("opacity".to_owned(), KiwiValue::Float(node.opacity));
    }
    if node.blend_mode != BlendMode::PassThrough
        || (!is_invalidated
            && preserved
                .and_then(|p| p.node_field_presence.get(&guid))
                .is_some_and(|m| m.present_fields.contains("blendMode")))
    {
        nc.insert(
            "blendMode".to_owned(),
            KiwiValue::enum_named(blend_mode_to_wire(node.blend_mode)),
        );
    }

    if node.kind != NodeKind::Vector {
        let disabled = !node.clips_content;
        if !disabled || !should_omit_default(preserved, guid, is_invalidated, "frameMaskDisabled") {
            nc.insert("frameMaskDisabled".to_owned(), KiwiValue::Bool(disabled));
        }
    }
    if node.is_mask {
        nc.insert("mask".to_owned(), KiwiValue::Bool(true));
        let mtype = match node.mask_kind.unwrap_or(MaskKind::Alpha) {
            MaskKind::Alpha => "ALPHA",
            MaskKind::Vector => "OUTLINE",
            MaskKind::Luminance => "LUMINANCE",
        };
        nc.insert("maskType".to_owned(), KiwiValue::enum_named(mtype));
    }

    let r = node.corner_radii;
    let any_r =
        r.top_left > 0.0 || r.top_right > 0.0 || r.bottom_right > 0.0 || r.bottom_left > 0.0;
    if any_r {
        let uniform = (r.top_left - r.top_right).abs() < 1e-5
            && (r.top_left - r.bottom_right).abs() < 1e-5
            && (r.top_left - r.bottom_left).abs() < 1e-5;
        nc.insert("cornerRadius".to_owned(), KiwiValue::Float(r.top_left));
        if !uniform {
            nc.insert(
                "rectangleCornerRadiiIndependent".to_owned(),
                KiwiValue::Bool(true),
            );
            nc.insert(
                "rectangleTopLeftCornerRadius".to_owned(),
                KiwiValue::Float(r.top_left),
            );
            nc.insert(
                "rectangleTopRightCornerRadius".to_owned(),
                KiwiValue::Float(r.top_right),
            );
            nc.insert(
                "rectangleBottomRightCornerRadius".to_owned(),
                KiwiValue::Float(r.bottom_right),
            );
            nc.insert(
                "rectangleBottomLeftCornerRadius".to_owned(),
                KiwiValue::Float(r.bottom_left),
            );
        }
    }
    if node.corner_smoothing > 0.0 {
        nc.insert(
            "cornerSmoothing".to_owned(),
            KiwiValue::Float(node.corner_smoothing),
        );
    }
}

pub(super) fn export_node_plugins(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    guid: WireGuid,
    preserved: Option<&PreservedFigData>,
    sha256_to_wire: &BTreeMap<String, String>,
    schema: &KiwiSchema,
) {
    // Preserve all foreign plugin entries verbatim even across edits and invalidations.
    let mut plugins = preserved
        .and_then(|p| p.plugin_data.get(&guid))
        .cloned()
        .unwrap_or_default();
    plugins.retain(|r| r.plugin_id != AKORT_PLUGIN_ID);
    if let Some(sid) = &node.source_id {
        upsert_akort_plugin(&mut plugins, AKORT_SEMANTIC_ID_KEY, sid.as_str().to_owned());
    }
    if node.kind == NodeKind::Icon {
        upsert_akort_plugin(&mut plugins, AKORT_NODE_KIND_KEY, "icon".to_owned());
    } else if node.kind == NodeKind::Image {
        upsert_akort_plugin(&mut plugins, AKORT_NODE_KIND_KEY, "image".to_owned());
    }
    if let Some(icon) = &node.icon_name {
        upsert_akort_plugin(&mut plugins, AKORT_ICON_NAME_KEY, icon.clone());
    }
    if let Some(img) = &node.image_asset {
        upsert_akort_plugin(
            &mut plugins,
            AKORT_IMAGE_ASSET_KEY,
            resolve_export_image_wire_key(img, sha256_to_wire),
        );
    }
    if let Some(slot) = &node.slot_name {
        upsert_akort_plugin(&mut plugins, AKORT_SLOT_NAME_KEY, slot.clone());
    }
    if !node.instance_overrides.is_empty()
        && let Ok(ov_json) = serde_json::to_string(&node.instance_overrides)
    {
        upsert_akort_plugin(&mut plugins, AKORT_OVERRIDES_KEY, ov_json);
    }
    if node.flip_x && node.flip_y {
        upsert_akort_plugin(&mut plugins, AKORT_FLIP_KEY, "xy".to_owned());
    }
    emit_plugin_and_shared_data(
        nc,
        plugins,
        preserved.and_then(|p| p.shared_plugin_data.get(&guid)),
        schema,
    );
}
