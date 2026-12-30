use std::cell::{Cell, RefCell};

use super::super::absent_refs::AbsentRefs;
use super::super::component_props::import_native_instance_overrides;
use super::super::import_pass::ImportPurpose;
use super::super::override_paths::OverridePathIndex;
use super::*;
use crate::ir::ImportDiagnostics;
use crate::kiwi::schema_table::{
    decode_message_exact, encode_message_strict, try_default_fig_schema,
};

const CARD: WireGuid = guid(1, 10);
const CARD_KEY: WireGuid = guid(9, 1);
const LABEL: WireGuid = guid(1, 20);
const LABEL_KEY: WireGuid = guid(9, 5);

const fn guid(session_id: u32, local_id: u32) -> WireGuid {
    WireGuid {
        session_id,
        local_id,
    }
}

#[derive(Default)]
struct NoMaps {
    names: BTreeMap<WireGuid, String>,
    modes: BTreeMap<(WireGuid, WireGuid), String>,
    strings: BTreeMap<String, String>,
    grids: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
}

/// Runs `test` on a component `card` with one child `label`, both carrying override keys.
fn with_card(test: impl FnOnce(&NodeProjectionCtx<'_>, &RequestMemoryBudget)) {
    let budget = RequestMemoryBudget::default();
    let mut index = OverridePathIndex::default();
    for (node, key, kind, parent) in [
        (CARD, CARD_KEY, "SYMBOL", None),
        (LABEL, LABEL_KEY, "TEXT", Some(CARD)),
    ] {
        let nc = kobj!("type" => K::enum_named(kind), "overrideKey" => g2k(key));
        index.record_node(&nc, node, parent, &budget).unwrap();
    }
    let ids = BTreeMap::from([(CARD, "card".into()), (LABEL, "label".into())]);
    let no = NoMaps::default();
    let absent_refs = AbsentRefs::inactive();
    let style_paints = BTreeMap::new();
    let diagnostics = RefCell::new(ImportDiagnostics::default());
    let ctx = NodeProjectionCtx {
        schema: try_default_fig_schema().unwrap(),
        guid_to_node_id: &ids,
        col_guid_to_name: &no.names,
        mode_guid_to_id: &no.modes,
        var_guid_to_token: &no.names,
        style_guid_to_name: &no.names,
        wire_to_sha256: &no.strings,
        grid_parent_row_index: &no.grids,
        grid_parent_col_index: &no.grids,
        prop_def_to_canonical: &no.strings,
        max_prop_entries: 100,
        max_nesting_depth: 8,
        cumulative_prop_entries: Cell::new(0),
        override_paths: &index,
        absent_refs: &absent_refs,
        purpose: ImportPurpose::Editable,
        style_paints: &style_paints,
        diagnostics: &diagnostics,
    };
    test(&ctx, &budget);
}

fn path(guids: &[WireGuid]) -> K {
    kobj!("guids" => K::Array(guids.iter().copied().map(g2k).collect()))
}

fn instance(rows: Vec<K>) -> BTreeMap<String, K> {
    let symbol = kobj!("symbolID" => g2k(CARD), "symbolOverrides" => K::Array(rows));
    kmap!("guid" => g2k(guid(1, 30)), "symbolData" => symbol)
}

fn rows_of(nc: &BTreeMap<String, K>) -> &[K] {
    let rows = nc["symbolData"].field("symbolOverrides").unwrap();
    rows.as_array().unwrap()
}

fn import(nc: &K, ctx: &NodeProjectionCtx<'_>, b: &RequestMemoryBudget) -> Vec<InstanceOverride> {
    let mut res = b.try_reserve(0).unwrap();
    import_native_instance_overrides(nc, NodeKind::Instance, ctx, b, &mut res).unwrap()
}

fn export(value: OV, target_path: &str) -> DesignResult<BTreeMap<String, K>> {
    let target_path = target_path.into();
    let node = NodeRecord {
        kind: NodeKind::Instance,
        component_id: Some("card".into()),
        instance_overrides: vec![InstanceOverride { target_path, value }],
        ..NodeRecord::default()
    };
    let ids = BTreeMap::from([("card".into(), CARD), ("label".into(), LABEL)]);
    let mut nc = BTreeMap::new();
    export_component_props_and_overrides(
        &mut nc,
        &node,
        &"inst".into(),
        &ids,
        try_default_fig_schema()?,
        &|_| None,
        &WireImages::default(),
        &mut GuidAllocator::new(),
    )?;
    Ok(nc)
}

#[test]
fn only_an_empty_root_fill_list_is_imported_as_a_clear() {
    with_card(|ctx, b| {
        let clear = |gs: &[WireGuid]| kobj!("guidPath" => path(gs), "fillPaints" => K::Array(vec![]), "opacity" => K::Float(0.1));
        let want = vec![InstanceOverride {
            target_path: "card".into(),
            value: OV::Fills(vec![]),
        }];
        for root in [CARD, CARD_KEY] {
            let nc = K::Object(instance(vec![clear(&[root])]));
            assert_eq!(import(&nc, ctx, b), want);
        }

        let mut filled = instance(vec![clear(&[CARD])]);
        filled.insert("fillPaints".into(), K::Array(vec![kobj!()]));
        assert_eq!(import(&K::Object(filled), ctx, b), vec![]);
        let unstated = kobj!("guidPath" => path(&[CARD]), "opacity" => K::Float(0.1));
        let nc = K::Object(instance(vec![unstated]));
        assert_eq!(import(&nc, ctx, b), vec![]);
    });
}

#[test]
fn root_fill_clear_survives_export_merge_and_the_wire() {
    with_card(|ctx, b| {
        let mut res = b.try_reserve(0).unwrap();
        let row = kobj!("guidPath" => path(&[CARD]), "fillPaints" => K::Array(vec![]));
        let raw = K::Object(instance(vec![row.clone()]));
        for raw_ref in [None, Some(&raw)] {
            let mut nc = export(OV::Fills(vec![]), "card").unwrap();
            merge_raw_component_prop_assignments(&mut nc, raw_ref, ctx, b, &mut res).unwrap();
            assert_eq!(rows_of(&nc), std::slice::from_ref(&row));
            let bytes = encode_message_strict(ctx.schema, "NodeChange", &K::Object(nc)).unwrap();
            let back = decode_message_exact(ctx.schema, "NodeChange", &bytes).unwrap();
            assert_eq!(import(&back, ctx, b)[0].value, OV::Fills(vec![]));
        }
    });
}

#[test]
fn layer_row_is_written_and_unwritable_targets_fail() {
    let layer = || {
        OV::Layer(Box::new(LayerOverride {
            stroke_weight: Some(3.0),
            ..LayerOverride::default()
        }))
    };
    let nc = export(layer(), "label").unwrap();
    let row = kobj!("guidPath" => path(&[LABEL]), "strokeWeight" => K::Float(3.0));
    assert_eq!(rows_of(&nc), [row]);
    for target in ["", "card", "missing", "label/missing", "@prop:Label"] {
        assert!(export(layer(), target).is_err(), "{target}");
    }
}

#[test]
fn keyed_raw_rows_match_modeled_rows_once() {
    with_card(|ctx, b| {
        let mut res = b.try_reserve(0).unwrap();
        let row = |g, opacity| kobj!("guidPath" => path(&[g]), "opacity" => K::Float(opacity));
        let raw = K::Object(instance(vec![row(LABEL_KEY, 0.5)]));
        let bare = kobj!("symbolData" => kobj!("symbolID" => g2k(CARD)));
        for raw_ref in [Some(&raw), Some(&bare), None] {
            let mut nc = instance(vec![row(LABEL, 0.25), row(CARD, 0.75)]);
            merge_raw_component_prop_assignments(&mut nc, raw_ref, ctx, b, &mut res).unwrap();
            assert_eq!(rows_of(&nc), [row(LABEL_KEY, 0.25), row(CARD, 0.75)]);
        }
    });
}
