//! What an instance states of its look: a file says it only in the row for the instance itself, and its record has the final look.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::binding::{BindingField, binding_key, effective_binding};
use crate::ir::{
    AkDesignDocument, CornerRadii, NodeId, NodeKind, NodeRecord, StatedLook, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::split_io::baselines::{LegacyDigestMatcher, compute_single_node_baseline_digest};

use super::blob_table::rows_of;
use super::geometry::corner_radii_from_kiwi;
use super::instance_root::{RADIUS_FIELDS, is_root_row};
use super::older_import::read_records;
use super::utf::{guid_from_kiwi, write_corner_radii};
use super::variables::extract_alias_guid;

/// Texts below this level print the copies in a record and have no words for a stated default.
pub(crate) const STATED_LOOK_LEVEL: u32 = 14;

const BINDING_MAPS: [&str; 2] = ["variableConsumptionMap", "parameterConsumptionMap"];
/// Wire names of the corners in the order of `CornerRadii`.
const CORNER_FIELDS: [(&str, BindingField); 4] = [
    (
        "rectangleTopLeftCornerRadius",
        BindingField::CornerRadiusTopLeft,
    ),
    (
        "rectangleTopRightCornerRadius",
        BindingField::CornerRadiusTopRight,
    ),
    (
        "rectangleBottomRightCornerRadius",
        BindingField::CornerRadiusBottomRight,
    ),
    (
        "rectangleBottomLeftCornerRadius",
        BindingField::CornerRadiusBottomLeft,
    ),
];

/// The wire names of the properties that a record or a row binds.
fn bound_fields(record: &KiwiValue) -> impl Iterator<Item = &str> {
    let entries = BINDING_MAPS
        .into_iter()
        .filter_map(|map| record.field(map))
        .flat_map(|map| rows_of(Some(map), "entries"));
    entries.filter_map(|entry| {
        entry.field("variableData").and_then(extract_alias_guid)?;
        entry.field("variableField")?.as_str()
    })
}

/// What the record `nc` of an instance states of its look.
fn stated_in_rows(nc: &KiwiValue) -> StatedLook {
    let data = nc.field("symbolData");
    let symbol = data.and_then(|data| data.field("symbolID"));
    let Some(symbol) = symbol.and_then(guid_from_kiwi) else {
        return StatedLook::default();
    };
    let mut stated = StatedLook::default();
    let rows = rows_of(data, "symbolOverrides").iter();
    for row in rows.filter(|row| is_root_row(row, symbol)) {
        let mut bound = StatedLook::default();
        bound_fields(row).for_each(|field| bound.add_bound(field));
        bound_fields(row).for_each(|field| stated.add_bound(field));
        if row.field("opacity").is_some() {
            stated.add(BindingField::Opacity);
        }
        // Figma names all four corners when one changes; a number without a token is one of a whole list in the text.
        let has_literal = RADIUS_FIELDS.iter().any(|field| {
            let corner = CORNER_FIELDS.iter().find(|(name, _)| name == field);
            row.field(field).is_some() && corner.is_none_or(|(_, corner)| !bound.has(*corner))
        });
        if has_literal {
            stated.add_all_corners();
        }
    }
    stated
}

/// Marks what the stored record `nc` of `node` states; without `component_is_known` that is all it has.
pub(super) fn read(node: &mut NodeRecord, nc: &KiwiValue, component_is_known: bool) {
    if node.kind != NodeKind::Instance {
        return;
    }
    if component_is_known {
        node.stated_look = stated_in_rows(nc);
        return;
    }
    if node.opacity != 1.0 {
        node.stated_look.add(BindingField::Opacity);
    }
    if node.corner_radii != CornerRadii::default() {
        node.stated_look.add_all_corners();
    }
    node.state_bindings();
}

/// Leaves of an instance what a text can say: no copies, and no number beside the token of a single corner.
pub(super) fn as_text(node: &mut NodeRecord) {
    if node.kind != NodeKind::Instance {
        return;
    }
    node.drop_copied_look();
    if !node.stated_look.has_all_corners() {
        node.corner_radii = CornerRadii::default();
    }
}

/// `node` as a complete record has it, if it is one of Figma: with a copy of what it leaves to its component.
pub(super) fn with_copies(doc: &AkDesignDocument, node: &NodeRecord) -> Option<NodeRecord> {
    let is_figmas = node.kind == NodeKind::Instance && node.source_id.is_none();
    let id = node.component_id.as_ref().filter(|_| is_figmas)?;
    let component = doc.nodes.get(id)?;
    let mut own = node.clone();
    own.copy_look(component);
    Some(own)
}

/// Writes what the instance `node` states of its look into `row`, what it changes on itself.
pub(super) fn write(
    nc: &mut BTreeMap<String, KiwiValue>,
    row: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    component: &NodeRecord,
) {
    if node.states_opacity() {
        let value = KiwiValue::Float(node.opacity);
        nc.insert("opacity".to_owned(), value.clone());
        row.insert("opacity".to_owned(), value);
    } else if node.source_id.is_some() && component.opacity != 1.0 {
        nc.remove("opacity");
    }
    let stated = node.stated_look;
    if stated.has_all_corners() {
        let mut radii = BTreeMap::new();
        write_corner_radii(&mut radii, node.corner_radii);
        radii
            .entry("cornerRadius".to_owned())
            .or_insert(KiwiValue::Float(0.0));
        let base = component.corner_radii;
        if base != CornerRadii::uniform(base.top_left) {
            radii
                .entry("rectangleCornerRadiiIndependent".to_owned())
                .or_insert(KiwiValue::Bool(false));
        }
        nc.extend(radii.clone());
        row.extend(radii);
    } else {
        let radii = node.corner_radii;
        let corners = [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ];
        let corners = CORNER_FIELDS.into_iter().zip(corners);
        for ((name, _), radius) in corners.filter(|((_, corner), _)| stated.has(*corner)) {
            nc.insert(name.to_owned(), KiwiValue::Float(radius));
            row.insert(name.to_owned(), KiwiValue::Float(radius));
        }
        if node.states_corner_radii() {
            let independent = "rectangleCornerRadiiIndependent".to_owned();
            nc.insert(independent, KiwiValue::Bool(true));
        }
    }
    let mut keys = node.variable_bindings.fields.keys();
    if keys.any(|key| {
        let mut bound = StatedLook::default();
        bound.add_bound(key);
        !bound.is_empty() && !node.is_copied_binding(key)
    }) {
        for map in BINDING_MAPS {
            if let Some(value) = nc.get(map) {
                row.insert(map.to_owned(), value.clone());
            }
        }
    }
}

/// Takes the look that `node` leaves to its component out of the row for the instance itself.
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
        for map in BINDING_MAPS {
            if row
                .get_mut(map)
                .is_some_and(|map| drop_copied_entries(map, node))
            {
                row.remove(map);
            }
        }
        row.len() > 1
    });
}

/// Returns whether nothing is left because of it.
fn drop_copied_entries(map: &mut KiwiValue, node: &NodeRecord) -> bool {
    let KiwiValue::Object(map) = map else {
        return false;
    };
    let Some(KiwiValue::Array(entries)) = map.get_mut("entries") else {
        return false;
    };
    let count = entries.len();
    entries.retain(|entry| {
        let field = entry.field("variableField").and_then(KiwiValue::as_str);
        !field.is_some_and(|field| binding_key(field).is_some() && node.is_copied_binding(field))
    });
    entries.is_empty() && count > 0
}

/// The look that the stored record of an instance has, and what of it the record states.
struct StoredLook {
    opacity: f32,
    radii: CornerRadii,
    bound: StatedLook,
    stated: StatedLook,
}

impl StoredLook {
    fn of(nc: &KiwiValue) -> Self {
        let mut bound = StatedLook::default();
        bound_fields(nc).for_each(|field| bound.add_bound(field));
        let opacity = nc.field("opacity").and_then(KiwiValue::as_f32);
        Self {
            opacity: opacity.filter(|value| value.is_finite()).unwrap_or(1.0),
            radii: corner_radii_from_kiwi(nc),
            bound,
            stated: stated_in_rows(nc),
        }
    }
}

/// Settles what an older text of `node` says: a value that the record only copies is none of the instance, and a default may be one.
///
/// Somebody may have edited such a text; `is_edited` then keeps every value that differs from the record.
fn settle(
    node: &mut NodeRecord,
    stored: &StoredLook,
    component: Option<&NodeRecord>,
    is_edited: bool,
) {
    let was_bound = |field| {
        let own = effective_binding(&node.variable_bindings.fields, field);
        let base = component.map(|base| &base.variable_bindings.fields);
        let base = base.and_then(|fields| effective_binding(fields, field));
        own.is_some() == stored.bound.has(field) && (!is_edited || own.is_none() || own == base)
    };
    let mut stated = stored.stated;
    if !was_bound(BindingField::Opacity) || (is_edited && node.opacity != stored.opacity) {
        stated.add(BindingField::Opacity);
    }
    if is_edited && node.corner_radii != stored.radii {
        stated.add_all_corners();
    }
    for (_, corner) in CORNER_FIELDS {
        if !was_bound(corner) {
            stated.add(corner);
        }
    }
    node.stated_look = stated;
    as_text(node);
}

/// Reads the instances of the modules `older`, whose texts are below [`STATED_LOOK_LEVEL`], as a text of today.
pub(crate) fn settle_older_looks(
    doc: &mut AkDesignDocument,
    older: &BTreeSet<NodeId>,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let Some(preserved) = doc.preserved.as_ref().filter(|p| !p.wire_store.is_empty()) else {
        return Ok(());
    };
    let guid_of = |id: &NodeId| {
        let node = doc.nodes.get(id)?;
        let is_instance = node.kind == NodeKind::Instance;
        let known = node.component_id.as_ref()?;
        let guid = node
            .wire_guid
            .or_else(|| preserved.source_to_wire.get(id).copied())?;
        (is_instance && doc.nodes.contains_key(known)).then(|| (guid, id.clone()))
    };
    let instances: Vec<(WireGuid, NodeId)> = older.iter().filter_map(guid_of).collect();
    if instances.is_empty() {
        return Ok(());
    }
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let mut stored = Vec::new();
    read_records(preserved, instances, &budget, limits, |id, record| {
        stored.push((id, StoredLook::of(record)));
    })?;
    let mut matcher = LegacyDigestMatcher::new(doc);
    let mut settled = Vec::with_capacity(stored.len());
    for (id, look) in stored {
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        let baseline = preserved.baseline_node_digests.get(&id);
        let is_edited = !baseline.is_some_and(|baseline| {
            let mut then = node.clone();
            then.stated_look = StatedLook::default();
            matcher.older_node_matches(&then, baseline)
        });
        let component = node.component_id.as_ref().and_then(|id| doc.nodes.get(id));
        let mut own = node.clone();
        settle(&mut own, &look, component, is_edited);
        let digest = (!is_edited).then(|| compute_single_node_baseline_digest(doc, &own));
        settled.push((id, own, digest));
    }
    for (id, own, digest) in settled {
        // The digest of an unedited node follows it, or a build would take it for changed.
        if let (Some(digest), Some(preserved)) = (digest, doc.preserved.as_mut())
            && preserved.baseline_node_digests.get(&id) != Some(&digest)
        {
            preserved.baseline_node_digests.insert(id.clone(), digest);
        }
        doc.nodes.insert(id, own);
    }
    Ok(())
}
