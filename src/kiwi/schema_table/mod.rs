pub mod message_codec;
pub mod schema_codec;
mod select;
mod skip;
mod transcode;
mod view;

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::PropertyValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

pub(crate) use message_codec::decode_view_exact;
pub(crate) use select::{FieldSelection, decode_selected_exact};
pub(crate) use skip::{skip_field, walk_def_fields};
pub(crate) use view::{SchemaIndex, SchemaView};

pub use message_codec::{
    decode_field_exact_with_limits, decode_message, decode_message_exact,
    decode_message_exact_with_budget, decode_message_exact_with_limits, decode_message_with_budget,
    decode_message_with_limits, encode_field_with_budget, encode_message, encode_message_strict,
    encode_message_strict_with_budget, encode_message_with_budget,
};
pub use schema_codec::{
    decode_binary_schema, decode_binary_schema_with_budget, decode_binary_schema_with_limits,
    encode_binary_schema, try_default_fig_schema,
};
pub use transcode::{
    SchemaTranscodeError, SchemaTranscodeErrorKind, transcode_value_between_schemas,
    transcode_value_between_schemas_with_budget, try_transcode_value_between_schemas_with_budget,
};

pub const MAX_KIWI_DEPTH: usize = 128;
pub(crate) const MAX_KIWI_ARRAY_LEN: usize = 1_048_576;
pub(crate) const MAX_INITIAL_VEC_CAP: usize = 4_096;
pub(crate) const MAP_ENTRY_BASE_BYTES: usize =
    std::mem::size_of::<String>() + std::mem::size_of::<KiwiValue>();

pub(crate) const PRIMITIVE_TYPES: [KiwiFieldType; 8] = [
    KiwiFieldType::Bool,
    KiwiFieldType::Byte,
    KiwiFieldType::Int,
    KiwiFieldType::Uint,
    KiwiFieldType::Float,
    KiwiFieldType::String,
    KiwiFieldType::Int64,
    KiwiFieldType::Uint64,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KiwiDefKind {
    Enum,
    Struct,
    Message,
}

impl KiwiDefKind {
    pub(crate) fn from_byte(b: u8) -> DesignResult<Self> {
        match b {
            0 => Ok(Self::Enum),
            1 => Ok(Self::Struct),
            2 => Ok(Self::Message),
            other => Err(DesignError::Codec(format!(
                "invalid Kiwi schema definition kind: {other}"
            ))),
        }
    }

    pub(crate) fn to_byte(self) -> u8 {
        match self {
            Self::Enum => 0,
            Self::Struct => 1,
            Self::Message => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KiwiFieldType {
    Bool,
    Byte,
    Int,
    Uint,
    Float,
    String,
    Int64,
    Uint64,
    Named(String),
}

impl KiwiFieldType {
    pub(crate) fn primitive_index(&self) -> Option<i32> {
        match self {
            Self::Bool => Some(0),
            Self::Byte => Some(1),
            Self::Int => Some(2),
            Self::Uint => Some(3),
            Self::Float => Some(4),
            Self::String => Some(5),
            Self::Int64 => Some(6),
            Self::Uint64 => Some(7),
            Self::Named(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiwiField {
    pub name: String,
    pub field_type: Option<KiwiFieldType>,
    pub is_array: bool,
    pub value: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiwiDef {
    pub name: String,
    pub kind: KiwiDefKind,
    pub fields: Vec<KiwiField>,
    pub fields_by_id: BTreeMap<u32, usize>,
    pub fields_by_name: BTreeMap<String, usize>,
    pub enum_by_value: BTreeMap<u32, String>,
    pub enum_by_name: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiwiSchema {
    pub defs: Vec<KiwiDef>,
    pub defs_by_name: BTreeMap<String, usize>,
}

impl KiwiSchema {
    pub fn definition(&self, name: &str) -> DesignResult<&KiwiDef> {
        Ok(&self.defs[self.definition_index(name)?])
    }

    fn definition_index(&self, name: &str) -> DesignResult<usize> {
        self.defs_by_name
            .get(name)
            .copied()
            .ok_or_else(|| DesignError::Codec(format!("Kiwi schema missing type `{name}`")))
    }

    pub fn field_of(&self, type_name: &str, field_name: &str) -> Option<&KiwiField> {
        let def = self.definition(type_name).ok()?;
        let idx = def.fields_by_name.get(field_name).copied()?;
        Some(&def.fields[idx])
    }

    pub fn enum_value(&self, enum_name: &str, variant: &str) -> Option<u32> {
        let def = self.definition(enum_name).ok()?;
        def.enum_by_name.get(variant).copied()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KiwiValue {
    Null,
    Bool(bool),
    Byte(u8),
    Int(i32),
    Uint(u32),
    Int64(i64),
    Uint64(u64),
    Float(f32),
    String(String),
    Bytes(Vec<u8>),
    Enum(String, u32),
    Array(Vec<KiwiValue>),
    Object(BTreeMap<String, KiwiValue>),
}

impl KiwiValue {
    pub fn as_object(&self) -> Option<&BTreeMap<String, KiwiValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[KiwiValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::Enum(s, _) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Float(v) => Some(*v),
            Self::Int(v) => Some(*v as f32),
            Self::Uint(v) => Some(*v as f32),
            Self::Byte(v) => Some(f32::from(*v)),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Uint(v) => Some(*v),
            Self::Byte(v) => Some(u32::from(*v)),
            Self::Int(v) => u32::try_from(*v).ok(),
            Self::Uint64(v) => u32::try_from(*v).ok(),
            Self::Enum(_, v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Byte(v) => Some(i32::from(*v)),
            Self::Uint(v) => i32::try_from(*v).ok(),
            Self::Int64(v) => i32::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    pub fn field(&self, name: &str) -> Option<&KiwiValue> {
        self.as_object()?.get(name)
    }

    pub fn enum_named(name: impl Into<String>) -> Self {
        Self::Enum(name.into(), 0)
    }

    pub(crate) fn to_u8_strict(&self) -> Result<u8, String> {
        match self {
            Self::Byte(v) => Ok(*v),
            Self::Uint(v) => u8::try_from(*v).map_err(|_| format!("byte out of range: {v}")),
            Self::Int(v) => u8::try_from(*v).map_err(|_| format!("byte out of range: {v}")),
            _ => Err(format!("expected byte, got {self:?}")),
        }
    }

    pub(crate) fn to_i64_strict(&self) -> Result<i64, String> {
        match self {
            Self::Int64(v) => Ok(*v),
            Self::Int(v) => Ok(i64::from(*v)),
            Self::Uint(v) => Ok(i64::from(*v)),
            Self::Uint64(v) => i64::try_from(*v).map_err(|_| format!("int64 out of range: {v}")),
            _ => Err(format!("expected int64, got {self:?}")),
        }
    }

    pub(crate) fn to_u64_strict(&self) -> Result<u64, String> {
        match self {
            Self::Uint64(v) => Ok(*v),
            Self::Uint(v) => Ok(u64::from(*v)),
            Self::Int(v) => u64::try_from(*v).map_err(|_| format!("uint64 out of range: {v}")),
            Self::Int64(v) => u64::try_from(*v).map_err(|_| format!("uint64 out of range: {v}")),
            _ => Err(format!("expected uint64, got {self:?}")),
        }
    }
}

pub(crate) fn check_kiwi_depth(depth: usize) -> DesignResult<()> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    Ok(())
}

pub(crate) fn checked_array_bytes(
    count: usize,
    elem_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<usize> {
    count
        .checked_mul(elem_bytes)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })
}

pub(crate) fn ensure_fits_budget(
    budget: &RequestMemoryBudget,
    required: usize,
) -> DesignResult<()> {
    if required > budget.remaining_bytes() {
        let actual = (budget.current_bytes() as u64).saturating_add(required as u64);
        return Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max: budget.limit_bytes() as u64,
        });
    }
    Ok(())
}

pub(crate) fn clone_str_budgeted(
    s: &str,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<String> {
    reserve_additional(budget, reservation, s.len())?;
    let mut out = String::new();
    out.reserve_exact(s.len());
    out.push_str(s);
    if out.capacity() > s.len() {
        reserve_additional(budget, reservation, out.capacity() - s.len())?;
    }
    Ok(out)
}

pub(crate) fn alloc_exact_vec_budgeted<T>(
    count: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<T>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes = checked_array_bytes(count, std::mem::size_of::<T>(), budget)?;
    reserve_additional(budget, reservation, bytes)?;
    let mut out = Vec::new();
    out.reserve_exact(count);
    if out.capacity() > count {
        let extra = checked_array_bytes(out.capacity() - count, std::mem::size_of::<T>(), budget)?;
        reserve_additional(budget, reservation, extra)?;
    }
    Ok(out)
}

pub(crate) fn push_budgeted<T>(
    vec: &mut Vec<T>,
    value: T,
    target_len: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    if vec.len() == vec.capacity() {
        let current_cap = vec.capacity();
        let next_cap = if current_cap == 0 {
            target_len.clamp(1, MAX_INITIAL_VEC_CAP)
        } else {
            current_cap
                .saturating_mul(2)
                .min(target_len.max(current_cap.saturating_add(1)))
        };
        let delta_slots = next_cap.saturating_sub(current_cap);
        let delta_bytes = checked_array_bytes(delta_slots, std::mem::size_of::<T>(), budget)?;
        reserve_additional(budget, reservation, delta_bytes)?;
        vec.reserve_exact(next_cap.saturating_sub(vec.len()));
        if vec.capacity() > next_cap {
            let extra_bytes =
                checked_array_bytes(vec.capacity() - next_cap, std::mem::size_of::<T>(), budget)?;
            reserve_additional(budget, reservation, extra_bytes)?;
        }
    }
    vec.push(value);
    Ok(())
}

fn single_prop_obj(key: &str, val: PropertyValue) -> PropertyValue {
    let mut map = BTreeMap::new();
    map.insert(key.to_owned(), val);
    PropertyValue::Object(map)
}

fn parse_kiwi_float_tag(tag: &str) -> DesignResult<f32> {
    match tag {
        "NaN" => Ok(f32::NAN),
        "Infinity" => Ok(f32::INFINITY),
        "-Infinity" => Ok(f32::NEG_INFINITY),
        other => Err(DesignError::Codec(format!(
            "invalid $kiwiFloat tag: {other}"
        ))),
    }
}

fn decode_kiwi_bytes_b64(b64: &str) -> DesignResult<Vec<u8>> {
    BASE64_STANDARD
        .decode(b64)
        .map_err(|err| DesignError::Codec(format!("invalid $kiwiBytes base64: {err}")))
}

pub fn kiwi_to_property(value: &KiwiValue) -> PropertyValue {
    match value {
        KiwiValue::Null => PropertyValue::Null,
        KiwiValue::Bool(b) => PropertyValue::Bool(*b),
        KiwiValue::Byte(b) => PropertyValue::Uint(u64::from(*b)),
        KiwiValue::Int(v) => PropertyValue::Int(i64::from(*v)),
        KiwiValue::Uint(v) => PropertyValue::Uint(u64::from(*v)),
        KiwiValue::Int64(v) => PropertyValue::Int(*v),
        KiwiValue::Uint64(v) => PropertyValue::Uint(*v),
        KiwiValue::Float(f) => {
            if f.is_finite() {
                PropertyValue::Float(f64::from(*f))
            } else {
                let tag = if f.is_nan() {
                    "NaN"
                } else if f.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                single_prop_obj("$kiwiFloat", PropertyValue::String(tag.to_owned()))
            }
        }
        KiwiValue::String(s) => PropertyValue::String(s.clone()),
        KiwiValue::Bytes(bytes) => single_prop_obj(
            "$kiwiBytes",
            PropertyValue::String(BASE64_STANDARD.encode(bytes)),
        ),
        KiwiValue::Enum(name, num) => {
            if name.starts_with("UNKNOWN_") {
                single_prop_obj("$kiwiEnum", PropertyValue::Uint(u64::from(*num)))
            } else {
                PropertyValue::String(name.clone())
            }
        }
        KiwiValue::Array(items) => {
            PropertyValue::Array(items.iter().map(kiwi_to_property).collect())
        }
        KiwiValue::Object(map) => PropertyValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), kiwi_to_property(v)))
                .collect(),
        ),
    }
}

pub fn property_to_kiwi(value: &PropertyValue) -> DesignResult<KiwiValue> {
    match value {
        PropertyValue::Null => Ok(KiwiValue::Null),
        PropertyValue::Bool(b) => Ok(KiwiValue::Bool(*b)),
        PropertyValue::Uint(u) => {
            Ok(u32::try_from(*u).map_or(KiwiValue::Uint64(*u), KiwiValue::Uint))
        }
        PropertyValue::Int(i) => {
            if let Ok(u32_val) = u32::try_from(*i) {
                Ok(KiwiValue::Uint(u32_val))
            } else if let Ok(i32_val) = i32::try_from(*i) {
                Ok(KiwiValue::Int(i32_val))
            } else if let Ok(u64_val) = u64::try_from(*i) {
                Ok(KiwiValue::Uint64(u64_val))
            } else {
                Ok(KiwiValue::Int64(*i))
            }
        }
        PropertyValue::Float(f) => Ok(KiwiValue::Float(*f as f32)),
        PropertyValue::String(s) => Ok(KiwiValue::String(s.clone())),
        PropertyValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(property_to_kiwi(item)?);
            }
            Ok(KiwiValue::Array(out))
        }
        PropertyValue::Object(map) => {
            if map.len() == 1 {
                if let Some(tag) = map.get("$kiwiFloat").and_then(PropertyValue::as_str) {
                    return Ok(KiwiValue::Float(parse_kiwi_float_tag(tag)?));
                }
                if let Some(b64) = map.get("$kiwiBytes").and_then(PropertyValue::as_str) {
                    return Ok(KiwiValue::Bytes(decode_kiwi_bytes_b64(b64)?));
                }
                if let Some(num) = map.get("$kiwiEnum").and_then(PropertyValue::as_u64) {
                    let v = u32::try_from(num)
                        .map_err(|_| DesignError::Codec(format!("$kiwiEnum overflow: {num}")))?;
                    return Ok(KiwiValue::Enum(format!("UNKNOWN_{v}"), v));
                }
            }
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), property_to_kiwi(v)?);
            }
            Ok(KiwiValue::Object(out))
        }
    }
}

pub fn property_to_kiwi_for_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &PropertyValue,
) -> DesignResult<KiwiValue> {
    property_to_kiwi_for_field_inner(schema, field, value, 0)
}

fn property_to_kiwi_for_field_inner(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &PropertyValue,
    depth: usize,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    let Some(ft) = field.field_type.as_ref() else {
        return property_to_kiwi(value);
    };
    if field.is_array {
        if matches!(ft, KiwiFieldType::Byte) {
            if let Some(b64) = value
                .as_object()
                .and_then(|m| m.get("$kiwiBytes"))
                .and_then(PropertyValue::as_str)
            {
                return Ok(KiwiValue::Bytes(decode_kiwi_bytes_b64(b64)?));
            }
            if let Some(arr) = value.as_array() {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let n = item.as_u64().ok_or_else(|| {
                        DesignError::Codec("expected byte integer in byte array".to_owned())
                    })?;
                    let b = u8::try_from(n)
                        .map_err(|_| DesignError::Codec(format!("byte out of range: {n}")))?;
                    out.push(b);
                }
                return Ok(KiwiValue::Bytes(out));
            }
            return Err(DesignError::Codec(format!(
                "expected byte array property for `{}`",
                field.name
            )));
        }
        let arr = value.as_array().ok_or_else(|| {
            DesignError::Codec(format!("expected property array for `{}`", field.name))
        })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(property_to_kiwi_for_type(schema, ft, item, depth + 1)?);
        }
        return Ok(KiwiValue::Array(out));
    }
    property_to_kiwi_for_type(schema, ft, value, depth + 1)
}

pub fn property_to_kiwi_for_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    value: &PropertyValue,
    depth: usize,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    match ft {
        KiwiFieldType::Bool => value
            .as_bool()
            .map(KiwiValue::Bool)
            .ok_or_else(|| DesignError::Codec(format!("expected bool property, got {value:?}"))),
        KiwiFieldType::Byte => {
            let n = value.as_u64().ok_or_else(|| {
                DesignError::Codec(format!("expected byte property, got {value:?}"))
            })?;
            u8::try_from(n)
                .map(KiwiValue::Byte)
                .map_err(|_| DesignError::Codec(format!("byte property out of range: {n}")))
        }
        KiwiFieldType::Int => {
            let n = value.as_i64().ok_or_else(|| {
                DesignError::Codec(format!("expected int property, got {value:?}"))
            })?;
            i32::try_from(n)
                .map(KiwiValue::Int)
                .map_err(|_| DesignError::Codec(format!("int property out of range: {n}")))
        }
        KiwiFieldType::Uint => {
            let n = value.as_u64().ok_or_else(|| {
                DesignError::Codec(format!("expected uint property, got {value:?}"))
            })?;
            u32::try_from(n)
                .map(KiwiValue::Uint)
                .map_err(|_| DesignError::Codec(format!("uint property out of range: {n}")))
        }
        KiwiFieldType::Int64 => value
            .as_i64()
            .map(KiwiValue::Int64)
            .ok_or_else(|| DesignError::Codec(format!("expected int64 property, got {value:?}"))),
        KiwiFieldType::Uint64 => value
            .as_u64()
            .map(KiwiValue::Uint64)
            .ok_or_else(|| DesignError::Codec(format!("expected uint64 property, got {value:?}"))),
        KiwiFieldType::Float => {
            if let Some(f) = value.as_f64() {
                Ok(KiwiValue::Float(f as f32))
            } else if let Some(tag) = value
                .as_object()
                .and_then(|m| m.get("$kiwiFloat"))
                .and_then(PropertyValue::as_str)
            {
                Ok(KiwiValue::Float(parse_kiwi_float_tag(tag)?))
            } else {
                Err(DesignError::Codec(format!(
                    "expected float property, got {value:?}"
                )))
            }
        }
        KiwiFieldType::String => value
            .as_str()
            .map(|s| KiwiValue::String(s.to_owned()))
            .ok_or_else(|| DesignError::Codec(format!("expected string property, got {value:?}"))),
        KiwiFieldType::Named(name) => {
            let def = schema.definition(name)?;
            match def.kind {
                KiwiDefKind::Enum => {
                    if let Some(s) = value.as_str() {
                        let num = def.enum_by_name.get(s).copied().unwrap_or(0);
                        Ok(KiwiValue::Enum(s.to_owned(), num))
                    } else if let Some(n) = value
                        .as_object()
                        .and_then(|m| m.get("$kiwiEnum"))
                        .and_then(PropertyValue::as_u64)
                        .or_else(|| value.as_u64())
                    {
                        let v = u32::try_from(n).map_err(|_| {
                            DesignError::Codec(format!("enum value overflow for `{name}`: {n}"))
                        })?;
                        let label = def
                            .enum_by_value
                            .get(&v)
                            .cloned()
                            .unwrap_or_else(|| format!("UNKNOWN_{v}"));
                        Ok(KiwiValue::Enum(label, v))
                    } else {
                        Err(DesignError::Codec(format!(
                            "expected enum property for `{name}`, got {value:?}"
                        )))
                    }
                }
                KiwiDefKind::Struct | KiwiDefKind::Message => {
                    let obj = value.as_object().ok_or_else(|| {
                        DesignError::Codec(format!(
                            "expected object property for `{name}`, got {value:?}"
                        ))
                    })?;
                    let mut out = BTreeMap::new();
                    for (k, v) in obj {
                        if v.is_null() {
                            continue;
                        }
                        if let Some(&idx) = def.fields_by_name.get(k) {
                            let f = &def.fields[idx];
                            out.insert(
                                k.clone(),
                                property_to_kiwi_for_field_inner(schema, f, v, depth + 1)?,
                            );
                        }
                    }
                    Ok(KiwiValue::Object(out))
                }
            }
        }
    }
}
