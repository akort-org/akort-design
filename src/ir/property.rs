use std::collections::BTreeMap;
use std::fmt;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DesignError, DesignResult};
use crate::ir::normalize_f64;

/// Concrete, recursively typed property value replacing dynamic JSON DOM representations.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PropertyValue {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    String(String),
    Array(Vec<PropertyValue>),
    Object(BTreeMap<String, PropertyValue>),
}

impl PropertyValue {
    /// Recursively normalizes `-0.0` floats to `+0.0`.
    pub fn normalize(&mut self) {
        match self {
            Self::Float(v) => *v = normalize_f64(*v),
            Self::Array(items) => {
                for item in items {
                    item.normalize();
                }
            }
            Self::Object(map) => {
                for val in map.values_mut() {
                    val.normalize();
                }
            }
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Uint(_) | Self::String(_) => {}
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Uint(u) => i64::try_from(*u).ok(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(u) => Some(*u),
            Self::Int(i) => u64::try_from(*i).ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(i) => Some(*i as f64),
            Self::Uint(u) => Some(*u as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PropertyValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<PropertyValue>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, PropertyValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut BTreeMap<String, PropertyValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&PropertyValue> {
        self.as_object().and_then(|map| map.get(key))
    }

    /// Conservative heap memory estimate for `RequestMemoryBudget` accounting.
    pub fn estimated_heap_bytes(&self) -> usize {
        const BTREE_FIRST_LEAF_BYTES: usize = 640;
        match self {
            Self::Null | Self::Bool(_) => 16,
            Self::Int(_) | Self::Uint(_) | Self::Float(_) => 24,
            Self::String(s) => s.capacity().saturating_add(32),
            Self::Array(items) => {
                let mut total = items
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Self>())
                    .saturating_add(32);
                for item in items {
                    total = total.saturating_add(item.estimated_heap_bytes());
                }
                total
            }
            Self::Object(map) => {
                let base = if map.is_empty() {
                    32
                } else {
                    BTREE_FIRST_LEAF_BYTES
                };
                let mut total = map.len().saturating_mul(96).saturating_add(base);
                for (k, v) in map {
                    total = total
                        .saturating_add(k.capacity())
                        .saturating_add(v.estimated_heap_bytes());
                }
                total
            }
        }
    }
}

impl From<bool> for PropertyValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for PropertyValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<i32> for PropertyValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u64> for PropertyValue {
    fn from(v: u64) -> Self {
        Self::Uint(v)
    }
}

impl From<u32> for PropertyValue {
    fn from(v: u32) -> Self {
        Self::Uint(u64::from(v))
    }
}

impl From<usize> for PropertyValue {
    fn from(v: usize) -> Self {
        Self::Uint(v as u64)
    }
}

impl From<f64> for PropertyValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<f32> for PropertyValue {
    fn from(v: f32) -> Self {
        Self::Float(f64::from(v))
    }
}

impl From<String> for PropertyValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for PropertyValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<Vec<PropertyValue>> for PropertyValue {
    fn from(v: Vec<PropertyValue>) -> Self {
        Self::Array(v)
    }
}

impl From<BTreeMap<String, PropertyValue>> for PropertyValue {
    fn from(v: BTreeMap<String, PropertyValue>) -> Self {
        Self::Object(v)
    }
}

impl Serialize for PropertyValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Int(i) => serializer.serialize_i64(*i),
            Self::Uint(u) => serializer.serialize_u64(*u),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(ser::Error::custom(
                        "non-finite float cannot be serialized to JSON",
                    ));
                }
                serializer.serialize_f64(*f)
            }
            Self::String(s) => serializer.serialize_str(s),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(map) => {
                let mut out = serializer.serialize_map(Some(map.len()))?;
                for (k, v) in map {
                    out.serialize_entry(k, v)?;
                }
                out.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for PropertyValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PropertyValueVisitor;

        impl<'de> Visitor<'de> for PropertyValueVisitor {
            type Value = PropertyValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a valid JSON property value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(PropertyValue::Bool(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(PropertyValue::Int(v))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PropertyValue::Uint(v))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(PropertyValue::Float(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(PropertyValue::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(PropertyValue::String(v))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(PropertyValue::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(PropertyValue::Null)
            }

            fn visit_seq<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(item) = access.next_element()? {
                    items.push(item);
                }
                Ok(PropertyValue::Array(items))
            }

            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut map = BTreeMap::new();
                while let Some((k, v)) = access.next_entry()? {
                    map.insert(k, v);
                }
                Ok(PropertyValue::Object(map))
            }
        }

        deserializer.deserialize_any(PropertyValueVisitor)
    }
}

#[derive(Debug)]
struct PropertySerError(String);

impl fmt::Display for PropertySerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PropertySerError {}

impl ser::Error for PropertySerError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

struct PropertySerializer;

struct SeqSer {
    items: Vec<PropertyValue>,
}

struct TupleVariantSer {
    variant: String,
    items: Vec<PropertyValue>,
}

struct MapSer {
    entries: BTreeMap<String, PropertyValue>,
    next_key: Option<String>,
}

struct StructSer {
    fields: BTreeMap<String, PropertyValue>,
}

struct StructVariantSer {
    variant: String,
    fields: BTreeMap<String, PropertyValue>,
}

struct MapKeySerializer;

impl Serializer for MapKeySerializer {
    type Ok = String;
    type Error = PropertySerError;

    type SerializeSeq = ser::Impossible<String, PropertySerError>;
    type SerializeTuple = ser::Impossible<String, PropertySerError>;
    type SerializeTupleStruct = ser::Impossible<String, PropertySerError>;
    type SerializeTupleVariant = ser::Impossible<String, PropertySerError>;
    type SerializeMap = ser::Impossible<String, PropertySerError>;
    type SerializeStruct = ser::Impossible<String, PropertySerError>;
    type SerializeStructVariant = ser::Impossible<String, PropertySerError>;

    fn serialize_bool(self, v: bool) -> Result<String, PropertySerError> {
        Ok(if v { "true" } else { "false" }.to_owned())
    }

    fn serialize_i8(self, v: i8) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_i16(self, v: i16) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_i32(self, v: i32) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_i64(self, v: i64) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_i128(self, v: i128) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_u8(self, v: u8) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_u16(self, v: u16) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_u32(self, v: u32) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_u64(self, v: u64) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_u128(self, v: u128) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_f32(self, v: f32) -> Result<String, PropertySerError> {
        if v.is_finite() {
            serde_json::to_string(&v).map_err(|err| PropertySerError(err.to_string()))
        } else {
            Err(PropertySerError("map key float must be finite".to_owned()))
        }
    }

    fn serialize_f64(self, v: f64) -> Result<String, PropertySerError> {
        if v.is_finite() {
            serde_json::to_string(&v).map_err(|err| PropertySerError(err.to_string()))
        } else {
            Err(PropertySerError("map key float must be finite".to_owned()))
        }
    }

    fn serialize_char(self, v: char) -> Result<String, PropertySerError> {
        Ok(v.to_string())
    }

    fn serialize_str(self, v: &str) -> Result<String, PropertySerError> {
        Ok(v.to_owned())
    }

    fn serialize_bytes(self, _v: &[u8]) -> Result<String, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_none(self) -> Result<String, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<String, PropertySerError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<String, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<String, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<String, PropertySerError> {
        Ok(variant.to_owned())
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<String, PropertySerError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<String, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleStruct, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, PropertySerError> {
        Err(PropertySerError("map key must be a string".to_owned()))
    }
}

impl Serializer for PropertySerializer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    type SerializeSeq = SeqSer;
    type SerializeTuple = SeqSer;
    type SerializeTupleStruct = SeqSer;
    type SerializeTupleVariant = TupleVariantSer;
    type SerializeMap = MapSer;
    type SerializeStruct = StructSer;
    type SerializeStructVariant = StructVariantSer;

    fn serialize_bool(self, v: bool) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Bool(v))
    }

    fn serialize_i8(self, v: i8) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Int(i64::from(v)))
    }

    fn serialize_i16(self, v: i16) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Int(i64::from(v)))
    }

    fn serialize_i32(self, v: i32) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Int(i64::from(v)))
    }

    fn serialize_i64(self, v: i64) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Int(v))
    }

    fn serialize_i128(self, v: i128) -> Result<PropertyValue, PropertySerError> {
        if let Ok(i) = i64::try_from(v) {
            Ok(PropertyValue::Int(i))
        } else if let Ok(u) = u64::try_from(v) {
            Ok(PropertyValue::Uint(u))
        } else {
            Err(PropertySerError(format!("i128 out of JSON range: {v}")))
        }
    }

    fn serialize_u8(self, v: u8) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Uint(u64::from(v)))
    }

    fn serialize_u16(self, v: u16) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Uint(u64::from(v)))
    }

    fn serialize_u32(self, v: u32) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Uint(u64::from(v)))
    }

    fn serialize_u64(self, v: u64) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Uint(v))
    }

    fn serialize_u128(self, v: u128) -> Result<PropertyValue, PropertySerError> {
        u64::try_from(v)
            .map(PropertyValue::Uint)
            .map_err(|_| PropertySerError(format!("u128 out of JSON range: {v}")))
    }

    fn serialize_f32(self, v: f32) -> Result<PropertyValue, PropertySerError> {
        self.serialize_f64(f64::from(v))
    }

    fn serialize_f64(self, v: f64) -> Result<PropertyValue, PropertySerError> {
        if v.is_finite() {
            Ok(PropertyValue::Float(normalize_f64(v)))
        } else {
            Ok(PropertyValue::Null)
        }
    }

    fn serialize_char(self, v: char) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::String(v.to_string()))
    }

    fn serialize_str(self, v: &str) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::String(v.to_owned()))
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Array(
            v.iter()
                .map(|&b| PropertyValue::Uint(u64::from(b)))
                .collect(),
        ))
    }

    fn serialize_none(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Null)
    }

    fn serialize_some<T: ?Sized + Serialize>(
        self,
        value: &T,
    ) -> Result<PropertyValue, PropertySerError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Null)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Null)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::String(variant.to_owned()))
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<PropertyValue, PropertySerError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<PropertyValue, PropertySerError> {
        let mut map = BTreeMap::new();
        map.insert(variant.to_owned(), value.serialize(self)?);
        Ok(PropertyValue::Object(map))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, PropertySerError> {
        Ok(SeqSer {
            items: Vec::with_capacity(len.unwrap_or(0)),
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, PropertySerError> {
        Ok(SeqSer {
            items: Vec::with_capacity(len),
        })
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, PropertySerError> {
        Ok(SeqSer {
            items: Vec::with_capacity(len),
        })
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, PropertySerError> {
        Ok(TupleVariantSer {
            variant: variant.to_owned(),
            items: Vec::with_capacity(len),
        })
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, PropertySerError> {
        Ok(MapSer {
            entries: BTreeMap::new(),
            next_key: None,
        })
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, PropertySerError> {
        Ok(StructSer {
            fields: BTreeMap::new(),
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, PropertySerError> {
        Ok(StructVariantSer {
            variant: variant.to_owned(),
            fields: BTreeMap::new(),
        })
    }
}

impl SerializeSeq for SeqSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_element<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), PropertySerError> {
        self.items.push(value.serialize(PropertySerializer)?);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Array(self.items))
    }
}

impl SerializeTuple for SeqSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_element<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), PropertySerError> {
        self.items.push(value.serialize(PropertySerializer)?);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Array(self.items))
    }
}

impl SerializeTupleStruct for SeqSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), PropertySerError> {
        self.items.push(value.serialize(PropertySerializer)?);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Array(self.items))
    }
}

impl SerializeTupleVariant for TupleVariantSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), PropertySerError> {
        self.items.push(value.serialize(PropertySerializer)?);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        let mut map = BTreeMap::new();
        map.insert(self.variant, PropertyValue::Array(self.items));
        Ok(PropertyValue::Object(map))
    }
}

impl SerializeMap for MapSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), PropertySerError> {
        self.next_key = Some(key.serialize(MapKeySerializer)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), PropertySerError> {
        let key = self.next_key.take().ok_or_else(|| {
            PropertySerError("serialize_value called before serialize_key".to_owned())
        })?;
        let val = value.serialize(PropertySerializer)?;
        self.entries.insert(key, val);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Object(self.entries))
    }
}

impl SerializeStruct for StructSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), PropertySerError> {
        let val = value.serialize(PropertySerializer)?;
        self.fields.insert(key.to_owned(), val);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        Ok(PropertyValue::Object(self.fields))
    }
}

impl SerializeStructVariant for StructVariantSer {
    type Ok = PropertyValue;
    type Error = PropertySerError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), PropertySerError> {
        let val = value.serialize(PropertySerializer)?;
        self.fields.insert(key.to_owned(), val);
        Ok(())
    }

    fn end(self) -> Result<PropertyValue, PropertySerError> {
        let mut map = BTreeMap::new();
        map.insert(self.variant, PropertyValue::Object(self.fields));
        Ok(PropertyValue::Object(map))
    }
}

/// Serializes any `Serialize` type directly into a sorted-key, `-0.0`-normalized [`PropertyValue`].
pub fn to_property_value<T: Serialize + ?Sized>(value: &T) -> DesignResult<PropertyValue> {
    value
        .serialize(PropertySerializer)
        .map_err(|err| DesignError::Codec(format!("failed to convert to PropertyValue: {err}")))
}
