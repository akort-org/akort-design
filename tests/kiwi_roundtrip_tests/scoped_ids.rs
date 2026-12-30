use std::collections::{BTreeMap, BTreeSet};

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, InstanceOverride, LinkTarget, NodeId, NodeKind, NodeRecord,
    OverrideValue, PageMeta, PaintKind, ParseMode, PropertyValue, SourceId, TextData, TextLink,
    TextStyle, WireGuid, scoped_id,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, ZipWriteEntry, compile_fig, decode_binary_schema,
    decode_fig_container, decode_message, encode_fig_container, encode_message, import_fig,
    read_zip_archive, write_zip_archive,
};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::traits::FigCompiler;
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_nc, mk_pi, mk_sz};

fn semantic_plugin(value: &str) -> KiwiValue {
    KiwiValue::Array(vec![kv_obj([
        ("pluginID", KiwiValue::String("akort.design".to_owned())),
        ("key", KiwiValue::String("semantic_id".to_owned())),
        ("value", KiwiValue::String(value.to_owned())),
    ])])
}

fn read_all_semantic_plugins(fig_bytes: &[u8]) -> Vec<String> {
    let zip = read_zip_archive(fig_bytes).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let mut out = Vec::new();
    for nc in msg
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .expect("nodeChanges")
    {
        for entry in nc
            .field("pluginData")
            .and_then(KiwiValue::as_array)
            .unwrap_or(&[])
        {
            if entry.field("pluginID").and_then(KiwiValue::as_str) == Some("akort.design")
                && entry.field("key").and_then(KiwiValue::as_str) == Some("semantic_id")
                && let Some(val) = entry.field("value").and_then(KiwiValue::as_str)
            {
                out.push(val.to_owned());
            }
        }
    }
    out
}

fn strip_akort_overrides_plugin(fig_bytes: &[u8]) -> Vec<u8> {
    let zip = read_zip_archive(fig_bytes).expect("read fig zip");
    let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let mut msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    if let KiwiValue::Object(ref mut msg_obj) = msg
        && let Some(KiwiValue::Array(nodes)) = msg_obj.get_mut("nodeChanges")
    {
        for nc in nodes {
            if let KiwiValue::Object(ref mut nc_obj) = *nc
                && let Some(KiwiValue::Array(plugins)) = nc_obj.get_mut("pluginData")
            {
                plugins.retain(|p| {
                    !(p.field("pluginID").and_then(KiwiValue::as_str) == Some("akort.design")
                        && p.field("key").and_then(KiwiValue::as_str) == Some("instance_overrides"))
                });
            }
        }
    }
    let data_raw = encode_message(&schema, "Message", &msg).expect("encode message");
    let canvas_fig = encode_fig_container(
        container.kind,
        container.version,
        &container.schema_raw,
        &data_raw,
    )
    .expect("encode container");
    let mut entries = BTreeMap::new();
    for (k, v) in zip {
        let data = if k == "canvas.fig" {
            canvas_fig.clone()
        } else {
            v
        };
        let deflate = k == "canvas.fig" || k == "meta.json";
        entries.insert(k, ZipWriteEntry { data, deflate });
    }
    write_zip_archive(&entries).expect("write zip")
}

fn link_project_files(files: &[(&str, &str)]) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    fs.write_atomic(
        MANIFEST_FILE,
        b"name = \"scoped-roundtrip\"\n\n[rules]\nstrict_ids = true\nrequire_tokens = false\n",
    )
    .expect("write manifest");
    for (path, body) in files {
        fs.write_atomic(path, body.as_bytes())
            .expect("write module");
    }
    link_project(
        load_project_graph(&fs, &AkDesignParser, MANIFEST_FILE, ParseMode::Strict)
            .expect("load project"),
    )
    .expect("link project")
    .document
}

#[test]
fn three_file_scoped_project_round_trips_identically_and_recompiles_byte_identically() {
    let linked = link_project_files(&[
        (
            "components/card.akd",
            r#"
component "Card" id="header" w=200 h=80 {
    text "Default Card" id="title"
}
"#,
        ),
        (
            "screens/home.akd",
            r#"
use "components/card.akd" as card

artboard "Home" id="header" w=390 h=844 {
    text "Home Title" id="title" link-to="screens/settings.akd#header"
    instance "Home Card" id="card-inst" component="card.header" {
        override "title" text="Home Card Title"
    }
}
"#,
        ),
        (
            "screens/settings.akd",
            r#"
use "components/card.akd" as card

artboard "Settings" id="header" w=390 h=844 {
    text "Settings Title" id="title"
    instance "Settings Card" id="card-inst" component="card.header" {
        override "title" text="Settings Card Title"
    }
}
"#,
        ),
    ]);

    let fig1 = compile_fig(&linked, &AssetStore::new(), None).expect("first compile");
    let (imported, imported_assets) = import_fig(&fig1).expect("import compiled fig");

    let expected_ids: BTreeSet<&NodeId> = linked.nodes.keys().collect();
    let imported_ids: BTreeSet<&NodeId> = imported.nodes.keys().collect();
    assert_eq!(imported_ids, expected_ids);

    for (id, orig) in &linked.nodes {
        let rt = &imported.nodes[id];
        assert_eq!(rt.id, orig.id, "node id mismatch for `{id}`");
        assert_eq!(
            rt.source_id, orig.source_id,
            "source_id mismatch for `{id}`"
        );
        assert_eq!(rt.name, orig.name, "name mismatch for `{id}`");
        if orig.parent.is_some() {
            assert_eq!(rt.parent, orig.parent, "parent mismatch for `{id}`");
        }
        assert_eq!(
            rt.component_id, orig.component_id,
            "component_id mismatch for `{id}`"
        );
        assert_eq!(
            rt.instance_overrides, orig.instance_overrides,
            "overrides mismatch for `{id}`"
        );
    }

    let card_header = scoped_id("header", "components/card.akd");
    let card_title = scoped_id("title", "components/card.akd");
    let home_inst = scoped_id("card-inst", "screens/home.akd");
    let settings_inst = scoped_id("card-inst", "screens/settings.akd");
    let home_title = scoped_id("title", "screens/home.akd");
    let settings_header = scoped_id("header", "screens/settings.akd");

    assert_eq!(
        imported.nodes[&home_inst].component_id.as_ref(),
        Some(&card_header)
    );
    assert_eq!(
        imported.nodes[&settings_inst].component_id.as_ref(),
        Some(&card_header)
    );
    assert_eq!(
        imported.nodes[&home_inst].instance_overrides,
        vec![InstanceOverride {
            target_path: card_title.as_str().to_owned(),
            value: OverrideValue::Text("Home Card Title".to_owned()),
        }]
    );
    assert_eq!(
        imported.nodes[&settings_inst].instance_overrides,
        vec![InstanceOverride {
            target_path: card_title.as_str().to_owned(),
            value: OverrideValue::Text("Settings Card Title".to_owned()),
        }]
    );
    assert_eq!(
        imported.nodes[&home_title].link_nodes().next(),
        Some(&settings_header)
    );

    // Second compile of the imported document must be byte-identical (Oracle B).
    let fig2 = compile_fig(&imported, &imported_assets, None).expect("second compile");
    assert_eq!(fig2, fig1, "second compile must be byte-identical");

    // Native symbolOverrides (without Akort override plugin JSON) must resolve to the same scoped target.
    let fig_native = strip_akort_overrides_plugin(&fig1);
    let (native_imported, _) = import_fig(&fig_native).expect("import without override plugin");
    assert_eq!(
        native_imported.nodes[&home_inst].instance_overrides,
        imported.nodes[&home_inst].instance_overrides
    );
    assert_eq!(
        native_imported.nodes[&settings_inst].instance_overrides,
        imported.nodes[&settings_inst].instance_overrides
    );
}

#[test]
fn scoped_pages_pattern_sources_and_nested_prop_paths_round_trip_cleanly() {
    let linked = link_project_files(&[
        (
            "components/prop/card.akd",
            r#"
component "PropCard" id="header" w=200 h=80 {
    text "Prop Card" id="title"
}
"#,
        ),
        (
            "screens/home.akd",
            r#"
use "components/prop/card.akd" as card

page "Home" id="main" {
    artboard "Home" id="header" w=390 h=844 {
        frame "Swatch" id="tile" w=24 h=24
        text "Go Settings" id="title" link-to="screens/settings.akd#main"
        instance "Card" id="inst" component="card.header" {
            override "title" text="Overridden Prop Dir"
        }
    }
}
"#,
        ),
        (
            "screens/settings.akd",
            r#"
use "components/prop/card.akd" as card

page "Settings" id="main" {
    artboard "Settings" id="header" w=390 h=844 {
        fill pattern "screens/home.akd#tile" spacing=[4, 4]
        frame "Swatch" id="tile" w=24 h=24
        text "Back Home" id="title" link-to="screens/home.akd#main"
    }
}
"#,
        ),
    ]);

    let home_tile = scoped_id("tile", "screens/home.akd");
    let settings_header = scoped_id("header", "screens/settings.akd");

    let fig1 = compile_fig(&linked, &AssetStore::new(), None).expect("compile scoped pages");
    let (rt, rt_assets) = import_fig(&fig1).expect("import scoped pages");

    let home_page = scoped_id("main", "screens/home.akd");
    let settings_page = scoped_id("main", "screens/settings.akd");
    let prop_title = scoped_id("title", "components/prop/card.akd");
    assert_eq!(prop_title.as_str(), "title@components:prop:card.akd");

    let rt_page_ids: Vec<&NodeId> = rt.pages.iter().map(|p| &p.id).collect();
    assert_eq!(rt_page_ids, vec![&home_page, &settings_page]);
    assert_eq!(
        rt.nodes[&scoped_id("title", "screens/home.akd")]
            .link_nodes()
            .next(),
        Some(&settings_page)
    );
    assert_eq!(
        rt.nodes[&NodeId::new("inst")].instance_overrides,
        vec![InstanceOverride {
            target_path: "title@components:prop:card.akd".to_owned(),
            value: OverrideValue::Text("Overridden Prop Dir".to_owned()),
        }]
    );
    let rt_pattern_source = rt.nodes[&settings_header]
        .fills
        .iter()
        .find_map(|p| match &p.kind {
            PaintKind::Pattern { raw } => raw
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("sourceNodeId"))
                .and_then(PropertyValue::as_str),
            _ => None,
        });
    assert_eq!(rt_pattern_source, Some(home_tile.as_str()));

    let fig2 = compile_fig(&rt, &rt_assets, None).expect("second compile scoped pages");
    assert_eq!(
        fig2, fig1,
        "scoped pages second compile must be byte-identical"
    );
}

#[test]
fn non_colliding_project_emits_bare_semantic_ids_identical_to_baseline() {
    let linked = link_project_files(&[
        (
            "components/badge.akd",
            r#"
component "Badge" id="badge" w=80 h=24 {
    text "New" id="badge-label"
}
"#,
        ),
        (
            "screens/home.akd",
            r#"
use "components/badge.akd" as badge

artboard "Home" id="home-screen" w=390 h=844 {
    text "Welcome" id="home-heading"
    instance "Status" id="status-badge" component="badge.badge" {
        override "badge-label" text="Live"
    }
}
"#,
        ),
    ]);

    let fig1 = compile_fig(&linked, &AssetStore::new(), None).expect("compile non-colliding");
    let plugins = read_all_semantic_plugins(&fig1);
    assert!(!plugins.is_empty());
    for val in &plugins {
        assert!(
            !val.contains('@'),
            "non-colliding project must emit bare semantic_id, got `{val}`"
        );
    }

    let (rt, rt_assets) = import_fig(&fig1).expect("import non-colliding");
    for (id, orig) in &linked.nodes {
        assert_eq!(rt.nodes[id].source_id, orig.source_id);
    }
    let fig2 = compile_fig(&rt, &rt_assets, None).expect("second compile non-colliding");
    assert_eq!(fig2, fig1);
}

#[test]
fn foreign_fig_malformed_and_duplicated_scoped_values_disambiguate_without_silent_loss() {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let frame = |local: u32, pos: &str, name: &str, sem: &str| {
        mk_nc(
            1,
            local,
            "FRAME",
            name,
            vec![
                ("parentIndex", mk_pi(1, 1, pos)),
                ("size", mk_sz(40.0, 40.0)),
                ("pluginData", semantic_plugin(sem)),
            ],
        )
    };

    let fig = encode_test_fig(
        vec![
            mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
            mk_nc(1, 1, "CANVAS", "Page 1", page),
            frame(10, "a0", "Home Header", "header@screens:home.akd"),
            frame(11, "a1", "Settings Header", "header@screens:settings.akd"),
            frame(12, "a2", "Bare Header", "header"),
            frame(13, "a3", "Dup Scoped Header", "header@screens:home.akd"),
            frame(14, "a4", "Malformed Empty Path", "header@"),
            frame(15, "a5", "Malformed Slash", "header@screens/home.akd"),
            frame(16, "a6", "Malformed Percent", "header@screens:%ZZ.akd"),
            frame(
                17,
                "a7",
                "Malformed NonCanonical",
                "header@screens:home%2eakd",
            ),
            frame(18, "a8", "Malformed Local", "123@screens:home.akd"),
        ],
        vec![],
    );

    let (doc, _) = import_fig(&fig).expect("foreign fig with malformed/dup scoped values imports");
    assert_eq!(doc.nodes.len(), 9, "every node must be preserved");

    let home_id = scoped_id("header", "screens/home.akd");
    let settings_id = scoped_id("header", "screens/settings.akd");
    let bare_id = NodeId::new("header");
    let dup_id = NodeId::new("header-g1-13");

    assert_eq!(doc.nodes[&home_id].name, "Home Header");
    assert_eq!(doc.nodes[&home_id].source_id, SourceId::new("header").ok());
    assert_eq!(doc.nodes[&settings_id].name, "Settings Header");
    assert_eq!(
        doc.nodes[&settings_id].source_id,
        SourceId::new("header").ok()
    );
    assert_eq!(doc.nodes[&bare_id].name, "Bare Header");
    assert_eq!(doc.nodes[&bare_id].source_id, SourceId::new("header").ok());
    assert_eq!(doc.nodes[&dup_id].name, "Dup Scoped Header");
    assert_eq!(
        doc.nodes[&dup_id].source_id,
        SourceId::new("header-g1-13").ok()
    );

    for local in 14_u32..=18 {
        let guid_id = NodeId::new(format!("1:{local}"));
        let node = doc
            .nodes
            .get(&guid_id)
            .unwrap_or_else(|| panic!("malformed node 1:{local} must fall back to GUID"));
        assert_eq!(node.source_id, None);
    }

    let preserved = doc.preserved.as_ref().expect("preserved data");
    let invalid_diag = preserved
        .import_diagnostics()
        .entries()
        .get("InvalidSemanticId")
        .expect("malformed semantic_id must emit an explicit InvalidSemanticId diagnostic");
    assert_eq!(invalid_diag.count, 5);
}

#[test]
fn bare_and_scoped_coexistence_round_trips_in_both_orders() {
    let compiler = KiwiFigCompiler::new();
    let page_id = NodeId::new("page-1");
    let bare_id = NodeId::new("header");
    let scoped = scoped_id("header", "screens/settings.akd");
    let local_sid = SourceId::new("header").expect("valid sid");

    for (first_id, second_id) in [(&bare_id, &scoped), (&scoped, &bare_id)] {
        let mut doc = AkDesignDocument {
            name: "Bare and Scoped".to_owned(),
            version: 1,
            pages: vec![PageMeta {
                id: page_id.clone(),
                name: "Page 1".to_owned(),
                root_children: vec![first_id.clone(), second_id.clone()],
                ..PageMeta::default()
            }],
            ..AkDesignDocument::default()
        };
        for (idx, id) in [first_id, second_id].into_iter().enumerate() {
            let mut node = NodeRecord {
                id: id.clone(),
                source_id: Some(local_sid.clone()),
                wire_guid: Some(WireGuid::new(1, 20 + idx as u32)),
                parent: Some(page_id.clone()),
                kind: NodeKind::Text,
                name: format!("Node {idx}"),
                width: 100.0,
                height: 24.0,
                text: Some(TextData {
                    content: format!("Text {idx}"),
                    default_style: TextStyle {
                        link: Some(TextLink {
                            target: LinkTarget::Node(page_id.clone()),
                            new_tab: false,
                        }),
                        ..TextStyle::default()
                    },
                    ..TextData::default()
                }),
                ..NodeRecord::default()
            };
            if idx == 1 {
                node.text = None;
                node.kind = NodeKind::Frame;
            }
            doc.nodes.insert(id.clone(), node);
        }

        let fig = compiler
            .compile_fig(&doc, &AssetStore::new(), None)
            .expect("compile");
        let (rt, rt_assets) = compiler.import_fig(&fig).expect("import");
        assert!(rt.nodes.contains_key(&bare_id));
        assert!(rt.nodes.contains_key(&scoped));
        assert_eq!(rt.nodes[&bare_id].source_id.as_ref(), Some(&local_sid));
        assert_eq!(rt.nodes[&scoped].source_id.as_ref(), Some(&local_sid));

        let fig2 = compiler
            .compile_fig(&rt, &rt_assets, None)
            .expect("second compile");
        assert_eq!(fig2, fig);
    }
}
