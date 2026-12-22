//! Schema access shared by the decoder and the skipper: by name on a plain schema, or pre-resolved on an index.
use crate::error::DesignResult;

use super::{KiwiDef, KiwiField, KiwiFieldType, KiwiSchema};

pub(crate) trait SchemaView<'s>: Copy {
    type Def: Copy;
    type Field: Copy;

    fn def_named(self, name: &str) -> DesignResult<Self::Def>;
    fn kiwi_def(self, def: Self::Def) -> &'s KiwiDef;
    fn field_at(self, def: Self::Def, idx: usize) -> Self::Field;
    fn field_by_id(self, def: Self::Def, id: u32) -> Option<Self::Field>;
    fn kiwi_field(self, field: Self::Field) -> &'s KiwiField;
    /// The definition `name` that the type of `field` refers to.
    fn target(self, field: Self::Field, name: &str) -> DesignResult<Self::Def>;
}

impl<'s> SchemaView<'s> for &'s KiwiSchema {
    type Def = &'s KiwiDef;
    type Field = &'s KiwiField;

    fn def_named(self, name: &str) -> DesignResult<Self::Def> {
        self.definition(name)
    }

    fn kiwi_def(self, def: Self::Def) -> &'s KiwiDef {
        def
    }

    fn field_at(self, def: Self::Def, idx: usize) -> Self::Field {
        &def.fields[idx]
    }

    fn field_by_id(self, def: Self::Def, id: u32) -> Option<Self::Field> {
        def.fields_by_id.get(&id).map(|&idx| &def.fields[idx])
    }

    fn kiwi_field(self, field: Self::Field) -> &'s KiwiField {
        field
    }

    fn target(self, _: Self::Field, name: &str) -> DesignResult<Self::Def> {
        self.definition(name)
    }
}

const NO_FIELD: u32 = u32::MAX;
/// Ids above this are looked up in the map, so that a hostile id cannot size the table.
const MAX_DENSE_FIELD_ID: u32 = 4_096;

#[derive(Debug)]
pub(crate) struct IndexedField<'s> {
    field: &'s KiwiField,
    pub(crate) position: usize,
    target: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct IndexedDef<'s> {
    def: &'s KiwiDef,
    fields: Vec<IndexedField<'s>>,
    by_id: Vec<u32>,
}

/// A schema with its type names and field ids resolved once, for decoding many records.
#[derive(Debug)]
pub(crate) struct SchemaIndex<'s> {
    schema: &'s KiwiSchema,
    defs: Vec<IndexedDef<'s>>,
}

impl<'s> SchemaIndex<'s> {
    pub(crate) fn new(schema: &'s KiwiSchema) -> Self {
        let defs = schema
            .defs
            .iter()
            .map(|def| {
                let fields = def.fields.iter().enumerate().map(|(position, field)| {
                    let target = match &field.field_type {
                        Some(KiwiFieldType::Named(name)) => schema.defs_by_name.get(name).copied(),
                        _ => None,
                    };
                    IndexedField {
                        field,
                        position,
                        target,
                    }
                });
                let dense = def.fields_by_id.range(..=MAX_DENSE_FIELD_ID);
                let len = dense.clone().next_back().map_or(0, |(&id, _)| id + 1);
                let mut by_id = vec![NO_FIELD; len as usize];
                for (&id, &idx) in dense {
                    by_id[id as usize] = u32::try_from(idx).unwrap_or(NO_FIELD);
                }
                IndexedDef {
                    def,
                    fields: fields.collect(),
                    by_id,
                }
            })
            .collect();
        Self { schema, defs }
    }

    /// Upper bound of the heap bytes that [`Self::new`] allocates for `schema`.
    pub(crate) fn estimated_bytes(schema: &KiwiSchema) -> usize {
        schema.defs.iter().fold(0, |total: usize, def| {
            let dense = def.fields_by_id.range(..=MAX_DENSE_FIELD_ID).next_back();
            let ids = dense.map_or(0, |(&id, _)| id as usize + 1);
            total
                .saturating_add(size_of::<IndexedDef<'_>>())
                .saturating_add(
                    def.fields
                        .len()
                        .saturating_mul(size_of::<IndexedField<'_>>()),
                )
                .saturating_add(ids.saturating_mul(size_of::<u32>()))
        })
    }
}

impl<'s: 'i, 'i> SchemaView<'s> for &'i SchemaIndex<'s> {
    type Def = &'i IndexedDef<'s>;
    type Field = &'i IndexedField<'s>;

    fn def_named(self, name: &str) -> DesignResult<Self::Def> {
        Ok(&self.defs[self.schema.definition_index(name)?])
    }

    fn kiwi_def(self, def: Self::Def) -> &'s KiwiDef {
        def.def
    }

    fn field_at(self, def: Self::Def, idx: usize) -> Self::Field {
        &def.fields[idx]
    }

    fn field_by_id(self, def: Self::Def, id: u32) -> Option<Self::Field> {
        if id > MAX_DENSE_FIELD_ID {
            let idx = def.def.fields_by_id.get(&id)?;
            return Some(&def.fields[*idx]);
        }
        let idx = *def.by_id.get(id as usize)?;
        (idx != NO_FIELD).then(|| &def.fields[idx as usize])
    }

    fn kiwi_field(self, field: Self::Field) -> &'s KiwiField {
        field.field
    }

    fn target(self, field: Self::Field, name: &str) -> DesignResult<Self::Def> {
        match field.target {
            Some(idx) => Ok(&self.defs[idx]),
            None => self.def_named(name),
        }
    }
}
