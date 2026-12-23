//! Field lists of the import passes that read only a few fields of every node.
use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, WireNodeSlice};
use crate::kiwi::schema_table::{
    FieldSelection, KiwiSchema, KiwiValue, SchemaIndex, decode_selected_exact, decode_view_exact,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::asset_refs::AssetIndex;
use super::import_pass::node_slice_bytes;

/// What pass 1 and `SceneCandidates::push` read.
const RECORD_KIND_FIELDS: &[&str] = &[
    "guid",
    "type",
    "styleType",
    "internalOnly",
    "isStateGroup",
    "parentIndex",
    "pluginData",
];

/// What pass 4, `collect_prop_def_canonical_map`, `OverridePathIndex::record_node` and `count_non_finite` read.
const SCENE_INDEX_FIELDS: &[&str] = &[
    "type",
    "parentIndex",
    "pluginData",
    "componentPropDefs",
    "overrideKey",
    "stackMode",
    "gridRows",
    "gridColumns",
    "size",
    "transform",
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
    "arcData",
    "vectorData.normalizedSize",
    "symbolData.symbolID",
    "symbolData.symbolOverrides.overriddenSymbolID",
    "symbolData.symbolOverrides.guidPath",
    "symbolData.symbolOverrides.size",
    "derivedSymbolData.size",
    "derivedSymbolData.transform",
    "derivedSymbolData.derivedTextData.layoutSize",
];

/// Decodes whole records or the parts one import pass needs, with the schema resolved once.
pub(super) struct NodeDecoder<'a> {
    index: SchemaIndex<'a>,
    record_kind: FieldSelection,
    scene_index: FieldSelection,
    data_raw: &'a [u8],
    budget: &'a RequestMemoryBudget,
    limits: &'a DesignLimits,
    asset_index: AssetIndex,
    _reservation: MemoryReservation,
}

type Decoded = (KiwiValue, MemoryReservation);

impl<'a> NodeDecoder<'a> {
    pub(super) fn new(
        schema: &'a KiwiSchema,
        data_raw: &'a [u8],
        budget: &'a RequestMemoryBudget,
        limits: &'a DesignLimits,
    ) -> DesignResult<Self> {
        let _reservation = budget.try_reserve(SchemaIndex::estimated_bytes(schema))?;
        Ok(Self {
            index: SchemaIndex::new(schema),
            record_kind: FieldSelection::new(schema, "NodeChange", RECORD_KIND_FIELDS)?,
            scene_index: FieldSelection::new(schema, "NodeChange", SCENE_INDEX_FIELDS)?,
            data_raw,
            budget,
            limits,
            asset_index: AssetIndex::default(),
            _reservation,
        })
    }

    /// Every record decoded whole from now on has its asset references rewritten.
    pub(super) fn set_asset_index(&mut self, index: AssetIndex) {
        self.asset_index = index;
    }

    pub(super) fn into_asset_diagnostics(self) -> ImportDiagnostics {
        self.asset_index.into_diagnostics()
    }

    pub(super) fn whole(&self, slice: WireNodeSlice) -> DesignResult<Decoded> {
        let bytes = node_slice_bytes(self.data_raw, slice)?;
        let (mut nc, reservation) =
            decode_view_exact(&self.index, "NodeChange", bytes, self.budget, self.limits)?;
        self.asset_index.rewrite(&mut nc);
        Ok((nc, reservation))
    }

    /// Pass 1: only the kind of record, except for the few resources whose every field is captured.
    pub(super) fn for_partitioning(&self, slice: WireNodeSlice) -> DesignResult<Decoded> {
        let head = self.part(&self.record_kind, slice)?;
        let internal = || head.0.field("internalOnly").and_then(KiwiValue::as_bool) == Some(true);
        match head.0.field("type").and_then(KiwiValue::as_str) {
            Some("DOCUMENT" | "VARIABLE_SET") => self.whole(slice),
            Some("CANVAS") if internal() => self.whole(slice),
            _ => Ok(head),
        }
    }

    /// Pass 4: hierarchy, grids, property definitions and override paths; pages are captured whole.
    pub(super) fn for_scene_index(&self, slice: WireNodeSlice) -> DesignResult<Decoded> {
        let head = self.part(&self.scene_index, slice)?;
        if head.0.field("type").and_then(KiwiValue::as_str) == Some("CANVAS") {
            return self.whole(slice);
        }
        Ok(head)
    }

    fn part(&self, selection: &FieldSelection, slice: WireNodeSlice) -> DesignResult<Decoded> {
        let bytes = node_slice_bytes(self.data_raw, slice)?;
        decode_selected_exact(
            &self.index,
            "NodeChange",
            selection,
            bytes,
            self.budget,
            self.limits,
        )
    }
}
