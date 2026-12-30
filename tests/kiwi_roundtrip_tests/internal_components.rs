//! Internal component Kiwi round-trip tests.
use std::collections::{BTreeMap, BTreeSet};

use akort_design::ir::{
    AkDesignDocument, AssetStore, INTERNAL_COMPONENTS_PAGE_ID, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OverrideValue, PageMeta, PropertyValue, SourceId, WireGuid,
};
use akort_design::kiwi::{KiwiFigCompiler, KiwiValue};
use akort_design::traits::FigCompiler;
use serde_json::Value;

use crate::common::decode_fig_message_parts;
use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type NodeChanges = BTreeMap<(u32, u32), Vec<Value>>;
type Extra = Vec<(&'static str, KiwiValue)>;

const IC: (u64, u64) = (0, 1);

fn node(id: &str, kind: NodeKind, parent: Option<&str>, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new(id).expect("semantic id")),
        kind,
        parent: parent.map(NodeId::new),
        children: children.iter().map(|c| NodeId::new(*c)).collect(),
        name: id.to_owned(),
        width: 80.0,
        height: 40.0,
        ..Default::default()
    }
}

fn instance(id: &str, of: &str, parent: &str) -> NodeRecord {
    NodeRecord {
        component_id: Some(NodeId::new(of)),
        ..node(id, NodeKind::Instance, Some(parent), &[])
    }
}

fn page(id: &str, name: &str, roots: &[&str]) -> PageMeta {
    PageMeta {
        id: NodeId::new(id),
        name: name.to_owned(),
        background: None,
        background_token: None,
        root_children: roots.iter().map(|r| NodeId::new(*r)).collect(),
    }
}

fn document(pages: Vec<PageMeta>, nodes: Vec<NodeRecord>) -> AkDesignDocument {
    AkDesignDocument {
        name: "Internal Components".to_owned(),
        version: 1,
        pages,
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..Default::default()
    }
}

fn compile(doc: &AkDesignDocument) -> Vec<u8> {
    KiwiFigCompiler::new()
        .compile_fig(doc, &AssetStore::new(), None)
        .expect("compile fig")
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new()
        .import_fig(fig)
        .expect("import fig")
        .0
}

fn records(fig: &[u8]) -> NodeChanges {
    decode_fig_message_parts(fig).0
}

fn json_guid(v: &Value) -> Option<(u64, u64)> {
    Some((v.get("sessionID")?.as_u64()?, v.get("localID")?.as_u64()?))
}

fn named<'a>(ncs: &'a NodeChanges, name: &str) -> &'a Value {
    let hits: Vec<&Value> = ncs
        .values()
        .filter_map(|list| list.last())
        .filter(|nc| nc["name"] == name)
        .collect();
    assert_eq!(hits.len(), 1, "expected exactly one record named {name}");
    hits[0]
}

fn parent_of(nc: &Value) -> Option<(u64, u64)> {
    json_guid(&nc["parentIndex"]["guid"])
}

fn canvases(ncs: &NodeChanges, internal: bool) -> Vec<(u64, u64)> {
    ncs.values()
        .filter_map(|list| list.last())
        .filter(|nc| nc["type"] == "CANVAS" && (nc["internalOnly"] == true) == internal)
        .filter_map(|nc| json_guid(&nc["guid"]))
        .collect()
}

fn mentions_session(v: &Value, session: u64) -> bool {
    match v {
        Value::Object(map) => {
            json_guid(v).is_some_and(|(s, _)| s == session)
                || map.values().any(|x| mentions_session(x, session))
        }
        Value::Array(items) => items.iter().any(|x| mentions_session(x, session)),
        _ => false,
    }
}

type TopologyEntry = ((u32, u32), Option<(u64, u64)>);

fn topology(ncs: &NodeChanges) -> Vec<TopologyEntry> {
    ncs.iter()
        .map(|(g, list)| (*g, list.last().and_then(parent_of)))
        .collect()
}

fn assert_no_hidden_guid(ncs: &NodeChanges) {
    for (guid, list) in ncs {
        assert_ne!(guid.0, 9, "hidden record {guid:?} was re-exported");
        for nc in list {
            assert!(!mentions_session(nc, 9), "hidden guid referenced by {nc}");
        }
    }
}

fn assert_no_hidden_node(doc: &AkDesignDocument) {
    let leaked = doc
        .nodes
        .values()
        .find(|n| n.wire_guid.is_some_and(|g| g.session_id == 9));
    assert!(leaked.is_none(), "hidden node imported: {leaked:?}");
}

fn is_page_root(doc: &AkDesignDocument, id: &str) -> bool {
    doc.pages
        .iter()
        .any(|p| p.root_children.contains(&NodeId::new(id)))
}

fn node_by_guid(doc: &AkDesignDocument, guid: WireGuid) -> &NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.wire_guid == Some(guid))
        .expect("instance node")
}

fn semantic(id: &str) -> (&'static str, KiwiValue) {
    let entry = kv_obj([
        ("pluginID", KiwiValue::String("akort.design".to_owned())),
        ("key", KiwiValue::String("semantic_id".to_owned())),
        ("value", KiwiValue::String(id.to_owned())),
    ]);
    ("pluginData", KiwiValue::Array(vec![entry]))
}

fn layer(
    guid: (u32, u32),
    ty: &str,
    name: &str,
    parent: (u32, u32),
    pos: &str,
    extra: Extra,
) -> KiwiValue {
    let mut fields = vec![
        ("parentIndex", mk_pi(parent.0, parent.1, pos)),
        ("size", mk_sz(80.0, 40.0)),
    ];
    fields.extend(extra);
    mk_nc(guid.0, guid.1, ty, name, fields)
}

fn scaffold() -> [KiwiValue; 3] {
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    [
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(
            1,
            1,
            "CANVAS",
            "Page 1",
            vec![("parentIndex", mk_pi(0, 0, "!"))],
        ),
        mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
    ]
}

fn text_value(text: &str) -> KiwiValue {
    let chars = kv_obj([("characters", KiwiValue::String(text.to_owned()))]);
    kv_obj([("textValue", chars)])
}

fn prop_def(guid: (u32, u32), name: &str, ty: &str, initial: KiwiValue) -> KiwiValue {
    KiwiValue::Array(vec![kv_obj([
        ("id", mk_guid(guid.0, guid.1)),
        ("name", KiwiValue::String(name.to_owned())),
        ("sortPosition", KiwiValue::String("!".to_owned())),
        ("type", KiwiValue::enum_named(ty)),
        ("initialValue", initial),
    ])])
}

fn path_override(guid: (u32, u32), field: &str, value: KiwiValue) -> KiwiValue {
    let guids = KiwiValue::Array(vec![mk_guid(guid.0, guid.1)]);
    kv_obj([("guidPath", kv_obj([("guids", guids)])), (field, value)])
}

fn card_master(session: u32, parent: (u32, u32)) -> Vec<KiwiValue> {
    let defs = prop_def((session, 100), "Title", "TEXT", text_value("Default"));
    let master = (session, 10);
    vec![
        layer(
            master,
            "SYMBOL",
            "Card",
            parent,
            "!",
            vec![semantic("card"), ("componentPropDefs", defs)],
        ),
        layer((session, 11), "RECTANGLE", "Bg", master, "!", vec![]),
        layer(
            (session, 12),
            "RECTANGLE",
            "Icon",
            master,
            "\"",
            vec![semantic("card-icon")],
        ),
    ]
}

fn duplicate_master_fig(hidden_first: bool) -> Vec<u8> {
    let [document, page, internal] = scaffold();
    let assignment = kv_obj([("defID", mk_guid(9, 100)), ("value", text_value("Hi"))]);
    let symbol = kv_obj([
        ("symbolID", mk_guid(9, 10)),
        (
            "symbolOverrides",
            KiwiValue::Array(vec![
                path_override((9, 11), "visible", KiwiValue::Bool(false)),
                path_override((9, 12), "opacity", KiwiValue::Float(0.5)),
            ]),
        ),
    ]);
    let swap = kv_obj([("guidValue", mk_guid(9, 10))]);
    let mut visible = card_master(1, (1, 1));
    visible.push(layer(
        (1, 20),
        "INSTANCE",
        "CardInst",
        (1, 1),
        "\"",
        vec![
            ("symbolData", symbol),
            (
                "componentPropAssignments",
                KiwiValue::Array(vec![assignment]),
            ),
        ],
    ));
    visible.push(layer(
        (1, 30),
        "SYMBOL",
        "Host",
        (1, 1),
        "#",
        vec![
            semantic("host"),
            (
                "componentPropDefs",
                prop_def((1, 130), "Slot", "INSTANCE_SWAP", swap),
            ),
        ],
    ));
    let mut ncs = vec![document, page];
    if hidden_first {
        ncs.extend(card_master(9, (0, 1)));
        ncs.push(internal);
        ncs.extend(visible);
    } else {
        ncs.extend(visible);
        ncs.push(internal);
        ncs.extend(card_master(9, (0, 1)));
    }
    encode_test_fig(ncs, vec![])
}

fn button_set(session: u32, parent: (u32, u32)) -> Vec<KiwiValue> {
    let set = (session, 10);
    vec![
        layer(
            set,
            "FRAME",
            "Button",
            parent,
            "!",
            vec![semantic("button"), ("isStateGroup", KiwiValue::Bool(true))],
        ),
        layer((session, 11), "SYMBOL", "State=On", set, "!", vec![]),
        layer((session, 12), "SYMBOL", "State=Off", set, "\"", vec![]),
    ]
}

fn button_instance() -> KiwiValue {
    let symbol = kv_obj([("symbolID", mk_guid(9, 12))]);
    layer(
        (1, 20),
        "INSTANCE",
        "ButtonInst",
        (1, 1),
        "\"",
        vec![("symbolData", symbol)],
    )
}

#[test]
fn unplaced_components_live_on_the_internal_canvas_across_cycles() {
    let doc = document(
        vec![page("page-main", "Main", &["screen"])],
        vec![
            node("screen", NodeKind::Frame, Some("page-main"), &["inst-a"]),
            instance("inst-a", "comp-a", "screen"),
            node("comp-a", NodeKind::Component, None, &["inst-b"]),
            instance("inst-b", "comp-b", "comp-a"),
            node("comp-b", NodeKind::Component, None, &["dot"]),
            node("dot", NodeKind::Rectangle, Some("comp-b"), &[]),
        ],
    );
    let first = compile(&doc);
    let ncs = records(&first);
    assert_eq!(canvases(&ncs, false).len(), 1);
    let internal = canvases(&ncs, true);
    assert_eq!(internal.len(), 1);
    for (component, inst) in [("comp-a", "inst-a"), ("comp-b", "inst-b")] {
        let master = named(&ncs, component);
        assert_eq!(parent_of(master), Some(internal[0]));
        let symbol = json_guid(&named(&ncs, inst)["symbolData"]["symbolID"]);
        assert!(symbol.is_some());
        assert_eq!(symbol, json_guid(&master["guid"]));
    }

    let second_doc = import(&first);
    assert_eq!(second_doc.pages.len(), 1);
    for (component, inst) in [("comp-a", "inst-a"), ("comp-b", "inst-b")] {
        let id = NodeId::new(component);
        assert_eq!(second_doc.nodes[&id].kind, NodeKind::Component);
        assert_eq!(second_doc.nodes[&id].parent, None);
        assert!(!is_page_root(&second_doc, component));
        let inst = &second_doc.nodes[&NodeId::new(inst)];
        assert_eq!(inst.component_id, Some(id));
    }

    let second = compile(&second_doc);
    let third_doc = import(&second);
    let third = compile(&third_doc);
    assert_eq!(topology(&ncs), topology(&records(&second)));
    assert_eq!(records(&second), records(&third));
    assert_eq!(second_doc.nodes, third_doc.nodes);
    assert_eq!(second_doc.pages, third_doc.pages);
}

#[test]
fn transient_internal_page_is_never_exported_as_a_canvas() {
    let component = || {
        node(
            "comp-a",
            NodeKind::Component,
            Some(INTERNAL_COMPONENTS_PAGE_ID),
            &[],
        )
    };
    let internal_page = || page(INTERNAL_COMPONENTS_PAGE_ID, "Transient", &["comp-a"]);
    let mixed = document(
        vec![page("page-main", "Main", &["screen"]), internal_page()],
        vec![
            node("screen", NodeKind::Frame, Some("page-main"), &[]),
            component(),
        ],
    );
    let only_internal = document(
        vec![internal_page()],
        vec![
            node("loose", NodeKind::Frame, None, &[]),
            node("comp-a", NodeKind::Component, None, &[]),
        ],
    );
    for (doc, page_name, root) in [
        (mixed, "Main", "screen"),
        (only_internal, "Page 1", "loose"),
    ] {
        let fig = compile(&doc);
        let ncs = records(&fig);
        assert_eq!(canvases(&ncs, false).len(), 1);
        assert_eq!(canvases(&ncs, true).len(), 1);
        assert!(ncs.values().flatten().all(|nc| nc["name"] != "Transient"));
        assert_eq!(
            parent_of(named(&ncs, "comp-a")),
            Some(canvases(&ncs, true)[0])
        );
        let imported = import(&fig);
        assert_eq!(imported.pages.len(), 1);
        assert_eq!(imported.pages[0].name, page_name);
        assert_eq!(imported.pages[0].root_children, vec![NodeId::new(root)]);
    }
}

#[test]
fn components_on_a_visible_page_never_reach_the_internal_canvas() {
    let doc = document(
        vec![page("page-main", "Main", &["comp-root", "screen"])],
        vec![
            node("comp-root", NodeKind::Component, None, &[]),
            node("screen", NodeKind::Frame, Some("page-main"), &["nested"]),
            node("nested", NodeKind::Component, Some("screen"), &[]),
            node("deleted", NodeKind::Component, Some("page-main"), &[]),
            node("spare", NodeKind::Component, None, &[]),
        ],
    );
    let fig = compile(&doc);
    let ncs = records(&fig);
    let internal = canvases(&ncs, true)[0];
    let on_internal: BTreeSet<&str> = ncs
        .values()
        .flatten()
        .filter(|nc| parent_of(nc) == Some(internal))
        .filter_map(|nc| nc["name"].as_str())
        .collect();
    assert_eq!(on_internal, BTreeSet::from(["spare"]));
    let visible = Some(canvases(&ncs, false)[0]);
    assert_eq!(parent_of(named(&ncs, "comp-root")), visible);
    assert_eq!(
        parent_of(named(&ncs, "nested")),
        json_guid(&named(&ncs, "screen")["guid"])
    );
    assert!(ncs.values().flatten().all(|nc| nc["name"] != "deleted"));
}

#[test]
fn hidden_duplicate_master_resolves_to_the_visible_one_in_any_wire_order() {
    for hidden_first in [false, true] {
        let first = import(&duplicate_master_fig(hidden_first));
        assert_no_hidden_node(&first);
        let cards = first.nodes.values().filter(|n| n.name == "Card").count();
        assert_eq!(cards, 1);
        let card = &first.nodes[&NodeId::new("card")];
        assert_eq!(card.wire_guid, Some(WireGuid::new(1, 10)));

        let inst = node_by_guid(&first, WireGuid::new(1, 20));
        assert_eq!(inst.component_id, Some(NodeId::new("card")));
        let expected = |path: &str, value: OverrideValue| InstanceOverride {
            target_path: path.to_owned(),
            value,
        };
        assert_eq!(
            inst.instance_overrides,
            vec![
                expected("@prop:1:100", OverrideValue::Text("Hi".to_owned())),
                expected("1:11", OverrideValue::Visible(false)),
                expected("card-icon", OverrideValue::Opacity(0.5)),
            ]
        );
        let host = &first.nodes[&NodeId::new("host")];
        assert_eq!(
            host.component_props["Slot"].default_value,
            PropertyValue::String("1:10".to_owned())
        );

        let fig = compile(&first);
        let ncs = records(&fig);
        assert_no_hidden_guid(&ncs);
        let wire_inst = named(&ncs, "CardInst");
        assert_eq!(
            json_guid(&wire_inst["symbolData"]["symbolID"]),
            Some((1, 10))
        );
        assert_eq!(
            json_guid(&wire_inst["componentPropAssignments"][0]["defID"]),
            Some((1, 100))
        );
        let swap = &named(&ncs, "Host")["componentPropDefs"][0]["initialValue"]["guidValue"];
        assert_eq!(json_guid(swap), Some((1, 10)));

        let second = import(&fig);
        assert_eq!(first.nodes, second.nodes);
        assert_eq!(first.pages, second.pages);
        assert_eq!(ncs, records(&compile(&second)));

        let mut unplaced = first.clone();
        let card_id = NodeId::new("card");
        unplaced.pages[0].root_children.retain(|id| id != &card_id);
        unplaced.nodes.get_mut(&card_id).expect("card").parent = None;
        let ncs = records(&compile(&unplaced));
        assert_no_hidden_guid(&ncs);
        assert_eq!(parent_of(named(&ncs, "Card")), Some(IC));
    }
}

#[test]
fn hidden_component_set_without_a_visible_twin_is_imported_unplaced() {
    let mut ncs = scaffold().to_vec();
    ncs.extend(button_set(9, (0, 1)));
    ncs.push(button_instance());
    let doc = import(&encode_test_fig(ncs, vec![]));
    let set = &doc.nodes[&NodeId::new("button")];
    assert_eq!(set.kind, NodeKind::ComponentSet);
    assert_eq!(set.parent, None);
    assert_eq!(set.children, vec![NodeId::new("9:11"), NodeId::new("9:12")]);
    assert!(!is_page_root(&doc, "button"));
    let inst = node_by_guid(&doc, WireGuid::new(1, 20));
    assert_eq!(inst.component_id, Some(NodeId::new("9:12")));

    let fig = compile(&doc);
    let ncs = records(&fig);
    assert_eq!(parent_of(named(&ncs, "Button")), Some(IC));
    assert_eq!(parent_of(named(&ncs, "State=On")), Some((9, 10)));
    assert_eq!(parent_of(named(&ncs, "State=Off")), Some((9, 10)));
    let second = import(&fig);
    assert_eq!(doc.nodes, second.nodes);
    assert_eq!(ncs, records(&compile(&second)));
}

#[test]
fn hidden_component_set_with_a_visible_twin_is_deduplicated() {
    let mut ncs = scaffold().to_vec();
    ncs.extend(button_set(9, (0, 1)));
    ncs.extend(button_set(1, (1, 1)));
    ncs.push(button_instance());
    let doc = import(&encode_test_fig(ncs, vec![]));
    assert_no_hidden_node(&doc);
    let sets = doc
        .nodes
        .values()
        .filter(|n| n.kind == NodeKind::ComponentSet)
        .count();
    assert_eq!(sets, 1);
    assert!(is_page_root(&doc, "button"));
    let inst = node_by_guid(&doc, WireGuid::new(1, 20));
    assert_eq!(inst.component_id, Some(NodeId::new("1:12")));

    let fig = compile(&doc);
    assert_no_hidden_guid(&records(&fig));
    assert_eq!(doc.nodes, import(&fig).nodes);
}

#[test]
fn non_master_internal_child_subtree_survives_raw_without_projecting() {
    let mut ncs = scaffold().to_vec();
    ncs.push(layer((1, 5), "RECTANGLE", "Visible", (1, 1), "!", vec![]));
    ncs.push(layer((9, 50), "FRAME", "Holder", (0, 1), "!", vec![]));
    ncs.push(layer(
        (9, 51),
        "SYMBOL",
        "Buried",
        (9, 50),
        "!",
        vec![semantic("buried")],
    ));
    ncs.push(layer((9, 52), "RECTANGLE", "Leaf", (9, 51), "!", vec![]));
    let doc = import(&encode_test_fig(ncs, vec![]));
    assert_no_hidden_node(&doc);
    assert_eq!(doc.nodes.len(), 1);

    let fig = compile(&doc);
    let ncs = records(&fig);
    for (name, parent) in [("Holder", IC), ("Buried", (9, 50)), ("Leaf", (9, 51))] {
        assert_eq!(parent_of(named(&ncs, name)), Some(parent));
    }
    assert_eq!(ncs, records(&compile(&import(&fig))));
}
