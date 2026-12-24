use akort_design::ir::{OverrideValue, PreparedRenderData, WireGuid};
use akort_design::kiwi::{KiwiFigCompiler, KiwiValue};
use akort_design::traits::FigCompiler;

use crate::common::decode_fig_message_parts;
use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

#[test]
fn dirty_instance_drops_stale_derived_symbol_data_while_clean_instance_preserves_it() {
    let compiler = KiwiFigCompiler::new();
    let derived_sym = KiwiValue::Array(vec![kv_obj([
        (
            "guidPath",
            kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 11)]))]),
        ),
        (
            "derivedTextData",
            kv_obj([(
                "glyphs",
                KiwiValue::Array(vec![kv_obj([
                    ("commandsBlob", KiwiValue::Uint(0)),
                    ("position", mk_sz(0.0, 12.0)),
                    ("fontSize", KiwiValue::Float(16.0)),
                    ("firstCharacter", KiwiValue::Uint(0)),
                    ("rotation", KiwiValue::Float(0.0)),
                ])]),
            )]),
        ),
    ])]);
    let ncs = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(
            1,
            1,
            "CANVAS",
            "Page 1",
            vec![("parentIndex", mk_pi(0, 0, "!"))],
        ),
        mk_nc(
            1,
            10,
            "SYMBOL",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "!")),
                ("size", mk_sz(120.0, 40.0)),
            ],
        ),
        mk_nc(
            1,
            11,
            "TEXT",
            "TitleText",
            vec![
                ("parentIndex", mk_pi(1, 10, "!")),
                ("size", mk_sz(100.0, 20.0)),
                (
                    "textData",
                    kv_obj([("characters", KiwiValue::String("Original".to_owned()))]),
                ),
            ],
        ),
        mk_nc(
            1,
            20,
            "INSTANCE",
            "CleanInst",
            vec![
                ("parentIndex", mk_pi(1, 1, "\"")),
                ("size", mk_sz(120.0, 40.0)),
                ("symbolData", kv_obj([("symbolID", mk_guid(1, 10))])),
                ("derivedSymbolData", derived_sym.clone()),
            ],
        ),
        mk_nc(
            1,
            21,
            "INSTANCE",
            "DirtyInst",
            vec![
                ("parentIndex", mk_pi(1, 1, "#")),
                ("size", mk_sz(120.0, 40.0)),
                (
                    "symbolData",
                    kv_obj([
                        ("symbolID", mk_guid(1, 10)),
                        (
                            "symbolOverrides",
                            KiwiValue::Array(vec![kv_obj([
                                (
                                    "guidPath",
                                    kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 11)]))]),
                                ),
                                (
                                    "textData",
                                    kv_obj([(
                                        "characters",
                                        KiwiValue::String("OldOverride".to_owned()),
                                    )]),
                                ),
                            ])]),
                        ),
                    ]),
                ),
                ("derivedSymbolData", derived_sym),
            ],
        ),
    ];
    let glyph_blob = vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 128, 63, 0, 0, 0, 0, 0];
    let container = encode_test_fig(ncs, vec![glyph_blob]);

    let (mut doc, assets) = compiler.import_fig(&container).expect("import");
    let p0 = doc.preserved.as_ref().expect("preserved");
    assert!(p0.derived_symbol_text.contains_key("1:20/1:11"));
    assert!(p0.derived_symbol_text.contains_key("1:21/1:11"));

    let dirty_id = doc
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(WireGuid::new(1, 21)))
        .expect("DirtyInst")
        .id
        .clone();
    let dirty_node = doc.nodes.get_mut(&dirty_id).expect("mut DirtyInst");
    let mut edited = false;
    for ov in &mut dirty_node.instance_overrides {
        if matches!(ov.value, OverrideValue::Text(_)) {
            ov.value = OverrideValue::Text("UpdatedOverride".to_owned());
            edited = true;
        }
    }
    assert!(edited, "expected text override on DirtyInst");

    let compiled_none = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile without prepared");
    let (ncs_none, _) = decode_fig_message_parts(&compiled_none);
    assert!(
        ncs_none[&(1, 20)]
            .last()
            .expect("CleanInst")
            .get("derivedSymbolData")
            .is_some()
    );
    assert!(
        ncs_none[&(1, 21)]
            .last()
            .expect("DirtyInst")
            .get("derivedSymbolData")
            .is_none()
    );

    let (rt_doc, _) = compiler.import_fig(&compiled_none).expect("reimport");
    let rt_dirty = rt_doc
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(WireGuid::new(1, 21)))
        .expect("rt DirtyInst");
    assert!(
        rt_dirty
            .instance_overrides
            .iter()
            .any(|ov| ov.value == OverrideValue::Text("UpdatedOverride".to_owned()))
    );
    let rt_p = rt_doc.preserved.as_ref().expect("rt preserved");
    assert!(rt_p.derived_symbol_text.contains_key("1:20/1:11"));
    assert!(!rt_p.derived_symbol_text.contains_key("1:21/1:11"));

    let mut prepared = PreparedRenderData::default();
    prepared.invalidated_nodes.insert(dirty_id);
    let compiled_prep = compiler
        .compile_fig(&doc, &assets, Some(&prepared))
        .expect("compile with prepared");
    let (ncs_prep, _) = decode_fig_message_parts(&compiled_prep);
    assert!(
        ncs_prep[&(1, 20)]
            .last()
            .expect("CleanInst prep")
            .get("derivedSymbolData")
            .is_some()
    );
    assert!(
        ncs_prep[&(1, 21)]
            .last()
            .expect("DirtyInst prep")
            .get("derivedSymbolData")
            .is_none()
    );
}

#[test]
fn dirty_instance_merges_component_prop_assignments_and_symbol_overrides() {
    let compiler = KiwiFigCompiler::new();
    let mk_txt = |l: u32, text: &str, lx: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            (
                "value",
                kv_obj([(
                    "textValue",
                    kv_obj([("characters", KiwiValue::String(text.to_owned()))]),
                )]),
            ),
            (
                "legacyDerivedTextData",
                kv_obj([("layoutSize", mk_sz(lx, 12.0))]),
            ),
        ])
    };
    let mk_float = |l: u32, v: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            ("value", kv_obj([("floatValue", KiwiValue::Float(v))])),
        ])
    };
    let paint_assign = kv_obj([
        ("defID", mk_guid(1, 103)),
        (
            "value",
            kv_obj([(
                "paintValue",
                kv_obj([
                    ("type", KiwiValue::enum_named("SOLID")),
                    (
                        "color",
                        kv_obj([
                            ("r", KiwiValue::Float(1.0)),
                            ("g", KiwiValue::Float(0.0)),
                            ("b", KiwiValue::Float(0.0)),
                            ("a", KiwiValue::Float(1.0)),
                        ]),
                    ),
                    ("opacity", KiwiValue::Float(1.0)),
                    ("visible", KiwiValue::Bool(true)),
                ]),
            )]),
        ),
    ]);
    let ncs = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(
            1,
            1,
            "CANVAS",
            "Page 1",
            vec![("parentIndex", mk_pi(0, 0, "!"))],
        ),
        mk_nc(
            1,
            10,
            "SYMBOL",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "!")),
                ("size", mk_sz(120.0, 40.0)),
            ],
        ),
        mk_nc(
            1,
            12,
            "FRAME",
            "NestedSlot",
            vec![
                ("parentIndex", mk_pi(1, 10, "!")),
                ("size", mk_sz(80.0, 20.0)),
            ],
        ),
        mk_nc(
            1,
            20,
            "INSTANCE",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "\"")),
                ("size", mk_sz(120.0, 40.0)),
                (
                    "componentPropAssignments",
                    KiwiValue::Array(vec![
                        mk_txt(100, "KeepTitle", 40.0),
                        mk_txt(101, "OldSub", 50.0),
                        mk_float(102, 16.5),
                        paint_assign,
                    ]),
                ),
                (
                    "symbolData",
                    kv_obj([
                        ("symbolID", mk_guid(1, 10)),
                        (
                            "symbolOverrides",
                            KiwiValue::Array(vec![kv_obj([
                                (
                                    "guidPath",
                                    kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 12)]))]),
                                ),
                                (
                                    "componentPropAssignments",
                                    KiwiValue::Array(vec![
                                        mk_txt(200, "KeepNested", 30.0),
                                        mk_float(201, 8.25),
                                    ]),
                                ),
                            ])]),
                        ),
                    ]),
                ),
            ],
        ),
    ];
    let container = encode_test_fig(ncs, vec![]);

    let (mut doc, assets) = compiler.import_fig(&container).expect("import");
    let inst_id = doc
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(WireGuid::new(1, 20)))
        .expect("CardInst")
        .id
        .clone();
    let inst = doc.nodes.get_mut(&inst_id).expect("mut CardInst");
    let mut edited = false;
    for ov in &mut inst.instance_overrides {
        if ov.target_path == "@prop:1:101" {
            ov.value = OverrideValue::Text("NewSub".to_owned());
            edited = true;
        }
    }
    assert!(edited, "expected @prop:1:101 override");

    fn by_lid(arr: &[serde_json::Value], lid: u64) -> &serde_json::Value {
        arr.iter()
            .find(|a| a["defID"]["localID"].as_u64() == Some(lid))
            .unwrap_or_else(|| panic!("missing assignment localID {lid}"))
    }
    let fig_dirty = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile dirty");
    let (ncs_dirty, _) = decode_fig_message_parts(&fig_dirty);
    let wire_inst = ncs_dirty[&(1, 20)].last().expect("wire CardInst");
    let top = wire_inst["componentPropAssignments"]
        .as_array()
        .expect("top assigns");
    let a100 = by_lid(top, 100);
    assert_eq!(a100["value"]["textValue"]["characters"], "KeepTitle");
    assert_eq!(a100["legacyDerivedTextData"]["layoutSize"]["x"], 40.0);
    let a101 = by_lid(top, 101);
    assert_eq!(a101["value"]["textValue"]["characters"], "NewSub");
    assert!(a101.get("legacyDerivedTextData").is_none());
    assert_eq!(by_lid(top, 102)["value"]["floatValue"], 16.5);
    assert_eq!(by_lid(top, 103)["value"]["paintValue"]["type"], "SOLID");

    let nested_a = wire_inst["symbolData"]["symbolOverrides"][0]["componentPropAssignments"]
        .as_array()
        .expect("nested assigns");
    let a200 = by_lid(nested_a, 200);
    assert_eq!(a200["value"]["textValue"]["characters"], "KeepNested");
    assert_eq!(a200["legacyDerivedTextData"]["layoutSize"]["x"], 30.0);
    assert_eq!(by_lid(nested_a, 201)["value"]["floatValue"], 8.25);

    // Clearing all modeled overrides must still preserve unmodeled top-level and nested rows.
    doc.nodes
        .get_mut(&inst_id)
        .expect("mut CardInst")
        .instance_overrides
        .clear();
    let fig_cleared = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile cleared");
    let (ncs_cleared, _) = decode_fig_message_parts(&fig_cleared);
    let wire_cleared = ncs_cleared[&(1, 20)].last().expect("cleared CardInst");
    let cleared_top = wire_cleared["componentPropAssignments"]
        .as_array()
        .expect("cleared top");
    assert_eq!(cleared_top.len(), 2);
    assert_eq!(by_lid(cleared_top, 102)["value"]["floatValue"], 16.5);
    assert_eq!(
        by_lid(cleared_top, 103)["value"]["paintValue"]["type"],
        "SOLID"
    );
    let cleared_nested =
        wire_cleared["symbolData"]["symbolOverrides"][0]["componentPropAssignments"]
            .as_array()
            .expect("cleared nested");
    assert_eq!(cleared_nested.len(), 1);
    assert_eq!(by_lid(cleared_nested, 201)["value"]["floatValue"], 8.25);
}

#[test]
fn dirty_instance_reconciles_empty_guid_path_symbol_override_assignments() {
    let compiler = KiwiFigCompiler::new();
    let mk_txt = |l: u32, text: &str, lx: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            (
                "value",
                kv_obj([(
                    "textValue",
                    kv_obj([("characters", KiwiValue::String(text.to_owned()))]),
                )]),
            ),
            (
                "legacyDerivedTextData",
                kv_obj([("layoutSize", mk_sz(lx, 12.0))]),
            ),
        ])
    };
    let mk_float = |l: u32, v: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            ("value", kv_obj([("floatValue", KiwiValue::Float(v))])),
        ])
    };
    let ncs = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(
            1,
            1,
            "CANVAS",
            "Page 1",
            vec![("parentIndex", mk_pi(0, 0, "!"))],
        ),
        mk_nc(
            1,
            10,
            "SYMBOL",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "!")),
                ("size", mk_sz(120.0, 40.0)),
            ],
        ),
        mk_nc(
            1,
            12,
            "FRAME",
            "NestedSlot",
            vec![
                ("parentIndex", mk_pi(1, 10, "!")),
                ("size", mk_sz(80.0, 20.0)),
            ],
        ),
        mk_nc(
            1,
            20,
            "INSTANCE",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "\"")),
                ("size", mk_sz(120.0, 40.0)),
                (
                    "symbolData",
                    kv_obj([
                        ("symbolID", mk_guid(1, 10)),
                        (
                            "symbolOverrides",
                            KiwiValue::Array(vec![
                                kv_obj([
                                    ("guidPath", kv_obj([("guids", KiwiValue::Array(vec![]))])),
                                    (
                                        "componentPropAssignments",
                                        KiwiValue::Array(vec![
                                            mk_txt(100, "KeepTitle", 40.0),
                                            mk_txt(101, "OldSub", 50.0),
                                            mk_float(102, 16.5),
                                        ]),
                                    ),
                                ]),
                                kv_obj([
                                    (
                                        "guidPath",
                                        kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 12)]))]),
                                    ),
                                    (
                                        "componentPropAssignments",
                                        KiwiValue::Array(vec![mk_txt(200, "KeepNested", 30.0)]),
                                    ),
                                ]),
                            ]),
                        ),
                    ]),
                ),
            ],
        ),
    ];
    let container = encode_test_fig(ncs, vec![]);

    let (mut doc, assets) = compiler.import_fig(&container).expect("import");
    let inst_id = doc
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(WireGuid::new(1, 20)))
        .expect("CardInst")
        .id
        .clone();
    let inst = doc.nodes.get_mut(&inst_id).expect("mut CardInst");
    let mut edited = false;
    for ov in &mut inst.instance_overrides {
        if ov.target_path == "@prop:1:101" {
            ov.value = OverrideValue::Text("NewSub".to_owned());
            edited = true;
        }
    }
    assert!(edited, "expected flattened @prop:1:101 override");

    fn by_lid(arr: &[serde_json::Value], lid: u64) -> &serde_json::Value {
        arr.iter()
            .find(|a| a["defID"]["localID"].as_u64() == Some(lid))
            .unwrap_or_else(|| panic!("missing assignment localID {lid}"))
    }
    let fig_dirty = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile dirty");
    let (ncs_dirty, _) = decode_fig_message_parts(&fig_dirty);
    let wire_inst = ncs_dirty[&(1, 20)].last().expect("wire CardInst");
    let top = wire_inst["componentPropAssignments"]
        .as_array()
        .expect("top assigns");
    assert_eq!(top.len(), 3);
    let a100 = by_lid(top, 100);
    assert_eq!(a100["value"]["textValue"]["characters"], "KeepTitle");
    assert_eq!(a100["legacyDerivedTextData"]["layoutSize"]["x"], 40.0);
    let a101 = by_lid(top, 101);
    assert_eq!(a101["value"]["textValue"]["characters"], "NewSub");
    assert!(a101.get("legacyDerivedTextData").is_none());
    assert_eq!(by_lid(top, 102)["value"]["floatValue"], 16.5);

    let sovs = wire_inst["symbolData"]["symbolOverrides"]
        .as_array()
        .expect("nested symbolOverrides");
    assert_eq!(sovs.len(), 1);
    assert_eq!(
        sovs[0]["guidPath"]["guids"].as_array().map_or(0, Vec::len),
        1
    );
    let nested_a = sovs[0]["componentPropAssignments"]
        .as_array()
        .expect("nested assigns");
    assert_eq!(nested_a.len(), 1);
    let a200 = by_lid(nested_a, 200);
    assert_eq!(a200["value"]["textValue"]["characters"], "KeepNested");
    assert_eq!(a200["legacyDerivedTextData"]["layoutSize"]["x"], 30.0);

    // Clearing modeled overrides must still preserve the unmodeled row once at top level.
    doc.nodes
        .get_mut(&inst_id)
        .expect("mut CardInst")
        .instance_overrides
        .clear();
    let fig_cleared = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile cleared");
    let (ncs_cleared, _) = decode_fig_message_parts(&fig_cleared);
    let wire_cleared = ncs_cleared[&(1, 20)].last().expect("cleared CardInst");
    let cleared_top = wire_cleared["componentPropAssignments"]
        .as_array()
        .expect("cleared top");
    assert_eq!(cleared_top.len(), 1);
    assert_eq!(by_lid(cleared_top, 102)["value"]["floatValue"], 16.5);
    assert_eq!(
        wire_cleared["symbolData"]
            .get("symbolOverrides")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len),
        0
    );
}

#[test]
fn dirty_instance_unmodeled_assignment_does_not_steal_modeled_def_slot() {
    let compiler = KiwiFigCompiler::new();
    let mk_txt = |l: u32, text: &str, lx: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            (
                "value",
                kv_obj([(
                    "textValue",
                    kv_obj([("characters", KiwiValue::String(text.to_owned()))]),
                )]),
            ),
            (
                "legacyDerivedTextData",
                kv_obj([("layoutSize", mk_sz(lx, 12.0))]),
            ),
        ])
    };
    let mk_float = |l: u32, v: f32| {
        kv_obj([
            ("defID", mk_guid(1, l)),
            ("value", kv_obj([("floatValue", KiwiValue::Float(v))])),
        ])
    };
    let ncs = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(
            1,
            1,
            "CANVAS",
            "Page 1",
            vec![("parentIndex", mk_pi(0, 0, "!"))],
        ),
        mk_nc(
            1,
            10,
            "SYMBOL",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "!")),
                ("size", mk_sz(120.0, 40.0)),
            ],
        ),
        mk_nc(
            1,
            20,
            "INSTANCE",
            "CardComp",
            vec![
                ("parentIndex", mk_pi(1, 1, "\"")),
                ("size", mk_sz(120.0, 40.0)),
                (
                    "componentPropAssignments",
                    KiwiValue::Array(vec![
                        mk_float(100, 16.5),
                        mk_float(102, 8.25),
                        mk_txt(102, "KeepTop", 60.0),
                    ]),
                ),
                (
                    "symbolData",
                    kv_obj([
                        ("symbolID", mk_guid(1, 10)),
                        (
                            "symbolOverrides",
                            KiwiValue::Array(vec![kv_obj([
                                ("guidPath", kv_obj([("guids", KiwiValue::Array(vec![]))])),
                                (
                                    "componentPropAssignments",
                                    KiwiValue::Array(vec![
                                        mk_txt(100, "KeepEmptyPath", 40.0),
                                        mk_txt(101, "OldSub", 50.0),
                                    ]),
                                ),
                            ])]),
                        ),
                    ]),
                ),
            ],
        ),
    ];
    let container = encode_test_fig(ncs, vec![]);

    let (mut doc, assets) = compiler.import_fig(&container).expect("import");
    let inst_id = doc
        .nodes
        .values()
        .find(|n| n.wire_guid == Some(WireGuid::new(1, 20)))
        .expect("CardInst")
        .id
        .clone();
    let inst = doc.nodes.get_mut(&inst_id).expect("mut CardInst");
    let mut edited = false;
    for ov in &mut inst.instance_overrides {
        if ov.target_path == "@prop:1:101" {
            ov.value = OverrideValue::Text("NewSub".to_owned());
            edited = true;
        }
    }
    assert!(edited, "expected flattened @prop:1:101 override");

    let fig_dirty = compiler
        .compile_fig(&doc, &assets, None)
        .expect("compile dirty");
    let (ncs_dirty, _) = decode_fig_message_parts(&fig_dirty);
    let wire_inst = ncs_dirty[&(1, 20)].last().expect("wire CardInst");
    let top = wire_inst["componentPropAssignments"]
        .as_array()
        .expect("top assigns");
    assert_eq!(top.len(), 5);

    let rows_for = |lid: u64| -> Vec<&serde_json::Value> {
        top.iter()
            .filter(|a| a["defID"]["localID"].as_u64() == Some(lid))
            .collect()
    };

    let rows_100 = rows_for(100);
    assert_eq!(rows_100.len(), 2);
    assert_eq!(rows_100[0]["value"]["floatValue"], 16.5);
    assert!(rows_100[0]["value"].get("textValue").is_none());
    assert_eq!(
        rows_100[1]["value"]["textValue"]["characters"],
        "KeepEmptyPath"
    );
    assert_eq!(
        rows_100[1]["legacyDerivedTextData"]["layoutSize"]["x"],
        40.0
    );

    let rows_102 = rows_for(102);
    assert_eq!(rows_102.len(), 2);
    assert_eq!(rows_102[0]["value"]["floatValue"], 8.25);
    assert!(rows_102[0]["value"].get("textValue").is_none());
    assert_eq!(rows_102[1]["value"]["textValue"]["characters"], "KeepTop");
    assert_eq!(
        rows_102[1]["legacyDerivedTextData"]["layoutSize"]["x"],
        60.0
    );

    let rows_101 = rows_for(101);
    assert_eq!(rows_101.len(), 1);
    assert_eq!(rows_101[0]["value"]["textValue"]["characters"], "NewSub");
    assert!(rows_101[0].get("legacyDerivedTextData").is_none());
    assert_eq!(
        wire_inst["symbolData"]
            .get("symbolOverrides")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len),
        0
    );
}
