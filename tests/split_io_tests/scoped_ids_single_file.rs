use std::collections::{BTreeMap, BTreeSet};

use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, DocumentColorProfile, NodeId, NodeKind, NodeRecord, PageMeta,
    ParseMode, PreservedFigData, SharedPreservedFigData, SourceId, TextData, WireGuid, scoped_id,
};
use akort_design::kiwi::import_fig;
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::linker::{
    MANIFEST_FILE, link_project, load_project_graph, single_file_sidecar_path,
};
use akort_design::scene::expand_scene;
use akort_design::split_io::split_import::plan_single_file_import_with_budget;
use akort_design::traits::{DesignFormatter, DesignParser};
use tempfile::TempDir;

fn write_project_and_compile_fig(files: &[(&str, &str)]) -> (AkDesignDocument, Vec<u8>) {
    let dir = TempDir::new().expect("project tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    for (rel_path, body) in files {
        fs.write_atomic(rel_path, body.as_bytes())
            .expect("write project file");
    }
    let linked = link_project(
        load_project_graph(
            &fs,
            &AkDesignParser::new(),
            MANIFEST_FILE,
            ParseMode::Strict,
        )
        .expect("load project graph"),
    )
    .expect("link project");
    let engine = DesignEngine::new(dir.path()).expect("project engine");
    let artifact = engine
        .compile_to_fig(MANIFEST_FILE, None, None)
        .expect("compile split project to fig");
    let fig_bytes = std::fs::read(dir.path().join(&artifact.path)).expect("read compiled .fig");
    (linked.document, fig_bytes)
}

fn expanded_summary(doc: &AkDesignDocument) -> Vec<(String, NodeKind, Option<String>, f32, f32)> {
    let page_id = &doc.pages[0].id;
    let expanded = expand_scene(doc, page_id).expect("expand scene");
    let mut rows: Vec<_> = expanded
        .values()
        .map(|inst| {
            let n = &inst.effective_node;
            (
                n.name.clone(),
                n.kind,
                n.text.as_ref().map(|t| t.content.clone()),
                n.width,
                n.height,
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    rows
}

#[test]
fn single_file_import_of_colliding_fig_localizes_disambiguates_and_rebuilds_losslessly() {
    let (linked_orig, fig_bytes) = write_project_and_compile_fig(&[
        (
            "akdesign.toml",
            r#"name = "scoped-single-import"
color_profile = "Srgb"
pages = ["pages/main.akd"]

[rules]
strict_ids = true
max_artboards_per_screen = 1
require_tokens = false
"#,
        ),
        (
            "components/card.akd",
            r#"component "Card" id="header" w=200 h=80 {
  text "Card Default" id="title"
}
"#,
        ),
        (
            "screens/home.akd",
            r#"use "components/card.akd" as card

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
            r#"use "components/card.akd" as card

artboard "Settings" id="header" w=390 h=844 {
  text "Settings Title" id="title"
  instance "Settings Card" id="card-inst" component="card.header" {
    override "title" text="Settings Card Title"
  }
}
"#,
        ),
        (
            "pages/main.akd",
            r#"use "screens/home.akd" as home
use "screens/settings.akd" as settings

page "Main" id="page.main" {}
"#,
        ),
    ]);

    let workspace = TempDir::new().expect("workspace tempdir");
    let fs = JailedFs::new(workspace.path()).expect("jailed fs");
    fs.write_atomic("compiled.fig", &fig_bytes)
        .expect("write compiled.fig");

    let engine = DesignEngine::new(workspace.path()).expect("engine");
    let commit = engine
        .import("compiled.fig", "imported")
        .expect("single-file import");

    let renamed_diags: Vec<_> = commit
        .diagnostics
        .iter()
        .filter(|d| d.code == "ScopedIdDisambiguated")
        .collect();
    // 3 `header` -> 2 renames, 3 `title` -> 2 renames, 2 `card-inst` -> 1 rename = 5 renames.
    assert_eq!(
        renamed_diags.len(),
        5,
        "expected 5 disambiguation diagnostics, got: {renamed_diags:?}"
    );
    let renamed_ids: BTreeSet<&str> = renamed_diags
        .iter()
        .filter_map(|d| d.node_id.as_deref())
        .collect();
    assert_eq!(
        renamed_ids,
        BTreeSet::from(["card-inst-2", "header-2", "header-3", "title-2", "title-3"])
    );
    for old in [
        "header@screens:home.akd",
        "header@screens:settings.akd",
        "title@screens:home.akd",
        "title@screens:settings.akd",
        "card-inst@screens:settings.akd",
    ] {
        assert!(
            renamed_diags.iter().any(|d| d.message.contains(old)),
            "diagnostics should name renamed id `{old}`: {renamed_diags:?}"
        );
    }

    let imported_src =
        std::fs::read_to_string(workspace.path().join("imported.akd")).expect("read imported.akd");
    assert!(
        !imported_src.contains('@'),
        "single-file import must contain no `@` scoped ids:\n{imported_src}"
    );

    let parsed = AkDesignParser::new()
        .parse(&imported_src, ParseMode::Strict)
        .expect("strict parse of imported.akd");
    let check_report = engine
        .check("imported.akd", ValidationMode::StrictAuthoring)
        .expect("strict check");
    assert!(
        check_report.passed,
        "strict check must pass, validation={:?}, lint={:?}",
        check_report.validation.issues, check_report.lint.issues
    );

    // Verify link target and overrides in parsed single file.
    let home_title_node = parsed
        .document
        .nodes
        .values()
        .find(|n| n.text.as_ref().is_some_and(|t| t.content == "Home Title"))
        .expect("Home Title node");
    let settings_artboard = parsed
        .document
        .nodes
        .values()
        .find(|n| n.is_artboard && n.name == "Settings")
        .expect("Settings artboard");
    assert_eq!(
        home_title_node.link_nodes().next(),
        Some(&settings_artboard.id),
        "link-to must point to disambiguated Settings artboard id"
    );

    // Verify sidecar is keyed by final ids with no `@`.
    let sidecar_path = single_file_sidecar_path("imported.akd");
    let sidecar_bytes = std::fs::read(workspace.path().join(&sidecar_path)).expect("read sidecar");
    let sidecar: PreservedFigData =
        serde_json::from_slice(&sidecar_bytes).expect("parse sidecar json");
    assert!(
        sidecar
            .source_to_wire
            .keys()
            .all(|k| !k.as_str().contains('@')),
        "sidecar source_to_wire must use final ids: {:?}",
        sidecar.source_to_wire.keys().collect::<Vec<_>>()
    );
    assert!(
        sidecar
            .baseline_node_digests
            .keys()
            .all(|k| !k.as_str().contains('@')),
        "sidecar baseline_node_digests must use final ids"
    );
    for node_id in parsed.document.nodes.keys() {
        assert!(
            sidecar.source_to_wire.contains_key(node_id),
            "sidecar source_to_wire missing final id `{node_id}`"
        );
        assert!(
            sidecar.baseline_node_digests.contains_key(node_id),
            "sidecar baseline_node_digests missing final id `{node_id}`"
        );
    }

    // Rebuild the imported single file and verify rendering-relevant equivalence with original .fig.
    let rebuilt_artifact = engine
        .compile_to_fig("imported.akd", None, None)
        .expect("rebuild imported.akd to .fig");
    let rebuilt_bytes =
        std::fs::read(workspace.path().join(&rebuilt_artifact.path)).expect("read rebuilt .fig");
    let (rebuilt_doc, _) = import_fig(&rebuilt_bytes).expect("import rebuilt.fig");
    let (orig_imported_doc, _) = import_fig(&fig_bytes).expect("import original.fig");

    assert_eq!(
        expanded_summary(&rebuilt_doc),
        expanded_summary(&orig_imported_doc)
    );
    let strip_text_dims = |rows: Vec<(String, NodeKind, Option<String>, f32, f32)>| {
        rows.into_iter()
            .map(|(name, kind, text, _, _)| (name, kind, text))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        strip_text_dims(expanded_summary(&rebuilt_doc)),
        strip_text_dims(expanded_summary(&linked_orig))
    );
    let rebuilt_home_title = rebuilt_doc
        .nodes
        .values()
        .find(|n| n.text.as_ref().is_some_and(|t| t.content == "Home Title"))
        .expect("rebuilt Home Title");
    let rebuilt_settings = rebuilt_doc
        .nodes
        .values()
        .find(|n| n.is_artboard && n.name == "Settings")
        .expect("rebuilt Settings");
    assert_eq!(
        rebuilt_home_title.link_nodes().next(),
        Some(&rebuilt_settings.id)
    );
}

#[test]
fn single_file_import_without_collisions_is_byte_identical_and_emits_no_diagnostics() {
    let (_, fig_bytes) = write_project_and_compile_fig(&[
        (
            "akdesign.toml",
            r#"name = "non-colliding"
color_profile = "Srgb"
pages = ["pages/main.akd"]

[rules]
strict_ids = true
max_artboards_per_screen = 1
require_tokens = false
"#,
        ),
        (
            "screens/home.akd",
            r#"artboard "Home" id="home" w=390 h=844 {
  text "Hello" id="home-title"
}
"#,
        ),
        (
            "pages/main.akd",
            r#"use "screens/home.akd" as home

page "Main" id="page.main" {}
"#,
        ),
    ]);

    let (imported_doc, assets) = import_fig(&fig_bytes).expect("import non-colliding fig");
    let formatter = AkDesignFormatter::new();
    let expected_text = formatter.format(&imported_doc);

    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let budgeted = plan_single_file_import_with_budget(
        "plain",
        &imported_doc,
        &assets,
        &BTreeMap::new(),
        &formatter,
        &limits,
        &budget,
    )
    .expect("plan single file import");

    assert!(budgeted.diagnostics.is_empty());
    let source_write = budgeted
        .plan
        .writes
        .iter()
        .find(|w| w.rel_path == "plain.akd")
        .expect("plain.akd write");
    assert_eq!(
        std::str::from_utf8(&source_write.contents).expect("utf8"),
        expected_text
    );
}

#[test]
fn single_file_import_remaps_prepopulated_baselines_for_scoped_ids() {
    let id_a = scoped_id("box", "screens/a.akd");
    let id_b = scoped_id("box", "screens/b.akd");
    let wg_a = WireGuid::new(5, 1);
    let wg_b = WireGuid::new(5, 2);

    let preserved = PreservedFigData {
        container_version: 21,
        source_to_wire: BTreeMap::from([(id_a.clone(), wg_a), (id_b.clone(), wg_b)]),
        baseline_node_digests: BTreeMap::from([
            (id_a.clone(), "digest-a".to_owned()),
            (id_b.clone(), "digest-b".to_owned()),
        ]),
        ..PreservedFigData::default()
    };
    let doc = AkDesignDocument {
        name: "Prepopulated".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page.main"),
            name: "Main".to_owned(),
            root_children: vec![id_a.clone(), id_b.clone()],
            ..PageMeta::default()
        }],
        nodes: BTreeMap::from([
            (
                id_a.clone(),
                NodeRecord {
                    id: id_a,
                    source_id: SourceId::new("box").ok(),
                    wire_guid: Some(wg_a),
                    kind: NodeKind::Frame,
                    is_artboard: true,
                    name: "A".to_owned(),
                    width: 100.0,
                    height: 100.0,
                    ..NodeRecord::default()
                },
            ),
            (
                id_b.clone(),
                NodeRecord {
                    id: id_b,
                    source_id: SourceId::new("box").ok(),
                    wire_guid: Some(wg_b),
                    kind: NodeKind::Text,
                    name: "B".to_owned(),
                    text: Some(TextData {
                        content: "B".to_owned(),
                        ..TextData::default()
                    }),
                    ..NodeRecord::default()
                },
            ),
        ]),
        preserved: Some(SharedPreservedFigData::new(preserved)),
        ..Default::default()
    };

    let formatter = AkDesignFormatter::new();
    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let budgeted = plan_single_file_import_with_budget(
        "prepop",
        &doc,
        &AssetStore::new(),
        &BTreeMap::new(),
        &formatter,
        &limits,
        &budget,
    )
    .expect("plan single file import");

    assert_eq!(budgeted.diagnostics.len(), 1);
    assert_eq!(budgeted.diagnostics[0].code, "ScopedIdDisambiguated");
    assert_eq!(budgeted.diagnostics[0].node_id.as_deref(), Some("box-2"));

    let sidecar_path = single_file_sidecar_path("prepop.akd");
    let sidecar_write = budgeted
        .plan
        .writes
        .iter()
        .find(|w| w.rel_path == sidecar_path)
        .expect("sidecar write");
    let sidecar: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("parse sidecar");
    assert_eq!(sidecar.source_to_wire.get(&NodeId::new("box")), Some(&wg_a));
    assert_eq!(
        sidecar.source_to_wire.get(&NodeId::new("box-2")),
        Some(&wg_b)
    );
    assert_eq!(
        sidecar
            .baseline_node_digests
            .get(&NodeId::new("box"))
            .map(String::as_str),
        Some("digest-a")
    );
    assert_eq!(
        sidecar
            .baseline_node_digests
            .get(&NodeId::new("box-2"))
            .map(String::as_str),
        Some("digest-b")
    );
}
