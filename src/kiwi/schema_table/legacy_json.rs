use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};

use super::{KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH};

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
