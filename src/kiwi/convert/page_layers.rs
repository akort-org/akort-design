//! Reads the outline of page layers that an import does not load, without the resources of the file.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, NodeId, NodeRecord, WireGuid};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::absent_refs::AbsentRefs;
use super::blob_table::BlobBytesLookup;
use super::import_pass::ImportPurpose;
use super::node_import::{NodeProjectionCtx, project_node_record_from_nc};
use super::override_paths::OverridePathIndex;
use super::utf::{matrix_from_kiwi, vector_from_kiwi};

/// Projects records like a render-only import that knows no other node, style or variable.
pub(crate) struct LayerProjector<'a> {
    schema: &'a KiwiSchema,
    limits: &'a DesignLimits,
    absent_refs: AbsentRefs<'static>,
    override_paths: OverridePathIndex,
}

impl<'a> LayerProjector<'a> {
    pub(crate) fn new(schema: &'a KiwiSchema, limits: &'a DesignLimits) -> Self {
        Self {
            schema,
            limits,
            absent_refs: AbsentRefs::inactive(),
            override_paths: OverridePathIndex::default(),
        }
    }

    /// `fields` lack all content, so nothing is looked up and nothing is retained.
    pub(crate) fn project(
        &self,
        fields: &KiwiValue,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<NodeRecord> {
        let ctx = NodeProjectionCtx {
            schema: self.schema,
            guid_to_node_id: &BTreeMap::new(),
            col_guid_to_name: &BTreeMap::new(),
            mode_guid_to_id: &BTreeMap::new(),
            var_guid_to_token: &BTreeMap::new(),
            style_guid_to_name: &BTreeMap::new(),
            wire_to_sha256: &BTreeMap::new(),
            grid_parent_row_index: &BTreeMap::new(),
            grid_parent_col_index: &BTreeMap::new(),
            prop_def_to_canonical: &BTreeMap::new(),
            max_prop_entries: self.limits.max_nodes.saturating_mul(16),
            max_nesting_depth: self.limits.max_instance_depth,
            cumulative_prop_entries: Cell::new(0),
            override_paths: &self.override_paths,
            absent_refs: &self.absent_refs,
            purpose: ImportPurpose::RenderOnly,
            style_paints: &BTreeMap::new(),
            diagnostics: &RefCell::new(ImportDiagnostics::default()),
        };
        let blobs = BlobBytesLookup::WireSlices {
            raw: &[],
            blob_slices: &[],
        };
        project_node_record_from_nc(
            fields,
            WireGuid::default(),
            NodeId::default(),
            None,
            None,
            None,
            false,
            String::new(),
            Vec::new(),
            &ctx,
            blobs,
            budget,
            &mut budget.try_reserve(0)?,
        )
    }
}

/// Whether the record states a finite size and transform.
pub(crate) fn is_placed(fields: &KiwiValue) -> bool {
    let size = fields.field("size").and_then(vector_from_kiwi);
    let transform = fields.field("transform").and_then(matrix_from_kiwi);
    let (Some((width, height)), Some(at)) = (size, transform) else {
        return false;
    };
    let stored = [
        width, height, at.m00, at.m01, at.m02, at.m10, at.m11, at.m12,
    ];
    stored.iter().all(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiwi::convert::utf::{guid_to_kiwi, matrix_to_kiwi, vector_to_kiwi};
    use crate::kiwi::schema_table::try_default_fig_schema;

    fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
    }

    #[test]
    fn a_layer_whose_visibility_follows_a_component_property_is_projected() {
        let def = object([("defId", guid_to_kiwi(WireGuid::new(1, 2)))]);
        let value = object([("propRefValue", def)]);
        let entry = object([
            ("variableField", KiwiValue::enum_named("VISIBLE")),
            ("variableData", object([("value", value)])),
        ]);
        let entries = object([("entries", KiwiValue::Array(vec![entry]))]);
        let record = object([
            ("name", KiwiValue::String("Badge".to_owned())),
            ("visible", KiwiValue::Bool(false)),
            ("parameterConsumptionMap", entries),
        ]);
        let limits = DesignLimits::default();
        let projector = LayerProjector::new(try_default_fig_schema().unwrap(), &limits);
        let budget = RequestMemoryBudget::default();
        let node = projector.project(&record, &budget).unwrap();
        assert_eq!((node.name.as_str(), node.visible), ("Badge", false));
        assert_eq!(node.component_prop_refs.len(), 1);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn a_layer_is_placed_only_by_a_finite_size_and_transform() {
        let place = ("transform", matrix_to_kiwi(Default::default()));
        let size = |width| ("size", vector_to_kiwi(width, 20.0));
        assert!(is_placed(&object([size(30.0), place.clone()])));
        assert!(!is_placed(&object([size(f32::NAN), place.clone()])));
        assert!(!is_placed(&object([size(30.0)])));
        assert!(!is_placed(&object([place])));
    }
}
