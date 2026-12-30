use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, DiffKind, DocumentColorProfile,
    InstanceOverride, LinkTarget, ModuleKind, NodeId, NodeKind, OverrideValue, PageMeta, ParseMode,
    ParsedModule, SourceSpan, TextData, TextLink, TextStyle, scoped_id,
};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::traits::DesignParser;
use akort_design::vcs::{diff_documents, merge_scenes, validate_document_invariants};
use tempfile::TempDir;

use crate::common::make_node;

struct JsonCodec;

impl DesignParser for JsonCodec {
    fn parse(&self, source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
        serde_json::from_str(source).map_err(|err| DesignError::Codec(err.to_string()))
    }
}

fn text(content: &str, link_target: Option<&str>) -> TextData {
    TextData {
        content: content.to_owned(),
        default_style: TextStyle {
            link: link_target.map(|target| TextLink {
                target: LinkTarget::Node(NodeId::new(target)),
                new_tab: false,
            }),
            ..TextStyle::default()
        },
        ..TextData::default()
    }
}

fn screen_module(
    rel_path: &str,
    page_id: &str,
    screen_id: &str,
    header_id: Option<&str>,
    header_width: f32,
    title_text: &str,
) -> ParsedModule {
    let mut screen = make_node(
        screen_id,
        Some(screen_id),
        NodeKind::Frame,
        screen_id,
        None,
        1440.0,
        900.0,
    );
    screen.is_artboard = true;
    screen.order_key = "a0".to_owned();

    let mut nodes = BTreeMap::new();
    let mut code_connect = BTreeMap::new();
    if let Some(hid) = header_id {
        screen.children.push(NodeId::new(hid));
        let mut header = make_node(
            hid,
            Some(hid),
            NodeKind::Frame,
            "Header",
            Some(screen_id),
            header_width,
            64.0,
        );
        header.order_key = "a0".to_owned();
        let tid = format!("{hid}-title");
        header.children.push(NodeId::new(&tid));
        let mut title = make_node(
            &tid,
            Some(&tid),
            NodeKind::Text,
            "Title",
            Some(hid),
            200.0,
            24.0,
        );
        title.order_key = "a0".to_owned();
        title.text = Some(text(title_text, Some(hid)));
        nodes.insert(header.id.clone(), header);
        nodes.insert(title.id.clone(), title);
        code_connect.insert(
            hid.to_owned(),
            CodeConnectEntry {
                node_id: hid.to_owned(),
                source: "src/header.rs".to_owned(),
                component_name: "Header".to_owned(),
                label: CodeConnectLabel::Gpui,
                prop_map: BTreeMap::new(),
            },
        );
    }
    nodes.insert(screen.id.clone(), screen);

    let mut spans: BTreeMap<NodeId, SourceSpan> = nodes
        .keys()
        .enumerate()
        .map(|(i, id)| {
            (
                id.clone(),
                SourceSpan {
                    file: rel_path.to_owned(),
                    start_byte: i * 10,
                    end_byte: i * 10 + 5,
                    line: (i + 1) as u32,
                    col: 1,
                },
            )
        })
        .collect();
    spans.insert(NodeId::new(page_id), SourceSpan::file_only(rel_path));

    ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: rel_path.to_owned(),
        document: AkDesignDocument {
            name: "MoveTest".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            pages: vec![PageMeta {
                id: NodeId::new(page_id),
                name: page_id.to_owned(),
                root_children: vec![NodeId::new(screen_id)],
                ..PageMeta::default()
            }],
            nodes,
            code_connect,
            ..AkDesignDocument::default()
        },
        spans,
        ..ParsedModule::default()
    }
}

fn link_project_modules(modules: Vec<ParsedModule>) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    for module in &modules {
        let json = serde_json::to_vec(module).expect("serialize module");
        fs.write_atomic(&module.rel_path, &json)
            .expect("write module");
    }
    let pages: Vec<String> = modules
        .iter()
        .map(|m| format!("{:?}", m.rel_path))
        .collect();
    let manifest = format!("name = \"move-test\"\npages = [{}]\n", pages.join(", "));
    fs.write_atomic(MANIFEST_FILE, manifest.as_bytes())
        .expect("write manifest");

    let graph =
        load_project_graph(&fs, &JsonCodec, MANIFEST_FILE, ParseMode::Strict).expect("load graph");
    let linked = link_project(graph).expect("link project");
    validate_document_invariants(&linked.document).expect("linked doc valid");
    linked.document
}

fn link_single_file(module: ParsedModule) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let json = serde_json::to_vec(&module).expect("serialize module");
    fs.write_atomic(&module.rel_path, &json)
        .expect("write module");
    let graph = load_project_graph(&fs, &JsonCodec, &module.rel_path, ParseMode::Strict)
        .expect("load single-file graph");
    let linked = link_project(graph).expect("link single file");
    validate_document_invariants(&linked.document).expect("linked single-file doc valid");
    linked.document
}

#[test]
fn diff_two_linked_single_files_reports_only_changed_property() {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let link_akd = |rel_path: &str, width: u32| {
        let src = format!(
            "design \"Demo\" version=1 {{\n  artboard \"Screen\" id=\"screen-main\" w=1440 h=900 {{\n    frame \"Header\" id=\"header\" w={width} h=64 {{\n      text \"Hello\" id=\"header-title\" w=200 h=24\n    }}\n  }}\n}}\n"
        );
        fs.write_atomic(rel_path, src.as_bytes())
            .expect("write akd");
        let graph = load_project_graph(&fs, &AkDesignParser, rel_path, ParseMode::Strict)
            .expect("load single-file akd");
        let linked = link_project(graph).expect("link single-file akd");
        validate_document_invariants(&linked.document).expect("linked single-file doc valid");
        linked.document
    };

    let doc_a = link_akd("a.akd", 1440);
    let doc_b = link_akd("b.akd", 1280);
    assert_eq!(
        doc_a.provenance.as_ref().expect("prov").node_sources[&NodeId::new("header")].file,
        "a.akd"
    );
    assert_eq!(
        doc_b.provenance.as_ref().expect("prov").node_sources[&NodeId::new("header")].file,
        "b.akd"
    );

    let report = diff_documents(&doc_a, &doc_b);
    let non_doc_changes: Vec<_> = report
        .changes
        .iter()
        .filter(|c| c.node_id != "document")
        .collect();
    assert_eq!(
        non_doc_changes.len(),
        1,
        "diff a.akd b.akd must emit only the single changed node property (no removed+added): {:#?}",
        report.changes
    );
    assert_eq!(non_doc_changes[0].kind, DiffKind::PropertyChanged);
    assert_eq!(non_doc_changes[0].node_id, "source:header");
    assert_eq!(non_doc_changes[0].property.as_deref(), Some("width"));
}

#[test]
fn diff_renamed_file_without_collision_has_zero_changes() {
    let base = link_project_modules(vec![screen_module(
        "screens/home.akd",
        "page-home",
        "home",
        Some("header"),
        1440.0,
        "Home",
    )]);
    let renamed = link_project_modules(vec![screen_module(
        "screens/main.akd",
        "page-home",
        "home",
        Some("header"),
        1440.0,
        "Home",
    )]);

    let report = diff_documents(&base, &renamed);
    assert!(
        report.changes.is_empty(),
        "renaming screens/home.akd -> screens/main.akd must emit no node changes: {:#?}",
        report.changes
    );
}

#[test]
fn diff_moved_node_without_collision_matches_reparent_not_remove_and_add() {
    let base = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "page-home",
            "home",
            Some("banner"),
            1440.0,
            "Banner",
        ),
        screen_module("screens/other.akd", "page-other", "other", None, 0.0, ""),
    ]);
    let moved = link_project_modules(vec![
        screen_module("screens/home.akd", "page-home", "home", None, 0.0, ""),
        screen_module(
            "screens/other.akd",
            "page-other",
            "other",
            Some("banner"),
            1440.0,
            "Banner",
        ),
    ]);

    let report = diff_documents(&base, &moved);
    assert_eq!(
        report.changes.len(),
        1,
        "moving a unique node between files must report only Reparented, matching 31454984: {:#?}",
        report.changes
    );
    assert_eq!(report.changes[0].kind, DiffKind::Reparented);
    assert_eq!(report.changes[0].node_id, "source:banner");
    assert_eq!(report.changes[0].property.as_deref(), Some("parent"));
}

#[test]
fn merge_rename_or_move_on_one_side_with_edit_on_other_without_collision() {
    let base = link_project_modules(vec![screen_module(
        "screens/home.akd",
        "page-home",
        "home",
        Some("header"),
        1440.0,
        "Home",
    )]);
    let ours_renamed = link_project_modules(vec![screen_module(
        "screens/main.akd",
        "page-home",
        "home",
        Some("header"),
        1440.0,
        "Home",
    )]);
    let theirs_edited = link_project_modules(vec![screen_module(
        "screens/home.akd",
        "page-home",
        "home",
        Some("header"),
        1600.0,
        "Home Updated",
    )]);

    // Rename on ours + edit on theirs.
    let merged = merge_scenes(&base, &ours_renamed, &theirs_edited).expect("merge succeeds");
    assert!(merged.conflicts.is_empty(), "{:#?}", merged.conflicts);
    validate_document_invariants(&merged.document).expect("merged doc valid");
    assert!((merged.document.nodes[&NodeId::new("header")].width - 1600.0).abs() < f32::EPSILON);
    assert_eq!(
        merged
            .document
            .provenance
            .as_ref()
            .expect("prov")
            .node_sources[&NodeId::new("header")]
            .file,
        "screens/main.akd"
    );

    // Edit on ours + rename on theirs (provenance must still reflect theirs's rename).
    let symmetric = merge_scenes(&base, &theirs_edited, &ours_renamed).expect("symmetric succeeds");
    assert!(symmetric.conflicts.is_empty(), "{:#?}", symmetric.conflicts);
    validate_document_invariants(&symmetric.document).expect("symmetric merged doc valid");
    assert!((symmetric.document.nodes[&NodeId::new("header")].width - 1600.0).abs() < f32::EPSILON);
    assert_eq!(
        symmetric
            .document
            .provenance
            .as_ref()
            .expect("prov")
            .node_sources[&NodeId::new("header")]
            .file,
        "screens/main.akd"
    );

    // Move on ours + edit on theirs.
    let base_mv = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "page-home",
            "home",
            Some("banner"),
            1440.0,
            "Banner",
        ),
        screen_module("screens/other.akd", "page-other", "other", None, 0.0, ""),
    ]);
    let ours_mv = link_project_modules(vec![
        screen_module("screens/home.akd", "page-home", "home", None, 0.0, ""),
        screen_module(
            "screens/other.akd",
            "page-other",
            "other",
            Some("banner"),
            1440.0,
            "Banner",
        ),
    ]);
    let theirs_mv_edit = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "page-home",
            "home",
            Some("banner"),
            1200.0,
            "Banner Edited",
        ),
        screen_module("screens/other.akd", "page-other", "other", None, 0.0, ""),
    ]);
    let merged_mv =
        merge_scenes(&base_mv, &ours_mv, &theirs_mv_edit).expect("move+edit merge succeeds");
    assert!(merged_mv.conflicts.is_empty(), "{:#?}", merged_mv.conflicts);
    validate_document_invariants(&merged_mv.document).expect("moved merged doc valid");
    let banner = &merged_mv.document.nodes[&NodeId::new("banner")];
    assert_eq!(banner.parent, Some(NodeId::new("other")));
    assert!((banner.width - 1200.0).abs() < f32::EPSILON);
    assert_eq!(
        merged_mv
            .document
            .provenance
            .as_ref()
            .expect("prov")
            .node_sources[&NodeId::new("banner")]
            .file,
        "screens/other.akd"
    );
}

#[test]
fn rule3_colliding_rename_and_move_match_single_unmatched_and_refuse_multi_guess() {
    // Colliding rename: {home.akd, settings.akd} -> {main.akd, settings.akd} (pages + nodes).
    let base = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "main",
            "screen",
            Some("header"),
            1440.0,
            "Home",
        ),
        screen_module(
            "screens/settings.akd",
            "main",
            "screen",
            Some("header"),
            1280.0,
            "Settings",
        ),
    ]);
    let renamed = link_project_modules(vec![
        screen_module(
            "screens/main.akd",
            "main",
            "screen",
            Some("header"),
            1440.0,
            "Home",
        ),
        screen_module(
            "screens/settings.akd",
            "main",
            "screen",
            Some("header"),
            1280.0,
            "Settings",
        ),
    ]);
    let rename_diff = diff_documents(&base, &renamed);
    assert!(
        rename_diff.changes.is_empty(),
        "renaming one colliding file must emit zero changes: {:#?}",
        rename_diff.changes
    );

    // Colliding rename + edit in merge (both ours-renames and theirs-renames).
    let theirs_edited = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "main",
            "screen",
            Some("header"),
            1600.0,
            "Home Edited",
        ),
        screen_module(
            "screens/settings.akd",
            "main",
            "screen",
            Some("header"),
            1280.0,
            "Settings",
        ),
    ]);
    let merged_ours_rename =
        merge_scenes(&base, &renamed, &theirs_edited).expect("colliding rename+edit merges");
    assert!(
        merged_ours_rename.conflicts.is_empty(),
        "{:#?}",
        merged_ours_rename.conflicts
    );
    validate_document_invariants(&merged_ours_rename.document).expect("merged doc valid");
    let main_header_id = scoped_id("header", "screens/main.akd");
    assert!(
        (merged_ours_rename.document.nodes[&main_header_id].width - 1600.0).abs() < f32::EPSILON
    );
    assert_eq!(
        merged_ours_rename
            .document
            .provenance
            .as_ref()
            .expect("prov")
            .node_sources[&main_header_id]
            .file,
        "screens/main.akd"
    );

    let merged_theirs_rename =
        merge_scenes(&base, &theirs_edited, &renamed).expect("symmetric colliding rename merges");
    assert!(
        merged_theirs_rename.conflicts.is_empty(),
        "{:#?}",
        merged_theirs_rename.conflicts
    );
    validate_document_invariants(&merged_theirs_rename.document).expect("symmetric doc valid");
    assert!(
        (merged_theirs_rename.document.nodes[&main_header_id].width - 1600.0).abs() < f32::EPSILON
    );
    assert_eq!(
        merged_theirs_rename
            .document
            .provenance
            .as_ref()
            .expect("prov")
            .node_sources[&main_header_id]
            .file,
        "screens/main.akd"
    );

    // Colliding move: move `header` from home.akd into extra.akd while settings.akd keeps `header`.
    let base_mv = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "page-home",
            "home",
            Some("header"),
            1440.0,
            "Home",
        ),
        screen_module(
            "screens/settings.akd",
            "page-settings",
            "settings",
            Some("header"),
            1280.0,
            "Settings",
        ),
        screen_module("screens/extra.akd", "page-extra", "extra", None, 0.0, ""),
    ]);
    let ours_mv = link_project_modules(vec![
        screen_module("screens/home.akd", "page-home", "home", None, 0.0, ""),
        screen_module(
            "screens/settings.akd",
            "page-settings",
            "settings",
            Some("header"),
            1280.0,
            "Settings",
        ),
        screen_module(
            "screens/extra.akd",
            "page-extra",
            "extra",
            Some("header"),
            1440.0,
            "Home",
        ),
    ]);
    let theirs_mv_edit = link_project_modules(vec![
        screen_module(
            "screens/home.akd",
            "page-home",
            "home",
            Some("header"),
            1550.0,
            "Home Edited",
        ),
        screen_module(
            "screens/settings.akd",
            "page-settings",
            "settings",
            Some("header"),
            1280.0,
            "Settings",
        ),
        screen_module("screens/extra.akd", "page-extra", "extra", None, 0.0, ""),
    ]);

    let mv_diff = diff_documents(&base_mv, &ours_mv);
    assert_eq!(
        mv_diff.changes.len(),
        1,
        "moving one colliding node into a file that lacked it must be Reparented, not removed+added: {:#?}",
        mv_diff.changes
    );
    assert_eq!(mv_diff.changes[0].kind, DiffKind::Reparented);
    assert_eq!(mv_diff.changes[0].node_id, "screens/extra.akd#header");

    let merged_mv =
        merge_scenes(&base_mv, &ours_mv, &theirs_mv_edit).expect("colliding move+edit merges");
    assert!(merged_mv.conflicts.is_empty(), "{:#?}", merged_mv.conflicts);
    validate_document_invariants(&merged_mv.document).expect("colliding move merged doc valid");
    let extra_header_id = scoped_id("header", "screens/extra.akd");
    assert!((merged_mv.document.nodes[&extra_header_id].width - 1550.0).abs() < f32::EPSILON);
    assert_eq!(
        merged_mv.document.nodes[&extra_header_id].parent,
        Some(NodeId::new("extra"))
    );

    // Several unmatched on a side: {a.akd, b.akd, c.akd} -> {x.akd, y.akd, c.akd} => NO GUESS (removed + added).
    let base_multi = link_project_modules(vec![
        screen_module("screens/a.akd", "pa", "sa", Some("header"), 100.0, "A"),
        screen_module("screens/b.akd", "pb", "sb", Some("header"), 200.0, "B"),
        screen_module("screens/c.akd", "pc", "sc", Some("header"), 300.0, "C"),
    ]);
    let head_multi = link_project_modules(vec![
        screen_module("screens/x.akd", "px", "sx", Some("header"), 100.0, "A"),
        screen_module("screens/y.akd", "py", "sy", Some("header"), 200.0, "B"),
        screen_module("screens/c.akd", "pc", "sc", Some("header"), 300.0, "C"),
    ]);
    let multi_diff = diff_documents(&base_multi, &head_multi);
    assert!(
        multi_diff
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Removed && c.node_id == "screens/a.akd#header")
    );
    assert!(
        multi_diff
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Removed && c.node_id == "screens/b.akd#header")
    );
    assert!(
        multi_diff
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "screens/x.akd#header")
    );
    assert!(
        multi_diff
            .changes
            .iter()
            .any(|c| c.kind == DiffKind::Added && c.node_id == "screens/y.akd#header")
    );
    assert!(
        multi_diff
            .changes
            .iter()
            .all(|c| !c.node_id.contains("screens/c.akd")),
        "unchanged colliding file c.akd must have no changes: {:#?}",
        multi_diff.changes
    );
}

#[test]
fn one_sided_scoped_id_without_second_holder_matches_bare_node_and_refs() {
    let bare = link_single_file(screen_module(
        "screens/home.akd",
        "page-main",
        "screen-main",
        Some("header"),
        1440.0,
        "Hello",
    ));
    let mut scoped_only = bare.clone();
    scoped_only.provenance = None;
    let sc_header = scoped_id("header", "screens/home.akd");
    let mut header = scoped_only
        .nodes
        .remove(&NodeId::new("header"))
        .expect("header");
    header.id = sc_header.clone();
    scoped_only.nodes.insert(sc_header.clone(), header);
    scoped_only
        .nodes
        .get_mut(&NodeId::new("screen-main"))
        .expect("screen")
        .children = vec![sc_header.clone()];
    let title = scoped_only
        .nodes
        .get_mut(&NodeId::new("header-title"))
        .expect("title");
    title.parent = Some(sc_header.clone());
    title.text = Some(text("Hello", Some(sc_header.as_str())));
    let mut cc = scoped_only.code_connect.remove("header").expect("cc");
    cc.node_id = sc_header.0.clone();
    scoped_only.code_connect.insert(sc_header.0, cc);
    validate_document_invariants(&scoped_only).expect("scoped single-holder doc valid");

    // Also verify a single-holder scoped override target_path matches its bare counterpart.
    let mut bare_with_inst = bare.clone();
    let mut comp = make_node(
        "card",
        Some("card"),
        NodeKind::Component,
        "Card",
        Some("screen-main"),
        100.0,
        50.0,
    );
    comp.order_key = "a1".to_owned();
    let mut lbl = make_node(
        "lbl",
        Some("lbl"),
        NodeKind::Text,
        "Lbl",
        Some("card"),
        50.0,
        20.0,
    );
    lbl.order_key = "a0".to_owned();
    lbl.text = Some(text("A", None));
    comp.children.push(NodeId::new("lbl"));
    let mut inst = make_node(
        "inst",
        Some("inst"),
        NodeKind::Instance,
        "Inst",
        Some("screen-main"),
        100.0,
        50.0,
    );
    inst.order_key = "a2".to_owned();
    inst.component_id = Some(NodeId::new("card"));
    inst.instance_overrides = vec![InstanceOverride {
        target_path: "lbl".to_owned(),
        value: OverrideValue::Text("B".to_owned()),
    }];
    bare_with_inst
        .nodes
        .get_mut(&NodeId::new("screen-main"))
        .expect("screen")
        .children
        .extend([NodeId::new("card"), NodeId::new("inst")]);
    for node in [comp.clone(), lbl.clone(), inst.clone()] {
        bare_with_inst.nodes.insert(node.id.clone(), node);
    }

    let sc_lbl = scoped_id("lbl", "screens/home.akd");
    comp.children = vec![sc_lbl.clone()];
    lbl.id = sc_lbl.clone();
    inst.instance_overrides[0].target_path = sc_lbl.0.clone();
    scoped_only
        .nodes
        .get_mut(&NodeId::new("screen-main"))
        .expect("screen")
        .children
        .extend([NodeId::new("card"), NodeId::new("inst")]);
    for node in [comp, lbl, inst] {
        scoped_only.nodes.insert(node.id.clone(), node);
    }
    validate_document_invariants(&scoped_only).expect("scoped doc with override valid");

    let report = diff_documents(&scoped_only, &bare_with_inst);
    assert!(
        report.changes.is_empty(),
        "one-sided scoped id with no second holder must match bare node with zero changes: {:#?}",
        report.changes
    );
}
