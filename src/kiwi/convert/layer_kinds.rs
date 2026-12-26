//! The kinds of layers that a file names, and what a slice has of the fields of a layer.

use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, CapabilityDiagnostic, NodeKind};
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

/// Slices with a look or with layers in them: a file may have them, and neither shows.
pub(crate) fn unused_in_slices(
    doc: &AkDesignDocument,
) -> impl Iterator<Item = CapabilityDiagnostic> {
    let slices = doc.nodes.values().filter(|node| {
        let has_look = !(node.fills.is_empty()
            && node.strokes.is_empty()
            && node.effects.is_empty()
            && node.style_refs.is_empty());
        node.kind == NodeKind::Slice && (has_look || !node.children.is_empty())
    });
    slices.map(|node| CapabilityDiagnostic {
        code: "SliceContentNotUsed".to_owned(),
        node_id: Some(node.id.as_str().to_owned()),
        message: "a slice draws nothing and holds no layers, so its fill, stroke, effect, style or children are not used; `check` refuses them".to_owned(),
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
