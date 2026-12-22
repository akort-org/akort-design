//! Walks encoded records without building values, with the same structural checks as the decoder.
use crate::error::{DesignError, DesignResult};
use crate::kiwi::wire::ByteReader;

use super::message_codec::{is_zero_size_struct, next_message_field};
use super::{KiwiDefKind, KiwiFieldType, MAX_KIWI_ARRAY_LEN, SchemaView, check_kiwi_depth};

fn codec(msg: String) -> DesignError {
    DesignError::Codec(msg)
}

/// Calls `f` with the start offset of every field of one encoded `def`; `f` must consume the field.
pub(crate) fn walk_def_fields<'s, V, F>(
    view: V,
    view_def: V::Def,
    r: &mut ByteReader<'_>,
    mut f: F,
) -> DesignResult<()>
where
    V: SchemaView<'s>,
    F: FnMut(usize, V::Field, &mut ByteReader<'_>) -> DesignResult<()>,
{
    let def = view.kiwi_def(view_def);
    match def.kind {
        KiwiDefKind::Struct => {
            for idx in 0..def.fields.len() {
                f(r.offset(), view.field_at(view_def, idx), r)?;
            }
            Ok(())
        }
        KiwiDefKind::Message => loop {
            let start = r.offset();
            let Some(field) = next_message_field(view, view_def, r)? else {
                return Ok(());
            };
            f(start, field, r)?;
        },
        KiwiDefKind::Enum => Err(codec(format!("expected struct/message for `{}`", def.name))),
    }
}

fn skip_type<'s, V: SchemaView<'s>>(
    view: V,
    field: V::Field,
    ft: &KiwiFieldType,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<()> {
    check_kiwi_depth(d)?;
    match ft {
        KiwiFieldType::Bool | KiwiFieldType::Byte => r.skip_bytes(1),
        KiwiFieldType::Int | KiwiFieldType::Uint => r.read_var_uint().map(|_| ()),
        KiwiFieldType::Float => {
            if r.read_byte()? != 0 {
                r.skip_bytes(3)?;
            }
            Ok(())
        }
        KiwiFieldType::String => r.read_str().map(|_| ()),
        KiwiFieldType::Int64 | KiwiFieldType::Uint64 => r.read_var_uint64().map(|_| ()),
        KiwiFieldType::Named(name) => {
            check_kiwi_depth(d + 1)?;
            let def = view.target(field, name)?;
            if view.kiwi_def(def).kind == KiwiDefKind::Enum {
                return r.read_var_uint().map(|_| ());
            }
            walk_def_fields(view, def, r, |_, inner, r| {
                skip_field(view, inner, r, d + 1)
            })
        }
    }
}

pub(crate) fn skip_field<'s, V: SchemaView<'s>>(
    view: V,
    view_field: V::Field,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<()> {
    check_kiwi_depth(d)?;
    let field = view.kiwi_field(view_field);
    let ft = field
        .field_type
        .as_ref()
        .ok_or_else(|| codec(format!("field `{}` has no type", field.name)))?;
    if !field.is_array {
        return skip_type(view, view_field, ft, r, d);
    }
    let len = r.read_var_uint()? as usize;
    if matches!(ft, KiwiFieldType::Byte) {
        return r.skip_bytes(len);
    }
    if len > MAX_KIWI_ARRAY_LEN {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_ARRAY_LEN",
            actual: len as u64,
            max: MAX_KIWI_ARRAY_LEN as u64,
        });
    }
    if is_zero_size_struct(view, view_field) {
        return if len > 0 {
            check_kiwi_depth(d + 1)
        } else {
            Ok(())
        };
    }
    if len > r.remaining() {
        return Err(codec(format!(
            "array `{}` len {len} > remaining {}",
            field.name,
            r.remaining()
        )));
    }
    if matches!(ft, KiwiFieldType::Bool) {
        return r.skip_bytes(len);
    }
    for _ in 0..len {
        skip_type(view, view_field, ft, r, d)?;
    }
    Ok(())
}
