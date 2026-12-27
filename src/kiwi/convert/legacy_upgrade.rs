use std::collections::BTreeMap;
use std::io::{self, BufReader, Read};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{
    CompactWireStore, DerivedSymbolText, DerivedTextData, LegacyDerivedTextEntry,
    LegacyPreservedEnvelope, PreservedFigData, PropertyValue, RawBlobRef, RawWireField, WireGuid,
};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH,
    decode_binary_schema_with_limits, encode_field_with_budget, property_to_kiwi_for_field,
    property_to_kiwi_for_type, try_default_fig_schema,
};
use crate::kiwi::stream::WireMessageSplicer;
use crate::kiwi::wire::{ByteWriter, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::linker::manifest::{SidecarJson, SidecarScan, map_heap_bytes, scan_sidecar_slice};

use super::blob_table::extract_derived_text_data;
use super::utf::guid_to_kiwi;

pub fn estimate_sidecar_json_parse_peak_bytes(json_bytes: &[u8]) -> usize {
    let est = crate::linker::manifest::estimate_sidecar_json_parse_peak_bytes(json_bytes);
    usize::try_from(est).unwrap_or(usize::MAX)
}

fn invalid_sidecar(err: serde_json::Error) -> DesignError {
    DesignError::Validation(format!("invalid preservation sidecar: {err}"))
}

struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read_n = self.inner.read(buf)?;
        self.hasher.update(&buf[..read_n]);
        Ok(read_n)
    }
}

impl SidecarJson<'_> {
    fn parse_peak_bytes(&self, scan: &SidecarScan) -> u64 {
        match self {
            Self::Slice(_) => scan.slice_peak_bytes(),
            Self::Section { .. } => scan.reader_peak_bytes(),
        }
    }

    fn parse<T: DeserializeOwned>(&self) -> DesignResult<T> {
        let (section, sha256, buffer_bytes) = match *self {
            Self::Slice(bytes) => return serde_json::from_slice(bytes).map_err(invalid_sidecar),
            Self::Section {
                section,
                sha256,
                buffer_bytes,
            } => (section, sha256, buffer_bytes),
        };
        let mut reader = BufReader::with_capacity(
            buffer_bytes,
            HashingReader {
                inner: section.reader(0, section.len())?,
                hasher: Sha256::new(),
            },
        );
        let parsed: Result<T, serde_json::Error> = serde_json::from_reader(&mut reader);
        let parsed = match parsed {
            Err(err) if err.is_io() => return Err(design_from_io(err.into())),
            other => other,
        };
        // A syntax error stops early, so hash the rest before comparing.
        io::copy(&mut reader, &mut io::sink()).map_err(design_from_io)?;
        if hex::encode(reader.into_inner().hasher.finalize()) != sha256 {
            return Err(DesignError::Merge(format!(
                "file `{}` changed between the sidecar scan and the sidecar parse",
                section.label()
            )));
        }
        parsed.map_err(invalid_sidecar)
    }

    /// Reserves the scanned bound, parses the JSON, upgrades legacy shapes, and shrinks the reservation to the retained heap.
    pub(crate) fn load_preserved(
        self,
        scan: &SidecarScan,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(PreservedFigData, MemoryReservation)> {
        let limits = limits.clamped_to_hard_ceilings();
        let mut parsed_res =
            budget.try_reserve(heap_bytes_usize(self.parse_peak_bytes(scan), budget)?)?;

        if !scan.facts.needs_legacy_parse() {
            let preserved: PreservedFigData = self.parse()?;
            parsed_res.resize(preserved.estimated_heap_bytes())?;
            return Ok((preserved, parsed_res));
        }

        let env: LegacyPreservedEnvelope = self.parse()?;
        let needs_upgrade = env.needs_legacy_upgrade();
        let LegacyPreservedEnvelope {
            schema_blob,
            container_version,
            color_profile,
            wire_store,
            node_unmodeled_fields,
            node_field_presence,
            derived_text: legacy_derived_text,
            saved_geometry,
            blobs,
            mut extra_blobs,
            resource_guids,
            mode_order,
            plugin_data,
            shared_plugin_data,
            raw_node_changes,
            preserved_videos,
            asset_wire_to_sha256,
            image_thumbnails,
            source_to_wire,
            baseline_node_digests,
            baseline_collection_digests,
            baseline_variable_digests,
            baseline_style_digests,
            text_level,
        } = env;

        let owned_schema = if needs_upgrade && !schema_blob.is_empty() {
            Some(decode_binary_schema_with_limits(
                &schema_blob,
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
        let wire_store =
            if wire_store.is_empty() && !(raw_node_changes.is_empty() && blobs.is_empty()) {
                let (built_store, store_res) =
                    build_legacy_wire_store(schema, blobs, raw_node_changes, budget, &limits)?;
                upgrade_res.absorb(store_res);
                built_store
            } else {
                drop(raw_node_changes);
                for (idx, blob_ref) in blobs {
                    if !wire_store.has_blob(idx) {
                        extra_blobs.entry(idx).or_insert(blob_ref);
                    }
                }
                wire_store
            };

        // The scan bound covers `derived_symbol_text`, but not a second map of derived_text entries.
        let mut modern_res = budget.try_reserve(0)?;
        let modern: ModernOnlyFields = if scan.facts.has_fields_missing_in_legacy() {
            modern_res.resize(heap_bytes_usize(
                map_heap_bytes::<WireGuid, ModernDerivedTextFields>(legacy_derived_text.len()),
                budget,
            )?)?;
            self.parse()?
        } else {
            ModernOnlyFields::default()
        };

        let mut derived_text = BTreeMap::new();
        for (guid, entry) in legacy_derived_text {
            let mut converted =
                upgrade_derived_text_entry(schema, entry, budget, &mut upgrade_res)?;
            if let Some(fields) = modern.derived_text.get(&guid) {
                if let Some(index) = fields.truncation_start_index {
                    converted.truncation_start_index = Some(index);
                }
                converted.is_blank_layout |= fields.is_blank_layout;
            }
            derived_text.insert(guid, converted);
        }
        let derived_symbol_text = modern.derived_symbol_text;
        drop((modern.derived_text, modern_res));

        let node_unmodeled_fields =
            upgrade_unmodeled_fields(schema, node_unmodeled_fields, budget, &mut upgrade_res)?;
        drop(owned_schema);

        let preserved = PreservedFigData {
            schema_blob,
            container_version,
            color_profile,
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
            source_to_wire,
            baseline_node_digests,
            baseline_collection_digests,
            baseline_variable_digests,
            baseline_style_digests,
            text_level,
        };
        parsed_res.absorb(upgrade_res);
        parsed_res.resize(preserved.estimated_heap_bytes())?;
        Ok((preserved, parsed_res))
    }
}

/// Envelope fields that `LegacyPreservedEnvelope` does not have.
#[derive(Default, Deserialize)]
struct ModernOnlyFields {
    #[serde(default)]
    derived_symbol_text: BTreeMap<String, DerivedSymbolText>,
    #[serde(default, with = "crate::ir::wire_types::wire_guid_map")]
    derived_text: BTreeMap<WireGuid, ModernDerivedTextFields>,
}

#[derive(Deserialize)]
struct ModernDerivedTextFields {
    #[serde(default)]
    truncation_start_index: Option<u32>,
    #[serde(default)]
    is_blank_layout: bool,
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

fn build_legacy_wire_store(
    schema: &KiwiSchema,
    blobs: BTreeMap<u32, RawBlobRef>,
    raw_node_changes: BTreeMap<WireGuid, PropertyValue>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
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

    if let Some(&max_idx) = blobs.keys().next_back() {
        let total_blobs = u64::from(max_idx) + 1;
        if total_blobs > limits.max_node_changes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: total_blobs,
                max: limits.max_node_changes as u64,
            });
        }
    }
    let mut next_idx = 0;
    for (idx, raw_ref) in blobs {
        while next_idx < idx {
            splicer.push_blob_payload(schema, &[])?;
            next_idx += 1;
        }
        let est = (raw_ref.bytes_b64.len() / 4)
            .saturating_mul(3)
            .saturating_add(3);
        let mut b_res = budget.try_reserve(est)?;
        let bytes = BASE64_STANDARD.decode(&raw_ref.bytes_b64).map_err(|err| {
            DesignError::Validation(format!("invalid legacy preserved blob {idx} base64: {err}"))
        })?;
        if bytes.capacity() > est {
            reserve_additional(budget, &mut b_res, bytes.capacity() - est)?;
        }
        splicer.push_blob_payload(schema, &bytes)?;
        drop((bytes, b_res));
        next_idx += 1;
    }

    for (guid, raw_val) in raw_node_changes {
        match raw_val {
            PropertyValue::Object(_) => {
                push_legacy_nc_record(schema, guid, &raw_val, &mut splicer, limits)?;
            }
            PropertyValue::Array(items) => {
                for rec in items {
                    if rec.as_object().is_none() {
                        return Err(DesignError::Codec(format!(
                            "legacy raw_node_changes entry for guid {}:{} contains non-object record",
                            guid.session_id, guid.local_id
                        )));
                    }
                    push_legacy_nc_record(schema, guid, &rec, &mut splicer, limits)?;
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
    splicer.finish_compact_store(schema, limits)
}

fn upgrade_derived_text_entry(
    schema: &KiwiSchema,
    entry: LegacyDerivedTextEntry,
    budget: &RequestMemoryBudget,
    upgrade_res: &mut MemoryReservation,
) -> DesignResult<DerivedTextData> {
    if !entry.raw_kiwi_bytes.is_empty() || !entry.glyphs.is_empty() {
        let truncation_start_index = entry
            .raw_json
            .as_ref()
            .and_then(|p| p.as_object()?.get("truncationStartIndex"))
            .and_then(|v| {
                v.as_i64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            });
        return Ok(DerivedTextData {
            glyphs: entry.glyphs,
            glyph_blobs: entry.glyph_blobs,
            raw_kiwi_bytes: entry.raw_kiwi_bytes,
            truncation_start_index,
            is_blank_layout: false,
            style_overrides: BTreeMap::new(),
        });
    }
    let Some(raw_prop) = entry.raw_json else {
        return Ok(DerivedTextData {
            glyph_blobs: entry.glyph_blobs,
            ..DerivedTextData::default()
        });
    };
    let dt_type_name = schema
        .field_of("NodeChange", "derivedTextData")
        .and_then(|f| match f.field_type.as_ref() {
            Some(KiwiFieldType::Named(name)) => Some(name.as_str()),
            _ => None,
        })
        .unwrap_or("DerivedTextData");
    let dt_type = KiwiFieldType::Named(dt_type_name.to_owned());
    validate_property_for_type(schema, &dt_type, &raw_prop, 0)?;
    let kv = property_to_kiwi_for_type(schema, &dt_type, &raw_prop, 0)?;
    drop(raw_prop);
    let (mut dt_data, dt_res) = extract_derived_text_data(schema, &kv, budget)?;
    drop(kv);
    upgrade_res.absorb(dt_res);
    if dt_data.glyph_blobs.is_empty() && !entry.glyph_blobs.is_empty() {
        dt_data.glyph_blobs = entry.glyph_blobs;
    }
    Ok(dt_data)
}

fn upgrade_unmodeled_fields(
    schema: &KiwiSchema,
    nodes: BTreeMap<WireGuid, BTreeMap<String, PropertyValue>>,
    budget: &RequestMemoryBudget,
    upgrade_res: &mut MemoryReservation,
) -> DesignResult<BTreeMap<WireGuid, BTreeMap<String, RawWireField>>> {
    let mut upgraded = BTreeMap::new();
    for (guid, fields) in nodes {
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
            upgraded.insert(guid, converted);
        }
    }
    Ok(upgraded)
}

pub fn upgrade_legacy_preserved_envelope_with_budget(
    json_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(PreservedFigData, MemoryReservation)> {
    let scan = scan_sidecar_slice(json_bytes);
    SidecarJson::Slice(json_bytes).load_preserved(&scan, budget, limits)
}

fn heap_bytes_usize(bytes: u64, budget: &RequestMemoryBudget) -> DesignResult<usize> {
    usize::try_from(bytes).map_err(|_| DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: bytes,
        max: budget.limit_bytes() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_section::FileSection;
    use crate::ir::{DerivedTextGlyph, PluginDataRecord};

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

    fn upgrade(json: &[u8]) -> PreservedFigData {
        let budget = RequestMemoryBudget::default();
        let (preserved, res) =
            upgrade_legacy_preserved_envelope_with_budget(json, &budget, &DesignLimits::default())
                .unwrap();
        assert_eq!(budget.current_bytes(), res.bytes());
        assert_eq!(res.bytes(), preserved.estimated_heap_bytes());
        drop(res);
        assert_eq!(budget.current_bytes(), 0);
        preserved
    }

    fn preserved_with_symbol_text() -> PreservedFigData {
        let mut preserved = PreservedFigData::default();
        preserved.derived_symbol_text.insert(
            "1:2/3:4".to_owned(),
            DerivedSymbolText {
                layout_width: Some(31.0),
                glyphs: vec![DerivedTextGlyph::default()],
                ..DerivedSymbolText::default()
            },
        );
        preserved.derived_text.insert(
            WireGuid::new(1, 3),
            DerivedTextData {
                raw_kiwi_bytes: vec![1, 2, 3],
                truncation_start_index: Some(7),
                ..DerivedTextData::default()
            },
        );
        preserved
    }

    #[test]
    fn escaped_plugin_data_value_keeps_derived_symbol_text() {
        let mut preserved = preserved_with_symbol_text();
        preserved.plugin_data.insert(
            WireGuid::new(1, 2),
            vec![PluginDataRecord {
                plugin_id: "p".to_owned(),
                key: "\"raw_json\"".to_owned(),
                value: "{\"blobs\":\"a\\b\"}".to_owned(),
            }],
        );
        let json = serde_json::to_vec(&preserved).unwrap();
        assert!(json.contains(&b'\\'));
        assert_eq!(upgrade(&json), preserved);
    }

    #[test]
    fn legacy_upgrade_keeps_fields_missing_in_the_legacy_envelope() {
        let modern = preserved_with_symbol_text();
        let json = String::from_utf8(serde_json::to_vec(&modern).unwrap()).unwrap();
        let body = json.strip_prefix('{').unwrap();
        let blob = r#"{"0":{"index":0,"sha256":"","bytes_b64":"AQID"}}"#;
        for json in [
            format!(r#"{{"blobs":{blob},{body}"#),
            format!(r#"{{"\u0062lobs":{blob},{body}"#),
            format!(r#"{{"blobs":{blob},{body}"#).replacen(
                "derived_symbol_text",
                r"derived\u005fsymbol_text",
                1,
            ),
        ] {
            let upgraded = upgrade(json.as_bytes());
            assert!(upgraded.wire_store.has_blob(0), "{json}");
            assert_eq!(upgraded.derived_symbol_text, modern.derived_symbol_text);
            assert_eq!(upgraded.derived_text, modern.derived_text);
        }
    }

    #[test]
    fn legacy_upgrade_keeps_a_blank_layout_without_other_modern_fields() {
        let json = br#"{"blobs":{"0":{"index":0,"sha256":"","bytes_b64":"AQID"}},"derived_text":{"1:3":{"raw_kiwi_bytes":"AQID","is_blank_layout":true},"1:4":{"raw_kiwi_bytes":"AQID"}}}"#;
        let upgraded = upgrade(json);
        assert!(upgraded.wire_store.has_blob(0));
        assert!(upgraded.derived_text[&WireGuid::new(1, 3)].is_blank_layout);
        assert!(!upgraded.derived_text[&WireGuid::new(1, 4)].is_blank_layout);
    }

    #[test]
    fn sparse_legacy_blob_indices_keep_their_positions() {
        let json = br#"{"blobs":{"0":{"index":0,"sha256":"","bytes_b64":"AQID"},"3":{"index":3,"sha256":"","bytes_b64":"BA=="}}}"#;
        assert_eq!(upgrade(json).wire_store.blob_count(), 4);
    }

    #[test]
    fn section_parse_reports_changed_content_as_merge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        let json = serde_json::to_vec(&preserved_with_symbol_text()).unwrap();
        std::fs::write(&path, &json).unwrap();
        let section = FileSection::open_external(&path).unwrap();
        let sha256 = hex::encode(Sha256::digest(&json));
        let scan = scan_sidecar_slice(&json);
        let load = |sha256: &str| {
            SidecarJson::Section {
                section: &section,
                sha256,
                buffer_bytes: 16,
            }
            .load_preserved(
                &scan,
                &RequestMemoryBudget::default(),
                &DesignLimits::default(),
            )
            .map(|(preserved, _res)| preserved)
        };
        assert_eq!(load(&sha256).unwrap(), preserved_with_symbol_text());
        assert!(matches!(load("other"), Err(DesignError::Merge(_))));

        std::fs::write(&path, b"{}").unwrap();
        assert!(matches!(load(&sha256), Err(DesignError::Merge(_))));
    }
}
