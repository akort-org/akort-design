//! What an instance changes on itself. Figma reads it only from a row of `symbolOverrides` that names the component, and otherwise resets the instance to the component.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, LayoutMode, NodeKind, NodeRecord, SizingMode, Stroke, StrokeWeights, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::scene::with_component_properties;

use super::blob_table::rows_of;
use super::layout::stack_fields;
use super::utf::{guid_from_kiwi, guid_to_kiwi};
use super::{export_presets, guides, proportions, stated_defaults};

const SIZE_TOLERANCE: f32 = 1e-4;
pub(super) const RADIUS_FIELDS: &[&str] = &[
    "cornerRadius",
    "rectangleCornerRadiiIndependent",
    "rectangleTopLeftCornerRadius",
    "rectangleTopRightCornerRadius",
    "rectangleBottomRightCornerRadius",
    "rectangleBottomLeftCornerRadius",
];
const SIDE_FIELDS: &[&str] = &[
    "borderStrokeWeightsIndependent",
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
];
const STYLE_FIELDS: &[&str] = &[
    "styleIdForFill",
    "styleIdForStrokeFill",
    "styleIdForEffect",
    "styleIdForGrid",
];

/// Whether an override row changes the instance itself, whose component is `symbol`.
pub(super) fn is_root_row(row: &KiwiValue, symbol: WireGuid) -> bool {
    let path = rows_of(row.field("guidPath"), "guids");
    matches!(path, [only] if guid_from_kiwi(only) == Some(symbol))
}

/// Adds what the instance `node`, written as `nc`, changes on itself to its override rows.
pub(super) fn write_root_row(
    nc: &mut BTreeMap<String, KiwiValue>,
    doc: &AkDesignDocument,
    node: &NodeRecord,
) {
    let component = node
        .component_id
        .as_ref()
        .filter(|_| node.kind == NodeKind::Instance);
    let Some(component) = component.and_then(|id| doc.nodes.get(id)) else {
        return;
    };
    let mut changed: BTreeMap<String, KiwiValue> = changed_fields(doc, node, component)
        .into_iter()
        .filter_map(|field| Some((field.to_owned(), nc.get(field)?.clone())))
        .collect();
    for (field, value) in changed_stack_fields(node, component) {
        nc.entry(field.to_owned()).or_insert_with(|| value.clone());
        changed.insert(field.to_owned(), value);
    }
    stated_defaults::write(nc, &mut changed, node, component);
    // Figma leaves an open lock out of the instance and states it in the row.
    if node.proportions.locked != component.proportions.locked {
        let locked = KiwiValue::Bool(node.proportions.locked);
        changed.insert(proportions::LOCK.to_owned(), locked);
    }
    // What the instance takes away is an empty list in the row, and in the row alone.
    let layout = |node: &NodeRecord| {
        let guides = node.guides.as_ref();
        guides
            .map(|guides| guides.layout.clone())
            .unwrap_or_default()
    };
    let empty = |field: &str| (field.to_owned(), KiwiValue::Array(Vec::new()));
    let own_guides = layout(node);
    if own_guides != layout(component) {
        let row = nc.get(guides::LAYOUT).cloned();
        let row = row.map(|own| (guides::LAYOUT.to_owned(), own));
        changed.extend(row.or_else(|| own_guides.is_empty().then(|| empty(guides::LAYOUT))));
    }
    if node.export_presets.is_empty() && !component.export_presets.is_empty() {
        changed.extend([empty(export_presets::FIELD)]);
    }
    let Some(KiwiValue::Object(symbol_data)) = nc.get_mut("symbolData") else {
        return;
    };
    let Some(symbol) = symbol_data.get("symbolID").and_then(guid_from_kiwi) else {
        return;
    };
    if changed.is_empty() {
        return;
    }
    let rows = symbol_data
        .entry("symbolOverrides".to_owned())
        .or_insert_with(|| KiwiValue::Array(Vec::new()));
    let KiwiValue::Array(rows) = rows else {
        return;
    };
    if let Some(KiwiValue::Object(row)) = rows.iter_mut().find(|row| is_root_row(row, symbol)) {
        row.extend(changed);
        return;
    }
    let guids = KiwiValue::Array(vec![guid_to_kiwi(symbol)]);
    let path = KiwiValue::Object(BTreeMap::from([("guids".to_owned(), guids)]));
    changed.insert("guidPath".to_owned(), path);
    rows.insert(0, KiwiValue::Object(changed));
}

/// The name that Figma gives an instance: that of the component, or of the set it is a variant of.
fn has_default_name(doc: &AkDesignDocument, node: &NodeRecord, component: &NodeRecord) -> bool {
    let set = component.parent.as_ref().and_then(|id| doc.nodes.get(id));
    let set = set.filter(|set| set.kind == NodeKind::ComponentSet);
    node.name == component.name || set.is_some_and(|set| node.name == set.name)
}

fn differs_in_size(own: (f32, SizingMode), component: (f32, SizingMode)) -> bool {
    own.1 == SizingMode::Fixed && (own.0 - component.0).abs() > SIZE_TOLERANCE
}

/// The wire names of the fields in which the instance differs. Where it stands in its parent is no change of the component.
fn changed_fields(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    component: &NodeRecord,
) -> Vec<&'static str> {
    let own = with_component_properties(node, component);
    let size_differs = differs_in_size(
        (own.width, own.layout_sizing_h),
        (component.width, component.layout_sizing_h),
    ) || differs_in_size(
        (own.height, own.layout_sizing_v),
        (component.height, component.layout_sizing_v),
    );
    let groups: [(bool, &[&str]); 14] = [
        (!has_default_name(doc, node, component), &["name"]),
        (size_differs, &["size"]),
        (own.opacity != component.opacity, &["opacity"]),
        (own.blend_mode != component.blend_mode, &["blendMode"]),
        (
            own.clips_content != component.clips_content,
            &["frameMaskDisabled"],
        ),
        (own.fills != component.fills, &["fillPaints"]),
        (own.effects != component.effects, &["effects"]),
        (own.corner_radii != component.corner_radii, RADIUS_FIELDS),
        (
            own.corner_smoothing != component.corner_smoothing,
            &["cornerSmoothing"],
        ),
        (
            (own.min_width, own.min_height) != (component.min_width, component.min_height),
            &["minSize"],
        ),
        (
            (own.max_width, own.max_height) != (component.max_width, component.max_height),
            &["maxSize"],
        ),
        (own.layout_positioning_absolute, &["stackPositioning"]),
        (own.style_refs != component.style_refs, STYLE_FIELDS),
        (
            !node.pinned_modes.is_empty() && node.pinned_modes != component.pinned_modes,
            &["variableModeBySetMap"],
        ),
    ];
    let mut fields: Vec<_> = groups
        .into_iter()
        .filter(|(differs, _)| *differs)
        .flat_map(|(_, fields)| fields.iter().copied())
        .collect();
    let mut bindings = node.variable_bindings.fields.iter();
    if bindings.any(|(field, token)| {
        field != "visible" && component.variable_bindings.fields.get(field) != Some(token)
    }) {
        fields.extend(["variableConsumptionMap", "parameterConsumptionMap"]);
    }
    if !node.export_presets.is_empty() && node.export_presets != component.export_presets {
        fields.push("exportSettings");
    }
    if node.stroke_look.is_some() && node.stroke_look != component.stroke_look {
        fields.extend([
            super::stroke_looks::WIDTHS,
            super::stroke_looks::DYNAMIC,
            super::stroke_looks::SEED,
        ]);
    }
    if own.proportions.ratio != component.proportions.ratio {
        fields.push(proportions::RATIO);
    }
    fields.extend(changed_stroke_fields(&own, component));
    fields
}

fn changed_stroke_fields(own: &NodeRecord, component: &NodeRecord) -> Vec<&'static str> {
    let paints = |node: &NodeRecord| -> Vec<_> {
        let paints = node.strokes.iter().map(|stroke| stroke.paint.clone());
        paints.collect()
    };
    let plain = Stroke::default();
    let first = |node: &NodeRecord| node.strokes.first().unwrap_or(&plain).clone();
    let (a, b) = (first(own), first(component));
    let sides = |node: &NodeRecord, weight: f32| {
        node.stroke_weights.unwrap_or(StrokeWeights {
            top: weight,
            right: weight,
            bottom: weight,
            left: weight,
        })
    };
    let differs: [(bool, &[&str]); 7] = [
        (paints(own) != paints(component), &["strokePaints"]),
        (a.weight != b.weight, &["strokeWeight"]),
        (a.align != b.align, &["strokeAlign"]),
        (a.cap != b.cap, &["strokeCap"]),
        (a.join != b.join, &["strokeJoin", "miterLimit"]),
        (a.dash_pattern != b.dash_pattern, &["dashPattern"]),
        (
            sides(own, a.weight) != sides(component, b.weight),
            SIDE_FIELDS,
        ),
    ];
    let differs = differs.into_iter().filter(|(differs, _)| *differs);
    differs
        .flat_map(|(_, fields)| fields.iter().copied())
        .collect()
}

fn changed_stack_fields(
    node: &NodeRecord,
    component: &NodeRecord,
) -> Vec<(&'static str, KiwiValue)> {
    let own = with_component_properties(node, component);
    let stack = |node: &NodeRecord| {
        let layout = node.auto_layout.as_ref();
        let layout = layout.filter(|layout| layout.mode != LayoutMode::None);
        layout.map(|layout| stack_fields(layout, node.layout_sizing_h, node.layout_sizing_v))
    };
    let Some(own) = stack(&own) else {
        return Vec::new();
    };
    let component = stack(component);
    let is_same = |field: &(&str, KiwiValue)| {
        let component = component.as_ref();
        component.is_some_and(|component| component.iter().any(|other| other == field))
    };
    own.into_iter().filter(|field| !is_same(field)).collect()
}
