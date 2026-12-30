//! Links from layer fields to the component properties that drive them.

use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::WireGuid;
use crate::kiwi::convert::node_import::NodeProjectionCtx;
use crate::kiwi::schema_table::KiwiValue as K;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::{STR_ENTRY, arr, canon, charge, live, vguid};

const PROP_FIELDS: [&str; 5] = [
    "VISIBLE",
    "TEXT_DATA",
    "OVERRIDDEN_SYMBOL_ID",
    "INHERIT_FILL_STYLE_ID",
    "SLOT_CONTENT_ID",
];
pub(super) const SWAP_FIELD: &str = "OVERRIDDEN_SYMBOL_ID";
pub(in crate::kiwi::convert) const TEXT_FIELD: &str = "TEXT_DATA";

const UNSUPPORTED: &str = "ComponentPropertyRefUnsupported";
const UNSUPPORTED_MESSAGE: &str =
    "a component property drives a layer field that is not supported; the link was dropped";

/// The node field that a `componentPropRefs` entry drives.
fn prop_ref_field(e: &K) -> Option<&str> {
    let idx = e.field("nodeField").and_then(K::as_u32);
    let nf = idx.and_then(|n| PROP_FIELDS.get(n as usize).copied());
    let cf = e.field("componentPropNodeField").and_then(K::as_str);
    cf.filter(|s| !s.is_empty()).or(nf)
}

fn listed_refs(nc: &K) -> impl DoubleEndedIterator<Item = &K> {
    let entries = arr(nc, "componentPropRefs").unwrap_or_default().iter();
    entries.filter(|e| live(e))
}

fn listed_ref(e: &K) -> Option<(&str, WireGuid)> {
    Some((prop_ref_field(e)?, e.field("defID").and_then(vguid)?))
}

/// The `PROP_REF` entries of `parameterConsumptionMap`; other entries of the map bind variables.
fn mapped_refs(nc: &K) -> impl DoubleEndedIterator<Item = (&str, WireGuid)> {
    let map = nc.field("parameterConsumptionMap");
    let entries = map.and_then(|map| arr(map, "entries")).unwrap_or_default();
    entries.iter().filter_map(|entry| {
        let data = entry.field("variableData")?;
        let kind = data.field("dataType").and_then(K::as_str);
        if kind.is_some_and(|kind| kind != "PROP_REF") {
            return None;
        }
        let def = data.field("value")?.field("propRefValue")?.field("defId")?;
        let field = entry.field("variableField").and_then(K::as_str);
        Some((field.unwrap_or("MISSING"), vguid(def)?))
    })
}

/// The raw definition GUID of the property that swaps the instance `nc`, chosen as in the import.
pub(in crate::kiwi::convert) fn swap_prop_ref(nc: &K) -> Option<WireGuid> {
    prop_ref(nc, SWAP_FIELD)
}

/// The raw definition GUID of the property that gives the text `nc` its characters.
pub(in crate::kiwi::convert) fn text_prop_ref(nc: &K) -> Option<WireGuid> {
    prop_ref(nc, TEXT_FIELD)
}

fn prop_ref(nc: &K, wanted: &str) -> Option<WireGuid> {
    let mapped = mapped_refs(nc).rev();
    let mut newest_first = mapped.chain(listed_refs(nc).rev().filter_map(listed_ref));
    let found = newest_first.find(|(field, _)| *field == wanted);
    found.map(|(_, def)| def)
}

/// Definition by driven field; `parameterConsumptionMap` wins over `componentPropRefs`.
pub(in crate::kiwi::convert) fn import_component_prop_refs(
    nc: &K,
    ctx: &NodeProjectionCtx<'_>,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut insert = |field: &str, def: WireGuid| -> DesignResult<()> {
        let def = canon(def, ctx);
        reserve_additional(b, res, STR_ENTRY + field.len() + def.len())?;
        out.insert(field.to_owned(), def);
        Ok(())
    };
    for entry in listed_refs(nc) {
        charge(ctx)?;
        if let Some((field, def)) = listed_ref(entry) {
            insert(field, def)?;
        }
    }
    for (field, def) in mapped_refs(nc) {
        charge(ctx)?;
        if PROP_FIELDS.contains(&field) {
            insert(field, def)?;
            continue;
        }
        let guid = nc.field("guid").and_then(vguid);
        let node = guid.map(|guid| super::gnid(guid, ctx));
        let node = node.as_ref().map(|id| id.as_str());
        let mut diagnostics = ctx.diagnostics.borrow_mut();
        diagnostics.record(UNSUPPORTED, UNSUPPORTED_MESSAGE, node);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::ir::{ImportDiagnostics, InstanceOverride, NodeId, NodeKind, OverrideValue as OV};
    use crate::kiwi::convert::absent_refs::AbsentRefs;
    use crate::kiwi::convert::component_props::{
        SIBLING_VARIANT_PROP, import_native_instance_overrides,
    };
    use crate::kiwi::convert::import_pass::ImportPurpose;
    use crate::kiwi::convert::override_paths::OverridePathIndex;
    use crate::kiwi::convert::utf::guid_to_kiwi;
    use crate::kiwi::try_default_fig_schema;

    fn g(local: u32) -> WireGuid {
        WireGuid::new(1, local)
    }

    fn id(local: u32) -> K {
        guid_to_kiwi(g(local))
    }

    fn obj<const N: usize>(fields: [(&str, K); N]) -> K {
        K::Object(fields.map(|(k, v)| (k.to_owned(), v)).into())
    }

    fn listed(def: u32, extra: &[(&str, K)]) -> K {
        let fields = extra.iter().cloned().chain([("defID", id(def))]);
        K::Object(fields.map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn named(name: &str) -> (&str, K) {
        ("componentPropNodeField", K::enum_named(name))
    }

    fn mapped(field: &str, def: u32) -> K {
        let data = obj([
            ("dataType", K::enum_named("PROP_REF")),
            ("value", obj([("propRefValue", obj([("defId", id(def))]))])),
        ]);
        obj([
            ("variableField", K::enum_named(field)),
            ("variableData", data),
        ])
    }

    fn node(refs: Vec<K>, map: Vec<K>) -> K {
        obj([
            ("guid", id(90)),
            ("componentPropRefs", K::Array(refs)),
            ("parameterConsumptionMap", obj([("entries", K::Array(map))])),
        ])
    }

    /// Runs `test` with `index`, the property parents in `canonical`, and no other resources.
    fn with_ctx(
        index: &OverridePathIndex,
        canonical: &[(u32, u32)],
        test: impl FnOnce(&NodeProjectionCtx<'_>, &RequestMemoryBudget, &mut MemoryReservation),
    ) -> ImportDiagnostics {
        let parents = canonical.iter();
        let canonical = parents.map(|&(def, parent)| (g(def).to_string(), g(parent).to_string()));
        let diagnostics = RefCell::default();
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).expect("reservation");
        let ctx = NodeProjectionCtx {
            schema: try_default_fig_schema().expect("schema"),
            guid_to_node_id: &BTreeMap::new(),
            col_guid_to_name: &BTreeMap::new(),
            mode_guid_to_id: &BTreeMap::new(),
            var_guid_to_token: &BTreeMap::new(),
            style_guid_to_name: &BTreeMap::new(),
            wire_to_sha256: &BTreeMap::new(),
            grid_parent_row_index: &BTreeMap::new(),
            grid_parent_col_index: &BTreeMap::new(),
            prop_def_to_canonical: &canonical.collect(),
            max_prop_entries: 1_000,
            max_nesting_depth: 32,
            cumulative_prop_entries: Cell::new(0),
            override_paths: index,
            absent_refs: &AbsentRefs::inactive(),
            purpose: ImportPurpose::Editable,
            style_paints: &BTreeMap::new(),
            diagnostics: &diagnostics,
        };
        test(&ctx, &budget, &mut res);
        diagnostics.take()
    }

    #[test]
    fn swap_prop_ref_reads_both_field_spellings_of_live_entries() {
        let swap = || named("OVERRIDDEN_SYMBOL_ID");
        let deleted = ("isDeleted", K::Bool(true));
        let swap_index = ("nodeField", K::Uint(2));
        let swap_of = |refs| swap_prop_ref(&node(refs, vec![]));

        let visible = listed(1, &[named("VISIBLE"), swap_index.clone()]);
        let gone = listed(2, &[swap(), deleted]);
        assert_eq!(swap_of(vec![visible.clone(), gone.clone()]), None);
        let by_name = listed(3, &[swap()]);
        let entries = vec![visible.clone(), by_name.clone(), gone];
        assert_eq!(swap_of(entries), Some(g(3)));
        let by_index = listed(4, &[swap_index]);
        assert_eq!(swap_of(vec![by_name, by_index, visible]), Some(g(4)));
        assert_eq!(swap_prop_ref(&K::Object(BTreeMap::new())), None);
    }

    #[test]
    fn swap_prop_ref_prefers_the_parameter_map() {
        let old = || vec![listed(3, &[named("OVERRIDDEN_SYMBOL_ID")])];
        let map = |field, def| vec![mapped(field, def)];
        let swap = "OVERRIDDEN_SYMBOL_ID";
        assert_eq!(swap_prop_ref(&node(old(), map(swap, 5))), Some(g(5)));
        assert_eq!(swap_prop_ref(&node(vec![], map(swap, 5))), Some(g(5)));
        assert_eq!(swap_prop_ref(&node(old(), map("VISIBLE", 5))), Some(g(3)));
    }

    #[test]
    fn parameter_map_links_are_imported_and_win() {
        let alias = obj([
            ("variableField", K::enum_named("TEXT_DATA")),
            (
                "variableData",
                obj([
                    ("dataType", K::enum_named("ALIAS")),
                    ("value", obj([("alias", obj([("guid", id(70))]))])),
                ]),
            ),
        ]);
        let refs = vec![
            listed(20, &[named("VISIBLE")]),
            listed(21, &[named("TEXT_DATA")]),
        ];
        let map = vec![
            mapped("VISIBLE", 30),
            mapped("SLOT_CONTENT_ID", 31),
            mapped("WIDTH", 32),
            alias,
        ];
        let nc = node(refs, map);
        let index = OverridePathIndex::default();
        let diagnostics = with_ctx(&index, &[(30, 40)], |ctx, b, res| {
            let got = import_component_prop_refs(&nc, ctx, b, res).expect("refs");
            let want = [("SLOT_CONTENT_ID", 31), ("TEXT_DATA", 21), ("VISIBLE", 40)];
            let want = want.map(|(field, def)| (field.to_owned(), g(def).to_string()));
            assert_eq!(got, BTreeMap::from(want));
        });
        assert_eq!(diagnostics.entries().len(), 1);
        let entry = &diagnostics.entries()[UNSUPPORTED];
        assert_eq!(
            (entry.count, &entry.sample_node_ids[..]),
            (1, &["1:90".to_owned()][..])
        );
    }

    #[test]
    fn an_assignment_for_a_sibling_variant_has_no_effect_and_is_reported() {
        let budget = RequestMemoryBudget::default();
        let mut index = OverridePathIndex::default();
        let def = |def: u32, parent: Option<u32>| {
            let mut fields = BTreeMap::from([("id".to_owned(), id(def))]);
            fields.extend(parent.map(|parent| ("parentPropDefId".to_owned(), id(parent))));
            ("componentPropDefs", K::Array(vec![K::Object(fields)]))
        };
        for (node, parent, kind, defs) in [
            (10, 1, "FRAME", def(100, None)),
            (11, 10, "SYMBOL", def(101, Some(100))),
            (12, 10, "SYMBOL", def(102, Some(100))),
        ] {
            let nc = obj([("type", K::enum_named(kind)), defs]);
            let recorded = index.record_node(&nc, g(node), Some(g(parent)), &budget);
            recorded.expect("record");
        }
        let assign = |def: u32, text: &str| {
            let characters = obj([("characters", K::String(text.to_owned()))]);
            obj([
                ("defID", id(def)),
                ("value", obj([("textValue", characters)])),
            ])
        };
        let assigned = vec![assign(100, "set"), assign(102, "own"), assign(101, "stale")];
        let nc = obj([
            ("guid", id(50)),
            ("componentPropAssignments", K::Array(assigned)),
            ("symbolData", obj([("symbolID", id(12))])),
        ]);
        let diagnostics = with_ctx(&index, &[(101, 100), (102, 100)], |ctx, b, res| {
            let kind = NodeKind::Instance;
            let got = import_native_instance_overrides(&nc, kind, ctx, b, res).expect("overrides");
            // The stale one keeps its own definition, which no layer names, so an export can write it back.
            let want = [(100, "set"), (100, "own"), (101, "stale")];
            let want = want.map(|(def, text)| InstanceOverride {
                target_path: format!("@prop:{}", g(def)),
                value: OV::Text(text.to_owned()),
            });
            assert_eq!(got, want);
        });
        let entry = &diagnostics.entries()[SIBLING_VARIANT_PROP];
        let instance = NodeId::new(g(50).to_string());
        assert_eq!(entry.count, 1);
        assert_eq!(entry.sample_node_ids, [instance.as_str()]);
    }
}
