use std::collections::BTreeMap;
use std::fmt;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH,
    alloc_exact_vec_budgeted, clone_str_budgeted,
};

const BTREE_FIRST_LEAF_BYTES: usize = 640;
const BTREE_ENTRY_OVERHEAD_BYTES: usize = 48;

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

enum TcErr {
    Schema(SchemaTranscodeError),
    Budget(DesignError),
}

impl From<SchemaTranscodeError> for TcErr {
    fn from(err: SchemaTranscodeError) -> Self {
        Self::Schema(err)
    }
}

fn tc(
    k: SchemaTranscodeErrorKind,
    p: impl Into<String>,
    m: impl Into<String>,
) -> SchemaTranscodeError {
    SchemaTranscodeError {
        kind: k,
        field_path: p.into(),
        message: m.into(),
    }
}

#[derive(Clone, Copy)]
enum PathSeg<'a> {
    Field(&'a str),
    Index(usize),
}

const MAX_PATH_SEGS: usize = MAX_KIWI_DEPTH * 2 + 4;

struct PathStack<'a> {
    segs: [PathSeg<'a>; MAX_PATH_SEGS],
    len: usize,
}

impl<'a> PathStack<'a> {
    fn new() -> Self {
        Self {
            segs: [PathSeg::Index(0); MAX_PATH_SEGS],
            len: 0,
        }
    }

    fn push(&mut self, seg: PathSeg<'a>) {
        if self.len < MAX_PATH_SEGS {
            self.segs[self.len] = seg;
            self.len += 1;
        }
    }

    fn pop(&mut self) {
        if self.len > 0 {
            self.len -= 1;
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for seg in &self.segs[..self.len] {
            match *seg {
                PathSeg::Field(name) => {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(name);
                }
                PathSeg::Index(idx) => {
                    let _ = fmt::Write::write_fmt(&mut out, format_args!("[{idx}]"));
                }
            }
        }
        out
    }

    fn render_or(&self, fallback: &str) -> String {
        let rendered = self.render();
        if rendered.is_empty() {
            fallback.to_owned()
        } else {
            rendered
        }
    }

    fn render_with_field(&self, field: &str) -> String {
        let mut out = self.render();
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(field);
        out
    }

    fn render_with_index(&self, idx: usize) -> String {
        let mut out = self.render();
        let _ = fmt::Write::write_fmt(&mut out, format_args!("[{idx}]"));
        out
    }
}

fn tc_shape(path: &PathStack<'_>, expected: &str, value: &KiwiValue) -> SchemaTranscodeError {
    tc(
        SchemaTranscodeErrorKind::InvalidValueShape,
        path.render(),
        format!("expected {expected}, got {value:?}"),
    )
}

struct TranscodeCtx<'a> {
    source: &'a KiwiSchema,
    target: &'a KiwiSchema,
    budget: Option<(&'a RequestMemoryBudget, MemoryReservation)>,
}

impl<'a> TranscodeCtx<'a> {
    fn reserve(&mut self, bytes: usize) -> Result<(), TcErr> {
        let Some((b, res)) = self.budget.as_mut() else {
            return Ok(());
        };
        reserve_additional(b, res, bytes).map_err(TcErr::Budget)
    }

    fn clone_str(&mut self, s: &str) -> Result<String, TcErr> {
        let Some((b, res)) = self.budget.as_mut() else {
            return Ok(s.to_owned());
        };
        clone_str_budgeted(s, b, res).map_err(TcErr::Budget)
    }

    fn clone_bytes(&mut self, bytes: &[u8]) -> Result<Vec<u8>, TcErr> {
        let Some((b, res)) = self.budget.as_mut() else {
            return Ok(bytes.to_vec());
        };
        reserve_additional(b, res, bytes.len()).map_err(TcErr::Budget)?;
        let mut out = Vec::new();
        out.reserve_exact(bytes.len());
        out.extend_from_slice(bytes);
        if out.capacity() > bytes.len() {
            reserve_additional(b, res, out.capacity() - bytes.len()).map_err(TcErr::Budget)?;
        }
        Ok(out)
    }

    fn alloc_vec<T>(&mut self, count: usize) -> Result<Vec<T>, TcErr> {
        let Some((b, res)) = self.budget.as_mut() else {
            return Ok(Vec::with_capacity(count));
        };
        alloc_exact_vec_budgeted(count, b, res).map_err(TcErr::Budget)
    }

    fn insert_map_entry(
        &mut self,
        map: &mut BTreeMap<String, KiwiValue>,
        key_src: &str,
        val: KiwiValue,
    ) -> Result<(), TcErr> {
        let key = self.clone_str(key_src)?;
        if !map.contains_key(&key) {
            let leaf = if map.is_empty() {
                BTREE_FIRST_LEAF_BYTES
            } else {
                0
            };
            let entry_bytes = leaf
                .saturating_add(BTREE_ENTRY_OVERHEAD_BYTES)
                .saturating_add(std::mem::size_of::<(String, KiwiValue)>());
            self.reserve(entry_bytes)?;
        }
        map.insert(key, val);
        Ok(())
    }

    fn check_depth_tc(depth: usize, path: &PathStack<'_>) -> Result<(), SchemaTranscodeError> {
        if depth > MAX_KIWI_DEPTH {
            let msg = format!("Kiwi transcode depth {depth} exceeds MAX_KIWI_DEPTH");
            Err(tc(
                SchemaTranscodeErrorKind::DepthExceeded,
                path.render(),
                msg,
            ))
        } else {
            Ok(())
        }
    }

    fn resolve_defs(
        &self,
        src_type: &str,
        dst_type: &str,
        path: &PathStack<'_>,
        fallback: Option<&str>,
    ) -> Result<(&'a KiwiDef, &'a KiwiDef), SchemaTranscodeError> {
        use SchemaTranscodeErrorKind as Tk;
        let err_path = || match fallback {
            Some(fb) => path.render_or(fb),
            None => path.render(),
        };
        let dst_def = self.target.definition(dst_type).map_err(|_| {
            tc(
                Tk::MissingTargetType,
                err_path(),
                format!("target schema missing type `{dst_type}`"),
            )
        })?;
        let src_def = self.source.definition(src_type).map_err(|_| {
            tc(
                Tk::IncompatibleFieldType,
                err_path(),
                format!("source schema missing type `{src_type}`"),
            )
        })?;
        if src_def.kind != dst_def.kind {
            let msg = format!(
                "type kind mismatch: `{src_type}` ({:?}) vs `{dst_type}` ({:?})",
                src_def.kind, dst_def.kind
            );
            return Err(tc(Tk::IncompatibleFieldType, err_path(), msg));
        }
        Ok((src_def, dst_def))
    }

    fn check_types_compatible(
        &self,
        src_ft: &KiwiFieldType,
        dst_ft: &KiwiFieldType,
        path: &PathStack<'_>,
    ) -> Result<(), SchemaTranscodeError> {
        use SchemaTranscodeErrorKind as Tk;
        match (src_ft, dst_ft) {
            (KiwiFieldType::Named(s), KiwiFieldType::Named(d)) => {
                self.resolve_defs(s, d, path, Some(d)).map(|_| ())
            }
            (a, b) if a == b => Ok(()),
            _ => {
                let msg = format!("incompatible field types: {src_ft:?} vs {dst_ft:?}");
                Err(tc(Tk::IncompatibleFieldType, path.render(), msg))
            }
        }
    }

    fn transcode_type<'v>(
        &mut self,
        src_ft: &KiwiFieldType,
        dst_ft: &KiwiFieldType,
        value: &'v KiwiValue,
        path: &mut PathStack<'v>,
        depth: usize,
    ) -> Result<KiwiValue, TcErr> {
        use SchemaTranscodeErrorKind as Tk;
        Self::check_depth_tc(depth, path)?;
        self.check_types_compatible(src_ft, dst_ft, path)?;
        let shape = |msg| TcErr::Schema(tc(Tk::InvalidValueShape, path.render(), msg));
        match (src_ft, dst_ft) {
            (KiwiFieldType::Named(s), KiwiFieldType::Named(d)) => {
                self.transcode_named(s, d, value, path, depth + 1)
            }
            (KiwiFieldType::Bool, KiwiFieldType::Bool) => value
                .as_bool()
                .map(KiwiValue::Bool)
                .ok_or_else(|| tc_shape(path, "bool", value).into()),
            (KiwiFieldType::Byte, KiwiFieldType::Byte) => {
                value.to_u8_strict().map(KiwiValue::Byte).map_err(shape)
            }
            (KiwiFieldType::Int, KiwiFieldType::Int) => value
                .as_i32()
                .map(KiwiValue::Int)
                .ok_or_else(|| tc_shape(path, "int", value).into()),
            (KiwiFieldType::Uint, KiwiFieldType::Uint) => match value {
                KiwiValue::Enum(_, _) => Err(tc_shape(path, "uint", value).into()),
                _ => value
                    .as_u32()
                    .map(KiwiValue::Uint)
                    .ok_or_else(|| tc_shape(path, "uint", value).into()),
            },
            (KiwiFieldType::Float, KiwiFieldType::Float) => value
                .as_f32()
                .map(KiwiValue::Float)
                .ok_or_else(|| tc_shape(path, "float", value).into()),
            (KiwiFieldType::String, KiwiFieldType::String) => match value {
                KiwiValue::String(s) => Ok(KiwiValue::String(self.clone_str(s)?)),
                _ => Err(tc_shape(path, "string", value).into()),
            },
            (KiwiFieldType::Int64, KiwiFieldType::Int64) => {
                value.to_i64_strict().map(KiwiValue::Int64).map_err(shape)
            }
            (KiwiFieldType::Uint64, KiwiFieldType::Uint64) => {
                value.to_u64_strict().map(KiwiValue::Uint64).map_err(shape)
            }
            _ => {
                let msg = format!("incompatible field types: {src_ft:?} vs {dst_ft:?}");
                Err(tc(Tk::IncompatibleFieldType, path.render(), msg).into())
            }
        }
    }

    fn transcode_field<'v>(
        &mut self,
        src_field: &KiwiField,
        dst_field: &KiwiField,
        value: &'v KiwiValue,
        path: &mut PathStack<'v>,
        depth: usize,
    ) -> Result<KiwiValue, TcErr> {
        use SchemaTranscodeErrorKind as Tk;
        let (Some(src_ft), Some(dst_ft)) =
            (src_field.field_type.as_ref(), dst_field.field_type.as_ref())
        else {
            return Err(tc(
                Tk::IncompatibleFieldType,
                path.render(),
                "field is missing a Kiwi field type",
            )
            .into());
        };
        if !dst_field.is_array {
            return self.transcode_type(src_ft, dst_ft, value, path, depth);
        }
        self.check_types_compatible(src_ft, dst_ft, path)?;
        if matches!(dst_ft, KiwiFieldType::Byte) {
            return match value {
                KiwiValue::Bytes(bytes) => Ok(KiwiValue::Bytes(self.clone_bytes(bytes)?)),
                KiwiValue::Array(items) => {
                    let mut out = self.alloc_vec::<u8>(items.len())?;
                    for (idx, item) in items.iter().enumerate() {
                        let b = item.to_u8_strict().map_err(|m| {
                            TcErr::Schema(tc(Tk::InvalidValueShape, path.render_with_index(idx), m))
                        })?;
                        out.push(b);
                    }
                    Ok(KiwiValue::Bytes(out))
                }
                _ => Err(tc_shape(path, "byte array", value).into()),
            };
        }
        let items = value
            .as_array()
            .ok_or_else(|| tc_shape(path, "array", value))?;
        let mut out = self.alloc_vec::<KiwiValue>(items.len())?;
        for (idx, item) in items.iter().enumerate() {
            path.push(PathSeg::Index(idx));
            let res = self.transcode_type(src_ft, dst_ft, item, path, depth);
            path.pop();
            out.push(res?);
        }
        Ok(KiwiValue::Array(out))
    }

    fn transcode_named<'v>(
        &mut self,
        src_type: &str,
        dst_type: &str,
        value: &'v KiwiValue,
        path: &mut PathStack<'v>,
        depth: usize,
    ) -> Result<KiwiValue, TcErr> {
        use SchemaTranscodeErrorKind as Tk;
        Self::check_depth_tc(depth, path)?;
        let (src_def, dst_def) = self.resolve_defs(src_type, dst_type, path, Some(dst_type))?;
        match src_def.kind {
            KiwiDefKind::Enum => {
                let unk_src = |m: String| {
                    TcErr::Schema(tc(
                        Tk::UnknownSourceEnumDiscriminant,
                        path.render_or(dst_type),
                        m,
                    ))
                };
                let variant_name = match value {
                    KiwiValue::Enum(label, _) | KiwiValue::String(label) => {
                        if label.starts_with("UNKNOWN_")
                            || !src_def.enum_by_name.contains_key(label)
                        {
                            return Err(unk_src(format!(
                                "unknown source enum variant `{label}` on `{src_type}`"
                            )));
                        }
                        label.as_str()
                    }
                    KiwiValue::Uint(_) | KiwiValue::Int(_) => {
                        let disc = match value {
                            KiwiValue::Uint(d) => *d,
                            KiwiValue::Int(i) => u32::try_from(*i).map_err(|_| {
                                unk_src(format!("negative enum discriminant {i} on `{src_type}`"))
                            })?,
                            _ => unreachable!(),
                        };
                        src_def
                            .enum_by_value
                            .get(&disc)
                            .map(String::as_str)
                            .ok_or_else(|| {
                                unk_src(format!(
                                    "unknown source enum discriminant {disc} on `{src_type}`"
                                ))
                            })?
                    }
                    _ => {
                        let m = format!("expected enum value for `{src_type}`, got {value:?}");
                        return Err(tc(Tk::InvalidValueShape, path.render_or(dst_type), m).into());
                    }
                };
                let Some(&target_disc) = dst_def.enum_by_name.get(variant_name) else {
                    let m = format!("target enum `{dst_type}` missing variant `{variant_name}`");
                    return Err(
                        tc(Tk::MissingTargetEnumVariant, path.render_or(dst_type), m).into(),
                    );
                };
                Ok(KiwiValue::Enum(self.clone_str(variant_name)?, target_disc))
            }
            KiwiDefKind::Message | KiwiDefKind::Struct => {
                let map = value.as_object().ok_or_else(|| {
                    let m = format!("expected object for `{src_type}`, got {value:?}");
                    tc(Tk::InvalidValueShape, path.render_or(dst_type), m)
                })?;
                let mut out = BTreeMap::new();
                for (k, v) in map {
                    if src_def.kind == KiwiDefKind::Message && matches!(v, KiwiValue::Null) {
                        continue;
                    }
                    let Some(&di) = dst_def.fields_by_name.get(k) else {
                        return Err(tc(
                            Tk::SourceOnlyField,
                            path.render_with_field(k),
                            format!("target `{dst_type}` missing field `{k}`"),
                        )
                        .into());
                    };
                    let Some(&si) = src_def.fields_by_name.get(k) else {
                        return Err(tc(
                            Tk::SourceOnlyField,
                            path.render_with_field(k),
                            format!("source `{src_type}` missing field `{k}`"),
                        )
                        .into());
                    };
                    let (sf, df) = (&src_def.fields[si], &dst_def.fields[di]);
                    if sf.is_array != df.is_array {
                        return Err(tc(
                            Tk::ArrayMismatch,
                            path.render_with_field(k),
                            format!("array mismatch on `{dst_type}.{k}`"),
                        )
                        .into());
                    }
                    path.push(PathSeg::Field(k.as_str()));
                    let tv = self.transcode_field(sf, df, v, path, depth);
                    path.pop();
                    self.insert_map_entry(&mut out, k, tv?)?;
                }
                if dst_def.kind == KiwiDefKind::Struct {
                    for df in &dst_def.fields {
                        if !out.contains_key(&df.name) {
                            let m =
                                format!("missing required struct field `{dst_type}.{}`", df.name);
                            return Err(tc(
                                Tk::InvalidValueShape,
                                path.render_with_field(&df.name),
                                m,
                            )
                            .into());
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
    let mut ctx = TranscodeCtx {
        source: source_schema,
        target: target_schema,
        budget: None,
    };
    let mut path = PathStack::new();
    match ctx.transcode_named(type_name, type_name, value, &mut path, 0) {
        Ok(v) => Ok(v),
        Err(TcErr::Schema(e)) => Err(e),
        Err(TcErr::Budget(_)) => unreachable!("unbudgeted transcode cannot hit budget error"),
    }
}

pub fn try_transcode_value_between_schemas_with_budget(
    src_schema: &KiwiSchema,
    dst_schema: &KiwiSchema,
    def_name: &str,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<Result<(KiwiValue, MemoryReservation), SchemaTranscodeError>> {
    let res = budget.try_reserve(std::mem::size_of::<KiwiValue>())?;
    let mut ctx = TranscodeCtx {
        source: src_schema,
        target: dst_schema,
        budget: Some((budget, res)),
    };
    let mut path = PathStack::new();
    let out = match ctx.transcode_named(def_name, def_name, value, &mut path, 0) {
        Ok(v) => v,
        Err(TcErr::Schema(e)) => return Ok(Err(e)),
        Err(TcErr::Budget(e)) => return Err(e),
    };
    let (_, res) = ctx.budget.ok_or_else(|| {
        DesignError::Codec("missing budget reservation in budgeted transcode".to_owned())
    })?;
    Ok(Ok((out, res)))
}

pub fn transcode_value_between_schemas_with_budget(
    src_schema: &KiwiSchema,
    dst_schema: &KiwiSchema,
    def_name: &str,
    value: &KiwiValue,
    budget: &RequestMemoryBudget,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    match try_transcode_value_between_schemas_with_budget(
        src_schema, dst_schema, def_name, value, budget,
    )? {
        Ok(pair) => Ok(pair),
        Err(err) => Err(DesignError::from(err)),
    }
}
