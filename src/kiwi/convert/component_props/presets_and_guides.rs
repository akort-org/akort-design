//! Export presets and layout guides in `symbolOverrides` rows.

use crate::ir::LayerOverride;
use crate::kiwi::convert::blob_table::rows_of;
use crate::kiwi::convert::{export_presets, guides};
use crate::kiwi::schema_table::KiwiValue as K;

/// Adds the presets of a row, and that it takes the layout guides away; `note` hears of what cannot be said.
pub(super) fn with_exports_and_guides(
    layer: Option<LayerOverride>,
    row: &K,
    note: &dyn Fn(&str, &str),
) -> Option<LayerOverride> {
    let clears_guides = rows_of(Some(row), guides::LAYOUT).is_empty();
    let clears_guides = row.field(guides::LAYOUT).is_some() && clears_guides;
    let states_presets = row.field(export_presets::FIELD).is_some();
    let exports = export_presets::presets_from_kiwi(row).filter(|_| states_presets);
    if states_presets && exports.is_none() {
        note(
            export_presets::UNREADABLE,
            export_presets::UNREADABLE_MESSAGE,
        );
    }
    if !clears_guides && exports.is_none() {
        return layer;
    }
    Some(LayerOverride {
        clears_guides,
        exports,
        ..layer.unwrap_or_default()
    })
}
