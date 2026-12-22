//! Decoding of a chosen part of a record; everything else is only walked.
use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::kiwi::wire::ByteReader;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::message_codec::{DecodeState, insert_decoded_field, read_array_len, require_consumed};
use super::skip::{skip_field, walk_def_fields};
use super::view::IndexedDef;
use super::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, KiwiValue, MAP_ENTRY_BASE_BYTES, SchemaIndex,
    SchemaView, check_kiwi_depth,
};

#[derive(Debug, Clone)]
enum Pick {
    Skip,
    Whole,
    Part(FieldSelection),
}

/// The fields of one definition to decode, resolved to their positions in it.
#[derive(Debug, Clone)]
pub(crate) struct FieldSelection {
    picks: Vec<Pick>,
}

impl FieldSelection {
    /// `paths` name fields of `type_name`; `a.b` keeps only `b` inside `a`. Fields the schema lacks are ignored.
    pub(crate) fn new(schema: &KiwiSchema, type_name: &str, paths: &[&str]) -> DesignResult<Self> {
        let def = schema.definition(type_name)?;
        let mut nested: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        let mut picks = vec![Pick::Skip; def.fields.len()];
        for path in paths {
            let (head, rest) = path
                .split_once('.')
                .map_or((*path, None), |(h, r)| (h, Some(r)));
            let Some(&idx) = def.fields_by_name.get(head) else {
                continue;
            };
            match rest {
                Some(rest) => nested.entry(idx).or_default().push(rest),
                None => picks[idx] = Pick::Whole,
            }
        }
        for (idx, inner) in nested {
            if matches!(picks[idx], Pick::Whole) {
                continue;
            }
            picks[idx] = match &def.fields[idx].field_type {
                Some(KiwiFieldType::Named(name))
                    if schema.definition(name)?.kind != KiwiDefKind::Enum =>
                {
                    Pick::Part(Self::new(schema, name, &inner)?)
                }
                _ => Pick::Whole,
            };
        }
        Ok(Self { picks })
    }
}

/// Decodes the selected fields of one `type_name` record that spans all of `bytes`.
pub(crate) fn decode_selected_exact(
    index: &SchemaIndex<'_>,
    type_name: &str,
    selection: &FieldSelection,
    bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(KiwiValue, MemoryReservation)> {
    let mut reader = ByteReader::new(bytes);
    let mut state = DecodeState::new(budget, limits.max_node_changes)?;
    state.reserve(std::mem::size_of::<KiwiValue>())?;
    let def = index.def_named(type_name)?;
    let value = decode_part(index, def, selection, &mut reader, 0, &mut state)?;
    require_consumed(&reader, type_name)?;
    Ok((value, state.into_reservation()))
}

fn decode_part<'i>(
    index: &'i SchemaIndex<'_>,
    def: &'i IndexedDef<'_>,
    selection: &FieldSelection,
    reader: &mut ByteReader<'_>,
    depth: usize,
    state: &mut DecodeState<'_>,
) -> DesignResult<KiwiValue> {
    check_kiwi_depth(depth)?;
    let mut obj = BTreeMap::new();
    walk_def_fields(index, def, reader, |_, field, reader| {
        match &selection.picks[field.position] {
            Pick::Skip => skip_field(index, field, reader, depth),
            Pick::Whole => insert_decoded_field(&mut obj, index, field, reader, depth, state),
            Pick::Part(inner) => {
                let kiwi = index.kiwi_field(field);
                let Some(KiwiFieldType::Named(name)) = &kiwi.field_type else {
                    return insert_decoded_field(&mut obj, index, field, reader, depth, state);
                };
                state.reserve(MAP_ENTRY_BASE_BYTES.saturating_add(kiwi.name.len()))?;
                let target = index.target(field, name)?;
                let value = if kiwi.is_array {
                    let len = read_array_len(index, field, reader, state)?;
                    let mut items = Vec::new();
                    for _ in 0..len {
                        let item = decode_part(index, target, inner, reader, depth + 1, state)?;
                        state.push(&mut items, item, len)?;
                    }
                    KiwiValue::Array(items)
                } else {
                    decode_part(index, target, inner, reader, depth + 1, state)?
                };
                obj.insert(kiwi.name.clone(), value);
                Ok(())
            }
        }
    })?;
    Ok(KiwiValue::Object(obj))
}
