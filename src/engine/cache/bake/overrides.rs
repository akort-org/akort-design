//! Bakes the colours that the overrides of an instance state through variables.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    ExpandedInstance, NodeId, NodeRecord, OccurrenceId, OverrideValue, ResolvedBindings,
};
use crate::variables::resolve::shadow_token;

use super::{materialize_alone, paint_has_token};

/// A node with the paints or effects of an override, if a variable gives one of them its colour.
pub(super) fn override_holder(value: &OverrideValue) -> Option<NodeRecord> {
    match value {
        OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
            if paints.iter().any(paint_has_token) =>
        {
            Some(NodeRecord {
                fills: paints.clone(),
                ..NodeRecord::default()
            })
        }
        OverrideValue::Layer(layer) => {
            let effects = layer.visual.as_ref()?.effects()?;
            let has_token = effects.iter().any(|own| shadow_token(own).is_some());
            has_token.then(|| NodeRecord {
                effects: effects.to_vec(),
                ..NodeRecord::default()
            })
        }
        _ => None,
    }
}

/// NUL cannot occur in a parsed id, so an override never shadows a real child occurrence.
pub(super) fn override_occurrence(id: &NodeId, index: usize) -> OccurrenceId {
    OccurrenceId::new(format!("{id}\0override{index}"))
}

pub(super) fn bake_overrides(
    node: &NodeRecord,
    flat: &BTreeMap<OccurrenceId, ExpandedInstance>,
    bindings: &mut ResolvedBindings,
    baked: &mut Cow<'_, NodeRecord>,
) {
    for index in 0..node.instance_overrides.len() {
        let occ = override_occurrence(&node.id, index);
        let Some(holder) = flat.get(&occ) else {
            continue;
        };
        let resolved = materialize_alone(&holder.effective_node, &occ, bindings).into_owned();
        match &mut baked.to_mut().instance_overrides[index].value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                *paints = resolved.fills;
            }
            OverrideValue::Layer(layer) => {
                if let Some(effects) = layer.visual.as_mut().and_then(|own| own.effects_mut()) {
                    effects.clone_from_slice(&resolved.effects);
                }
            }
            _ => {}
        }
    }
}
