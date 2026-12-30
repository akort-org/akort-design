//! The defaults that an instance states against its component, which a file has only in the row for the instance itself.

use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, NodeId, NodeKind, NodeRecord, StatedDefaults, TEXT_LEVEL, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::blob_table::rows_of;
use super::instance_root::{RADIUS_FIELDS, is_root_row};
use super::older_import::read_records;
use super::utf::guid_from_kiwi;

/// Texts below this level have no words for a stated default.
pub(super) const STATED_DEFAULTS_LEVEL: u32 = 14;

const _: () = assert!(STATED_DEFAULTS_LEVEL <= TEXT_LEVEL);

fn stated_in_row(nc: &KiwiValue) -> StatedDefaults {
    let data = nc.field("symbolData");
    let symbol = data
        .and_then(|data| data.field("symbolID"))
        .and_then(guid_from_kiwi);
    let Some(symbol) = symbol else {
        return StatedDefaults::default();
    };
    let rows = rows_of(data, "symbolOverrides").iter();
    let rows = rows.filter(|row| is_root_row(row, symbol));
    rows.fold(StatedDefaults::default(), |own, row| StatedDefaults {
        opacity: own.opacity || row.field("opacity").is_some(),
        corner_radii: own.corner_radii
            || RADIUS_FIELDS.iter().any(|field| row.field(field).is_some()),
    })
}

/// Marks the defaults that the stored record `nc` of `node` states.
pub(super) fn read(node: &mut NodeRecord, nc: &KiwiValue) {
    if node.kind == NodeKind::Instance {
        node.stated_defaults = stated_in_row(nc);
        node.normalize_stated_defaults();
    }
}

/// Adds to `own` what its text had no words for.
pub(super) fn complete(own: &mut NodeRecord, stored: StatedDefaults) {
    own.stated_defaults.opacity |= stored.opacity;
    own.stated_defaults.corner_radii |= stored.corner_radii;
    own.normalize_stated_defaults();
}

/// Whether the component gives `node` a value where the text of `node` has none.
fn may_hide_a_default(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    let component = node.component_id.as_ref().and_then(|id| doc.nodes.get(id));
    let is_plain = |component: &NodeRecord| {
        component.kind == NodeKind::Component
            && (node.states_opacity() || !component.states_opacity())
            && (node.states_corner_radii() || !component.states_corner_radii())
            && component.variable_bindings.fields.is_empty()
    };
    node.kind == NodeKind::Instance && !component.is_some_and(is_plain)
}

/// Marks the defaults that an older text took from a Figma file without a word for them.
pub(crate) fn state_stored_defaults(
    doc: &mut AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let older = doc.preserved.as_ref();
    let Some(preserved) =
        older.filter(|p| p.text_level < STATED_DEFAULTS_LEVEL && !p.wire_store.is_empty())
    else {
        return Ok(());
    };
    let guid_of = |(id, node): (&NodeId, &NodeRecord)| {
        let guid = node.wire_guid;
        let guid = guid.or_else(|| preserved.source_to_wire.get(id).copied())?;
        may_hide_a_default(doc, node).then(|| (guid, id.clone()))
    };
    let instances: Vec<(WireGuid, NodeId)> = doc.nodes.iter().filter_map(guid_of).collect();
    if instances.is_empty() {
        return Ok(());
    }
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let mut stored = Vec::new();
    read_records(preserved, instances, &budget, limits, |id, record| {
        stored.push((id, stated_in_row(record)));
    })?;
    for (id, stated) in stored {
        if let Some(node) = doc.nodes.get_mut(&id) {
            complete(node, stated);
        }
    }
    Ok(())
}

/// Writes how an instance stands to the opacity and the radii of `component`.
///
/// `row` is what the instance changes on itself. Figma reads a radius of `row` over the corner fields of the component.
pub(super) fn write(
    nc: &mut BTreeMap<String, KiwiValue>,
    row: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    component: &NodeRecord,
) {
    let is_complete = node.source_id.is_none();
    if node.stated_defaults.opacity {
        let value = KiwiValue::Float(node.opacity);
        nc.insert("opacity".to_owned(), value.clone());
        row.insert("opacity".to_owned(), value);
    } else if !node.states_opacity() && component.states_opacity() {
        // A record of ours leaves out what it does not state; one of Figma has a copy.
        nc.remove("opacity");
        if is_complete {
            nc.insert("opacity".to_owned(), KiwiValue::Float(component.opacity));
        }
    }
    let radii = component.corner_radii;
    if node.stated_defaults.corner_radii {
        let sharp = [
            ("cornerRadius", KiwiValue::Float(0.0)),
            ("rectangleCornerRadiiIndependent", KiwiValue::Bool(false)),
        ];
        for (field, value) in sharp {
            nc.insert(field.to_owned(), value.clone());
            row.insert(field.to_owned(), value);
        }
    } else if !node.states_corner_radii() && component.states_corner_radii() && is_complete {
        super::utf::write_corner_radii(nc, radii);
    }
}

/// Takes the opacity and the radii that `node` no longer states out of the row that a stored record had for it.
pub(super) fn drop_unstated(nc: &mut BTreeMap<String, KiwiValue>, node: &NodeRecord) {
    if node.kind != NodeKind::Instance {
        return;
    }
    let Some(KiwiValue::Object(data)) = nc.get_mut("symbolData") else {
        return;
    };
    let Some(symbol) = data.get("symbolID").and_then(guid_from_kiwi) else {
        return;
    };
    let Some(KiwiValue::Array(rows)) = data.get_mut("symbolOverrides") else {
        return;
    };
    rows.retain_mut(|row| {
        if !is_root_row(row, symbol) {
            return true;
        }
        let KiwiValue::Object(row) = row else {
            return true;
        };
        if !node.states_opacity() {
            row.remove("opacity");
        }
        if !node.states_corner_radii() {
            row.retain(|field, _| !RADIUS_FIELDS.contains(&field.as_str()));
        }
        row.len() > 1
    });
}
