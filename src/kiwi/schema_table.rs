use std::collections::BTreeMap;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::kiwi::wire::{ByteReader, ByteWriter, reserve_additional};
use crate::limits::{MAX_NODE_CHANGES, MAX_SCHEMA_DEFS, MemoryReservation, RequestMemoryBudget};

pub const MAX_KIWI_DEPTH: usize = 128;
const MAX_KIWI_ARRAY_LEN: usize = 1_048_576;
const MAX_INITIAL_VEC_CAP: usize = 4_096;
const MAP_ENTRY_BASE_BYTES: usize =
    std::mem::size_of::<String>() + std::mem::size_of::<KiwiValue>();

const PRIMITIVE_TYPES: [KiwiFieldType; 8] = [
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
    fn from_byte(b: u8) -> DesignResult<Self> {
        match b {
            0 => Ok(Self::Enum),
            1 => Ok(Self::Struct),
            2 => Ok(Self::Message),
            other => Err(DesignError::Codec(format!(
                "invalid Kiwi schema definition kind: {other}"
            ))),
        }
    }

    fn to_byte(self) -> u8 {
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
    fn primitive_index(&self) -> Option<i32> {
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
        let idx = self
            .defs_by_name
            .get(name)
            .copied()
            .ok_or_else(|| DesignError::Codec(format!("Kiwi schema missing type `{name}`")))?;
        Ok(&self.defs[idx])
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
}

pub fn default_fig_schema() -> &'static KiwiSchema {
    static SCHEMA: OnceLock<KiwiSchema> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        decode_binary_schema(KIWI_SCHEMA_BIN)
            .expect("embedded assets/kiwi/fig.kiwi.bin must decode cleanly")
    })
}

fn checked_array_bytes(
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

fn ensure_fits_budget(budget: &RequestMemoryBudget, required: usize) -> DesignResult<()> {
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

fn clone_str_budgeted(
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

fn alloc_exact_vec_budgeted<T>(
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

fn push_budgeted<T>(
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

pub fn decode_binary_schema_with_budget(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiSchema, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let def_count = reader.read_var_uint()? as usize;
    if def_count > MAX_SCHEMA_DEFS {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_SCHEMA_DEFS",
            actual: def_count as u64,
            max: MAX_SCHEMA_DEFS as u64,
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
        let name_str = reader.read_str()?;
        let name = clone_str_budgeted(name_str, budget, &mut temp_reservation)?;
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
            let field_name_str = reader.read_str()?;
            let field_name = clone_str_budgeted(field_name_str, budget, &mut temp_reservation)?;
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
}

impl<'a> DecodeState<'a> {
    fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(0)?,
            node_changes_decoded: 0,
        })
    }

    fn reserve(&mut self, additional: usize) -> DesignResult<()> {
        reserve_additional(self.budget, &mut self.reservation, additional)
    }
}

fn decode_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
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
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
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
        if len > MAX_NODE_CHANGES || projected > MAX_NODE_CHANGES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: projected.max(len) as u64,
                max: MAX_NODE_CHANGES as u64,
            });
        }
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
            if state.node_changes_decoded > MAX_NODE_CHANGES {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_NODE_CHANGES",
                    actual: state.node_changes_decoded as u64,
                    max: MAX_NODE_CHANGES as u64,
                });
            }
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
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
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

pub fn decode_message_with_budget(
    schema: &KiwiSchema,
    type_name: &str,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let mut state = DecodeState::new(budget)?;
    state.reserve(std::mem::size_of::<KiwiValue>())?;
    let value = decode_named(schema, type_name, &mut reader, 0, &mut state)?;
    Ok((value, state.reservation))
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
) -> DesignResult<()> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    match ft {
        KiwiFieldType::Bool => {
            let b = value
                .as_bool()
                .ok_or_else(|| DesignError::Codec(format!("expected bool, got {value:?}")))?;
            writer.write_bool(b);
            Ok(())
        }
        KiwiFieldType::Byte => {
            let b = match value {
                KiwiValue::Byte(v) => *v,
                KiwiValue::Uint(v) => u8::try_from(*v)
                    .map_err(|_| DesignError::Codec(format!("byte out of range: {v}")))?,
                KiwiValue::Int(v) => u8::try_from(*v)
                    .map_err(|_| DesignError::Codec(format!("byte out of range: {v}")))?,
                _ => return Err(DesignError::Codec(format!("expected byte, got {value:?}"))),
            };
            writer.write_byte(b);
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
            let v = match value {
                KiwiValue::Int64(v) => *v,
                KiwiValue::Int(v) => i64::from(*v),
                KiwiValue::Uint(v) => i64::from(*v),
                KiwiValue::Uint64(v) => i64::try_from(*v)
                    .map_err(|_| DesignError::Codec(format!("int64 out of range: {v}")))?,
                _ => return Err(DesignError::Codec(format!("expected int64, got {value:?}"))),
            };
            writer.write_var_int64(v);
            Ok(())
        }
        KiwiFieldType::Uint64 => {
            let v = match value {
                KiwiValue::Uint64(v) => *v,
                KiwiValue::Uint(v) => u64::from(*v),
                KiwiValue::Int(v) => u64::try_from(*v)
                    .map_err(|_| DesignError::Codec(format!("uint64 out of range: {v}")))?,
                KiwiValue::Int64(v) => u64::try_from(*v)
                    .map_err(|_| DesignError::Codec(format!("uint64 out of range: {v}")))?,
                _ => {
                    return Err(DesignError::Codec(format!(
                        "expected uint64, got {value:?}"
                    )));
                }
            };
            writer.write_var_uint64(v);
            Ok(())
        }
        KiwiFieldType::Named(name) => encode_named(schema, name, value, writer, depth + 1),
    }
}

fn encode_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &KiwiValue,
    writer: &mut ByteWriter,
    depth: usize,
) -> DesignResult<()> {
    let ft = field.field_type.as_ref().ok_or_else(|| {
        DesignError::Codec(format!("Kiwi field `{}` has no field type", field.name))
    })?;
    if !field.is_array {
        return encode_type(schema, ft, value, writer, depth);
    }
    if matches!(ft, KiwiFieldType::Byte) {
        match value {
            KiwiValue::Bytes(bytes) => return writer.write_byte_array(bytes),
            KiwiValue::Array(items) => {
                let mut bytes = Vec::with_capacity(items.len());
                for item in items {
                    let b = match item {
                        KiwiValue::Byte(v) => *v,
                        KiwiValue::Uint(v) => u8::try_from(*v)
                            .map_err(|_| DesignError::Codec(format!("byte out of range: {v}")))?,
                        KiwiValue::Int(v) => u8::try_from(*v)
                            .map_err(|_| DesignError::Codec(format!("byte out of range: {v}")))?,
                        _ => {
                            return Err(DesignError::Codec(format!(
                                "expected byte array element, got {item:?}"
                            )));
                        }
                    };
                    bytes.push(b);
                }
                return writer.write_byte_array(&bytes);
            }
            _ => {
                return Err(DesignError::Codec(format!(
                    "expected byte array for `{}`, got {value:?}",
                    field.name
                )));
            }
        }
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
        encode_type(schema, ft, item, writer, depth)?;
    }
    Ok(())
}

fn encode_named(
    schema: &KiwiSchema,
    type_name: &str,
    value: &KiwiValue,
    writer: &mut ByteWriter,
    depth: usize,
) -> DesignResult<()> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    let def = schema.definition(type_name)?;
    match def.kind {
        KiwiDefKind::Enum => {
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
            for field in &def.fields {
                let field_val = map.get(&field.name).ok_or_else(|| {
                    DesignError::Codec(format!(
                        "missing required struct field `{type_name}.{}`",
                        field.name
                    ))
                })?;
                encode_field(schema, field, field_val, writer, depth)?;
            }
            Ok(())
        }
        KiwiDefKind::Message => {
            let map = value.as_object().ok_or_else(|| {
                DesignError::Codec(format!(
                    "expected object for message `{type_name}`, got {value:?}"
                ))
            })?;
            for field in &def.fields {
                if let Some(field_val) = map.get(&field.name)
                    && !matches!(field_val, KiwiValue::Null)
                {
                    writer.write_var_uint(field.value);
                    encode_field(schema, field, field_val, writer, depth)?;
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
    encode_named(schema, type_name, value, &mut writer, 0)?;
    Ok(writer.into_vec())
}

pub fn kiwi_to_json(value: &KiwiValue) -> serde_json::Value {
    match value {
        KiwiValue::Null => serde_json::Value::Null,
        KiwiValue::Bool(b) => serde_json::Value::Bool(*b),
        KiwiValue::Byte(b) => serde_json::Value::from(*b),
        KiwiValue::Int(v) => serde_json::Value::from(*v),
        KiwiValue::Uint(v) => serde_json::Value::from(*v),
        KiwiValue::Int64(v) => serde_json::Value::from(*v),
        KiwiValue::Uint64(v) => serde_json::Value::from(*v),
        KiwiValue::Float(f) => {
            if f.is_finite() {
                serde_json::Number::from_f64(f64::from(*f))
                    .map_or(serde_json::Value::Null, serde_json::Value::Number)
            } else {
                let tag = if f.is_nan() {
                    "NaN"
                } else if f.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                serde_json::json!({ "$kiwiFloat": tag })
            }
        }
        KiwiValue::String(s) => serde_json::Value::String(s.clone()),
        KiwiValue::Bytes(bytes) => {
            serde_json::json!({ "$kiwiBytes": BASE64_STANDARD.encode(bytes) })
        }
        KiwiValue::Enum(name, num) => {
            if name.starts_with("UNKNOWN_") {
                serde_json::json!({ "$kiwiEnum": num })
            } else {
                serde_json::Value::String(name.clone())
            }
        }
        KiwiValue::Array(items) => {
            serde_json::Value::Array(items.iter().map(kiwi_to_json).collect())
        }
        KiwiValue::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), kiwi_to_json(v));
            }
            serde_json::Value::Object(out)
        }
    }
}

pub fn json_to_kiwi(value: &serde_json::Value) -> DesignResult<KiwiValue> {
    match value {
        serde_json::Value::Null => Ok(KiwiValue::Null),
        serde_json::Value::Bool(b) => Ok(KiwiValue::Bool(*b)),
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if let Ok(u32_val) = u32::try_from(u) {
                    Ok(KiwiValue::Uint(u32_val))
                } else {
                    Ok(KiwiValue::Uint64(u))
                }
            } else if let Some(i) = n.as_i64() {
                if let Ok(i32_val) = i32::try_from(i) {
                    Ok(KiwiValue::Int(i32_val))
                } else {
                    Ok(KiwiValue::Int64(i))
                }
            } else if let Some(f) = n.as_f64() {
                Ok(KiwiValue::Float(f as f32))
            } else {
                Err(DesignError::Codec(format!(
                    "unrepresentable JSON number: {n}"
                )))
            }
        }
        serde_json::Value::String(s) => Ok(KiwiValue::String(s.clone())),
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(json_to_kiwi(item)?);
            }
            Ok(KiwiValue::Array(out))
        }
        serde_json::Value::Object(map) => {
            if map.len() == 1 {
                if let Some(tag) = map.get("$kiwiFloat").and_then(serde_json::Value::as_str) {
                    return match tag {
                        "NaN" => Ok(KiwiValue::Float(f32::NAN)),
                        "Infinity" => Ok(KiwiValue::Float(f32::INFINITY)),
                        "-Infinity" => Ok(KiwiValue::Float(f32::NEG_INFINITY)),
                        other => Err(DesignError::Codec(format!(
                            "invalid $kiwiFloat tag: {other}"
                        ))),
                    };
                }
                if let Some(b64) = map.get("$kiwiBytes").and_then(serde_json::Value::as_str) {
                    let bytes = BASE64_STANDARD.decode(b64).map_err(|err| {
                        DesignError::Codec(format!("invalid $kiwiBytes base64: {err}"))
                    })?;
                    return Ok(KiwiValue::Bytes(bytes));
                }
                if let Some(num) = map.get("$kiwiEnum").and_then(serde_json::Value::as_u64) {
                    let v = u32::try_from(num)
                        .map_err(|_| DesignError::Codec(format!("$kiwiEnum overflow: {num}")))?;
                    return Ok(KiwiValue::Enum(format!("UNKNOWN_{v}"), v));
                }
            }
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), json_to_kiwi(v)?);
            }
            Ok(KiwiValue::Object(out))
        }
    }
}

pub fn json_to_kiwi_for_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &serde_json::Value,
) -> DesignResult<KiwiValue> {
    json_to_kiwi_for_field_inner(schema, field, value, 0)
}

fn json_to_kiwi_for_field_inner(
    schema: &KiwiSchema,
    field: &KiwiField,
    value: &serde_json::Value,
    depth: usize,
) -> DesignResult<KiwiValue> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    let Some(ft) = field.field_type.as_ref() else {
        return json_to_kiwi(value);
    };
    if field.is_array {
        if matches!(ft, KiwiFieldType::Byte) {
            if let Some(b64) = value
                .as_object()
                .and_then(|m| m.get("$kiwiBytes"))
                .and_then(serde_json::Value::as_str)
            {
                let bytes = BASE64_STANDARD.decode(b64).map_err(|err| {
                    DesignError::Codec(format!("invalid $kiwiBytes base64: {err}"))
                })?;
                return Ok(KiwiValue::Bytes(bytes));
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
                "expected byte array JSON for `{}`",
                field.name
            )));
        }
        let arr = value.as_array().ok_or_else(|| {
            DesignError::Codec(format!("expected JSON array for `{}`", field.name))
        })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(json_to_kiwi_for_type(schema, ft, item, depth + 1)?);
        }
        return Ok(KiwiValue::Array(out));
    }
    json_to_kiwi_for_type(schema, ft, value, depth + 1)
}

pub fn json_to_kiwi_for_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    value: &serde_json::Value,
    depth: usize,
) -> DesignResult<KiwiValue> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    match ft {
        KiwiFieldType::Bool => value
            .as_bool()
            .map(KiwiValue::Bool)
            .ok_or_else(|| DesignError::Codec(format!("expected JSON bool, got {value}"))),
        KiwiFieldType::Byte => {
            let n = value
                .as_u64()
                .ok_or_else(|| DesignError::Codec(format!("expected JSON byte, got {value}")))?;
            u8::try_from(n)
                .map(KiwiValue::Byte)
                .map_err(|_| DesignError::Codec(format!("JSON byte out of range: {n}")))
        }
        KiwiFieldType::Int => {
            let n = value
                .as_i64()
                .ok_or_else(|| DesignError::Codec(format!("expected JSON int, got {value}")))?;
            i32::try_from(n)
                .map(KiwiValue::Int)
                .map_err(|_| DesignError::Codec(format!("JSON int out of range: {n}")))
        }
        KiwiFieldType::Uint => {
            let n = value
                .as_u64()
                .ok_or_else(|| DesignError::Codec(format!("expected JSON uint, got {value}")))?;
            u32::try_from(n)
                .map(KiwiValue::Uint)
                .map_err(|_| DesignError::Codec(format!("JSON uint out of range: {n}")))
        }
        KiwiFieldType::Int64 => value
            .as_i64()
            .map(KiwiValue::Int64)
            .ok_or_else(|| DesignError::Codec(format!("expected JSON int64, got {value}"))),
        KiwiFieldType::Uint64 => value
            .as_u64()
            .map(KiwiValue::Uint64)
            .ok_or_else(|| DesignError::Codec(format!("expected JSON uint64, got {value}"))),
        KiwiFieldType::Float => {
            if let Some(f) = value.as_f64() {
                Ok(KiwiValue::Float(f as f32))
            } else if let Some(tag) = value
                .as_object()
                .and_then(|m| m.get("$kiwiFloat"))
                .and_then(serde_json::Value::as_str)
            {
                match tag {
                    "NaN" => Ok(KiwiValue::Float(f32::NAN)),
                    "Infinity" => Ok(KiwiValue::Float(f32::INFINITY)),
                    "-Infinity" => Ok(KiwiValue::Float(f32::NEG_INFINITY)),
                    other => Err(DesignError::Codec(format!(
                        "invalid $kiwiFloat tag: {other}"
                    ))),
                }
            } else {
                Err(DesignError::Codec(format!(
                    "expected JSON float, got {value}"
                )))
            }
        }
        KiwiFieldType::String => value
            .as_str()
            .map(|s| KiwiValue::String(s.to_owned()))
            .ok_or_else(|| DesignError::Codec(format!("expected JSON string, got {value}"))),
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
                        .and_then(serde_json::Value::as_u64)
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
                            "expected enum JSON for `{name}`, got {value}"
                        )))
                    }
                }
                KiwiDefKind::Struct | KiwiDefKind::Message => {
                    let obj = value.as_object().ok_or_else(|| {
                        DesignError::Codec(format!(
                            "expected JSON object for `{name}`, got {value}"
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
                                json_to_kiwi_for_field_inner(schema, f, v, depth + 1)?,
                            );
                        }
                    }
                    Ok(KiwiValue::Object(out))
                }
            }
        }
    }
}
