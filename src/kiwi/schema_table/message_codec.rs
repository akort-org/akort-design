use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::{ByteReader, ByteWriter, finalize_budgeted_vec, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

pub use super::transcode::{
    SchemaTranscodeError, SchemaTranscodeErrorKind, transcode_value_between_schemas,
    transcode_value_between_schemas_with_budget, try_transcode_value_between_schemas_with_budget,
};
use super::{
    KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAP_ENTRY_BASE_BYTES,
    MAX_KIWI_ARRAY_LEN, SchemaView, check_kiwi_depth, checked_array_bytes, clone_str_budgeted,
    ensure_fits_budget, push_budgeted,
};
pub use super::{
    kiwi_to_property, property_to_kiwi, property_to_kiwi_for_field, property_to_kiwi_for_type,
};

fn codec(msg: impl Into<String>) -> DesignError {
    DesignError::Codec(msg.into())
}

pub(super) fn is_zero_size_struct<'s, V: SchemaView<'s>>(view: V, field: V::Field) -> bool {
    let Some(KiwiFieldType::Named(name)) = &view.kiwi_field(field).field_type else {
        return false;
    };
    view.target(field, name).is_ok_and(|def| {
        let def = view.kiwi_def(def);
        def.kind == KiwiDefKind::Struct && def.fields.is_empty()
    })
}

pub(super) struct DecodeState<'a> {
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    node_changes_decoded: usize,
    max_node_changes: usize,
}

impl<'a> DecodeState<'a> {
    pub(super) fn new(
        budget: &'a RequestMemoryBudget,
        max_node_changes: usize,
    ) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(0)?,
            node_changes_decoded: 0,
            max_node_changes,
        })
    }

    pub(super) fn reserve(&mut self, additional: usize) -> DesignResult<()> {
        reserve_additional(self.budget, &mut self.reservation, additional)
    }

    pub(super) fn push<T>(&mut self, vec: &mut Vec<T>, item: T, len: usize) -> DesignResult<()> {
        push_budgeted(vec, item, len, self.budget, &mut self.reservation)
    }

    pub(super) fn into_reservation(self) -> MemoryReservation {
        self.reservation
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

fn decode_type<'s, V: SchemaView<'s>>(
    view: V,
    field: V::Field,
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
        KiwiFieldType::Named(name) => {
            check_kiwi_depth(depth + 1)?;
            decode_def(view, view.target(field, name)?, reader, depth + 1, state)
        }
    }
}

pub(super) fn decode_field<'s, V: SchemaView<'s>>(
    view: V,
    view_field: V::Field,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    let field = view.kiwi_field(view_field);
    let ft = field
        .field_type
        .as_ref()
        .ok_or_else(|| codec(format!("Kiwi field `{}` has no field type", field.name)))?;
    if !field.is_array {
        return decode_type(view, view_field, ft, reader, depth, state);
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
    let is_node_changes = field.name == "nodeChanges";
    let len = read_array_len(view, view_field, reader, state)?;
    let mut items = Vec::new();
    for _ in 0..len {
        if is_node_changes {
            state.node_changes_decoded = state.node_changes_decoded.saturating_add(1);
            state.check_node_changes(state.node_changes_decoded)?;
        }
        let item = decode_type(view, view_field, ft, reader, depth, state)?;
        state.push(&mut items, item, len)?;
    }
    Ok(KiwiValue::Array(items))
}

/// Reads and checks the length of an array of non-byte items before anything is allocated for it.
pub(super) fn read_array_len<'s, V: SchemaView<'s>>(
    view: V,
    view_field: V::Field,
    reader: &mut ByteReader<'_>,
    state: &DecodeState<'_>,
) -> DesignResult<usize> {
    let name = &view.kiwi_field(view_field).name;
    let len = reader.read_var_uint()? as usize;
    if name == "nodeChanges" {
        state.check_node_changes(state.node_changes_decoded.saturating_add(len).max(len))?;
    }
    if !is_zero_size_struct(view, view_field) && len > reader.remaining() {
        return Err(codec(format!(
            "Kiwi array `{name}` length {len} exceeds remaining {} bytes",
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
    Ok(len)
}

pub(super) fn insert_decoded_field<'s, V: SchemaView<'s>>(
    obj: &mut BTreeMap<String, KiwiValue>,
    view: V,
    field: V::Field,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<()> {
    let name = &view.kiwi_field(field).name;
    if !obj.contains_key(name) {
        state.reserve(MAP_ENTRY_BASE_BYTES.saturating_add(name.len()))?;
    }
    let val = decode_field(view, field, reader, depth, state)?;
    obj.insert(name.clone(), val);
    Ok(())
}

fn decode_def<'s, V: SchemaView<'s>>(
    view: V,
    view_def: V::Def,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    let def = view.kiwi_def(view_def);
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
            for idx in 0..def.fields.len() {
                let field = view.field_at(view_def, idx);
                insert_decoded_field(&mut obj, view, field, reader, depth, state)?;
            }
            Ok(KiwiValue::Object(obj))
        }
        KiwiDefKind::Message => {
            let mut obj = BTreeMap::new();
            while let Some(field) = next_message_field(view, view_def, reader)? {
                insert_decoded_field(&mut obj, view, field, reader, depth, state)?;
            }
            Ok(KiwiValue::Object(obj))
        }
    }
}

/// Reads the next field id of a message; `None` is the terminator.
pub(super) fn next_message_field<'s, V: SchemaView<'s>>(
    view: V,
    def: V::Def,
    reader: &mut ByteReader<'_>,
) -> DesignResult<Option<V::Field>> {
    let field_id = reader.read_var_uint()?;
    if field_id == 0 {
        return Ok(None);
    }
    let field = view.field_by_id(def, field_id).ok_or_else(|| {
        codec(format!(
            "unknown Kiwi field id {field_id} on message `{}`",
            view.kiwi_def(def).name
        ))
    })?;
    Ok(Some(field))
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
    let def = schema.definition(type_name)?;
    let value = decode_def(schema, def, &mut reader, 0, &mut state)?;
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

pub fn decode_message_exact_with_limits(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    decode_view_exact(schema, type_name, bytes, budget, limits)
}

/// [`decode_message_exact_with_limits`] for any [`SchemaView`].
pub(crate) fn decode_view_exact<'s, V: SchemaView<'s>>(
    view: V,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let mut state = DecodeState::new(budget, limits.max_node_changes)?;
    state.reserve(std::mem::size_of::<KiwiValue>())?;
    let def = view.def_named(type_name)?;
    let value = decode_def(view, def, &mut reader, 0, &mut state)?;
    require_consumed(&reader, type_name)?;
    Ok((value, state.reservation))
}

pub(super) fn require_consumed(reader: &ByteReader<'_>, type_name: &str) -> DesignResult<()> {
    if reader.remaining() != 0 {
        return Err(codec(format!(
            "trailing {} unread byte(s) after Kiwi `{type_name}`",
            reader.remaining()
        )));
    }
    Ok(())
}

pub fn decode_message_exact_with_budget(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    decode_message_exact_with_limits(schema, type_name, bytes, budget, &DesignLimits::default())
}

pub fn decode_message_exact(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
) -> DesignResult<KiwiValue> {
    let budget = RequestMemoryBudget::default();
    let (value, _reservation) =
        decode_message_exact_with_budget(schema, type_name, bytes, &budget)?;
    Ok(value)
}

pub fn decode_field_exact_with_limits(
    schema: &KiwiSchema,
    field: &KiwiField,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let mut state = DecodeState::new(budget, limits.max_node_changes)?;
    state.reserve(std::mem::size_of::<KiwiValue>())?;
    let value = decode_field(schema, field, &mut reader, 0, &mut state)?;
    if reader.remaining() != 0 {
        return Err(codec(format!(
            "trailing {} unread byte(s) after Kiwi field `{}`",
            reader.remaining(),
            field.name
        )));
    }
    Ok((value, state.reservation))
}

fn var_uint_len(v: u32) -> usize {
    (32 - v.max(1).leading_zeros() as usize).div_ceil(7)
}

fn var_uint64_len(v: u64) -> usize {
    (64 - v.max(1).leading_zeros() as usize).div_ceil(7).min(9)
}

struct EncodeWriter<'a> {
    w: ByteWriter,
    budget: Option<(&'a RequestMemoryBudget, MemoryReservation)>,
}

impl EncodeWriter<'_> {
    fn reserve(&mut self, add: usize) -> DesignResult<()> {
        let Some((b, res)) = self.budget.as_mut() else {
            return Ok(());
        };
        let need = self
            .w
            .len()
            .checked_add(add)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: b.limit_bytes() as u64,
            })?;
        if add == 0 || need <= self.w.capacity() {
            return Ok(());
        }
        let cur = self.w.capacity();
        let cap_lim = cur.saturating_add(b.remaining_bytes());
        let mut tgt = if need > cap_lim {
            need
        } else {
            cur.saturating_mul(2).max(need).min(cap_lim)
        };
        if let Err(err) = reserve_additional(b, res, tgt.saturating_sub(cur)) {
            if tgt > need {
                reserve_additional(b, res, need.saturating_sub(cur))?;
                tgt = need;
            } else {
                return Err(err);
            }
        }
        self.w.reserve_exact(tgt.saturating_sub(self.w.len()));
        if self.w.capacity() > tgt {
            reserve_additional(b, res, self.w.capacity() - tgt)?;
        }
        Ok(())
    }
    fn w_byte(&mut self, b: u8) -> DesignResult<()> {
        self.reserve(1)?;
        self.w.write_byte(b);
        Ok(())
    }
    fn w_var_uint(&mut self, v: u32) -> DesignResult<()> {
        self.reserve(var_uint_len(v))?;
        self.w.write_var_uint(v);
        Ok(())
    }
}

fn encode_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    value: &KiwiValue,
    writer: &mut EncodeWriter<'_>,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    check_kiwi_depth(depth)?;
    let exp = |t: &str| codec(format!("expected {t}, got {value:?}"));
    match ft {
        KiwiFieldType::Bool => writer.w_byte(u8::from(value.as_bool().ok_or_else(|| exp("bool"))?)),
        KiwiFieldType::Byte => writer.w_byte(value.to_u8_strict().map_err(codec)?),
        KiwiFieldType::Int => {
            let v = value.as_i32().ok_or_else(|| exp("int"))?;
            writer.w_var_uint(((v << 1) ^ (v >> 31)) as u32)
        }
        KiwiFieldType::Uint => writer.w_var_uint(value.as_u32().ok_or_else(|| exp("uint"))?),
        KiwiFieldType::Float => {
            let v = value.as_f32().ok_or_else(|| exp("float"))?;
            writer.reserve(if (v.to_bits().rotate_left(9) & 0xff) == 0 {
                1
            } else {
                4
            })?;
            writer.w.write_var_float(v);
            Ok(())
        }
        KiwiFieldType::String => {
            let s = value.as_str().ok_or_else(|| exp("string"))?;
            writer.reserve(s.len().saturating_add(1))?;
            writer.w.write_string(s)
        }
        KiwiFieldType::Int64 => {
            let v = value.to_i64_strict().map_err(codec)?;
            writer.reserve(var_uint64_len(((v << 1) ^ (v >> 63)) as u64))?;
            writer.w.write_var_int64(v);
            Ok(())
        }
        KiwiFieldType::Uint64 => {
            let v = value.to_u64_strict().map_err(codec)?;
            writer.reserve(var_uint64_len(v))?;
            writer.w.write_var_uint64(v);
            Ok(())
        }
        KiwiFieldType::Named(name) => encode_named(schema, name, value, writer, depth + 1, strict),
    }
}

fn encode_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &KiwiValue,
    writer: &mut EncodeWriter<'_>,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    let ft = field
        .field_type
        .as_ref()
        .ok_or_else(|| codec(format!("Kiwi field `{}` has no field type", field.name)))?;
    if !field.is_array {
        return encode_type(schema, ft, value, writer, depth, strict);
    }
    if matches!(ft, KiwiFieldType::Byte) {
        return match value {
            KiwiValue::Bytes(bytes) => {
                let len = u32::try_from(bytes.len())
                    .map_err(|_| codec("Kiwi byte array exceeds u32::MAX"))?;
                writer.reserve(var_uint_len(len).saturating_add(bytes.len()))?;
                writer.w.write_byte_array(bytes)
            }
            KiwiValue::Array(items) => {
                let len = u32::try_from(items.len())
                    .map_err(|_| codec("Kiwi byte array exceeds u32::MAX"))?;
                writer.reserve(var_uint_len(len).saturating_add(items.len()))?;
                writer.w.write_var_uint(len);
                for item in items {
                    writer.w.write_byte(item.to_u8_strict().map_err(codec)?);
                }
                Ok(())
            }
            _ => Err(codec(format!(
                "expected byte array for `{}`, got {value:?}",
                field.name
            ))),
        };
    }
    let items = value.as_array().ok_or_else(|| {
        codec(format!(
            "expected array for `{}`, got {value:?}",
            field.name
        ))
    })?;
    let len =
        u32::try_from(items.len()).map_err(|_| codec("Kiwi array length exceeds u32::MAX"))?;
    writer.w_var_uint(len)?;
    for item in items {
        encode_type(schema, ft, item, writer, depth, strict)?;
    }
    Ok(())
}

fn encode_named(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    writer: &mut EncodeWriter<'_>,
    depth: usize,
    strict: bool,
) -> DesignResult<()> {
    check_kiwi_depth(depth)?;
    let def = schema.definition(type_name)?;
    match def.kind {
        KiwiDefKind::Enum => {
            let unk = |l: &str| codec(format!("unknown enum variant `{l}` for `{type_name}`"));
            let num = if strict {
                let label = match value {
                    KiwiValue::Enum(l, _) | KiwiValue::String(l) => l.as_str(),
                    _ => {
                        return Err(codec(format!(
                            "strict encode requires known enum variant for `{type_name}`"
                        )));
                    }
                };
                if label.starts_with("UNKNOWN_") {
                    return Err(codec(format!(
                        "strict encode rejects unknown enum `{label}` for `{type_name}`"
                    )));
                }
                *def.enum_by_name.get(label).ok_or_else(|| unk(label))?
            } else {
                let lookup = |l: &str| {
                    def.enum_by_name.get(l).copied().or_else(|| {
                        l.strip_prefix("UNKNOWN_")
                            .and_then(|r| r.parse::<u32>().ok())
                    })
                };
                match value {
                    KiwiValue::Enum(l, fb) => lookup(l)
                        .or_else(|| (*fb != 0 || def.enum_by_value.contains_key(fb)).then_some(*fb))
                        .ok_or_else(|| unk(l))?,
                    KiwiValue::String(l) => lookup(l).ok_or_else(|| unk(l))?,
                    KiwiValue::Uint(v) => *v,
                    KiwiValue::Int(v) => u32::try_from(*v)
                        .map_err(|_| codec(format!("negative enum value {v} for `{type_name}`")))?,
                    _ => {
                        return Err(codec(format!(
                            "expected enum value for `{type_name}`, got {value:?}"
                        )));
                    }
                }
            };
            writer.w_var_uint(num)
        }
        KiwiDefKind::Struct | KiwiDefKind::Message => {
            let lbl = if def.kind == KiwiDefKind::Struct {
                "struct"
            } else {
                "message"
            };
            let map = value.as_object().ok_or_else(|| {
                codec(format!(
                    "expected object for {lbl} `{type_name}`, got {value:?}"
                ))
            })?;
            if strict {
                for (k, v) in map {
                    if !matches!(v, KiwiValue::Null) && !def.fields_by_name.contains_key(k) {
                        return Err(codec(format!(
                            "unknown {lbl} field `{type_name}.{k}` in strict encode"
                        )));
                    }
                }
            }
            if def.kind == KiwiDefKind::Struct {
                for field in &def.fields {
                    let fv = map.get(&field.name).ok_or_else(|| {
                        codec(format!(
                            "missing required struct field `{type_name}.{}`",
                            field.name
                        ))
                    })?;
                    encode_field(schema, field, fv, writer, depth, strict)?;
                }
            } else {
                for field in &def.fields {
                    if let Some(fv) = map.get(&field.name)
                        && !matches!(fv, KiwiValue::Null)
                    {
                        writer.w_var_uint(field.value)?;
                        encode_field(schema, field, fv, writer, depth, strict)?;
                    }
                }
                writer.w_byte(0)?;
            }
            Ok(())
        }
    }
}

fn encode_unbudgeted(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    strict: bool,
) -> DesignResult<Vec<u8>> {
    let mut writer = EncodeWriter {
        w: ByteWriter::with_capacity(256),
        budget: None,
    };
    encode_named(schema, type_name, value, &mut writer, 0, strict)?;
    Ok(writer.w.into_vec())
}

fn encode_budgeted(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
    strict: bool,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let mut writer = EncodeWriter {
        w: ByteWriter::new(),
        budget: Some((budget, budget.try_reserve(0)?)),
    };
    encode_named(schema, type_name, value, &mut writer, 0, strict)?;
    let (_, mut res) = writer
        .budget
        .ok_or_else(|| codec("missing budget reservation in budgeted encode"))?;
    let mut out = writer.w.into_vec();
    finalize_budgeted_vec(&mut out, 0, budget, &mut res)?;
    Ok((out, res))
}

pub fn encode_message(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
) -> DesignResult<Vec<u8>> {
    encode_unbudgeted(schema, type_name, value, false)
}

pub fn encode_message_strict(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
) -> DesignResult<Vec<u8>> {
    encode_unbudgeted(schema, type_name, value, true)
}

pub fn encode_message_with_budget(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    encode_budgeted(schema, type_name, value, budget, false)
}

pub fn encode_message_strict_with_budget(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    encode_budgeted(schema, type_name, value, budget, true)
}

pub fn encode_field_with_budget(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let mut writer = EncodeWriter {
        w: ByteWriter::new(),
        budget: Some((budget, budget.try_reserve(0)?)),
    };
    encode_field(schema, field, value, &mut writer, 0, false)?;
    let (_, mut res) = writer
        .budget
        .ok_or_else(|| codec("missing budget reservation in budgeted encode"))?;
    let mut out = writer.w.into_vec();
    finalize_budgeted_vec(&mut out, 0, budget, &mut res)?;
    Ok((out, res))
}
