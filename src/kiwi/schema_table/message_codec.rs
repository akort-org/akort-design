use std::collections::BTreeMap;
use std::fmt;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::{ByteReader, ByteWriter, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::{
    KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAP_ENTRY_BASE_BYTES,
    MAX_KIWI_ARRAY_LEN, MAX_KIWI_DEPTH, check_kiwi_depth, checked_array_bytes, clone_str_budgeted,
    ensure_fits_budget, push_budgeted,
};
pub use super::{
    kiwi_to_property, property_to_kiwi, property_to_kiwi_for_field, property_to_kiwi_for_type,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaTranscodeErrorKind {
    MissingTargetType,
    SourceOnlyField,
    IncompatibleFieldType,
    ArrayMismatch,
    UnknownSourceEnumDiscriminant,
    MissingTargetEnumVariant,
    InvalidValueShape,
    DepthExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaTranscodeError {
    pub kind: SchemaTranscodeErrorKind,
    pub field_path: String,
    pub message: String,
}

impl fmt::Display for SchemaTranscodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field_path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.field_path, self.message)
        }
    }
}

impl std::error::Error for SchemaTranscodeError {}

impl From<SchemaTranscodeError> for DesignError {
    fn from(err: SchemaTranscodeError) -> Self {
        match err.kind {
            SchemaTranscodeErrorKind::DepthExceeded => DesignError::LimitExceeded {
                limit: "MAX_KIWI_DEPTH",
                actual: (MAX_KIWI_DEPTH + 1) as u64,
                max: MAX_KIWI_DEPTH as u64,
            },
            _ => DesignError::Codec(err.to_string()),
        }
    }
}

fn is_zero_size_struct(schema: &KiwiSchema, ft: &KiwiFieldType) -> bool {
    let KiwiFieldType::Named(name) = ft else {
        return false;
    };
    schema
        .definition(name)
        .is_ok_and(|def| def.kind == KiwiDefKind::Struct && def.fields.is_empty())
}

struct DecodeState<'a> {
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    node_changes_decoded: usize,
    max_node_changes: usize,
}

impl<'a> DecodeState<'a> {
    fn new(budget: &'a RequestMemoryBudget, max_node_changes: usize) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(0)?,
            node_changes_decoded: 0,
            max_node_changes,
        })
    }

    fn reserve(&mut self, additional: usize) -> DesignResult<()> {
        reserve_additional(self.budget, &mut self.reservation, additional)
    }

    fn check_node_changes(&self, actual: usize) -> DesignResult<()> {
        if actual > self.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: actual as u64,
                max: self.max_node_changes as u64,
            });
        }
        Ok(())
    }
}

fn decode_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    match ft {
        KiwiFieldType::Bool => Ok(KiwiValue::Bool(reader.read_bool()?)),
        KiwiFieldType::Byte => Ok(KiwiValue::Byte(reader.read_byte()?)),
        KiwiFieldType::Int => Ok(KiwiValue::Int(reader.read_var_int()?)),
        KiwiFieldType::Uint => Ok(KiwiValue::Uint(reader.read_var_uint()?)),
        KiwiFieldType::Float => Ok(KiwiValue::Float(reader.read_var_float()?)),
        KiwiFieldType::String => {
            let s = reader.read_str()?;
            Ok(KiwiValue::String(clone_str_budgeted(
                s,
                state.budget,
                &mut state.reservation,
            )?))
        }
        KiwiFieldType::Int64 => Ok(KiwiValue::Int64(reader.read_var_int64()?)),
        KiwiFieldType::Uint64 => Ok(KiwiValue::Uint64(reader.read_var_uint64()?)),
        KiwiFieldType::Named(name) => decode_named(schema, name, reader, depth + 1, state),
    }
}

fn decode_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    let ft = field.field_type.as_ref().ok_or_else(|| {
        DesignError::Codec(format!("Kiwi field `{}` has no field type", field.name))
    })?;
    if !field.is_array {
        return decode_type(schema, ft, reader, depth, state);
    }
    if matches!(ft, KiwiFieldType::Byte) {
        let slice = reader.read_byte_slice()?;
        state.reserve(slice.len())?;
        let mut out = Vec::new();
        out.reserve_exact(slice.len());
        out.extend_from_slice(slice);
        if out.capacity() > slice.len() {
            state.reserve(out.capacity() - slice.len())?;
        }
        return Ok(KiwiValue::Bytes(out));
    }
    let len = reader.read_var_uint()? as usize;
    let is_node_changes = field.name == "nodeChanges";
    if is_node_changes {
        let projected = state.node_changes_decoded.saturating_add(len);
        state.check_node_changes(projected.max(len))?;
    }
    if !is_zero_size_struct(schema, ft) && len > reader.remaining() {
        return Err(DesignError::Codec(format!(
            "Kiwi array `{}` length {len} exceeds remaining {} bytes",
            field.name,
            reader.remaining()
        )));
    }
    if len > MAX_KIWI_ARRAY_LEN {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_ARRAY_LEN",
            actual: len as u64,
            max: MAX_KIWI_ARRAY_LEN as u64,
        });
    }
    let array_bytes = checked_array_bytes(len, std::mem::size_of::<KiwiValue>(), state.budget)?;
    ensure_fits_budget(state.budget, array_bytes)?;
    let mut items = Vec::new();
    for _ in 0..len {
        if is_node_changes {
            state.node_changes_decoded = state.node_changes_decoded.saturating_add(1);
            state.check_node_changes(state.node_changes_decoded)?;
        }
        let item = decode_type(schema, ft, reader, depth, state)?;
        push_budgeted(&mut items, item, len, state.budget, &mut state.reservation)?;
    }
    Ok(KiwiValue::Array(items))
}

fn decode_named(
    schema: &KiwiSchema,
    type_name: &str,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    let def = schema.definition(type_name)?;
    match def.kind {
        KiwiDefKind::Enum => {
            let raw = reader.read_var_uint()?;
            let label = match def.enum_by_value.get(&raw) {
                Some(known) => clone_str_budgeted(known, state.budget, &mut state.reservation)?,
                None => {
                    let unknown = format!("UNKNOWN_{raw}");
                    state.reserve(unknown.capacity())?;
                    unknown
                }
            };
            Ok(KiwiValue::Enum(label, raw))
        }
        KiwiDefKind::Struct => {
            let mut obj = BTreeMap::new();
            for field in &def.fields {
                if !obj.contains_key(&field.name) {
                    state.reserve(MAP_ENTRY_BASE_BYTES.saturating_add(field.name.len()))?;
                }
                let val = decode_field(schema, field, reader, depth, state)?;
                obj.insert(field.name.clone(), val);
            }
            Ok(KiwiValue::Object(obj))
        }
        KiwiDefKind::Message => {
            let mut obj = BTreeMap::new();
            loop {
                let field_id = reader.read_var_uint()?;
                if field_id == 0 {
                    break;
                }
                let field_idx = def.fields_by_id.get(&field_id).copied().ok_or_else(|| {
                    DesignError::Codec(format!(
                        "unknown Kiwi field id {field_id} on message `{type_name}`"
                    ))
                })?;
                let field = &def.fields[field_idx];
                if !obj.contains_key(&field.name) {
                    state.reserve(MAP_ENTRY_BASE_BYTES.saturating_add(field.name.len()))?;
                }
                let val = decode_field(schema, field, reader, depth, state)?;
                obj.insert(field.name.clone(), val);
            }
            Ok(KiwiValue::Object(obj))
        }
    }
}

pub fn decode_message_with_limits(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let mut state = DecodeState::new(budget, limits.max_node_changes)?;
    state.reserve(std::mem::size_of::<KiwiValue>())?;
    let value = decode_named(schema, type_name, &mut reader, 0, &mut state)?;
    Ok((value, state.reservation))
}

pub fn decode_message_with_budget(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    decode_message_with_limits(schema, type_name, bytes, budget, &DesignLimits::default())
}

pub fn decode_message(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
) -> DesignResult<KiwiValue> {
    let budget = RequestMemoryBudget::default();
    let (value, _reservation) = decode_message_with_budget(schema, type_name, bytes, &budget)?;
    Ok(value)
}

fn encode_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    value: &KiwiValue,
    writer: &mut ByteWriter,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    check_kiwi_depth(depth)?;
    match ft {
        KiwiFieldType::Bool => {
            let b = value
                .as_bool()
                .ok_or_else(|| DesignError::Codec(format!("expected bool, got {value:?}")))?;
            writer.write_bool(b);
            Ok(())
        }
        KiwiFieldType::Byte => {
            writer.write_byte(value.to_u8_strict().map_err(DesignError::Codec)?);
            Ok(())
        }
        KiwiFieldType::Int => {
            let v = value
                .as_i32()
                .ok_or_else(|| DesignError::Codec(format!("expected int, got {value:?}")))?;
            writer.write_var_int(v);
            Ok(())
        }
        KiwiFieldType::Uint => {
            let v = value
                .as_u32()
                .ok_or_else(|| DesignError::Codec(format!("expected uint, got {value:?}")))?;
            writer.write_var_uint(v);
            Ok(())
        }
        KiwiFieldType::Float => {
            let v = value
                .as_f32()
                .ok_or_else(|| DesignError::Codec(format!("expected float, got {value:?}")))?;
            writer.write_var_float(v);
            Ok(())
        }
        KiwiFieldType::String => {
            let s = value
                .as_str()
                .ok_or_else(|| DesignError::Codec(format!("expected string, got {value:?}")))?;
            writer.write_string(s)
        }
        KiwiFieldType::Int64 => {
            writer.write_var_int64(value.to_i64_strict().map_err(DesignError::Codec)?);
            Ok(())
        }
        KiwiFieldType::Uint64 => {
            writer.write_var_uint64(value.to_u64_strict().map_err(DesignError::Codec)?);
            Ok(())
        }
        KiwiFieldType::Named(name) => encode_named(schema, name, value, writer, depth + 1, strict),
    }
}

fn encode_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &KiwiValue,
    writer: &mut ByteWriter,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    let ft = field.field_type.as_ref().ok_or_else(|| {
        DesignError::Codec(format!("Kiwi field `{}` has no field type", field.name))
    })?;
    if !field.is_array {
        return encode_type(schema, ft, value, writer, depth, strict);
    }
    if matches!(ft, KiwiFieldType::Byte) {
        return match value {
            KiwiValue::Bytes(bytes) => writer.write_byte_array(bytes),
            KiwiValue::Array(items) => {
                let mut bytes = Vec::with_capacity(items.len());
                for item in items {
                    bytes.push(item.to_u8_strict().map_err(DesignError::Codec)?);
                }
                writer.write_byte_array(&bytes)
            }
            _ => Err(DesignError::Codec(format!(
                "expected byte array for `{}`, got {value:?}",
                field.name
            ))),
        };
    }
    let items = value.as_array().ok_or_else(|| {
        DesignError::Codec(format!(
            "expected array for `{}`, got {value:?}",
            field.name
        ))
    })?;
    let len = u32::try_from(items.len())
        .map_err(|_| DesignError::Codec("Kiwi array length exceeds u32::MAX".to_owned()))?;
    writer.write_var_uint(len);
    for item in items {
        encode_type(schema, ft, item, writer, depth, strict)?;
    }
    Ok(())
}

fn encode_named(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    writer: &mut ByteWriter,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    check_kiwi_depth(depth)?;
    let def = schema.definition(type_name)?;
    match def.kind {
        KiwiDefKind::Enum => {
            if strict {
                let label = match value {
                    KiwiValue::Enum(label, _) | KiwiValue::String(label) => label.as_str(),
                    _ => {
                        return Err(DesignError::Codec(format!(
                            "strict encode requires known enum variant for `{type_name}`, got {value:?}"
                        )));
                    }
                };
                if label.starts_with("UNKNOWN_") {
                    return Err(DesignError::Codec(format!(
                        "strict encode rejects unknown enum `{label}` for `{type_name}`"
                    )));
                }
                let Some(&num) = def.enum_by_name.get(label) else {
                    return Err(DesignError::Codec(format!(
                        "unknown enum variant `{label}` for `{type_name}`"
                    )));
                };
                writer.write_var_uint(num);
                return Ok(());
            }
            let num = match value {
                KiwiValue::Enum(label, fallback) => {
                    if let Some(&v) = def.enum_by_name.get(label) {
                        v
                    } else if let Some(rest) = label.strip_prefix("UNKNOWN_")
                        && let Ok(parsed) = rest.parse::<u32>()
                    {
                        parsed
                    } else if *fallback != 0 || def.enum_by_value.contains_key(fallback) {
                        *fallback
                    } else {
                        return Err(DesignError::Codec(format!(
                            "unknown enum variant `{label}` for `{type_name}`"
                        )));
                    }
                }
                KiwiValue::String(label) => {
                    if let Some(&v) = def.enum_by_name.get(label) {
                        v
                    } else if let Some(rest) = label.strip_prefix("UNKNOWN_")
                        && let Ok(parsed) = rest.parse::<u32>()
                    {
                        parsed
                    } else {
                        return Err(DesignError::Codec(format!(
                            "unknown enum variant `{label}` for `{type_name}`"
                        )));
                    }
                }
                KiwiValue::Uint(v) => *v,
                KiwiValue::Int(v) => u32::try_from(*v).map_err(|_| {
                    DesignError::Codec(format!("negative enum value {v} for `{type_name}`"))
                })?,
                _ => {
                    return Err(DesignError::Codec(format!(
                        "expected enum value for `{type_name}`, got {value:?}"
                    )));
                }
            };
            writer.write_var_uint(num);
            Ok(())
        }
        KiwiDefKind::Struct => {
            let map = value.as_object().ok_or_else(|| {
                DesignError::Codec(format!(
                    "expected object for struct `{type_name}`, got {value:?}"
                ))
            })?;
            if strict {
                for (k, v) in map {
                    if !matches!(v, KiwiValue::Null) && !def.fields_by_name.contains_key(k) {
                        return Err(DesignError::Codec(format!(
                            "unknown struct field `{type_name}.{k}` in strict encode"
                        )));
                    }
                }
            }
            for field in &def.fields {
                let field_val = map.get(&field.name).ok_or_else(|| {
                    DesignError::Codec(format!(
                        "missing required struct field `{type_name}.{}`",
                        field.name
                    ))
                })?;
                encode_field(schema, field, field_val, writer, depth, strict)?;
            }
            Ok(())
        }
        KiwiDefKind::Message => {
            let map = value.as_object().ok_or_else(|| {
                DesignError::Codec(format!(
                    "expected object for message `{type_name}`, got {value:?}"
                ))
            })?;
            if strict {
                for (k, v) in map {
                    if !matches!(v, KiwiValue::Null) && !def.fields_by_name.contains_key(k) {
                        return Err(DesignError::Codec(format!(
                            "unknown message field `{type_name}.{k}` in strict encode"
                        )));
                    }
                }
            }
            for field in &def.fields {
                if let Some(field_val) = map.get(&field.name)
                    && !matches!(field_val, KiwiValue::Null)
                {
                    writer.write_var_uint(field.value);
                    encode_field(schema, field, field_val, writer, depth, strict)?;
                }
            }
            writer.write_var_uint(0);
            Ok(())
        }
    }
}

pub fn encode_message(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
) -> DesignResult<Vec<u8>> {
    let mut writer = ByteWriter::with_capacity(256);
    encode_named(schema, type_name, value, &mut writer, 0, false)?;
    Ok(writer.into_vec())
}

pub fn encode_message_strict(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
) -> DesignResult<Vec<u8>> {
    let mut writer = ByteWriter::with_capacity(256);
    encode_named(schema, type_name, value, &mut writer, 0, true)?;
    Ok(writer.into_vec())
}

fn transcode_err(
    kind: SchemaTranscodeErrorKind,
    field_path: impl Into<String>,
    message: impl Into<String>,
) -> SchemaTranscodeError {
    SchemaTranscodeError {
        kind,
        field_path: field_path.into(),
        message: message.into(),
    }
}

fn join_path(base: &str, seg: &str) -> String {
    if base.is_empty() {
        seg.to_owned()
    } else {
        format!("{base}.{seg}")
    }
}

fn tc_shape(path: &str, expected: &str, value: &KiwiValue) -> SchemaTranscodeError {
    transcode_err(
        SchemaTranscodeErrorKind::InvalidValueShape,
        path,
        format!("expected {expected}, got {value:?}"),
    )
}

struct TranscodeCtx<'a> {
    source: &'a KiwiSchema,
    target: &'a KiwiSchema,
}

impl<'a> TranscodeCtx<'a> {
    fn check_types_compatible(
        &self,
        src_ft: &KiwiFieldType,
        dst_ft: &KiwiFieldType,
        path: &str,
    ) -> Result<(), SchemaTranscodeError> {
        match (src_ft, dst_ft) {
            (KiwiFieldType::Named(s), KiwiFieldType::Named(d)) => {
                let sdef = self.source.definition(s).map_err(|_| {
                    transcode_err(
                        SchemaTranscodeErrorKind::IncompatibleFieldType,
                        path,
                        format!("source schema missing type `{s}`"),
                    )
                })?;
                let ddef = self.target.definition(d).map_err(|_| {
                    transcode_err(
                        SchemaTranscodeErrorKind::MissingTargetType,
                        path,
                        format!("target schema missing type `{d}`"),
                    )
                })?;
                if sdef.kind != ddef.kind {
                    return Err(transcode_err(
                        SchemaTranscodeErrorKind::IncompatibleFieldType,
                        path,
                        format!(
                            "type kind mismatch: `{s}` ({:?}) vs `{d}` ({:?})",
                            sdef.kind, ddef.kind
                        ),
                    ));
                }
                Ok(())
            }
            (a, b) if a == b => Ok(()),
            _ => Err(transcode_err(
                SchemaTranscodeErrorKind::IncompatibleFieldType,
                path,
                format!("incompatible field types: {src_ft:?} vs {dst_ft:?}"),
            )),
        }
    }

    fn transcode_type(
        &self,
        src_ft: &KiwiFieldType,
        dst_ft: &KiwiFieldType,
        value: &KiwiValue,
        path: &str,
        depth: usize,
    ) -> Result<KiwiValue, SchemaTranscodeError> {
        if depth > MAX_KIWI_DEPTH {
            return Err(transcode_err(
                SchemaTranscodeErrorKind::DepthExceeded,
                path,
                format!("Kiwi transcode depth {depth} exceeds MAX_KIWI_DEPTH"),
            ));
        }
        self.check_types_compatible(src_ft, dst_ft, path)?;
        let shape = |msg| transcode_err(SchemaTranscodeErrorKind::InvalidValueShape, path, msg);
        match (src_ft, dst_ft) {
            (KiwiFieldType::Named(s), KiwiFieldType::Named(d)) => {
                self.transcode_named(s, d, value, path, depth + 1)
            }
            (KiwiFieldType::Bool, KiwiFieldType::Bool) => value
                .as_bool()
                .map(KiwiValue::Bool)
                .ok_or_else(|| tc_shape(path, "bool", value)),
            (KiwiFieldType::Byte, KiwiFieldType::Byte) => {
                value.to_u8_strict().map(KiwiValue::Byte).map_err(shape)
            }
            (KiwiFieldType::Int, KiwiFieldType::Int) => value
                .as_i32()
                .map(KiwiValue::Int)
                .ok_or_else(|| tc_shape(path, "int", value)),
            (KiwiFieldType::Uint, KiwiFieldType::Uint) => match value {
                KiwiValue::Enum(_, _) => Err(tc_shape(path, "uint", value)),
                _ => value
                    .as_u32()
                    .map(KiwiValue::Uint)
                    .ok_or_else(|| tc_shape(path, "uint", value)),
            },
            (KiwiFieldType::Float, KiwiFieldType::Float) => value
                .as_f32()
                .map(KiwiValue::Float)
                .ok_or_else(|| tc_shape(path, "float", value)),
            (KiwiFieldType::String, KiwiFieldType::String) => match value {
                KiwiValue::String(s) => Ok(KiwiValue::String(s.clone())),
                _ => Err(tc_shape(path, "string", value)),
            },
            (KiwiFieldType::Int64, KiwiFieldType::Int64) => {
                value.to_i64_strict().map(KiwiValue::Int64).map_err(shape)
            }
            (KiwiFieldType::Uint64, KiwiFieldType::Uint64) => {
                value.to_u64_strict().map(KiwiValue::Uint64).map_err(shape)
            }
            _ => Err(transcode_err(
                SchemaTranscodeErrorKind::IncompatibleFieldType,
                path,
                format!("incompatible field types: {src_ft:?} vs {dst_ft:?}"),
            )),
        }
    }

    fn transcode_field(
        &self,
        src_field: &KiwiField,
        dst_field: &KiwiField,
        value: &KiwiValue,
        path: &str,
        depth: usize,
    ) -> Result<KiwiValue, SchemaTranscodeError> {
        let (Some(src_ft), Some(dst_ft)) =
            (src_field.field_type.as_ref(), dst_field.field_type.as_ref())
        else {
            return Err(transcode_err(
                SchemaTranscodeErrorKind::IncompatibleFieldType,
                path,
                "field is missing a Kiwi field type",
            ));
        };
        if !dst_field.is_array {
            return self.transcode_type(src_ft, dst_ft, value, path, depth);
        }
        self.check_types_compatible(src_ft, dst_ft, path)?;
        if matches!(dst_ft, KiwiFieldType::Byte) {
            return match value {
                KiwiValue::Bytes(bytes) => Ok(KiwiValue::Bytes(bytes.clone())),
                KiwiValue::Array(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for (idx, item) in items.iter().enumerate() {
                        let b = item.to_u8_strict().map_err(|msg| {
                            transcode_err(
                                SchemaTranscodeErrorKind::InvalidValueShape,
                                format!("{path}[{idx}]"),
                                msg,
                            )
                        })?;
                        out.push(b);
                    }
                    Ok(KiwiValue::Bytes(out))
                }
                _ => Err(tc_shape(path, "byte array", value)),
            };
        }
        let items = value
            .as_array()
            .ok_or_else(|| tc_shape(path, "array", value))?;
        let mut out = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let elem_path = format!("{path}[{idx}]");
            out.push(self.transcode_type(src_ft, dst_ft, item, &elem_path, depth)?);
        }
        Ok(KiwiValue::Array(out))
    }

    fn transcode_named(
        &self,
        src_type: &str,
        dst_type: &str,
        value: &KiwiValue,
        path: &str,
        depth: usize,
    ) -> Result<KiwiValue, SchemaTranscodeError> {
        if depth > MAX_KIWI_DEPTH {
            return Err(transcode_err(
                SchemaTranscodeErrorKind::DepthExceeded,
                path,
                format!("Kiwi transcode depth {depth} exceeds MAX_KIWI_DEPTH"),
            ));
        }
        let err_path = if path.is_empty() { dst_type } else { path };
        let dst_def = self.target.definition(dst_type).map_err(|_| {
            transcode_err(
                SchemaTranscodeErrorKind::MissingTargetType,
                err_path,
                format!("target schema missing type `{dst_type}`"),
            )
        })?;
        let src_def = self.source.definition(src_type).map_err(|_| {
            transcode_err(
                SchemaTranscodeErrorKind::IncompatibleFieldType,
                err_path,
                format!("source schema missing type `{src_type}`"),
            )
        })?;
        if src_def.kind != dst_def.kind {
            return Err(transcode_err(
                SchemaTranscodeErrorKind::IncompatibleFieldType,
                err_path,
                format!(
                    "type kind mismatch: `{src_type}` ({:?}) vs `{dst_type}` ({:?})",
                    src_def.kind, dst_def.kind
                ),
            ));
        }
        match src_def.kind {
            KiwiDefKind::Enum => {
                let variant_name =
                    match value {
                        KiwiValue::Enum(label, _) | KiwiValue::String(label) => {
                            if label.starts_with("UNKNOWN_")
                                || !src_def.enum_by_name.contains_key(label)
                            {
                                return Err(transcode_err(
                                    SchemaTranscodeErrorKind::UnknownSourceEnumDiscriminant,
                                    err_path,
                                    format!(
                                        "unknown source enum variant `{label}` on `{src_type}`"
                                    ),
                                ));
                            }
                            label.as_str()
                        }
                        KiwiValue::Uint(disc) => src_def
                            .enum_by_value
                            .get(disc)
                            .map(String::as_str)
                            .ok_or_else(|| {
                                transcode_err(
                                    SchemaTranscodeErrorKind::UnknownSourceEnumDiscriminant,
                                    err_path,
                                    format!(
                                        "unknown source enum discriminant {disc} on `{src_type}`"
                                    ),
                                )
                            })?,
                        KiwiValue::Int(i) => {
                            let disc = u32::try_from(*i).map_err(|_| {
                                transcode_err(
                                    SchemaTranscodeErrorKind::UnknownSourceEnumDiscriminant,
                                    err_path,
                                    format!("negative enum discriminant {i} on `{src_type}`"),
                                )
                            })?;
                            src_def.enum_by_value.get(&disc).map(String::as_str).ok_or_else(|| {
                            transcode_err(
                                SchemaTranscodeErrorKind::UnknownSourceEnumDiscriminant,
                                err_path,
                                format!("unknown source enum discriminant {disc} on `{src_type}`"),
                            )
                        })?
                        }
                        _ => {
                            return Err(transcode_err(
                                SchemaTranscodeErrorKind::InvalidValueShape,
                                err_path,
                                format!("expected enum value for `{src_type}`, got {value:?}"),
                            ));
                        }
                    };
                let Some(&target_disc) = dst_def.enum_by_name.get(variant_name) else {
                    return Err(transcode_err(
                        SchemaTranscodeErrorKind::MissingTargetEnumVariant,
                        err_path,
                        format!("target enum `{dst_type}` missing variant `{variant_name}`"),
                    ));
                };
                Ok(KiwiValue::Enum(variant_name.to_owned(), target_disc))
            }
            KiwiDefKind::Message | KiwiDefKind::Struct => {
                let map = value.as_object().ok_or_else(|| {
                    transcode_err(
                        SchemaTranscodeErrorKind::InvalidValueShape,
                        err_path,
                        format!("expected object for `{src_type}`, got {value:?}"),
                    )
                })?;
                let mut out = BTreeMap::new();
                for (k, v) in map {
                    if src_def.kind == KiwiDefKind::Message && matches!(v, KiwiValue::Null) {
                        continue;
                    }
                    let field_path = join_path(path, k);
                    let Some(&dst_idx) = dst_def.fields_by_name.get(k) else {
                        return Err(transcode_err(
                            SchemaTranscodeErrorKind::SourceOnlyField,
                            field_path,
                            format!("target `{dst_type}` missing field `{k}`"),
                        ));
                    };
                    let Some(&src_idx) = src_def.fields_by_name.get(k) else {
                        return Err(transcode_err(
                            SchemaTranscodeErrorKind::SourceOnlyField,
                            field_path,
                            format!("source `{src_type}` missing field `{k}`"),
                        ));
                    };
                    let src_field = &src_def.fields[src_idx];
                    let dst_field = &dst_def.fields[dst_idx];
                    if src_field.is_array != dst_field.is_array {
                        return Err(transcode_err(
                            SchemaTranscodeErrorKind::ArrayMismatch,
                            field_path,
                            format!("array mismatch on `{dst_type}.{k}`"),
                        ));
                    }
                    let tv = self.transcode_field(src_field, dst_field, v, &field_path, depth)?;
                    out.insert(k.clone(), tv);
                }
                if dst_def.kind == KiwiDefKind::Struct {
                    for dst_field in &dst_def.fields {
                        if !out.contains_key(&dst_field.name) {
                            return Err(transcode_err(
                                SchemaTranscodeErrorKind::InvalidValueShape,
                                join_path(path, &dst_field.name),
                                format!(
                                    "missing required struct field `{dst_type}.{}`",
                                    dst_field.name
                                ),
                            ));
                        }
                    }
                }
                Ok(KiwiValue::Object(out))
            }
        }
    }
}

pub fn transcode_value_between_schemas(
    source_schema: &KiwiSchema,
    target_schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
) -> Result<KiwiValue, SchemaTranscodeError> {
    let ctx = TranscodeCtx {
        source: source_schema,
        target: target_schema,
    };
    ctx.transcode_named(type_name, type_name, value, "", 0)
}
