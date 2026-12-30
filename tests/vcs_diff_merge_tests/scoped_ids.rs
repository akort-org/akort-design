use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, CodeConnectEntry, CodeConnectLabel, DiffKind, DocumentColorProfile,
    InstanceOverride, LinkTarget, ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue,
    PageMeta, Paint, PaintKind, ParseMode, ParsedModule, PreservedFigData, ProjectProvenance,
    PropertyValue, SourceId, SourceSpan, TextData, TextLink, TextStyle, UnknownPaintRaw, WireGuid,
    scoped_id,
};
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::traits::DesignParser;
use akort_design::vcs::{
    diff_document_subtrees, diff_documents, format_diff_ansi, format_diff_markdown, merge_scenes,
    validate_document_invariants,
};
use tempfile::TempDir;

use crate::common::make_node;

const HOME_FILE: &str = "screens/home.akd";
const SETTINGS_FILE: &str = "screens/settings.akd";

struct JsonCodec;

impl DesignParser for JsonCodec {
    fn parse(&self, source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
        serde_json::from_str(source).map_err(|err| DesignError::Codec(err.to_string()))
    }
}

fn pattern_paint(source_node_id: &str) -> Paint {
    Paint {
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw {
                metadata: Some(PropertyValue::Object(BTreeMap::from([(
                    "sourceNodeId".to_owned(),
                    PropertyValue::String(source_node_id.to_owned()),
                )]))),
                ..UnknownPaintRaw::default()
            },
        },
        ..Paint::default()
    }
}

fn text_with_link(content: &str, link_target: Option<&str>) -> TextData {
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

fn build_screen_module(
    rel_path: &str,
    screen_name: &str,
    title_text: &str,
    header_width: f32,
    override_text: &str,
    include_unique_footer: bool,
) -> ParsedModule {
    let mut screen = make_node(
        "screen",
        Some("screen"),
        NodeKind::Frame,
        screen_name,
        None,
        1440.0,
        900.0,
    );
    screen.is_artboard = true;
    screen.order_key = "a0".to_owned();
    screen.children = vec![
        NodeId::new("header"),
        NodeId::new("badge"),
        NodeId::new("card"),
        NodeId::new("card-inst"),
    ];
    if include_unique_footer {
        screen.children.push(NodeId::new("home-footer"));
    }

    let mut header = make_node(
        "header",
        Some("header"),
        NodeKind::Frame,
        "Header",
        Some("screen"),
        header_width,
        64.0,
    );
    header.order_key = "a0".to_owned();
    header.fills = vec![pattern_paint("badge")];
    header.children = vec![NodeId::new("title")];

    let mut title = make_node(
        "title",
        Some("title"),
        NodeKind::Text,
        "Title",
        Some("header"),
        200.0,
        24.0,
    );
    title.order_key = "a0".to_owned();
    title.text = Some(text_with_link(title_text, Some("header")));

    let mut badge = make_node(
        "badge",
        Some("badge"),
        NodeKind::Rectangle,
        "Badge",
        Some("screen"),
        24.0,
        24.0,
    );
    badge.order_key = "a1".to_owned();

    let mut card = make_node(
        "card",
        Some("card"),
        NodeKind::Component,
        "Card",
        Some("screen"),
        320.0,
        180.0,
    );
    card.order_key = "a2".to_owned();
    card.children = vec![NodeId::new("label")];

    let mut label = make_node(
        "label",
        Some("label"),
        NodeKind::Text,
        "Label",
        Some("card"),
        120.0,
        20.0,
    );
    label.order_key = "a0".to_owned();
    label.text = Some(text_with_link("Default", None));

    let mut card_inst = make_node(
        "card-inst",
        Some("card-inst"),
        NodeKind::Instance,
        "Card Instance",
        Some("screen"),
        320.0,
        180.0,
    );
    card_inst.order_key = "a3".to_owned();
    card_inst.component_id = Some(NodeId::new("card"));
    card_inst.instance_overrides = vec![InstanceOverride {
        target_path: "label".to_owned(),
        value: OverrideValue::Text(override_text.to_owned()),
    }];

    let mut nodes: BTreeMap<NodeId, NodeRecord> =
        [screen, header, title, badge, card, label, card_inst]
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect();
    if include_unique_footer {
        let mut footer = make_node(
            "home-footer",
            Some("home-footer"),
            NodeKind::Frame,
            "Home Footer",
            Some("screen"),
            1440.0,
            40.0,
        );
        footer.order_key = "a4".to_owned();
        nodes.insert(footer.id.clone(), footer);
    }

    let mut spans: BTreeMap<NodeId, SourceSpan> = nodes
        .keys()
        .enumerate()
        .map(|(idx, id)| {
            (
                id.clone(),
                SourceSpan {
                    file: rel_path.to_owned(),
                    start_byte: idx * 10,
                    end_byte: idx * 10 + 5,
                    line: (idx + 1) as u32,
                    col: 1,
                },
            )
        })
        .collect();
    spans.insert(NodeId::new("main"), SourceSpan::file_only(rel_path));

    let code_connect = BTreeMap::from([(
        "header".to_owned(),
        CodeConnectEntry {
            node_id: "header".to_owned(),
            source: format!("src/{rel_path}.rs"),
            component_name: format!("{screen_name}Header"),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::new(),
        },
    )]);

    ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: rel_path.to_owned(),
        document: AkDesignDocument {
            name: "Scoped Project".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            pages: vec![PageMeta {
                id: NodeId::new("main"),
                name: format!("{screen_name} Page"),
                root_children: vec![NodeId::new("screen")],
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

fn link_modules(modules: Vec<ParsedModule>) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    for module in &modules {
        let json = serde_json::to_vec(module).expect("serialize module");
        fs.write_atomic(&module.rel_path, &json)
            .expect("write module");
    }
    let page_list: Vec<String> = modules
        .iter()
        .map(|m| format!("{:?}", m.rel_path))
        .collect();
    let manifest = format!(
        "name = \"scoped-project\"\npages = [{}]\n",
        page_list.join(", ")
    );
    fs.write_atomic(MANIFEST_FILE, manifest.as_bytes())
        .expect("write manifest");

    let graph =
        load_project_graph(&fs, &JsonCodec, MANIFEST_FILE, ParseMode::Strict).expect("load graph");
    let linked = link_project(graph).expect("link project");
    validate_document_invariants(&linked.document).expect("linked doc must pass invariants");
    linked.document
}

fn link_two_screens(
    home_title: &str,
    home_width: f32,
    home_override: &str,
    settings_title: &str,
) -> AkDesignDocument {
    link_modules(vec![
        build_screen_module(
            HOME_FILE,
            "Home",
            home_title,
            home_width,
            home_override,
            true,
        ),
        build_screen_module(
            SETTINGS_FILE,
            "Settings",
            settings_title,
            1280.0,
            "Settings Card",
            false,
        ),
    ])
}

#[test]
fn diff_collision_introduced_and_removed_matches_home_unchanged_and_formats_addresses() {
    let base = link_modules(vec![build_screen_module(
        HOME_FILE,
        "Home",
        "Home Title",
        1440.0,
        "Home Card",
        true,
    )]);
    assert!(base.nodes.contains_key(&NodeId::new("header")));

    let head = link_two_screens("Home Title", 1440.0, "Home Card", "Settings Title");
    assert!(head.nodes.contains_key(&scoped_id("header", HOME_FILE)));
    assert!(head.nodes.contains_key(&scoped_id("header", SETTINGS_FILE)));

    let introduced = diff_documents(&base, &head);
    assert!(!introduced.changes.is_empty());
    assert!(
        introduced
            .changes
            .iter()
            .all(|c| !c.node_id.contains(HOME_FILE)),
        "home.akd must have zero false changes: {:#?}",
        introduced.changes
    );
    assert!(
        introduced.changes.iter().all(|c| !c.node_id.contains('@')),
        "diff output must show path#id addresses: {:#?}",
        introduced.changes
    );
    assert!(
        introduced
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Added && c.node_id == "screens/settings.akd#header" })
    );
    assert!(
        introduced.changes.iter().any(|c| {
            c.kind == DiffKind::Added && c.node_id == "page:screens/settings.akd#main"
        })
    );
    assert!(introduced.changes.iter().any(|c| {
        c.kind == DiffKind::CodeConnectChanged
            && c.node_id == "code_connect:screens/settings.akd#header"
    }));
    let ansi = format_diff_ansi(&introduced);
    let md = format_diff_markdown(&introduced);
    assert!(ansi.contains("screens/settings.akd#header") && !ansi.contains("@screens:"));
    assert!(md.contains("screens/settings.akd#header") && !md.contains("@screens:"));

    // Reverse: collision removed (settings.akd deleted, home.akd returns to bare ids).
    let removed = diff_documents(&head, &base);
    assert!(
        removed
            .changes
            .iter()
            .all(|c| !c.node_id.contains(HOME_FILE)),
        "home.akd must have zero false changes on removal: {:#?}",
        removed.changes
    );
    assert!(
        removed
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Removed && c.node_id == "screens/settings.akd#header" })
    );
    assert!(removed.changes.iter().all(|c| !c.node_id.contains('@')));

    // Subtree diff across bare -> scoped transition matches home's header with zero changes.
    let sub_noop = diff_document_subtrees(
        &base,
        &head,
        Some(&NodeId::new("header")),
        Some(&scoped_id("header", HOME_FILE)),
    );
    assert!(sub_noop.changes.is_empty(), "{:#?}", sub_noop.changes);
}

#[test]
fn merge_independent_edits_to_colliding_titles_in_different_files_succeeds() {
    let base = link_two_screens("Home Base", 1440.0, "Home Card", "Settings Base");
    let ours = link_two_screens("Home Ours", 1440.0, "Home Card", "Settings Base");
    let theirs = link_two_screens("Home Base", 1440.0, "Home Card", "Settings Theirs");

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge must succeed");
    assert!(merged.conflicts.is_empty(), "{:#?}", merged.conflicts);
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let home_title = &merged.document.nodes[&scoped_id("title", HOME_FILE)];
    let settings_title = &merged.document.nodes[&scoped_id("title", SETTINGS_FILE)];
    assert_eq!(
        home_title.text.as_ref().map(|t| t.content.as_str()),
        Some("Home Ours")
    );
    assert_eq!(
        settings_title.text.as_ref().map(|t| t.content.as_str()),
        Some("Settings Theirs")
    );
}

#[test]
fn merge_ours_introduces_collision_while_theirs_edits_home_header_and_override() {
    let base = link_modules(vec![build_screen_module(
        HOME_FILE,
        "Home",
        "Home Base",
        1440.0,
        "Card Base",
        true,
    )]);
    let ours = link_two_screens("Home Base", 1440.0, "Card Base", "Settings New");
    let theirs = link_modules(vec![build_screen_module(
        HOME_FILE,
        "Home",
        "Home Base",
        1600.0,
        "Card Updated",
        true,
    )]);

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge must succeed");
    assert!(merged.conflicts.is_empty(), "{:#?}", merged.conflicts);
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let home_header_id = scoped_id("header", HOME_FILE);
    let settings_header_id = scoped_id("header", SETTINGS_FILE);
    assert!((merged.document.nodes[&home_header_id].width - 1600.0).abs() < f32::EPSILON);
    assert!(merged.document.nodes.contains_key(&settings_header_id));

    let home_inst = &merged.document.nodes[&scoped_id("card-inst", HOME_FILE)];
    assert_eq!(
        home_inst.component_id.as_ref(),
        Some(&scoped_id("card", HOME_FILE))
    );
    assert_eq!(home_inst.instance_overrides.len(), 1);
    assert_eq!(
        home_inst.instance_overrides[0].target_path,
        scoped_id("label", HOME_FILE).as_str()
    );
    assert_eq!(
        home_inst.instance_overrides[0].value,
        OverrideValue::Text("Card Updated".to_owned())
    );
    let home_title = &merged.document.nodes[&scoped_id("title", HOME_FILE)];
    assert_eq!(
        home_title.link_nodes().next().map(|id| id.as_str()),
        Some(home_header_id.as_str())
    );
    assert!(
        merged
            .document
            .code_connect
            .contains_key(home_header_id.as_str())
    );
    assert!(
        merged
            .document
            .code_connect
            .contains_key(settings_header_id.as_str())
    );

    // Symmetric check: theirs introduces settings.akd while ours edits home's header.
    let symmetric = merge_scenes(&base, &theirs, &ours).expect("symmetric merge succeeds");
    assert!(symmetric.conflicts.is_empty());
    validate_document_invariants(&symmetric.document).expect("symmetric merged doc valid");
    assert!((symmetric.document.nodes[&home_header_id].width - 1600.0).abs() < f32::EPSILON);
    assert!(symmetric.document.nodes.contains_key(&settings_header_id));

    // Reverse check: base has both files, ours deletes settings.akd (unscoping home), theirs edits home.
    let theirs_edited = link_two_screens("Home Base", 1700.0, "Card Base", "Settings New");
    let unscoped = merge_scenes(&ours, &base, &theirs_edited).expect("reverse merge succeeds");
    assert!(unscoped.conflicts.is_empty());
    validate_document_invariants(&unscoped.document).expect("reverse merged doc valid");
    assert!(!unscoped.document.nodes.contains_key(&settings_header_id));
    assert!((unscoped.document.nodes[&NodeId::new("header")].width - 1700.0).abs() < f32::EPSILON);
}

#[test]
fn merge_conflicting_edits_to_same_id_in_same_file_reports_right_file_address() {
    let base = link_two_screens("Home Base", 1440.0, "Home Card", "Settings Base");
    let ours = link_two_screens("Home Ours", 1440.0, "Home Card", "Settings Base");
    let theirs = link_two_screens("Home Theirs", 1440.0, "Home Card", "Settings Base");

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge with conflict returns result");
    validate_document_invariants(&merged.document).expect("merged doc valid");
    assert_eq!(merged.conflicts.len(), 1);
    assert_eq!(merged.conflicts[0].node_id, "screens/home.akd#title");
    assert_eq!(merged.conflicts[0].property, "text");
}

#[test]
fn fig_imported_documents_without_provenance_diff_merge_and_validate() {
    let mut base = link_two_screens("Home Base", 1440.0, "Home Card", "Settings Base");
    base.provenance = None;
    validate_document_invariants(&base).expect(".fig doc without provenance must validate");

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&scoped_id("header", HOME_FILE))
        .expect("home")
        .width = 1500.0;
    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&scoped_id("header", SETTINGS_FILE))
        .expect("settings")
        .height = 96.0;

    let diff = diff_documents(&base, &ours);
    assert_eq!(diff.changes.len(), 1);
    assert_eq!(diff.changes[0].node_id, "screens/home.akd#header");
    assert_eq!(diff.changes[0].property.as_deref(), Some("width"));

    let merged = merge_scenes(&base, &ours, &theirs).expect(".fig docs must merge cleanly");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged .fig doc valid");
    assert!(
        (merged.document.nodes[&scoped_id("header", HOME_FILE)].width - 1500.0).abs()
            < f32::EPSILON
    );
    assert!(
        (merged.document.nodes[&scoped_id("header", SETTINGS_FILE)].height - 96.0).abs()
            < f32::EPSILON
    );

    // Diff .fig (no provenance, 2 files) against unscoped .akd (with provenance, home only).
    let akd_home = link_modules(vec![build_screen_module(
        HOME_FILE,
        "Home",
        "Home Base",
        1440.0,
        "Home Card",
        true,
    )]);
    let cross_diff = diff_documents(&base, &akd_home);
    assert!(
        cross_diff
            .changes
            .iter()
            .all(|c| !c.node_id.contains(HOME_FILE))
    );
    assert!(
        cross_diff
            .changes
            .iter()
            .any(|c| { c.kind == DiffKind::Removed && c.node_id == "screens/settings.akd#header" })
    );
}

#[test]
fn invariants_allow_cross_file_duplicates_and_reject_same_file_or_unknown_file_duplicates() {
    let make_doc = |nodes: Vec<NodeRecord>, pages: Vec<PageMeta>, sources: Vec<(&str, &str)>| {
        let provenance = (!sources.is_empty()).then(|| ProjectProvenance {
            node_sources: sources
                .into_iter()
                .map(|(id, file)| (NodeId::new(id), SourceSpan::file_only(file)))
                .collect(),
            ..ProjectProvenance::default()
        });
        AkDesignDocument {
            name: "Inv".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            pages,
            nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
            provenance,
            ..AkDesignDocument::default()
        }
    };

    let n1 = make_node("a", Some("dup"), NodeKind::Frame, "A", None, 10.0, 10.0);
    let n2 = make_node("b", Some("dup"), NodeKind::Frame, "B", None, 10.0, 10.0);
    let page_ab = || {
        vec![PageMeta {
            id: NodeId::new("p1"),
            name: "P1".to_owned(),
            root_children: vec![NodeId::new("a"), NodeId::new("b")],
            ..PageMeta::default()
        }]
    };

    let same_file = make_doc(
        vec![n1.clone(), n2.clone()],
        page_ab(),
        vec![("a", HOME_FILE), ("b", HOME_FILE)],
    );
    assert!(matches!(
        validate_document_invariants(&same_file),
        Err(DesignError::Validation(msg)) if msg.contains(HOME_FILE)
    ));

    let one_unknown = make_doc(
        vec![n1.clone(), n2.clone()],
        page_ab(),
        vec![("a", HOME_FILE)],
    );
    assert!(matches!(
        validate_document_invariants(&one_unknown),
        Err(DesignError::Validation(_))
    ));

    let diff_files = make_doc(
        vec![n1, n2],
        page_ab(),
        vec![("a", HOME_FILE), ("b", SETTINGS_FILE)],
    );
    validate_document_invariants(&diff_files).expect("different files with same SourceId allowed");

    let page_pair = |p1: NodeId, p2: NodeId| {
        vec![
            PageMeta {
                id: p1,
                name: "M1".to_owned(),
                ..PageMeta::default()
            },
            PageMeta {
                id: p2,
                name: "M2".to_owned(),
                ..PageMeta::default()
            },
        ]
    };
    let same_file_pages = make_doc(
        vec![],
        page_pair(NodeId::new("main"), scoped_id("main", HOME_FILE)),
        vec![("main", HOME_FILE)],
    );
    assert!(matches!(
        validate_document_invariants(&same_file_pages),
        Err(DesignError::Validation(msg)) if msg.contains(HOME_FILE)
    ));

    let unknown_file_pages = make_doc(
        vec![],
        page_pair(NodeId::new("main"), scoped_id("main", SETTINGS_FILE)),
        vec![],
    );
    assert!(matches!(
        validate_document_invariants(&unknown_file_pages),
        Err(DesignError::Validation(_))
    ));

    let diff_file_pages = make_doc(
        vec![],
        page_pair(
            scoped_id("main", HOME_FILE),
            scoped_id("main", SETTINGS_FILE),
        ),
        vec![],
    );
    validate_document_invariants(&diff_file_pages).expect("different files with same page allowed");
}

#[test]
fn merge_preserves_bare_sidecar_id_when_other_file_introduces_collision() {
    let mut base = link_modules(vec![build_screen_module(
        HOME_FILE,
        "Home",
        "Home Base",
        1440.0,
        "Home Card",
        false,
    )]);
    let header_guid = WireGuid::new(1, 10);
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(header_guid);
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 20,
            color_profile: DocumentColorProfile::Srgb,
            source_to_wire: BTreeMap::from([(NodeId::new("header"), header_guid)]),
            baseline_node_digests: BTreeMap::from([(
                NodeId::new("header"),
                "digest-home-header".to_owned(),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    let settings_header_id = scoped_id("header", SETTINGS_FILE);
    let mut settings_header = make_node(
        settings_header_id.as_str(),
        Some("header"),
        NodeKind::Frame,
        "Settings Header",
        None,
        1280.0,
        64.0,
    );
    settings_header.order_key = "a1".to_owned();
    ours.pages[0].root_children.push(settings_header_id.clone());
    ours.nodes
        .insert(settings_header_id.clone(), settings_header);
    ours.provenance.as_mut().expect("prov").node_sources.insert(
        settings_header_id.clone(),
        SourceSpan::file_only(SETTINGS_FILE),
    );
    validate_document_invariants(&ours).expect("ours with preserved bare + scoped must validate");

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1520.0;

    let merged = merge_scenes(&base, &ours, &theirs).expect("preserved bare merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged preserved doc valid");
    assert!((merged.document.nodes[&NodeId::new("header")].width - 1520.0).abs() < f32::EPSILON);
    assert!(merged.document.nodes.contains_key(&settings_header_id));
    let preserved = merged.document.preserved.as_ref().expect("preserved");
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("header")),
        Some(&header_guid)
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("header"))
            .map(String::as_str),
        Some("digest-home-header")
    );
}

#[test]
fn non_colliding_multi_file_project_keeps_unchanged_source_diff_output() {
    let make_single = |file: &str, page_id: &str, node_id: &str, width: f32| {
        let mut node = make_node(
            node_id,
            Some(node_id),
            NodeKind::Frame,
            node_id,
            None,
            width,
            64.0,
        );
        node.is_artboard = true;
        ParsedModule {
            kind: ModuleKind::Screen,
            rel_path: file.to_owned(),
            document: AkDesignDocument {
                name: "Unique".to_owned(),
                version: 1,
                color_profile: DocumentColorProfile::Srgb,
                pages: vec![PageMeta {
                    id: NodeId::new(page_id),
                    name: page_id.to_owned(),
                    root_children: vec![NodeId::new(node_id)],
                    ..PageMeta::default()
                }],
                nodes: BTreeMap::from([(NodeId::new(node_id), node)]),
                ..AkDesignDocument::default()
            },
            spans: BTreeMap::from([
                (NodeId::new(node_id), SourceSpan::file_only(file)),
                (NodeId::new(page_id), SourceSpan::file_only(file)),
            ]),
            ..ParsedModule::default()
        }
    };

    let base = link_modules(vec![
        make_single(HOME_FILE, "page-home", "home-header", 1440.0),
        make_single(SETTINGS_FILE, "page-settings", "settings-header", 1280.0),
    ]);
    let head = link_modules(vec![
        make_single(HOME_FILE, "page-home", "home-header", 1360.0),
        make_single(SETTINGS_FILE, "page-settings", "settings-header", 1280.0),
    ]);

    let report = diff_documents(&base, &head);
    assert_eq!(report.changes.len(), 1);
    assert_eq!(report.changes[0].node_id, "source:home-header");
    assert_eq!(report.changes[0].property.as_deref(), Some("width"));
    assert_eq!(
        base.nodes[&NodeId::new("home-header")].source_id,
        Some(SourceId::new("home-header").expect("valid"))
    );
}

#[test]
fn merge_both_sides_add_same_local_id_in_different_files_without_conflict() {
    let empty_screen = |file: &str, page_id: &str| ParsedModule {
        kind: ModuleKind::Screen,
        rel_path: file.to_owned(),
        document: AkDesignDocument {
            name: "TwoAdd".to_owned(),
            version: 1,
            color_profile: DocumentColorProfile::Srgb,
            pages: vec![PageMeta {
                id: NodeId::new(page_id),
                name: page_id.to_owned(),
                ..PageMeta::default()
            }],
            ..AkDesignDocument::default()
        },
        spans: BTreeMap::from([(NodeId::new(page_id), SourceSpan::file_only(file))]),
        ..ParsedModule::default()
    };
    let with_header = |file: &str, page_id: &str, width: f32| {
        let mut m = empty_screen(file, page_id);
        let mut header = make_node(
            "header",
            Some("header"),
            NodeKind::Frame,
            "Header",
            None,
            width,
            64.0,
        );
        header.is_artboard = true;
        header.order_key = "a0".to_owned();
        m.document.pages[0]
            .root_children
            .push(NodeId::new("header"));
        m.document.nodes.insert(header.id.clone(), header);
        m.spans
            .insert(NodeId::new("header"), SourceSpan::file_only(file));
        m
    };

    let base = link_modules(vec![
        empty_screen(HOME_FILE, "page-home"),
        empty_screen(SETTINGS_FILE, "page-settings"),
    ]);
    let ours = link_modules(vec![
        with_header(HOME_FILE, "page-home", 1440.0),
        empty_screen(SETTINGS_FILE, "page-settings"),
    ]);
    let theirs = link_modules(vec![
        empty_screen(HOME_FILE, "page-home"),
        with_header(SETTINGS_FILE, "page-settings", 1280.0),
    ]);
    assert!(ours.nodes.contains_key(&NodeId::new("header")));
    assert!(theirs.nodes.contains_key(&NodeId::new("header")));

    let merged =
        merge_scenes(&base, &ours, &theirs).expect("disjoint file additions merge cleanly");
    assert!(merged.conflicts.is_empty(), "{:#?}", merged.conflicts);
    validate_document_invariants(&merged.document).expect("merged doc valid");
    assert!(
        (merged.document.nodes[&scoped_id("header", HOME_FILE)].width - 1440.0).abs()
            < f32::EPSILON
    );
    assert!(
        (merged.document.nodes[&scoped_id("header", SETTINGS_FILE)].width - 1280.0).abs()
            < f32::EPSILON
    );
}
