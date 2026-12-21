use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    DerivedTextData, LegacyPreservedEnvelope, PreservedFigData, PropertyValue, RawWireField,
    WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH,
    decode_binary_schema_with_limits, encode_field_with_budget, property_to_kiwi_for_field,
    property_to_kiwi_for_type, try_default_fig_schema,
};
use crate::kiwi::stream::WireMessageSplicer;
use crate::kiwi::wire::{ByteWriter, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::blob_table::extract_derived_text_data;
use super::utf::guid_to_kiwi;

pub fn estimate_sidecar_json_parse_peak_bytes(json_bytes: &[u8]) -> usize {
    let est = crate::linker::manifest::estimate_sidecar_json_parse_peak_bytes(json_bytes);
    usize::try_from(est).unwrap_or(usize::MAX)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn push_default_header_field(
    schema: &KiwiSchema,
    field_name: &str,
    val: &KiwiValue,
    splicer: &mut WireMessageSplicer<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let Some(field) = schema.field_of("Message", field_name) else {
        return Ok(());
    };
    let (field_bytes, f_res) = encode_field_with_budget(schema, field, val, budget)?;
    let mut raw = ByteWriter::with_capacity(field_bytes.len().saturating_add(5));
    raw.write_var_uint(field.value);
    raw.write_raw_bytes(&field_bytes);
    drop((field_bytes, f_res));
    splicer.push_header_field_raw(raw.as_slice())
}

fn try_decode_raw_wire_field_prop(
    prop: &PropertyValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(RawWireField, MemoryReservation)>> {
    let Some(map) = prop.as_object() else {
        return Ok(None);
    };
    if map.len() != 1 {
        return Ok(None);
    }
    let Some(val) = map.get("kiwi_bytes") else {
        return Ok(None);
    };
    if let Some(b64) = val.as_str() {
        let est = (b64.len() / 4).saturating_mul(3).saturating_add(3);
        let mut res = budget.try_reserve(est)?;
        let kiwi_bytes = BASE64_STANDARD.decode(b64).map_err(|err| {
            DesignError::Validation(format!("invalid unmodeled field kiwi_bytes base64: {err}"))
        })?;
        if kiwi_bytes.capacity() > est {
            reserve_additional(budget, &mut res, kiwi_bytes.capacity() - est)?;
        } else {
            res.resize(kiwi_bytes.capacity())?;
        }
        return Ok(Some((RawWireField { kiwi_bytes }, res)));
    }
    if let Some(arr) = val.as_array() {
        let mut res = budget.try_reserve(arr.len())?;
        let mut kiwi_bytes = Vec::with_capacity(arr.len());
        if kiwi_bytes.capacity() > arr.len() {
            reserve_additional(budget, &mut res, kiwi_bytes.capacity() - arr.len())?;
        }
        for item in arr {
            let Some(n) = item.as_u64() else {
                return Ok(None);
            };
            let Ok(b) = u8::try_from(n) else {
                return Ok(None);
            };
            kiwi_bytes.push(b);
        }
        return Ok(Some((RawWireField { kiwi_bytes }, res)));
    }
    Ok(None)
}

fn validate_property_for_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &PropertyValue,
    depth: usize,
) -> DesignResult<()> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    let ft = field
        .field_type
        .as_ref()
        .ok_or_else(|| DesignError::Codec(format!("Kiwi field `{}` has no type", field.name)))?;
    if field.is_array {
        if matches!(ft, KiwiFieldType::Byte) {
            return Ok(());
        }
        let arr = value.as_array().ok_or_else(|| {
            DesignError::Codec(format!("expected property array for `{}`", field.name))
        })?;
        for item in arr {
            validate_property_for_type(schema, ft, item, depth + 1)?;
        }
        return Ok(());
    }
    validate_property_for_type(schema, ft, value, depth + 1)
}

fn validate_property_for_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    value: &PropertyValue,
    depth: usize,
) -> DesignResult<()> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    let KiwiFieldType::Named(name) = ft else {
        return Ok(());
    };
    let def = schema.definition(name)?;
    match def.kind {
        KiwiDefKind::Enum => {
            if let Some(s) = value.as_str()
                && !def.enum_by_name.contains_key(s)
            {
                return Err(DesignError::Codec(format!(
                    "unknown Kiwi enum variant `{s}` for `{name}`"
                )));
            }
            Ok(())
        }
        KiwiDefKind::Struct | KiwiDefKind::Message => {
            let obj = value.as_object().ok_or_else(|| {
                DesignError::Codec(format!("expected object property for `{name}`"))
            })?;
            for (k, v) in obj {
                let Some(&idx) = def.fields_by_name.get(k) else {
                    return Err(DesignError::Codec(format!(
                        "legacy field `{k}` is not representable on Kiwi `{name}`"
                    )));
                };
                if v.is_null() {
                    if def.kind == KiwiDefKind::Struct {
                        return Err(DesignError::Codec(format!(
                            "null value for required Kiwi struct field `{name}.{k}`"
                        )));
                    }
                    continue;
                }
                validate_property_for_field(schema, &def.fields[idx], v, depth + 1)?;
            }
            Ok(())
        }
    }
}

fn push_legacy_nc_record(
    schema: &KiwiSchema,
    guid: WireGuid,
    rec: &PropertyValue,
    splicer: &mut WireMessageSplicer<'_>,
    limits: &DesignLimits,
) -> DesignResult<()> {
    if splicer.node_count() as usize >= limits.max_node_changes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            actual: u64::from(splicer.node_count()).saturating_add(1),
            max: limits.max_node_changes as u64,
        });
    }
    let nc_type = KiwiFieldType::Named("NodeChange".to_owned());
    validate_property_for_type(schema, &nc_type, rec, 0)?;
    let mut kv = property_to_kiwi_for_type(schema, &nc_type, rec, 0)?;
    if let KiwiValue::Object(map) = &mut kv
        && !map.contains_key("guid")
    {
        map.insert("guid".to_owned(), guid_to_kiwi(guid));
    }
    splicer.push_node_change_value(schema, &kv)?;
    drop(kv);
    Ok(())
}

pub fn upgrade_legacy_preserved_envelope_with_budget(
    json_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(PreservedFigData, MemoryReservation)> {
    let limits = limits.clamped_to_hard_ceilings();
    let preflight_u64 = crate::linker::manifest::estimate_sidecar_json_parse_peak_bytes(json_bytes);
    let parse_ceiling = usize::try_from(preflight_u64)
        .map_err(|_| DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: preflight_u64,
            max: budget.limit_bytes() as u64,
        })?
        .max(json_bytes.len());
    let mut parsed_res = budget.try_reserve(parse_ceiling)?;

    let has_legacy_markers = json_bytes.contains(&b'\\')
        || contains_subslice(json_bytes, b"\"raw_node_changes\"")
        || contains_subslice(json_bytes, b"\"blobs\"")
        || contains_subslice(json_bytes, b"\"raw_json\"");
    if !has_legacy_markers {
        match serde_json::from_slice::<PreservedFigData>(json_bytes) {
            Ok(preserved) => {
                let resident = preserved.estimated_heap_bytes().max(json_bytes.len());
                parsed_res.resize(resident)?;
                return Ok((preserved, parsed_res));
            }
            Err(err) if !contains_subslice(json_bytes, b"\"node_unmodeled_fields\"") => {
                return Err(DesignError::Validation(format!(
                    "invalid preservation sidecar: {err}"
                )));
            }
            Err(_) => {}
        }
    }

    let env: LegacyPreservedEnvelope = serde_json::from_slice(json_bytes)
        .map_err(|err| DesignError::Validation(format!("invalid preservation sidecar: {err}")))?;
    let needs_upgrade = env.needs_legacy_upgrade();
    let owned_schema = if needs_upgrade && !env.schema_blob.is_empty() {
        Some(decode_binary_schema_with_limits(
            &env.schema_blob,
            budget,
            &limits,
        )?)
    } else {
        None
    };
    let schema: &KiwiSchema = match owned_schema.as_ref() {
        Some((s, _)) => s,
        None => try_default_fig_schema()?,
    };
    if needs_upgrade && schema.defs.len() > limits.max_schema_defs {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SCHEMA_DEFS",
            actual: schema.defs.len() as u64,
            max: limits.max_schema_defs as u64,
        });
    }

    let mut upgrade_res = budget.try_reserve(0)?;
    let had_wire_store = !env.wire_store.is_empty();
    let wire_store = if !had_wire_store
        && (!env.raw_node_changes.is_empty() || !env.blobs.is_empty())
    {
        let mut splicer = WireMessageSplicer::new(budget)?;
        push_default_header_field(
            schema,
            "type",
            &KiwiValue::enum_named("NODE_CHANGES"),
            &mut splicer,
            budget,
        )?;
        push_default_header_field(
            schema,
            "sessionID",
            &KiwiValue::Uint(0),
            &mut splicer,
            budget,
        )?;
        push_default_header_field(schema, "ackID", &KiwiValue::Uint(0), &mut splicer, budget)?;

        if let Some(&max_idx) = env.blobs.keys().next_back() {
            let total_blobs =
                (max_idx as usize)
                    .checked_add(1)
                    .ok_or(DesignError::LimitExceeded {
                        limit: "MAX_NODE_CHANGES",
                        actual: u64::MAX,
                        max: limits.max_node_changes as u64,
                    })?;
            if total_blobs > limits.max_node_changes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_NODE_CHANGES",
                    actual: total_blobs as u64,
                    max: limits.max_node_changes as u64,
                });
            }
            for idx in 0..=max_idx {
                if let Some(raw_ref) = env.blobs.get(&idx) {
                    let est = (raw_ref.bytes_b64.len() / 4)
                        .saturating_mul(3)
                        .saturating_add(3);
                    let mut b_res = budget.try_reserve(est)?;
                    let bytes = BASE64_STANDARD.decode(&raw_ref.bytes_b64).map_err(|err| {
                        DesignError::Validation(format!(
                            "invalid legacy preserved blob {idx} base64: {err}"
                        ))
                    })?;
                    if bytes.capacity() > est {
                        reserve_additional(budget, &mut b_res, bytes.capacity() - est)?;
                    }
                    splicer.push_blob_payload(schema, &bytes)?;
                    drop((bytes, b_res));
                } else {
                    splicer.push_blob_payload(schema, &[])?;
                }
            }
        }

        for (&guid, raw_val) in &env.raw_node_changes {
            match raw_val {
                PropertyValue::Object(_) => {
                    push_legacy_nc_record(schema, guid, raw_val, &mut splicer, &limits)?;
                }
                PropertyValue::Array(items) => {
                    for rec in items {
                        if rec.as_object().is_none() {
                            return Err(DesignError::Codec(format!(
                                "legacy raw_node_changes entry for guid {}:{} contains non-object record",
                                guid.session_id, guid.local_id
                            )));
                        }
                        push_legacy_nc_record(schema, guid, rec, &mut splicer, &limits)?;
                    }
                }
                _ => {
                    return Err(DesignError::Codec(format!(
                        "legacy raw_node_changes entry for guid {}:{} must be an object or array of objects",
                        guid.session_id, guid.local_id
                    )));
                }
            }
        }

        let (built_store, store_res) = splicer.finish_compact_store(schema, &limits)?;
        upgrade_res.absorb(store_res);
        built_store
    } else {
        env.wire_store
    };

    let dt_type_name = schema
        .field_of("NodeChange", "derivedTextData")
        .and_then(|f| match f.field_type.as_ref() {
            Some(KiwiFieldType::Named(name)) => Some(name.as_str()),
            _ => None,
        })
        .unwrap_or("DerivedTextData");
    let mut derived_text = BTreeMap::new();
    for (guid, entry) in env.derived_text {
        let converted = if !entry.raw_kiwi_bytes.is_empty() || !entry.glyphs.is_empty() {
            let truncation_start_index = entry
                .raw_json
                .as_ref()
                .and_then(|p| p.as_object()?.get("truncationStartIndex"))
                .and_then(|v| {
                    v.as_i64()
                        .and_then(|n| u32::try_from(n).ok())
                        .or_else(|| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                });
            DerivedTextData {
                glyphs: entry.glyphs,
                glyph_blobs: entry.glyph_blobs,
                raw_kiwi_bytes: entry.raw_kiwi_bytes,
                truncation_start_index,
            }
        } else if let Some(raw_prop) = entry.raw_json {
            let dt_type = KiwiFieldType::Named(dt_type_name.to_owned());
            validate_property_for_type(schema, &dt_type, &raw_prop, 0)?;
            let kv = property_to_kiwi_for_type(schema, &dt_type, &raw_prop, 0)?;
            let (mut dt_data, dt_res) = extract_derived_text_data(schema, &kv, budget)?;
            drop(kv);
            upgrade_res.absorb(dt_res);
            if dt_data.glyph_blobs.is_empty() && !entry.glyph_blobs.is_empty() {
                dt_data.glyph_blobs = entry.glyph_blobs;
            }
            dt_data
        } else {
            DerivedTextData {
                glyphs: Vec::new(),
                glyph_blobs: entry.glyph_blobs,
                raw_kiwi_bytes: Vec::new(),
                truncation_start_index: None,
            }
        };
        derived_text.insert(guid, converted);
    }

    let mut node_unmodeled_fields: BTreeMap<WireGuid, BTreeMap<String, RawWireField>> =
        BTreeMap::new();
    for (guid, fields) in env.node_unmodeled_fields {
        let mut converted = BTreeMap::new();
        for (fname, prop) in fields {
            if let Some((raw_field, f_res)) = try_decode_raw_wire_field_prop(&prop, budget)? {
                upgrade_res.absorb(f_res);
                converted.insert(fname, raw_field);
            } else {
                let field = schema.field_of("NodeChange", &fname).ok_or_else(|| {
                    DesignError::Codec(format!(
                        "legacy node_unmodeled_fields field `{fname}` on guid {}:{} is not representable in Kiwi schema `NodeChange`",
                        guid.session_id, guid.local_id
                    ))
                })?;
                validate_property_for_field(schema, field, &prop, 0)?;
                let kv = property_to_kiwi_for_field(schema, field, &prop)?;
                let (kiwi_bytes, f_res) = encode_field_with_budget(schema, field, &kv, budget)?;
                drop(kv);
                upgrade_res.absorb(f_res);
                converted.insert(fname, RawWireField { kiwi_bytes });
            }
        }
        if !converted.is_empty() {
            node_unmodeled_fields.insert(guid, converted);
        }
    }

    let mut extra_blobs = env.extra_blobs;
    if had_wire_store {
        for (idx, blob_ref) in env.blobs {
            if !wire_store.has_blob(idx) {
                extra_blobs.entry(idx).or_insert(blob_ref);
            }
        }
    } else {
        drop(env.blobs);
    }

    let preserved = PreservedFigData {
        schema_blob: env.schema_blob,
        container_version: env.container_version,
        color_profile: env.color_profile,
        wire_store,
        node_unmodeled_fields,
        node_field_presence: env.node_field_presence,
        derived_text,
        derived_symbol_text: BTreeMap::new(),
        saved_geometry: env.saved_geometry,
        extra_blobs,
        resource_guids: env.resource_guids,
        mode_order: env.mode_order,
        plugin_data: env.plugin_data,
        shared_plugin_data: env.shared_plugin_data,
        preserved_videos: env.preserved_videos,
        asset_wire_to_sha256: env.asset_wire_to_sha256,
        source_to_wire: env.source_to_wire,
        baseline_node_digests: env.baseline_node_digests,
        baseline_collection_digests: env.baseline_collection_digests,
        baseline_variable_digests: env.baseline_variable_digests,
        baseline_style_digests: env.baseline_style_digests,
    };

    drop(env.raw_node_changes);
    drop(owned_schema);
    let resident = preserved.estimated_heap_bytes().max(json_bytes.len());
    parsed_res.absorb(upgrade_res);
    parsed_res.resize(resident)?;
    Ok((preserved, parsed_res))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_legacy_key_does_not_bypass_upgrade() {
        let json = br#"{"\u0072aw_node_changes":{"1:2":{"phase":"CREATED","type":"FRAME"}}}"#;
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let (preserved, res) =
            upgrade_legacy_preserved_envelope_with_budget(json, &budget, &limits).unwrap();
        assert!(preserved.has_wire_node(WireGuid::new(1, 2)));
        drop((preserved, res));
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn legacy_upgrade_rejects_unrepresentable_fields_fail_closed() {
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let cases: &[&[u8]] = &[
            br#"{"node_unmodeled_fields":{"1:2":{"noSuchKiwiField":123}}}"#,
            br#"{"raw_node_changes":{"1:2":{"noSuchKiwiField":123}}}"#,
            br#"{"raw_node_changes":{"1:2":[123]}}"#,
            br#"{"raw_node_changes":{"1:2":"not-an-object"}}"#,
            br#"{"derived_text":{"1:2":{"raw_json":{"noSuchDerivedField":1}}}}"#,
        ];
        for json in cases {
            let err =
                upgrade_legacy_preserved_envelope_with_budget(json, &budget, &limits).unwrap_err();
            assert!(matches!(err, DesignError::Codec(_)));
            assert_eq!(budget.current_bytes(), 0);
        }
    }

    #[test]
    fn legacy_upgrade_enforces_max_schema_defs_on_default_schema() {
        let json = br#"{"raw_node_changes":{"1:2":{"phase":"CREATED","type":"FRAME"}}}"#;
        let budget = RequestMemoryBudget::default();
        let limits = DesignLimits {
            max_schema_defs: 2,
            ..DesignLimits::default()
        };
        let err =
            upgrade_legacy_preserved_envelope_with_budget(json, &budget, &limits).unwrap_err();
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_SCHEMA_DEFS",
                ..
            }
        ));
        assert_eq!(budget.current_bytes(), 0);
    }
}
