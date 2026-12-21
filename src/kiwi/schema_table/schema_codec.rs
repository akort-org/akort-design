use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::kiwi::wire::{ByteReader, ByteWriter, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, PRIMITIVE_TYPES,
    alloc_exact_vec_budgeted, checked_array_bytes, clone_str_budgeted, ensure_fits_budget,
    push_budgeted,
};

pub fn try_default_fig_schema() -> DesignResult<&'static KiwiSchema> {
    static SCHEMA: OnceLock<Result<KiwiSchema, String>> = OnceLock::new();
    match SCHEMA
        .get_or_init(|| decode_binary_schema(KIWI_SCHEMA_BIN).map_err(|err| err.to_string()))
    {
        Ok(schema) => Ok(schema),
        Err(msg) => Err(DesignError::Codec(format!(
            "embedded assets/kiwi/fig.kiwi.bin decode failed: {msg}"
        ))),
    }
}

pub fn decode_binary_schema_with_limits(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiSchema, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let def_count = reader.read_var_uint()? as usize;
    if def_count > limits.max_schema_defs {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SCHEMA_DEFS",
            actual: def_count as u64,
            max: limits.max_schema_defs as u64,
        });
    }
    if def_count > reader.remaining() {
        return Err(DesignError::Codec(format!(
            "Kiwi schema definition count {def_count} exceeds remaining {} bytes",
            reader.remaining()
        )));
    }

    struct RawField {
        name: String,
        raw_type: i32,
        is_array: bool,
        value: u32,
    }
    struct RawDef {
        name: String,
        kind: KiwiDefKind,
        fields: Vec<RawField>,
    }

    let mut temp_reservation = budget.try_reserve(0)?;
    let raw_defs_bytes = checked_array_bytes(def_count, std::mem::size_of::<RawDef>(), budget)?;
    ensure_fits_budget(budget, raw_defs_bytes)?;
    let mut raw_defs = Vec::new();

    for _ in 0..def_count {
        let name = clone_str_budgeted(reader.read_str()?, budget, &mut temp_reservation)?;
        let kind = KiwiDefKind::from_byte(reader.read_byte()?)?;
        let field_count = reader.read_var_uint()? as usize;
        if field_count > reader.remaining() {
            return Err(DesignError::Codec(format!(
                "Kiwi schema definition `{name}` field count {field_count} exceeds remaining bytes"
            )));
        }
        let raw_fields_bytes =
            checked_array_bytes(field_count, std::mem::size_of::<RawField>(), budget)?;
        ensure_fits_budget(budget, raw_fields_bytes)?;
        let mut fields = Vec::new();
        for _ in 0..field_count {
            let field_name = clone_str_budgeted(reader.read_str()?, budget, &mut temp_reservation)?;
            let raw_type = reader.read_var_int()?;
            let is_array = (reader.read_byte()? & 1) != 0;
            let value = reader.read_var_uint()?;
            push_budgeted(
                &mut fields,
                RawField {
                    name: field_name,
                    raw_type,
                    is_array,
                    value,
                },
                field_count,
                budget,
                &mut temp_reservation,
            )?;
        }
        push_budgeted(
            &mut raw_defs,
            RawDef { name, kind, fields },
            def_count,
            budget,
            &mut temp_reservation,
        )?;
    }

    let mut schema_reservation = budget.try_reserve(0)?;
    let defs_map_bytes =
        checked_array_bytes(def_count, std::mem::size_of::<(String, usize)>(), budget)?;
    reserve_additional(budget, &mut schema_reservation, defs_map_bytes)?;
    let mut defs = alloc_exact_vec_budgeted(def_count, budget, &mut schema_reservation)?;
    let mut defs_by_name = BTreeMap::new();

    for (def_idx, raw_def) in raw_defs.iter().enumerate() {
        let field_map_bytes = checked_array_bytes(
            raw_def.fields.len(),
            std::mem::size_of::<(u32, usize)>() + std::mem::size_of::<(String, usize)>(),
            budget,
        )?;
        reserve_additional(budget, &mut schema_reservation, field_map_bytes)?;
        let mut fields =
            alloc_exact_vec_budgeted(raw_def.fields.len(), budget, &mut schema_reservation)?;
        let mut fields_by_id = BTreeMap::new();
        let mut fields_by_name = BTreeMap::new();
        let mut enum_by_value = BTreeMap::new();
        let mut enum_by_name = BTreeMap::new();

        for (field_idx, rf) in raw_def.fields.iter().enumerate() {
            let field_type = if raw_def.kind == KiwiDefKind::Enum {
                reserve_additional(
                    budget,
                    &mut schema_reservation,
                    std::mem::size_of::<(u32, String)>() + std::mem::size_of::<(String, u32)>(),
                )?;
                let enum_val_name = clone_str_budgeted(&rf.name, budget, &mut schema_reservation)?;
                let enum_key_name = clone_str_budgeted(&rf.name, budget, &mut schema_reservation)?;
                enum_by_value.insert(rf.value, enum_val_name);
                enum_by_name.insert(enum_key_name, rf.value);
                None
            } else if rf.raw_type < 0 {
                let prim_idx = (!rf.raw_type) as usize;
                let prim = PRIMITIVE_TYPES.get(prim_idx).cloned().ok_or_else(|| {
                    DesignError::Codec(format!(
                        "invalid Kiwi primitive type index {} on `{}.{}`",
                        rf.raw_type, raw_def.name, rf.name
                    ))
                })?;
                Some(prim)
            } else {
                let target_idx = rf.raw_type as usize;
                let target = raw_defs.get(target_idx).ok_or_else(|| {
                    DesignError::Codec(format!(
                        "invalid Kiwi type index {} on `{}.{}`",
                        rf.raw_type, raw_def.name, rf.name
                    ))
                })?;
                let target_name =
                    clone_str_budgeted(&target.name, budget, &mut schema_reservation)?;
                Some(KiwiFieldType::Named(target_name))
            };

            let field_key_name = clone_str_budgeted(&rf.name, budget, &mut schema_reservation)?;
            let field_owned_name = clone_str_budgeted(&rf.name, budget, &mut schema_reservation)?;
            fields_by_id.insert(rf.value, field_idx);
            fields_by_name.insert(field_key_name, field_idx);
            fields.push(KiwiField {
                name: field_owned_name,
                field_type,
                is_array: rf.is_array,
                value: rf.value,
            });
        }

        let def_key_name = clone_str_budgeted(&raw_def.name, budget, &mut schema_reservation)?;
        let def_owned_name = clone_str_budgeted(&raw_def.name, budget, &mut schema_reservation)?;
        defs_by_name.insert(def_key_name, def_idx);
        defs.push(KiwiDef {
            name: def_owned_name,
            kind: raw_def.kind,
            fields,
            fields_by_id,
            fields_by_name,
            enum_by_value,
            enum_by_name,
        });
    }

    drop(raw_defs);
    drop(temp_reservation);

    Ok((KiwiSchema { defs, defs_by_name }, schema_reservation))
}

pub fn decode_binary_schema_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiSchema, MemoryReservation)> {
    decode_binary_schema_with_limits(bytes, budget, &DesignLimits::default())
}

pub fn decode_binary_schema(bytes: &[u8]) -> DesignResult<KiwiSchema> {
    let budget = RequestMemoryBudget::default();
    decode_binary_schema_with_budget(bytes, &budget).map(|(schema, _)| schema)
}

pub fn encode_binary_schema(schema: &KiwiSchema) -> DesignResult<Vec<u8>> {
    let mut writer = ByteWriter::new();
    let def_count = u32::try_from(schema.defs.len())
        .map_err(|_| DesignError::Codec("Kiwi schema def count exceeds u32::MAX".to_owned()))?;
    writer.write_var_uint(def_count);

    for def in &schema.defs {
        writer.write_string(&def.name)?;
        writer.write_byte(def.kind.to_byte());
        let field_count = u32::try_from(def.fields.len())
            .map_err(|_| DesignError::Codec("Kiwi field count exceeds u32::MAX".to_owned()))?;
        writer.write_var_uint(field_count);

        for field in &def.fields {
            writer.write_string(&field.name)?;
            let raw_type = if def.kind == KiwiDefKind::Enum {
                0_i32
            } else {
                match field.field_type.as_ref() {
                    None => 0_i32,
                    Some(ft) => match ft.primitive_index() {
                        Some(prim) => !prim,
                        None => match ft {
                            KiwiFieldType::Named(target_name) => {
                                let idx =
                                    schema.defs_by_name.get(target_name).copied().ok_or_else(
                                        || {
                                            DesignError::Codec(format!(
                                                "unknown Kiwi type `{target_name}` in `{}.{}`",
                                                def.name, field.name
                                            ))
                                        },
                                    )?;
                                i32::try_from(idx).map_err(|_| {
                                    DesignError::Codec(
                                        "Kiwi type index exceeds i32::MAX".to_owned(),
                                    )
                                })?
                            }
                            _ => 0_i32,
                        },
                    },
                }
            };
            writer.write_var_int(raw_type);
            writer.write_byte(u8::from(field.is_array));
            writer.write_var_uint(field.value);
        }
    }

    Ok(writer.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::PropertyValue;
    use crate::kiwi::schema_table::KiwiValue;
    use crate::kiwi::schema_table::message_codec::{
        SchemaTranscodeErrorKind, decode_message, decode_message_with_limits,
        encode_message_strict, kiwi_to_property, property_to_kiwi, transcode_value_between_schemas,
    };

    fn make_enum(name: &str, variants: &[(&str, u32)]) -> KiwiDef {
        let mut fields = Vec::new();
        let mut fields_by_id = BTreeMap::new();
        let mut fields_by_name = BTreeMap::new();
        let mut enum_by_value = BTreeMap::new();
        let mut enum_by_name = BTreeMap::new();
        for (idx, &(vname, val)) in variants.iter().enumerate() {
            fields.push(KiwiField {
                name: vname.to_owned(),
                field_type: None,
                is_array: false,
                value: val,
            });
            fields_by_id.insert(val, idx);
            fields_by_name.insert(vname.to_owned(), idx);
            enum_by_value.insert(val, vname.to_owned());
            enum_by_name.insert(vname.to_owned(), val);
        }
        KiwiDef {
            name: name.to_owned(),
            kind: KiwiDefKind::Enum,
            fields,
            fields_by_id,
            fields_by_name,
            enum_by_value,
            enum_by_name,
        }
    }

    fn make_msg(name: &str, specs: &[(&str, KiwiFieldType, bool, u32)]) -> KiwiDef {
        let mut fields = Vec::new();
        let mut fields_by_id = BTreeMap::new();
        let mut fields_by_name = BTreeMap::new();
        for (idx, (fname, ft, is_array, id)) in specs.iter().enumerate() {
            fields.push(KiwiField {
                name: (*fname).to_owned(),
                field_type: Some(ft.clone()),
                is_array: *is_array,
                value: *id,
            });
            fields_by_id.insert(*id, idx);
            fields_by_name.insert((*fname).to_owned(), idx);
        }
        KiwiDef {
            name: name.to_owned(),
            kind: KiwiDefKind::Message,
            fields,
            fields_by_id,
            fields_by_name,
            enum_by_value: BTreeMap::new(),
            enum_by_name: BTreeMap::new(),
        }
    }

    fn make_schema(defs: Vec<KiwiDef>) -> KiwiSchema {
        let defs_by_name = defs
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name.clone(), i))
            .collect();
        KiwiSchema { defs, defs_by_name }
    }

    #[test]
    fn decode_binary_schema_with_limits_enforces_max_schema_defs() {
        let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let encoded = encode_binary_schema(schema).expect("encode default schema");
        let budget = RequestMemoryBudget::default();
        let tight = DesignLimits {
            max_schema_defs: 2,
            ..DesignLimits::default()
        };
        let err = decode_binary_schema_with_limits(&encoded, &budget, &tight)
            .expect_err("tight max_schema_defs must reject");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_SCHEMA_DEFS",
                max: 2,
                ..
            }
        ));
    }

    #[test]
    fn transcode_remaps_enum_and_rejects_missing_variant_or_field() {
        let src = make_schema(vec![
            make_enum(
                "BlendMode",
                &[("NORMAL", 1), ("MULTIPLY", 2), ("LINEAR_BURN", 3)],
            ),
            make_msg(
                "Paint",
                &[(
                    "blendMode",
                    KiwiFieldType::Named("BlendMode".into()),
                    false,
                    1,
                )],
            ),
            make_msg(
                "NodeChange",
                &[
                    ("fills", KiwiFieldType::Named("Paint".into()), true, 1),
                    ("srcOnly", KiwiFieldType::Bool, false, 2),
                ],
            ),
        ]);
        let dst = make_schema(vec![
            make_enum(
                "BlendMode",
                &[("NORMAL", 1), ("DARKEN", 3), ("MULTIPLY", 5)],
            ),
            make_msg(
                "Paint",
                &[(
                    "blendMode",
                    KiwiFieldType::Named("BlendMode".into()),
                    false,
                    1,
                )],
            ),
            make_msg(
                "NodeChange",
                &[("fills", KiwiFieldType::Named("Paint".into()), true, 1)],
            ),
        ]);

        let paint_ok = KiwiValue::Object(BTreeMap::from([(
            "blendMode".to_owned(),
            KiwiValue::Enum("MULTIPLY".to_owned(), 2),
        )]));
        let node_ok = KiwiValue::Object(BTreeMap::from([(
            "fills".to_owned(),
            KiwiValue::Array(vec![paint_ok]),
        )]));
        let transcoded = transcode_value_between_schemas(&src, &dst, "NodeChange", &node_ok)
            .expect("remapped variant must transcode");
        let encoded = encode_message_strict(&dst, "NodeChange", &transcoded)
            .expect("strict encode after transcode");
        let decoded = decode_message(&dst, "NodeChange", &encoded).expect("decode target");
        let mode = &decoded
            .field("fills")
            .and_then(KiwiValue::as_array)
            .expect("fills")[0];
        assert_eq!(
            mode.field("blendMode"),
            Some(&KiwiValue::Enum("MULTIPLY".to_owned(), 5))
        );

        let paint_missing = KiwiValue::Object(BTreeMap::from([(
            "blendMode".to_owned(),
            KiwiValue::Enum("LINEAR_BURN".to_owned(), 3),
        )]));
        let node_missing = KiwiValue::Object(BTreeMap::from([(
            "fills".to_owned(),
            KiwiValue::Array(vec![paint_missing]),
        )]));
        let err = transcode_value_between_schemas(&src, &dst, "NodeChange", &node_missing)
            .expect_err("missing target enum variant must fail");
        assert_eq!(err.kind, SchemaTranscodeErrorKind::MissingTargetEnumVariant);
        assert_eq!(err.field_path, "fills[0].blendMode");

        let node_src_only = KiwiValue::Object(BTreeMap::from([(
            "srcOnly".to_owned(),
            KiwiValue::Bool(true),
        )]));
        let err = transcode_value_between_schemas(&src, &dst, "NodeChange", &node_src_only)
            .expect_err("source-only field must fail");
        assert_eq!(err.kind, SchemaTranscodeErrorKind::SourceOnlyField);
        assert_eq!(err.field_path, "srcOnly");
        assert!(encode_message_strict(&dst, "NodeChange", &node_src_only).is_err());
    }

    #[test]
    fn decode_limits_and_property_roundtrip() {
        let schema = make_schema(vec![
            make_msg("NodeChange", &[("name", KiwiFieldType::String, false, 1)]),
            make_msg(
                "Message",
                &[(
                    "nodeChanges",
                    KiwiFieldType::Named("NodeChange".into()),
                    true,
                    1,
                )],
            ),
        ]);
        let nc = KiwiValue::Object(BTreeMap::from([(
            "name".to_owned(),
            KiwiValue::String("a".into()),
        )]));
        let msg = KiwiValue::Object(BTreeMap::from([(
            "nodeChanges".to_owned(),
            KiwiValue::Array(vec![nc.clone(), nc]),
        )]));
        let bytes = encode_message_strict(&schema, "Message", &msg).expect("encode msg");
        let budget = RequestMemoryBudget::default();
        let tight = DesignLimits {
            max_node_changes: 1,
            ..DesignLimits::default()
        };
        let err = decode_message_with_limits(&schema, "Message", &bytes, &budget, &tight)
            .expect_err("tight max_node_changes must reject");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                max: 1,
                ..
            }
        ));

        let nan_prop = kiwi_to_property(&KiwiValue::Float(f32::NAN));
        assert!(matches!(
            property_to_kiwi(&nan_prop).expect("nan"),
            KiwiValue::Float(f) if f.is_nan()
        ));
        let bytes_val = KiwiValue::Bytes(vec![1, 2, 3]);
        assert_eq!(
            property_to_kiwi(&kiwi_to_property(&bytes_val)).expect("bytes"),
            bytes_val
        );
        let unk_enum = KiwiValue::Enum("UNKNOWN_42".to_owned(), 42);
        assert_eq!(
            property_to_kiwi(&kiwi_to_property(&unk_enum)).expect("enum"),
            unk_enum
        );
        assert_eq!(
            property_to_kiwi(&PropertyValue::Int(-5)).expect("neg"),
            KiwiValue::Int(-5)
        );
    }
}
