use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fs::{FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, DocumentColorProfile, EditPlan, LinkTarget, NodeId, NodeKind,
    NodeRecord, PageMeta, ParseMode, PreservedFigData, ProjectProvenance, SourceId, SourceSpan,
    SplitProject, TextData, TextLink, WireGuid, node_address, scoped_id,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, link_project, load_project_graph,
};
use akort_design::split_io::split_import::split_import_with_budget;
use akort_design::split_io::sync_back::sync_back_with_budget;
use akort_design::split_io::{
    compute_baseline_digests, extract_component, split_import, sync_back,
};
use tempfile::TempDir;

fn write_files(dir: &TempDir, files: &[(&str, &str)]) -> JailedFs {
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    for (rel_path, body) in files {
        fs.write_atomic(rel_path, body.as_bytes())
            .expect("write file");
    }
    fs
}

fn load_split_and_digests(
    fs: &JailedFs,
    files: &[&str],
) -> (SplitProject, AkDesignDocument, BTreeMap<String, FileDigest>) {
    let graph = load_project_graph(fs, &AkDesignParser::new(), MANIFEST_FILE, ParseMode::Strict)
        .expect("load project graph");
    let linked = link_project(graph.clone()).expect("link project");
    let project = SplitProject {
        manifest: graph.manifest.manifest,
        modules: graph
            .modules
            .into_iter()
            .map(|(path, loaded)| (path, loaded.parsed))
            .collect(),
        preservation: graph.preservation,
        assets: AssetStore::new(),
    };
    let mut digests = BTreeMap::new();
    for rel_path in files {
        if fs.exists(rel_path).expect("exists") {
            digests.insert(
                (*rel_path).to_owned(),
                fs.stat_digest(rel_path).expect("stat"),
            );
        }
    }
    (project, linked.document, digests)
}

fn apply_plan(dir: &TempDir, fs: &JailedFs, plan: &EditPlan) {
    for del in &plan.deletes {
        std::fs::remove_file(dir.path().join(&del.rel_path)).expect("remove deleted file");
    }
    for write in &plan.writes {
        fs.write_atomic(&write.rel_path, &write.contents)
            .expect("write planned file");
    }
}

fn build_home_settings_card_disk_project(dir: &TempDir) -> (JailedFs, Vec<&'static str>) {
    let files: &[(&str, &str)] = &[
        (
            "akdesign.toml",
            r#"name = "scoped-demo"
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
  instance "Hero" id="hero" component="card.header" {
    override "title" text="Home Card"
  }
}
"#,
        ),
        (
            "screens/settings.akd",
            r#"use "components/card.akd" as card

artboard "Settings" id="header" w=390 h=844 {
  text "Settings Title" id="title"
  instance "Hero" id="hero" component="card.header" {
    override "title" text="Settings Card"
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
    ];
    let fs = write_files(dir, files);
    let paths = files.iter().map(|(p, _)| *p).collect();
    (fs, paths)
}

#[test]
fn sync_back_unedited_colliding_project_plans_no_write_and_edit_writes_only_target() {
    let dir = TempDir::new().expect("tempdir");
    let (fs, paths) = build_home_settings_card_disk_project(&dir);
    let (project, linked_doc, digests) = load_split_and_digests(&fs, &paths);
    let formatter = AkDesignFormatter::new();

    let unedited_plan =
        sync_back(&linked_doc, &project, &digests, &formatter).expect("sync back unedited");
    assert!(
        unedited_plan.writes.is_empty(),
        "unedited sync-back must plan no writes, got: {:?}",
        unedited_plan
            .writes
            .iter()
            .map(|w| &w.rel_path)
            .collect::<Vec<_>>()
    );
    assert!(unedited_plan.deletes.is_empty());

    let mut edited = linked_doc;
    let settings_title_id = scoped_id("title", "screens/settings.akd");
    edited
        .nodes
        .get_mut(&settings_title_id)
        .expect("settings title")
        .text
        .as_mut()
        .expect("text")
        .content = "Updated Settings Title".to_owned();

    let edit_plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back edit");
    assert!(edit_plan.deletes.is_empty());
    let written_paths: Vec<&str> = edit_plan
        .writes
        .iter()
        .map(|w| w.rel_path.as_str())
        .collect();
    assert_eq!(written_paths, vec!["screens/settings.akd"]);

    let settings_src =
        std::str::from_utf8(&edit_plan.writes[0].contents).expect("utf8 settings.akd");
    assert!(settings_src.contains("Updated Settings Title"));
    assert!(settings_src.contains("id=\"header\""));
    assert!(settings_src.contains("id=\"title\""));
    assert!(settings_src.contains("component=\"card.header\""));
    assert!(
        !settings_src.contains('@'),
        "written file must contain local ids only, got:\n{settings_src}"
    );

    apply_plan(&dir, &fs, &edit_plan);
    let (_, relinked, _) = load_split_and_digests(&fs, &paths);
    assert_eq!(
        relinked.nodes[&settings_title_id]
            .text
            .as_ref()
            .expect("text")
            .content,
        "Updated Settings Title"
    );
    assert_eq!(
        relinked.nodes[&scoped_id("title", "screens/home.akd")]
            .link_nodes()
            .next(),
        Some(&scoped_id("header", "screens/settings.akd"))
    );

    // Reordering colliding page roots writes addresses to `akdesign.toml`, relinks, and stays clean on re-sync.
    let (project_after, mut reordered, digests_after) = load_split_and_digests(&fs, &paths);
    let home_header = scoped_id("header", "screens/home.akd");
    let settings_header = scoped_id("header", "screens/settings.akd");
    reordered.pages[0].root_children = vec![settings_header.clone(), home_header.clone()];
    let reorder_plan =
        sync_back(&reordered, &project_after, &digests_after, &formatter).expect("reorder");
    let manifest_write = reorder_plan
        .writes
        .iter()
        .find(|w| w.rel_path == MANIFEST_FILE)
        .expect("manifest updated with page_root_order");
    let manifest_toml = std::str::from_utf8(&manifest_write.contents).expect("utf8 manifest");
    assert!(
        manifest_toml.contains("\"screens/settings.akd#header\""),
        "got:\n{manifest_toml}"
    );
    assert!(
        manifest_toml.contains("\"screens/home.akd#header\""),
        "got:\n{manifest_toml}"
    );
    apply_plan(&dir, &fs, &reorder_plan);
    let (project_reordered, relinked_reordered, digests_reordered) =
        load_split_and_digests(&fs, &paths);
    assert_eq!(
        relinked_reordered.pages[0].root_children,
        vec![settings_header, home_header]
    );
    let noop_again = sync_back(
        &relinked_reordered,
        &project_reordered,
        &digests_reordered,
        &formatter,
    )
    .expect("noop after reorder");
    assert!(
        noop_again.writes.is_empty(),
        "expected no writes after reorder, got: {:?}",
        noop_again
            .writes
            .iter()
            .map(|w| &w.rel_path)
            .collect::<Vec<_>>()
    );
}

#[test]
fn sync_back_moving_colliding_node_disambiguates_reports_diagnostic_and_updates_links() {
    let dir = TempDir::new().expect("tempdir");
    let (fs, paths) = build_home_settings_card_disk_project(&dir);
    let (project, mut edited, digests) = load_split_and_digests(&fs, &paths);
    let formatter = AkDesignFormatter::new();

    let home_header = scoped_id("header", "screens/home.akd");
    let home_title = scoped_id("title", "screens/home.akd");
    let settings_header = scoped_id("header", "screens/settings.akd");
    let settings_title = scoped_id("title", "screens/settings.akd");

    // Add a link-to from settings' own title pointing to home's title before moving home's title.
    edited
        .nodes
        .get_mut(&settings_title)
        .expect("settings title")
        .text
        .as_mut()
        .expect("text")
        .default_style
        .link = Some(TextLink {
        target: LinkTarget::Node(home_title.clone()),
        new_tab: false,
    });

    // Move home's `title` into `settings`'s `header` where `title` already exists.
    edited
        .nodes
        .get_mut(&home_header)
        .expect("home header")
        .children
        .retain(|c| c != &home_title);
    edited
        .nodes
        .get_mut(&settings_header)
        .expect("settings header")
        .children
        .push(home_title.clone());
    edited
        .nodes
        .get_mut(&home_title)
        .expect("home title")
        .parent = Some(settings_header);

    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let budgeted = sync_back_with_budget(
        &edited, &project, None, &digests, &formatter, &limits, &budget,
    )
    .expect("sync back move");

    assert!(
        budgeted
            .diagnostics
            .iter()
            .any(|d| d.code == "ScopedIdDisambiguated" && d.node_id.as_deref() == Some("title-2")),
        "expected disambiguation diagnostic, got: {:?}",
        budgeted.diagnostics
    );
    let written_paths: Vec<&str> = budgeted
        .plan
        .writes
        .iter()
        .map(|w| w.rel_path.as_str())
        .collect();
    assert_eq!(
        written_paths,
        vec!["screens/home.akd", "screens/settings.akd"]
    );

    let settings_write = budgeted
        .plan
        .writes
        .iter()
        .find(|w| w.rel_path == "screens/settings.akd")
        .expect("settings written");
    let settings_src = std::str::from_utf8(&settings_write.contents).expect("utf8");
    assert!(
        settings_src.contains("id=\"title\""),
        "got:\n{settings_src}"
    );
    assert!(
        settings_src.contains("id=\"title-2\""),
        "got:\n{settings_src}"
    );
    assert!(
        settings_src.contains("link-to=\"title-2\""),
        "moved target link-to should point to disambiguated own-file id, got:\n{settings_src}"
    );
    assert!(!settings_src.contains('@'), "got:\n{settings_src}");

    apply_plan(&dir, &fs, &budgeted.plan);
    let (_, relinked, _) = load_split_and_digests(&fs, &paths);
    assert!(relinked.nodes.contains_key(&NodeId::new("title-2")));
    assert_eq!(
        relinked.nodes[&NodeId::new("title-2")]
            .source_id
            .as_ref()
            .map(SourceId::as_str),
        Some("title-2")
    );
    assert_eq!(
        relinked.nodes[&settings_title].link_nodes().next(),
        Some(&NodeId::new("title-2"))
    );
}

#[test]
fn sync_back_matches_differing_collision_sets_without_delete_and_add() {
    let dir = TempDir::new().expect("tempdir");
    let files: &[(&str, &str)] = &[
        (
            "akdesign.toml",
            r#"name = "differing-collisions"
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
            r#"artboard "Home" id="header" w=390 h=844 {
  text "Home Title" id="title"
}
"#,
        ),
        (
            "pages/main.akd",
            r#"use "screens/home.akd" as home

page "Main" id="page.main" {}
"#,
        ),
    ];
    let fs = write_files(&dir, files);
    let paths: Vec<&str> = files.iter().map(|(p, _)| *p).collect();
    let (project, _, digests) = load_split_and_digests(&fs, &paths);
    let formatter = AkDesignFormatter::new();

    // Edited doc has scoped ids (e.g. from a .fig exported while another screen collided),
    // while `project` has only `screens/home.akd` with bare ids.
    let home_header_scoped = scoped_id("header", "screens/home.akd");
    let home_title_scoped = scoped_id("title", "screens/home.akd");
    let mut header = NodeRecord {
        id: home_header_scoped.clone(),
        source_id: SourceId::new("header").ok(),
        kind: NodeKind::Frame,
        is_artboard: true,
        name: "Home".to_owned(),
        width: 390.0,
        height: 844.0,
        children: vec![home_title_scoped.clone()],
        ..NodeRecord::default()
    };
    let mut title = NodeRecord {
        id: home_title_scoped.clone(),
        source_id: SourceId::new("title").ok(),
        parent: Some(home_header_scoped.clone()),
        kind: NodeKind::Text,
        name: "Home Title".to_owned(),
        text: Some(TextData {
            content: "Edited From Scoped Fig".to_owned(),
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    header.order_key = project.modules["screens/home.akd"].document.nodes[&NodeId::new("header")]
        .order_key
        .clone();
    title.order_key = project.modules["screens/home.akd"].document.nodes[&NodeId::new("title")]
        .order_key
        .clone();

    let edited_scoped = AkDesignDocument {
        name: "differing-collisions".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page.main"),
            name: "Main".to_owned(),
            root_children: vec![home_header_scoped.clone()],
            ..PageMeta::default()
        }],
        nodes: BTreeMap::from([(home_header_scoped, header), (home_title_scoped, title)]),
        ..Default::default()
    };

    let plan = sync_back(&edited_scoped, &project, &digests, &formatter).expect("sync back");
    assert!(plan.deletes.is_empty(), "must not delete screens/home.akd");
    let written_paths: Vec<&str> = plan.writes.iter().map(|w| w.rel_path.as_str()).collect();
    assert_eq!(written_paths, vec!["screens/home.akd"]);
    let home_src = std::str::from_utf8(&plan.writes[0].contents).expect("utf8");
    assert!(home_src.contains("Edited From Scoped Fig"));
    assert!(home_src.contains("id=\"header\""));
    assert!(!home_src.contains('@'));

    // Reverse direction: project has colliding `home` + `settings`, edited doc carries bare `header`
    // with provenance pointing to `screens/home.akd`.
    let dir2 = TempDir::new().expect("tempdir2");
    let (fs2, paths2) = build_home_settings_card_disk_project(&dir2);
    let (project2, mut doc2, digests2) = load_split_and_digests(&fs2, &paths2);
    let orig_home_h = scoped_id("header", "screens/home.akd");
    let orig_home_t = scoped_id("title", "screens/home.akd");
    let orig_home_hero = scoped_id("hero", "screens/home.akd");
    let mut bare_header = doc2.nodes.remove(&orig_home_h).expect("home header");
    bare_header.id = NodeId::new("header");
    bare_header.children = vec![NodeId::new("title"), NodeId::new("hero")];
    let mut bare_title = doc2.nodes.remove(&orig_home_t).expect("home title");
    bare_title.id = NodeId::new("title");
    bare_title.parent = Some(NodeId::new("header"));
    bare_title.text.as_mut().expect("text").content = "Bare With Provenance".to_owned();
    let mut bare_hero = doc2.nodes.remove(&orig_home_hero).expect("home hero");
    bare_hero.id = NodeId::new("hero");
    bare_hero.parent = Some(NodeId::new("header"));
    doc2.nodes.insert(NodeId::new("header"), bare_header);
    doc2.nodes.insert(NodeId::new("title"), bare_title);
    doc2.nodes.insert(NodeId::new("hero"), bare_hero);
    for root in &mut doc2.pages[0].root_children {
        if *root == orig_home_h {
            *root = NodeId::new("header");
        }
    }
    doc2.provenance = Some(ProjectProvenance {
        node_sources: BTreeMap::from([
            (
                NodeId::new("header"),
                SourceSpan::file_only("screens/home.akd"),
            ),
            (
                NodeId::new("title"),
                SourceSpan::file_only("screens/home.akd"),
            ),
            (
                NodeId::new("hero"),
                SourceSpan::file_only("screens/home.akd"),
            ),
        ]),
        ..Default::default()
    });

    let plan2 = sync_back(&doc2, &project2, &digests2, &formatter).expect("sync back bare");
    assert!(plan2.deletes.is_empty(), "must not delete screens/home.akd");
    let written2: Vec<&str> = plan2.writes.iter().map(|w| w.rel_path.as_str()).collect();
    assert_eq!(written2, vec!["screens/home.akd"]);
    let home_src2 = std::str::from_utf8(&plan2.writes[0].contents).expect("utf8");
    assert!(home_src2.contains("Bare With Provenance"));
}

#[test]
fn extract_address_succeeds_refuses_ambiguous_bare_and_leaves_other_files_untouched() {
    let dir = TempDir::new().expect("tempdir");
    let files: &[(&str, &str)] = &[
        (
            "akdesign.toml",
            r#"name = "extract-scoped"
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
  text "Card" id="title"
}
"#,
        ),
        (
            "screens/home.akd",
            r#"artboard "Home" id="screen" w=390 h=844 {
  frame "HomeHeader" id="header" w=390 h=64 {
    text "Home" id="title" link-to="screens/settings.akd#header"
  }
}
"#,
        ),
        (
            "screens/settings.akd",
            r#"artboard "Settings" id="screen" w=390 h=844 {
  frame "SettingsHeader" id="header" w=390 h=64 {
    text "Settings" id="title"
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
    ];
    let fs = write_files(&dir, files);
    let paths: Vec<&str> = files.iter().map(|(p, _)| *p).collect();
    let (project, _, digests) = load_split_and_digests(&fs, &paths);
    let formatter = AkDesignFormatter::new();

    let err = extract_component(
        &project,
        &NodeId::new("header"),
        "components/hero-header.akd",
        "HeroHeader",
        &digests,
        &formatter,
    )
    .expect_err("ambiguous bare id must fail");
    let DesignError::InvalidParams(msg) = err else {
        panic!("expected InvalidParams, got: {err:?}");
    };
    assert_eq!(
        msg,
        "node `header` is ambiguous: `components/card.akd#header`, `screens/home.akd#header`, `screens/settings.akd#header`"
    );

    let plan = extract_component(
        &project,
        &NodeId::new("screens/home.akd#header"),
        "components/hero-header.akd",
        "HeroHeader",
        &digests,
        &formatter,
    )
    .expect("extract by address");
    assert!(plan.deletes.is_empty());
    let written: Vec<&str> = plan.writes.iter().map(|w| w.rel_path.as_str()).collect();
    assert_eq!(
        written,
        vec!["components/hero-header.akd", "screens/home.akd"]
    );

    let comp_src = std::str::from_utf8(&plan.writes[0].contents).expect("utf8 comp");
    let home_src = std::str::from_utf8(&plan.writes[1].contents).expect("utf8 home");
    assert!(comp_src.contains("id=\"hero-header\""), "got:\n{comp_src}");
    assert!(comp_src.contains("id=\"title\""), "got:\n{comp_src}");
    assert!(
        comp_src.contains("link-to=\"screens/settings.akd#header\""),
        "cross-file link-to must stay address, got:\n{comp_src}"
    );
    assert!(!comp_src.contains('@'), "got:\n{comp_src}");
    assert!(home_src.contains("id=\"header\""), "got:\n{home_src}");
    assert!(
        home_src.contains("component=\"hero-header.HeroHeader\""),
        "got:\n{home_src}"
    );
    assert!(!home_src.contains('@'), "got:\n{home_src}");

    apply_plan(&dir, &fs, &plan);
    let mut all_paths = paths;
    all_paths.push("components/hero-header.akd");
    let (_, relinked, _) = load_split_and_digests(&fs, &all_paths);
    assert!(relinked.nodes.contains_key(&NodeId::new("hero-header")));
    assert_eq!(
        relinked.nodes[&scoped_id("title", "components/hero-header.akd")]
            .link_nodes()
            .next(),
        Some(&scoped_id("header", "screens/settings.akd"))
    );

    // Extracting into a colliding project only requires uniqueness inside the new file.
    let (project_for_stem, _, digests_for_stem) = load_split_and_digests(&fs, &all_paths);
    let stem_plan = extract_component(
        &project_for_stem,
        &NodeId::new("screens/settings.akd#header"),
        "components/header.akd",
        "SettingsHeader",
        &digests_for_stem,
        &formatter,
    )
    .expect("extract reusing colliding stem");
    let new_header_src = std::str::from_utf8(
        &stem_plan
            .writes
            .iter()
            .find(|w| w.rel_path == "components/header.akd")
            .expect("header.akd")
            .contents,
    )
    .expect("utf8");
    assert!(
        new_header_src.contains("id=\"header\""),
        "new component in colliding project should keep clean local id `header`, got:\n{new_header_src}"
    );
}

#[test]
fn split_import_with_scoped_ids_writes_local_ids_and_links_to_same_nodes() {
    let dir = TempDir::new().expect("tempdir");
    let (fs_orig, orig_paths) = build_home_settings_card_disk_project(&dir);
    let (_, linked_doc, _) = load_split_and_digests(&fs_orig, &orig_paths);

    let formatter = AkDesignFormatter::new();
    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let budgeted = split_import_with_budget(
        &linked_doc,
        &AssetStore::new(),
        &BTreeMap::new(),
        &formatter,
        &limits,
        &budget,
    )
    .expect("split import scoped doc");
    assert!(
        budgeted.diagnostics.is_empty(),
        "no same-file collision expected: {:?}",
        budgeted.diagnostics
    );

    let import_dir = TempDir::new().expect("import tempdir");
    let fs_imported = JailedFs::new(import_dir.path()).expect("jailed fs");
    for write in &budgeted.plan.writes {
        let text = std::str::from_utf8(&write.contents).expect("utf8");
        assert!(
            !text.contains('@'),
            "imported file `{}` must not contain scoped ids:\n{text}",
            write.rel_path
        );
        fs_imported
            .write_atomic(&write.rel_path, &write.contents)
            .expect("write imported");
    }

    let imported_graph = load_project_graph(
        &fs_imported,
        &AkDesignParser::new(),
        MANIFEST_FILE,
        ParseMode::Strict,
    )
    .expect("load imported project");
    let relinked = link_project(imported_graph).expect("link imported project");

    let expected_ids: Vec<&NodeId> = linked_doc.nodes.keys().collect();
    let actual_ids: Vec<&NodeId> = relinked.document.nodes.keys().collect();
    assert_eq!(actual_ids, expected_ids);
    assert_eq!(
        relinked.document.nodes[&scoped_id("title", "screens/home.akd")]
            .link_nodes()
            .next(),
        Some(&scoped_id("header", "screens/settings.akd"))
    );

    // Also verify two equal locals landing on the same page disambiguate with a diagnostic.
    let mut dup_doc = AkDesignDocument {
        name: "SameFileCollision".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page.main"),
            name: "Main".to_owned(),
            root_children: vec![
                scoped_id("note", "pages/main.akd"),
                scoped_id("note", "pages/other.akd"),
            ],
            ..PageMeta::default()
        }],
        ..Default::default()
    };
    dup_doc.nodes.insert(
        scoped_id("note", "pages/main.akd"),
        NodeRecord {
            id: scoped_id("note", "pages/main.akd"),
            source_id: SourceId::new("note").ok(),
            kind: NodeKind::Text,
            name: "Own".to_owned(),
            text: Some(TextData {
                content: "Own".to_owned(),
                ..TextData::default()
            }),
            ..NodeRecord::default()
        },
    );
    dup_doc.nodes.insert(
        scoped_id("note", "pages/other.akd"),
        NodeRecord {
            id: scoped_id("note", "pages/other.akd"),
            source_id: SourceId::new("note").ok(),
            kind: NodeKind::Text,
            name: "Foreign".to_owned(),
            text: Some(TextData {
                content: "Foreign".to_owned(),
                ..TextData::default()
            }),
            ..NodeRecord::default()
        },
    );
    let dup_plan = split_import_with_budget(
        &dup_doc,
        &AssetStore::new(),
        &BTreeMap::new(),
        &formatter,
        &limits,
        &budget,
    )
    .expect("split import colliding page nodes");
    assert_eq!(dup_plan.diagnostics.len(), 1);
    assert_eq!(dup_plan.diagnostics[0].code, "ScopedIdDisambiguated");
    assert_eq!(dup_plan.diagnostics[0].node_id.as_deref(), Some("note-2"));
}

#[test]
fn sidecar_project_with_added_colliding_file_syncs_back_preserving_bare_owner() {
    let dir = TempDir::new().expect("tempdir");
    let fs = write_files(
        &dir,
        &[
            (
                "akdesign.toml",
                r#"name = "sidecar-scoped"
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
                r#"preservation "preservation/fig-envelope.json"

artboard "Home" id="header" w=390 h=844 {
  text "Home Title" id="title"
}
"#,
            ),
            (
                "screens/settings.akd",
                r#"artboard "Settings" id="header" w=390 h=844 {
  text "Settings Title" id="title"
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
        ],
    );

    // Seed sidecar tracking only `screens/home.akd`'s bare `header` and `title`.
    let home_wg = WireGuid::new(10, 1);
    let title_wg = WireGuid::new(10, 2);
    let mut seed_doc = AkDesignDocument {
        name: "sidecar-scoped".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        ..Default::default()
    };
    let mut seed_header = NodeRecord {
        id: NodeId::new("header"),
        source_id: SourceId::new("header").ok(),
        wire_guid: Some(home_wg),
        kind: NodeKind::Frame,
        is_artboard: true,
        name: "Home".to_owned(),
        width: 390.0,
        height: 844.0,
        children: vec![NodeId::new("title")],
        ..NodeRecord::default()
    };
    let mut seed_title = NodeRecord {
        id: NodeId::new("title"),
        source_id: SourceId::new("title").ok(),
        wire_guid: Some(title_wg),
        parent: Some(NodeId::new("header")),
        kind: NodeKind::Text,
        name: "Home Title".to_owned(),
        text: Some(TextData {
            content: "Home Title".to_owned(),
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };
    seed_header.normalize();
    seed_title.normalize();
    seed_doc.nodes.insert(NodeId::new("header"), seed_header);
    seed_doc.nodes.insert(NodeId::new("title"), seed_title);
    let seed_digests = compute_baseline_digests(&seed_doc);

    let preserved = PreservedFigData {
        container_version: 21,
        source_to_wire: BTreeMap::from([
            (NodeId::new("header"), home_wg),
            (NodeId::new("title"), title_wg),
        ]),
        baseline_node_digests: seed_digests.nodes.clone(),
        ..PreservedFigData::default()
    };
    fs.write_atomic(
        PRESERVATION_SIDECAR_PATH,
        &serde_json::to_vec_pretty(&preserved).expect("serialize sidecar"),
    )
    .expect("write sidecar");

    let paths = [
        "akdesign.toml",
        "screens/home.akd",
        "screens/settings.akd",
        "pages/main.akd",
        PRESERVATION_SIDECAR_PATH,
    ];
    let (project, mut edited, digests) = load_split_and_digests(&fs, &paths);
    let settings_header = scoped_id("header", "screens/settings.akd");
    let settings_title = scoped_id("title", "screens/settings.akd");
    assert!(edited.nodes.contains_key(&NodeId::new("header")));
    assert!(edited.nodes.contains_key(&settings_header));

    edited
        .nodes
        .get_mut(&settings_title)
        .expect("settings title")
        .text
        .as_mut()
        .expect("text")
        .content = "Edited Added Screen".to_owned();

    let formatter = AkDesignFormatter::new();
    let plan = sync_back(&edited, &project, &digests, &formatter).expect("sync back sidecar");
    let written_paths: Vec<&str> = plan.writes.iter().map(|w| w.rel_path.as_str()).collect();
    assert!(
        !written_paths.contains(&"screens/home.akd"),
        "untouched preserved home.akd must not be written: {written_paths:?}"
    );
    assert!(written_paths.contains(&"screens/settings.akd"));
    let sidecar_write = plan
        .writes
        .iter()
        .find(|w| w.rel_path == PRESERVATION_SIDECAR_PATH)
        .expect("sidecar written");
    let updated_sidecar: PreservedFigData =
        serde_json::from_slice(&sidecar_write.contents).expect("parse updated sidecar");
    assert_eq!(
        updated_sidecar.source_to_wire.get(&NodeId::new("header")),
        Some(&home_wg)
    );
    assert_eq!(
        updated_sidecar.source_to_wire.get(&NodeId::new("title")),
        Some(&title_wg)
    );
    assert!(
        !updated_sidecar
            .source_to_wire
            .contains_key(&settings_header),
        "added colliding screen must not steal home's wire guid"
    );
    assert!(
        !updated_sidecar.source_to_wire.contains_key(&settings_title),
        "added colliding screen must not steal home's wire guid"
    );

    // Ensure non-scoped split_import stays untouched (no diagnostics, bare ids).
    let simple_plan = split_import(&seed_doc, &AssetStore::new(), &formatter).expect("import");
    for w in &simple_plan.writes {
        if w.rel_path.ends_with(".akd") {
            let text = std::str::from_utf8(&w.contents).expect("utf8");
            assert!(!text.contains('@') && !text.contains('#'), "got:\n{text}");
        }
    }
    assert_eq!(
        node_address("screens/home.akd", "header"),
        "screens/home.akd#header"
    );
}
