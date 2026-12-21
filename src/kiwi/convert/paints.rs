use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, Effect, EffectKind, GradientStop, ImageFilters, ImageScaleMode, NodeKind,
    NodeRecord, Paint, PaintKind, PreservedFigData, PropertyValue, StrokeCap, Transform2D,
    UnknownEffectRaw, UnknownPaintRaw, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema, decode_message, default_fig_schema,
    encode_message, json_to_kiwi, json_to_kiwi_for_type, kiwi_to_property,
    property_to_kiwi_for_type,
};

use super::PAINT_FILTER_CONTRAST_SCALE;
use super::blob_table::primary_raw_nc;
use super::utf::{
    blend_mode_from_wire, blend_mode_to_wire, color_from_kiwi, color_to_kiwi, guid_from_json,
    hex_or_utf8_bytes, matrix_from_kiwi, matrix_to_kiwi, should_omit_default, stroke_align_to_wire,
    stroke_cap_to_wire, stroke_join_to_wire, vector_from_kiwi, vector_to_kiwi,
};
use super::variables::{extract_alias_guid, make_variable_alias_data};

pub(super) fn resolve_imported_image_hash(
    wire_hex: &str,
    wire_to_sha256: &BTreeMap<String, String>,
) -> String {
    let lower = wire_hex.to_ascii_lowercase();
    wire_to_sha256.get(&lower).cloned().unwrap_or(lower)
}

pub(super) fn resolve_export_image_wire_key(
    asset_hash: &str,
    sha256_to_wire: &BTreeMap<String, String>,
) -> String {
    let key = crate::assets::normalize_asset_hash(asset_hash)
        .unwrap_or_else(|| asset_hash.to_ascii_lowercase());
    sha256_to_wire.get(&key).cloned().unwrap_or(key)
}

fn encode_unknown_paint_raw(schema: &KiwiSchema, p: &KiwiValue) -> UnknownPaintRaw {
    match encode_message(schema, "Paint", p) {
        Ok(kiwi_bytes) => UnknownPaintRaw::from_kiwi_bytes(kiwi_bytes),
        Err(_) => UnknownPaintRaw::from_metadata(kiwi_to_property(p)),
    }
}

fn encode_unknown_effect_raw(schema: &KiwiSchema, e: &KiwiValue) -> UnknownEffectRaw {
    match encode_message(schema, "Effect", e) {
        Ok(kiwi_bytes) => UnknownEffectRaw::from_kiwi_bytes(kiwi_bytes),
        Err(_) => UnknownEffectRaw::from_metadata(kiwi_to_property(e)),
    }
}

fn decode_unknown_raw(
    schema: &KiwiSchema,
    type_name: &str,
    kiwi_bytes: &[u8],
    metadata: Option<&PropertyValue>,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    let from_meta = |meta: &PropertyValue| match property_to_kiwi_for_type(
        schema,
        &KiwiFieldType::Named(type_name.to_owned()),
        meta,
        0,
    ) {
        Ok(KiwiValue::Object(m)) => Ok(Some(m)),
        Ok(other) => Err(DesignError::Codec(format!(
            "invalid {type_name} metadata: expected object, got {other:?}"
        ))),
        Err(err) => Err(DesignError::Codec(format!(
            "invalid {type_name} metadata: {err}"
        ))),
    };
    if !kiwi_bytes.is_empty() {
        return match decode_message(schema, type_name, kiwi_bytes) {
            Ok(KiwiValue::Object(m)) => Ok(Some(m)),
            Ok(other) => Err(DesignError::Codec(format!(
                "invalid {type_name} kiwi_bytes: expected object, got {other:?}"
            ))),
            Err(decode_err) => {
                if let Some(meta) = metadata
                    && let Ok(Some(m)) = from_meta(meta)
                {
                    return Ok(Some(m));
                }
                Err(DesignError::Codec(format!(
                    "invalid {type_name} kiwi_bytes: {decode_err}"
                )))
            }
        };
    }
    match metadata {
        Some(meta) => from_meta(meta),
        None => Ok(None),
    }
}

fn decode_unknown_paint_raw(
    schema: &KiwiSchema,
    raw: &UnknownPaintRaw,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    decode_unknown_raw(schema, "Paint", &raw.kiwi_bytes, raw.metadata.as_ref())
}

fn decode_unknown_effect_raw(
    schema: &KiwiSchema,
    raw: &UnknownEffectRaw,
) -> DesignResult<Option<BTreeMap<String, KiwiValue>>> {
    decode_unknown_raw(schema, "Effect", &raw.kiwi_bytes, raw.metadata.as_ref())
}

fn unknown_kind_enum(schema: &KiwiSchema, enum_name: &str, kind: &str) -> KiwiValue {
    if schema.enum_value(enum_name, kind).is_some() {
        KiwiValue::enum_named(kind)
    } else if let Some(num) = kind
        .strip_prefix("UNKNOWN_")
        .and_then(|s| s.parse::<u32>().ok())
    {
        KiwiValue::Enum(kind.to_owned(), num)
    } else {
        KiwiValue::enum_named("CUSTOM")
    }
}

pub(super) fn paint_from_kiwi(
    p: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> Paint {
    let visible = p
        .field("visible")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(true);
    let opacity = p
        .field("opacity")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0);
    let blend_mode = p
        .field("blendMode")
        .and_then(KiwiValue::as_str)
        .map_or(BlendMode::Normal, blend_mode_from_wire);
    let paint_type = p
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("SOLID");

    let parse_stops = || -> Vec<GradientStop> {
        if let Some(stops_var) = p.field("stopsVar").and_then(KiwiValue::as_array)
            && !stops_var.is_empty()
        {
            return stops_var
                .iter()
                .map(|sv| {
                    let color = sv
                        .field("color")
                        .and_then(color_from_kiwi)
                        .unwrap_or_default();
                    let position = sv
                        .field("position")
                        .and_then(KiwiValue::as_f32)
                        .unwrap_or(0.0);
                    let token_ref = sv.field("colorVar").and_then(extract_alias_guid).map(|g| {
                        var_guid_to_token
                            .get(&g)
                            .cloned()
                            .unwrap_or_else(|| g.to_string())
                    });
                    GradientStop {
                        position,
                        color,
                        token_ref,
                    }
                })
                .collect();
        }
        p.field("stops")
            .and_then(KiwiValue::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|s| GradientStop {
                        position: s
                            .field("position")
                            .and_then(KiwiValue::as_f32)
                            .unwrap_or(0.0),
                        color: s
                            .field("color")
                            .and_then(color_from_kiwi)
                            .unwrap_or_default(),
                        token_ref: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    let kind = match paint_type {
        "SOLID" => {
            let color = p
                .field("color")
                .and_then(color_from_kiwi)
                .unwrap_or_default();
            let token_ref = p.field("colorVar").and_then(extract_alias_guid).map(|g| {
                var_guid_to_token
                    .get(&g)
                    .cloned()
                    .unwrap_or_else(|| g.to_string())
            });
            PaintKind::Solid { color, token_ref }
        }
        "GRADIENT_LINEAR" => PaintKind::GradientLinear {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_RADIAL" => PaintKind::GradientRadial {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_ANGULAR" => PaintKind::GradientAngular {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "GRADIENT_DIAMOND" => PaintKind::GradientDiamond {
            stops: parse_stops(),
            transform: p
                .field("transform")
                .and_then(matrix_from_kiwi)
                .unwrap_or_default(),
        },
        "IMAGE" => {
            let asset_hash = p
                .field("image")
                .and_then(|img| img.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(|b| resolve_imported_image_hash(&hex::encode(b), wire_to_sha256))
                .unwrap_or_default();
            let scale_mode = match p.field("imageScaleMode").and_then(KiwiValue::as_str) {
                Some("FIT") => ImageScaleMode::Fit,
                Some("STRETCH") => ImageScaleMode::Crop,
                Some("TILE") => ImageScaleMode::Tile,
                _ => ImageScaleMode::Fill,
            };
            let image_transform = p.field("transform").and_then(matrix_from_kiwi);
            let scaling_factor = p
                .field("scale")
                .and_then(KiwiValue::as_f32)
                .filter(|v| v.is_finite() && *v != 0.0)
                .unwrap_or(1.0);
            let filters = p.field("paintFilter").map(|pf| ImageFilters {
                exposure: pf
                    .field("exposure")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                contrast: pf
                    .field("contrast")
                    .and_then(KiwiValue::as_f32)
                    .map_or(0.0, |v| v / PAINT_FILTER_CONTRAST_SCALE),
                saturation: pf
                    .field("vibrance")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                temperature: pf
                    .field("temperature")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                tint: pf.field("tint").and_then(KiwiValue::as_f32).unwrap_or(0.0),
                highlights: pf
                    .field("highlights")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
                shadows: pf
                    .field("shadows")
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(0.0),
            });
            PaintKind::Image {
                asset_hash,
                scale_mode,
                image_transform,
                scaling_factor,
                filters,
            }
        }
        "VIDEO" => {
            let video_hash = p
                .field("video")
                .and_then(|v| v.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(hex::encode)
                .unwrap_or_default();
            let poster_hash = p
                .field("image")
                .and_then(|v| v.field("hash"))
                .and_then(KiwiValue::as_bytes)
                .map(|b| resolve_imported_image_hash(&hex::encode(b), wire_to_sha256));
            PaintKind::Video {
                video_hash,
                poster_hash,
            }
        }
        "PATTERN" => PaintKind::Pattern {
            raw: encode_unknown_paint_raw(schema, p),
        },
        other => PaintKind::Custom {
            kind: other.to_owned(),
            raw: encode_unknown_paint_raw(schema, p),
        },
    };

    Paint {
        visible,
        opacity,
        blend_mode,
        kind,
    }
}

pub(super) fn paint_to_kiwi(
    paint: &Paint,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
) -> DesignResult<KiwiValue> {
    let mut map = BTreeMap::new();
    map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
    map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
    map.insert(
        "blendMode".to_owned(),
        KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
    );

    let emit_gradient = |map: &mut BTreeMap<String, KiwiValue>,
                         type_name: &str,
                         stops: &[GradientStop],
                         transform: Transform2D| {
        map.insert("type".to_owned(), KiwiValue::enum_named(type_name));
        let stop_vals: Vec<KiwiValue> = stops
            .iter()
            .map(|s| {
                let mut sm = BTreeMap::new();
                sm.insert("color".to_owned(), color_to_kiwi(s.color));
                sm.insert("position".to_owned(), KiwiValue::Float(s.position));
                KiwiValue::Object(sm)
            })
            .collect();
        map.insert("stops".to_owned(), KiwiValue::Array(stop_vals));
        if stops.iter().any(|s| s.token_ref.is_some()) {
            let stop_var_vals: Vec<KiwiValue> = stops
                .iter()
                .map(|s| {
                    let mut svm = BTreeMap::new();
                    svm.insert("color".to_owned(), color_to_kiwi(s.color));
                    svm.insert("position".to_owned(), KiwiValue::Float(s.position));
                    if let Some(tok) = &s.token_ref
                        && let Some((vg, _)) = resolve_var_guid(tok)
                    {
                        svm.insert("colorVar".to_owned(), make_variable_alias_data(vg, "COLOR"));
                    }
                    KiwiValue::Object(svm)
                })
                .collect();
            map.insert("stopsVar".to_owned(), KiwiValue::Array(stop_var_vals));
        }
        map.insert("transform".to_owned(), matrix_to_kiwi(transform));
    };

    match &paint.kind {
        PaintKind::Solid { color, token_ref } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("SOLID"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            if let Some(tok) = token_ref
                && let Some((vg, _)) = resolve_var_guid(tok)
            {
                map.insert("colorVar".to_owned(), make_variable_alias_data(vg, "COLOR"));
            }
        }
        PaintKind::GradientLinear { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_LINEAR", stops, *transform);
        }
        PaintKind::GradientRadial { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_RADIAL", stops, *transform);
        }
        PaintKind::GradientAngular { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_ANGULAR", stops, *transform);
        }
        PaintKind::GradientDiamond { stops, transform } => {
            emit_gradient(&mut map, "GRADIENT_DIAMOND", stops, *transform);
        }
        PaintKind::Image {
            asset_hash,
            scale_mode,
            image_transform,
            scaling_factor,
            filters,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("IMAGE"));
            let wire_key = resolve_export_image_wire_key(asset_hash, sha256_to_wire);
            let mut img = BTreeMap::new();
            img.insert(
                "hash".to_owned(),
                KiwiValue::Bytes(hex_or_utf8_bytes(&wire_key)),
            );
            map.insert("image".to_owned(), KiwiValue::Object(img));
            let mode_str = match scale_mode {
                ImageScaleMode::Fill => "FILL",
                ImageScaleMode::Fit => "FIT",
                ImageScaleMode::Crop => "STRETCH",
                ImageScaleMode::Tile => "TILE",
            };
            map.insert("imageScaleMode".to_owned(), KiwiValue::enum_named(mode_str));
            if let Some(t) = image_transform {
                map.insert("transform".to_owned(), matrix_to_kiwi(*t));
            }
            if (*scaling_factor - 1.0).abs() > 1e-6 {
                map.insert("scale".to_owned(), KiwiValue::Float(*scaling_factor));
            }
            if let Some(f) = filters {
                let mut pf = BTreeMap::new();
                if f.exposure != 0.0 {
                    pf.insert("exposure".to_owned(), KiwiValue::Float(f.exposure));
                }
                if f.contrast != 0.0 {
                    pf.insert(
                        "contrast".to_owned(),
                        KiwiValue::Float(f.contrast * PAINT_FILTER_CONTRAST_SCALE),
                    );
                }
                if f.saturation != 0.0 {
                    pf.insert("vibrance".to_owned(), KiwiValue::Float(f.saturation));
                }
                if f.temperature != 0.0 {
                    pf.insert("temperature".to_owned(), KiwiValue::Float(f.temperature));
                }
                if f.tint != 0.0 {
                    pf.insert("tint".to_owned(), KiwiValue::Float(f.tint));
                }
                if f.highlights != 0.0 {
                    pf.insert("highlights".to_owned(), KiwiValue::Float(f.highlights));
                }
                if f.shadows != 0.0 {
                    pf.insert("shadows".to_owned(), KiwiValue::Float(f.shadows));
                }
                if !pf.is_empty() {
                    map.insert("paintFilter".to_owned(), KiwiValue::Object(pf));
                }
            }
        }
        PaintKind::Video {
            video_hash,
            poster_hash,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("VIDEO"));
            let mut vid = BTreeMap::new();
            vid.insert(
                "hash".to_owned(),
                KiwiValue::Bytes(hex_or_utf8_bytes(video_hash)),
            );
            map.insert("video".to_owned(), KiwiValue::Object(vid));
            if let Some(poster) = poster_hash {
                let wire_poster = resolve_export_image_wire_key(poster, sha256_to_wire);
                let mut img = BTreeMap::new();
                img.insert(
                    "hash".to_owned(),
                    KiwiValue::Bytes(hex_or_utf8_bytes(&wire_poster)),
                );
                map.insert("image".to_owned(), KiwiValue::Object(img));
            }
        }
        PaintKind::Pattern { raw } => {
            if let Some(raw_map) = decode_unknown_paint_raw(schema, raw)? {
                map.extend(raw_map);
            }
            map.insert("type".to_owned(), KiwiValue::enum_named("PATTERN"));
            map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
            map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
            );
        }
        PaintKind::Custom { kind, raw } => {
            if let Some(raw_map) = decode_unknown_paint_raw(schema, raw)? {
                map.extend(raw_map);
            }
            if !map.contains_key("type") {
                map.insert(
                    "type".to_owned(),
                    unknown_kind_enum(schema, "PaintType", kind),
                );
            }
            map.insert("opacity".to_owned(), KiwiValue::Float(paint.opacity));
            map.insert("visible".to_owned(), KiwiValue::Bool(paint.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(paint.blend_mode)),
            );
        }
    }

    Ok(KiwiValue::Object(map))
}

pub(super) fn effect_from_kiwi(e: &KiwiValue, schema: &KiwiSchema) -> Effect {
    let visible = e
        .field("visible")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(true);
    let blend_mode = e
        .field("blendMode")
        .and_then(KiwiValue::as_str)
        .map_or(BlendMode::Normal, blend_mode_from_wire);
    let etype = e
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("DROP_SHADOW");
    let radius = e.field("radius").and_then(KiwiValue::as_f32).unwrap_or(0.0);

    let kind = match etype {
        "DROP_SHADOW" => {
            let (offset_x, offset_y) = e
                .field("offset")
                .and_then(vector_from_kiwi)
                .unwrap_or((0.0, 0.0));
            EffectKind::DropShadow {
                color: e
                    .field("color")
                    .and_then(color_from_kiwi)
                    .unwrap_or_default(),
                offset_x,
                offset_y,
                radius,
                spread: e.field("spread").and_then(KiwiValue::as_f32).unwrap_or(0.0),
                show_shadow_behind_node: e
                    .field("showShadowBehindNode")
                    .and_then(KiwiValue::as_bool)
                    .unwrap_or(true),
            }
        }
        "INNER_SHADOW" => {
            let (offset_x, offset_y) = e
                .field("offset")
                .and_then(vector_from_kiwi)
                .unwrap_or((0.0, 0.0));
            EffectKind::InnerShadow {
                color: e
                    .field("color")
                    .and_then(color_from_kiwi)
                    .unwrap_or_default(),
                offset_x,
                offset_y,
                radius,
                spread: e.field("spread").and_then(KiwiValue::as_f32).unwrap_or(0.0),
            }
        }
        "FOREGROUND_BLUR" | "LAYER_BLUR" => EffectKind::LayerBlur { radius },
        "BACKGROUND_BLUR" => EffectKind::BackgroundBlur { radius },
        other => EffectKind::Exotic {
            kind: other.to_owned(),
            raw: encode_unknown_effect_raw(schema, e),
        },
    };

    Effect {
        visible,
        blend_mode,
        kind,
    }
}

pub(super) fn effect_to_kiwi(effect: &Effect, schema: &KiwiSchema) -> DesignResult<KiwiValue> {
    let mut map = BTreeMap::new();
    map.insert("visible".to_owned(), KiwiValue::Bool(effect.visible));
    map.insert(
        "blendMode".to_owned(),
        KiwiValue::enum_named(blend_mode_to_wire(effect.blend_mode)),
    );
    match &effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("DROP_SHADOW"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            map.insert("offset".to_owned(), vector_to_kiwi(*offset_x, *offset_y));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
            map.insert("spread".to_owned(), KiwiValue::Float(*spread));
            map.insert(
                "showShadowBehindNode".to_owned(),
                KiwiValue::Bool(*show_shadow_behind_node),
            );
        }
        EffectKind::InnerShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
        } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("INNER_SHADOW"));
            map.insert("color".to_owned(), color_to_kiwi(*color));
            map.insert("offset".to_owned(), vector_to_kiwi(*offset_x, *offset_y));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
            map.insert("spread".to_owned(), KiwiValue::Float(*spread));
        }
        EffectKind::LayerBlur { radius } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("FOREGROUND_BLUR"));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
        }
        EffectKind::BackgroundBlur { radius } => {
            map.insert("type".to_owned(), KiwiValue::enum_named("BACKGROUND_BLUR"));
            map.insert("radius".to_owned(), KiwiValue::Float(*radius));
        }
        EffectKind::Exotic { kind, raw } => {
            if let Some(raw_map) = decode_unknown_effect_raw(schema, raw)? {
                map.extend(raw_map);
            }
            if !map.contains_key("type") {
                map.insert(
                    "type".to_owned(),
                    unknown_kind_enum(schema, "EffectType", kind),
                );
            }
            map.insert("visible".to_owned(), KiwiValue::Bool(effect.visible));
            map.insert(
                "blendMode".to_owned(),
                KiwiValue::enum_named(blend_mode_to_wire(effect.blend_mode)),
            );
        }
    }
    Ok(KiwiValue::Object(map))
}

pub(crate) struct RawStylePaintDecoder<'a> {
    preserved: &'a PreservedFigData,
    schema: Cow<'static, KiwiSchema>,
    var_guid_to_token: BTreeMap<WireGuid, String>,
}

impl<'a> RawStylePaintDecoder<'a> {
    pub(crate) fn new(preserved: &'a PreservedFigData) -> Self {
        let mut col_guid_to_name: BTreeMap<WireGuid, String> = BTreeMap::new();
        for (&guid, raw) in &preserved.raw_node_changes {
            let Some(nc) = primary_raw_nc(raw) else {
                continue;
            };
            if nc.get("type").and_then(serde_json::Value::as_str) == Some("VARIABLE_SET") {
                let name = nc
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Variables");
                col_guid_to_name.insert(guid, name.to_owned());
            }
        }
        let mut known_cols: Vec<&str> = preserved
            .resource_guids
            .keys()
            .filter_map(|k| k.strip_prefix("collection:"))
            .collect();
        known_cols.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        known_cols.dedup();

        let mut var_guid_to_token: BTreeMap<WireGuid, String> = BTreeMap::new();
        for (&guid, raw) in &preserved.raw_node_changes {
            let Some(nc) = primary_raw_nc(raw) else {
                continue;
            };
            if nc.get("type").and_then(serde_json::Value::as_str) != Some("VARIABLE") {
                continue;
            }
            let col_guid = nc
                .get("variableSetID")
                .and_then(|vs| vs.get("guid"))
                .and_then(guid_from_json)
                .or_else(|| {
                    nc.get("parentIndex")
                        .and_then(|pi| pi.get("guid"))
                        .and_then(guid_from_json)
                });
            let Some(col_name) = col_guid.and_then(|cg| col_guid_to_name.get(&cg)) else {
                continue;
            };
            let var_name = nc
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("variable");
            var_guid_to_token.insert(guid, format!("{col_name}/{var_name}"));
        }

        for (k, &vg) in &preserved.resource_guids {
            if var_guid_to_token.contains_key(&vg) {
                continue;
            }
            if let Some(rest) = k
                .strip_prefix("variable:")
                .or_else(|| k.strip_prefix("var:"))
            {
                let token = known_cols
                    .iter()
                    .find_map(|col| {
                        rest.strip_prefix(col)
                            .and_then(|tail| tail.strip_prefix(':'))
                            .map(|var| format!("{col}/{var}"))
                    })
                    .unwrap_or_else(|| match rest.split_once(':') {
                        Some((col, name)) => format!("{col}/{name}"),
                        None => rest.to_owned(),
                    });
                var_guid_to_token.insert(vg, token);
            }
        }
        let schema = if !preserved.schema_blob.is_empty() {
            decode_binary_schema(&preserved.schema_blob)
                .map(Cow::Owned)
                .unwrap_or_else(|_| Cow::Borrowed(default_fig_schema()))
        } else {
            Cow::Borrowed(default_fig_schema())
        };
        Self {
            preserved,
            schema,
            var_guid_to_token,
        }
    }

    pub(crate) fn decode_fill_paints(&self, style_name: &str) -> Option<Vec<Paint>> {
        let guid = self
            .preserved
            .resource_guids
            .get(&format!("style:{style_name}"))?;
        let raw_json = self
            .preserved
            .raw_node_changes
            .get(guid)
            .and_then(primary_raw_nc)?;
        let Some(raw_paints) = raw_json.get("fillPaints").filter(|v| !v.is_null()) else {
            return Some(Vec::new());
        };
        let kiwi_paints = json_to_kiwi(raw_paints).ok()?;
        let paints = kiwi_paints
            .as_array()?
            .iter()
            .map(|p| {
                paint_from_kiwi(
                    p,
                    &self.schema,
                    &self.var_guid_to_token,
                    &self.preserved.asset_wire_to_sha256,
                )
            })
            .collect();
        Some(paints)
    }
}

pub(super) fn remap_raw_paint_image_hash(
    paint: &mut KiwiValue,
    sha256_to_wire: &BTreeMap<String, String>,
) {
    let KiwiValue::Object(pm) = paint else {
        return;
    };
    let Some(KiwiValue::Object(img)) = pm.get_mut("image") else {
        return;
    };
    let Some(KiwiValue::Bytes(bytes)) = img.get_mut("hash") else {
        return;
    };
    let hex_key = hex::encode(&*bytes);
    if let Some(wire_key) = sha256_to_wire.get(&hex_key) {
        *bytes = hex_or_utf8_bytes(wire_key);
    }
}

pub(super) fn extract_raw_override_non_solid_paints(
    raw_text_data: Option<&serde_json::Value>,
    schema: &KiwiSchema,
    sha256_to_wire: &BTreeMap<String, String>,
) -> BTreeMap<u32, Vec<(bool, KiwiValue)>> {
    let mut out = BTreeMap::new();
    let Some(table) = raw_text_data
        .and_then(|r| r.get("styleOverrideTable"))
        .and_then(serde_json::Value::as_array)
    else {
        return out;
    };
    for entry in table {
        let Some(orig_sid) = entry
            .get("styleID")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let Some(paints_json) = entry
            .get("fillPaints")
            .and_then(serde_json::Value::as_array)
            .filter(|arr| !arr.is_empty())
        else {
            continue;
        };
        let has_non_solid = paints_json
            .iter()
            .any(|p| p.get("type").and_then(serde_json::Value::as_str) != Some("SOLID"));
        if !has_non_solid {
            continue;
        }
        let converted: Vec<(bool, KiwiValue)> = paints_json
            .iter()
            .filter_map(|p_json| {
                let is_solid =
                    p_json.get("type").and_then(serde_json::Value::as_str) == Some("SOLID");
                let mut val = json_to_kiwi_for_type(
                    schema,
                    &KiwiFieldType::Named("Paint".to_owned()),
                    p_json,
                    0,
                )
                .ok()?;
                remap_raw_paint_image_hash(&mut val, sha256_to_wire);
                Some((is_solid, val))
            })
            .collect();
        if !converted.is_empty() {
            out.insert(orig_sid, converted);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_node_fills_strokes_effects(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    guid: WireGuid,
    is_invalidated: bool,
    preserved: Option<&PreservedFigData>,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
) -> DesignResult<()> {
    // Synthesize solid paint for text default_style.color or image_asset when fills is empty.
    let mut effective_fills = node.fills.clone();
    if effective_fills.is_empty()
        && let Some(t) = &node.text
        && let Some(color) = t.default_style.color
    {
        effective_fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color,
                token_ref: t.default_style.color_token.clone(),
            },
        });
    }
    if effective_fills.is_empty()
        && node.kind == NodeKind::Image
        && let Some(asset_hash) = &node.image_asset
    {
        effective_fills.push(Paint {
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
    if !effective_fills.is_empty() {
        let paints: Vec<KiwiValue> = effective_fills
            .iter()
            .map(|p| paint_to_kiwi(p, schema, resolve_var_guid, sha256_to_wire))
            .collect::<DesignResult<_>>()?;
        nc.insert("fillPaints".to_owned(), KiwiValue::Array(paints));
    }

    if !node.strokes.is_empty() {
        let first = &node.strokes[0];
        let spaints: Vec<KiwiValue> = node
            .strokes
            .iter()
            .map(|s| paint_to_kiwi(&s.paint, schema, resolve_var_guid, sha256_to_wire))
            .collect::<DesignResult<_>>()?;
        nc.insert("strokePaints".to_owned(), KiwiValue::Array(spaints));
        nc.insert("strokeWeight".to_owned(), KiwiValue::Float(first.weight));
        nc.insert(
            "strokeAlign".to_owned(),
            KiwiValue::enum_named(stroke_align_to_wire(first.align)),
        );
        if first.cap != StrokeCap::None {
            nc.insert(
                "strokeCap".to_owned(),
                KiwiValue::enum_named(stroke_cap_to_wire(first.cap)),
            );
        }
        nc.insert(
            "strokeJoin".to_owned(),
            KiwiValue::enum_named(stroke_join_to_wire(first.join)),
        );
        if (first.miter_limit - 4.0).abs() > 1e-5 {
            nc.insert("miterLimit".to_owned(), KiwiValue::Float(first.miter_limit));
        }
        if !first.dash_pattern.is_empty() {
            nc.insert(
                "dashPattern".to_owned(),
                KiwiValue::Array(
                    first
                        .dash_pattern
                        .iter()
                        .copied()
                        .map(KiwiValue::Float)
                        .collect(),
                ),
            );
        }
    } else {
        if !should_omit_default(preserved, guid, is_invalidated, "strokeAlign") {
            nc.insert("strokeAlign".to_owned(), KiwiValue::enum_named("INSIDE"));
        }
        if !should_omit_default(preserved, guid, is_invalidated, "strokeJoin") {
            nc.insert("strokeJoin".to_owned(), KiwiValue::enum_named("MITER"));
        }
    }
    if let Some(sw) = node.stroke_weights {
        nc.insert(
            "borderStrokeWeightsIndependent".to_owned(),
            KiwiValue::Bool(true),
        );
        nc.insert("borderTopWeight".to_owned(), KiwiValue::Float(sw.top));
        nc.insert("borderRightWeight".to_owned(), KiwiValue::Float(sw.right));
        nc.insert("borderBottomWeight".to_owned(), KiwiValue::Float(sw.bottom));
        nc.insert("borderLeftWeight".to_owned(), KiwiValue::Float(sw.left));
    }

    if !node.effects.is_empty() {
        let effs: Vec<KiwiValue> = node
            .effects
            .iter()
            .map(|e| effect_to_kiwi(e, schema))
            .collect::<DesignResult<_>>()?;
        nc.insert("effects".to_owned(), KiwiValue::Array(effs));
    }
    Ok(())
}
