//! The kinds of layers that a file names, and what a slice has of the fields of a layer.

use std::collections::BTreeMap;

use crate::ir::NodeKind;
use crate::kiwi::schema_table::KiwiValue;

/// The kind of a stored layer, `None` where the language has no word for it.
pub(super) fn kind_from_wire(wire_type: &str) -> Option<NodeKind> {
    Some(match wire_type {
        "SECTION" => NodeKind::Section,
        "GROUP" => NodeKind::Group,
        "FRAME" => NodeKind::Frame,
        "RECTANGLE" => NodeKind::Rectangle,
        "ROUNDED_RECTANGLE" => NodeKind::RoundedRectangle,
        "ELLIPSE" => NodeKind::Ellipse,
        "LINE" => NodeKind::Line,
        "REGULAR_POLYGON" => NodeKind::Polygon,
        "STAR" => NodeKind::Star,
        "VECTOR" => NodeKind::Vector,
        "BOOLEAN_OPERATION" => NodeKind::BooleanOperation,
        "TEXT" => NodeKind::Text,
        "TEXT_PATH" => NodeKind::TextPath,
        "SYMBOL" => NodeKind::Component,
        "INSTANCE" => NodeKind::Instance,
        "SLICE" => NodeKind::Slice,
        _ => return None,
    })
}

/// A slice has a place, a size and export presets; these are the defaults that other layers state.
const NO_SLICE_FIELDS: [&str; 9] = [
    "fillPaints",
    "strokePaints",
    "strokeWeight",
    "strokeAlign",
    "strokeCap",
    "strokeJoin",
    "effects",
    "fillGeometry",
    "strokeGeometry",
];

/// Leaves out of the slice `nc` what only layers that draw have, unless the file stated it.
pub(super) fn strip_slice(nc: &mut BTreeMap<String, KiwiValue>, raw_nc: Option<&KiwiValue>) {
    for field in NO_SLICE_FIELDS {
        match raw_nc.and_then(|raw| raw.field(field)) {
            Some(stored) => nc.insert(field.to_owned(), stored.clone()),
            None => nc.remove(field),
        };
    }
}
