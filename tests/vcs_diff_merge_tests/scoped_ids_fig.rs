use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{AssetStore, DiffKind, NodeId, OverrideValue, ParseMode, scoped_id};
use akort_design::kiwi::{compile_fig, import_fig};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::vcs::{diff_documents, merge_scenes, validate_document_invariants};
use tempfile::TempDir;

const CARD_AKD: &str = "\
component \"Card\" id=\"card\" w=160 h=40 {
  text \"OK\" id=\"label\" w=80 h=20
}
";

fn home_akd(save_width: u32, save_label: &str) -> String {
    format!(
        "\
use \"components/card.akd\" as card

artboard \"Home\" id=\"home\" w=400 h=300 {{
  frame \"Bar\" id=\"bar\" w=400 h=60 {{
    instance \"Save\" id=\"save\" component=\"card.card\" w={save_width} h=40 {{
      override \"label\" text=\"{save_label}\"
    }}
  }}
}}
"
    )
}

const SETTINGS_AKD: &str = "\
use \"components/card.akd\" as card

artboard \"Settings\" id=\"settings\" w=400 h=300 {
  frame \"Bar\" id=\"bar\" w=400 h=60 {
    instance \"Save\" id=\"save\" component=\"card.card\" w=120 h=40 {
      override \"label\" text=\"Save Settings\"
    }
  }
}
";

pub(crate) fn roundtrip_project_fig(
    files: &[(&str, &str)],
    pages: &[&str],
) -> akort_design::ir::AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let page_list: Vec<String> = pages.iter().map(|p| format!("{p:?}")).collect();
    let manifest = format!(
        "name = \"fig-scoped\"\npages = [{}]\n",
        page_list.join(", ")
    );
    fs.write_atomic(MANIFEST_FILE, manifest.as_bytes())
        .expect("write manifest");
    for (rel, body) in files {
        fs.write_atomic(rel, body.as_bytes()).expect("write file");
    }

    let graph = load_project_graph(&fs, &AkDesignParser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load project graph");
    let linked = link_project(graph).expect("link project");
    let fig_bytes =
        compile_fig(&linked.document, &AssetStore::default(), None).expect("compile_fig");
    let (imported, _assets) = import_fig(&fig_bytes).expect("import_fig");
    assert!(
        imported.provenance.is_none(),
        ".fig import must have no provenance"
    );
    validate_document_invariants(&imported).expect("imported .fig must pass invariants");
    imported
}

#[test]
fn fig_diff_nested_two_levels_collision_introduced_and_reverse() {
    let home = home_akd(120, "Save Home");
    let base_fig = roundtrip_project_fig(
        &[
            ("components/card.akd", CARD_AKD),
            ("screens/home.akd", &home),
        ],
        &["screens/home.akd"],
    );
    let head_fig = roundtrip_project_fig(
        &[
            ("components/card.akd", CARD_AKD),
            ("screens/home.akd", &home),
            ("screens/settings.akd", SETTINGS_AKD),
        ],
        &["screens/home.akd", "screens/settings.akd"],
    );

    assert!(base_fig.nodes.contains_key(&NodeId::new("bar")));
    assert!(base_fig.nodes.contains_key(&NodeId::new("save")));
    assert!(
        head_fig
            .nodes
            .contains_key(&scoped_id("bar", "screens/home.akd"))
    );
    assert!(
        head_fig
            .nodes
            .contains_key(&scoped_id("save", "screens/home.akd"))
    );
    assert!(
        head_fig
            .nodes
            .contains_key(&scoped_id("bar", "screens/settings.akd"))
    );
    assert!(
        head_fig
            .nodes
            .contains_key(&scoped_id("save", "screens/settings.akd"))
    );

    // Collision introduced across two nested levels (home -> bar -> save).
    let introduced = diff_documents(&base_fig, &head_fig);
    assert!(
        introduced
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Added && c.node_id == "screens/settings.akd#bar" }),
        "expected settings bar Added: {:#?}",
        introduced.changes
    );
    assert!(
        introduced
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Added && c.node_id == "screens/settings.akd#save" }),
        "expected settings save Added: {:#?}",
        introduced.changes
    );
    for ch in &introduced.changes {
        assert!(
            !ch.node_id.contains("screens/home.akd")
                && ch.node_id != "node:bar"
                && ch.node_id != "node:save"
                && ch.node_id != "source:home",
            "home's nested colliding nodes must be unchanged, got {ch:#?} in {:#?}",
            introduced.changes
        );
    }

    // Reverse: collision removed (head.fig -> base.fig).
    let removed = diff_documents(&head_fig, &base_fig);
    assert!(
        removed
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Removed && c.node_id == "screens/settings.akd#bar" }),
        "expected settings bar Removed: {:#?}",
        removed.changes
    );
    assert!(
        removed
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Removed && c.node_id == "screens/settings.akd#save" }),
        "expected settings save Removed: {:#?}",
        removed.changes
    );
    for ch in &removed.changes {
        assert!(
            !ch.node_id.contains("screens/home.akd")
                && ch.node_id != "node:bar"
                && ch.node_id != "node:save"
                && ch.node_id != "source:home",
            "home's nested colliding nodes must be unchanged in reverse diff, got {ch:#?} in {:#?}",
            removed.changes
        );
    }
}

#[test]
fn fig_merge_theirs_edits_home_save_while_ours_adds_settings() {
    let home_base = home_akd(120, "Save Home");
    let home_edited = home_akd(180, "Save Updated");

    let base_fig = roundtrip_project_fig(
        &[
            ("components/card.akd", CARD_AKD),
            ("screens/home.akd", &home_base),
        ],
        &["screens/home.akd"],
    );
    let ours_fig = roundtrip_project_fig(
        &[
            ("components/card.akd", CARD_AKD),
            ("screens/home.akd", &home_base),
            ("screens/settings.akd", SETTINGS_AKD),
        ],
        &["screens/home.akd", "screens/settings.akd"],
    );
    let theirs_fig = roundtrip_project_fig(
        &[
            ("components/card.akd", CARD_AKD),
            ("screens/home.akd", &home_edited),
        ],
        &["screens/home.akd"],
    );

    let home_save_id = scoped_id("save", "screens/home.akd");
    let settings_save_id = scoped_id("save", "screens/settings.akd");

    for (label, merged) in [
        (
            "ours adds settings, theirs edits home save",
            merge_scenes(&base_fig, &ours_fig, &theirs_fig).expect("fig merge must succeed"),
        ),
        (
            "ours edits home save, theirs adds settings",
            merge_scenes(&base_fig, &theirs_fig, &ours_fig)
                .expect("symmetric fig merge must succeed"),
        ),
    ] {
        assert!(
            merged.conflicts.is_empty(),
            "{label}: unexpected conflicts: {:#?}",
            merged.conflicts
        );
        validate_document_invariants(&merged.document).expect("merged .fig doc valid");
        let home_save = merged
            .document
            .nodes
            .get(&home_save_id)
            .expect("home save must survive under scoped id");
        assert!((home_save.width - 180.0).abs() < f32::EPSILON, "{label}");
        assert!(
            home_save
                .instance_overrides
                .iter()
                .any(|ov| ov.value == OverrideValue::Text("Save Updated".to_owned())),
            "{label}: expected updated override text in {:#?}",
            home_save.instance_overrides
        );
        assert!(
            merged.document.nodes.contains_key(&settings_save_id),
            "{label}: settings save must survive"
        );
    }
}

#[test]
fn fig_diff_ambiguous_colliding_roots_under_same_page_stay_removed_and_added() {
    let home_root = "\
artboard \"Home\" id=\"screen\" w=400 h=300 {
  rect \"Bg\" id=\"home-bg\" w=400 h=300 fill=#ffffff
}
";
    let settings_root = "\
artboard \"Settings\" id=\"screen\" w=400 h=300 {
  rect \"Bg\" id=\"settings-bg\" w=400 h=300 fill=#eeeeee
}
";

    let base_fig = roundtrip_project_fig(&[("screens/home.akd", home_root)], &["screens/home.akd"]);
    let head_fig = roundtrip_project_fig(
        &[
            ("screens/home.akd", home_root),
            ("screens/settings.akd", settings_root),
        ],
        &["screens/home.akd", "screens/settings.akd"],
    );

    // Both `screen@screens:home.akd` and `screen@screens:settings.akd` sit directly under the same parent page.
    let report = diff_documents(&base_fig, &head_fig);
    assert!(
        report
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Removed && c.node_id == "node:screen"),
        "ambiguous bare root must stay Removed: {:#?}",
        report.changes
    );
    assert!(
        report
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "screens/home.akd#screen"),
        "ambiguous home scoped root must stay Added: {:#?}",
        report.changes
    );
    assert!(
        report
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "screens/settings.akd#screen"),
        "ambiguous settings scoped root must stay Added: {:#?}",
        report.changes
    );
}
