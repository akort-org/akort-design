//! `LayerVisualOverride` values of `symbolOverrides` rows.

use std::cell::RefCell;

use crate::ir::{ImportDiagnostics, LayerOverride, LayerVisualOverride, WireGuid};
use crate::kiwi::convert::import_pass::ImportPurpose;
use crate::kiwi::convert::node_import::NodeProjectionCtx;
use crate::kiwi::schema_table::KiwiValue as K;

/// Reads the visual fields stated on `row`, which lands on node `target`; an editable import has none.
pub(super) fn visual_from_row(
    row: &K,
    target: WireGuid,
    ctx: &NodeProjectionCtx<'_>,
) -> Option<Box<LayerVisualOverride>> {
    let NodeProjectionCtx {
        purpose,
        diagnostics,
        ..
    } = ctx;
    match purpose {
        ImportPurpose::Editable => None,
        ImportPurpose::RenderOnly => stated_visual(row, target, diagnostics),
    }
}

/// Reads nothing yet.
fn stated_visual(
    _row: &K,
    _target: WireGuid,
    _diagnostics: &RefCell<ImportDiagnostics>,
) -> Option<Box<LayerVisualOverride>> {
    None
}

/// Joins what one row states in both groups; a row with only visual fields still gives an override.
pub(super) fn merge_visual(
    layer: Option<LayerOverride>,
    visual: Option<Box<LayerVisualOverride>>,
) -> Option<LayerOverride> {
    if visual.is_none() {
        return layer;
    }
    Some(LayerOverride {
        visual,
        ..layer.unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::VisualField;

    #[test]
    fn merge_visual_keeps_both_groups_and_invents_none() {
        let layer = LayerOverride {
            stroke_weight: Some(2.0),
            ..LayerOverride::default()
        };
        let visual = Box::new(LayerVisualOverride::new(vec![VisualField::FillStyle(None)]));

        assert_eq!(merge_visual(None, None), None);
        assert_eq!(merge_visual(Some(layer.clone()), None), Some(layer.clone()));
        let alone = merge_visual(None, Some(visual.clone())).unwrap();
        assert_eq!(alone.visual.as_ref(), Some(&visual));
        assert_eq!(alone.stroke_weight, None);
        let both = merge_visual(Some(layer), Some(visual.clone())).unwrap();
        assert_eq!((both.stroke_weight, both.visual), (Some(2.0), Some(visual)));
    }
}
