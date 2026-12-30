//! A component inside another layer gets a file of its own and still comes back where it was.

use std::collections::BTreeMap;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, NodeId, NodeKind, NodeRecord, PageMeta, ParseMode, Transform2D,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::split_io::split_import;
use tempfile::TempDir;

use crate::common::make_node;

/// A `kind` with three children, the middle one a component that a screen elsewhere uses.
fn doc(kind: NodeKind, is_artboard: bool) -> AkDesignDocument {
    let mut nodes: Vec<NodeRecord> = Vec::new();
    let mut add = |id: &str, kind, parent: Option<&str>, x: f32| {
        let mut node = make_node(id, id, kind, id);
        node.parent = parent.map(NodeId::new);
        node.transform = Transform2D {
            m02: x,
            m12: 2.0 * x,
            ..Transform2D::identity()
        };
        (node.width, node.height) = (10.0, 20.0);
        nodes.push(node);
    };
    add("holder", kind, None, 0.0);
    add("holder.a", NodeKind::Rectangle, Some("holder"), 5.0);
    add("holder.card", NodeKind::Component, Some("holder"), 30.0);
    add("holder.z", NodeKind::Rectangle, Some("holder"), 60.0);
    add("home", NodeKind::Frame, None, 0.0);
    add("home.use", NodeKind::Instance, Some("home"), 7.0);
    add("holder.use", NodeKind::Instance, None, 90.0);
    let mut doc = AkDesignDocument {
        name: "Nested".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    for mut node in nodes {
        match node.id.as_str() {
            "holder" => {
                node.is_artboard = is_artboard;
                node.children = ["holder.a", "holder.card", "holder.z"]
                    .map(NodeId::new)
                    .into();
            }
            "home" => {
                node.is_artboard = true;
                node.children = vec![NodeId::new("home.use")];
            }
            "home.use" => node.component_id = Some(NodeId::new("holder.card")),
            "holder.use" => node.component_id = Some(NodeId::new("holder")),
            "holder.card" => (node.opacity, node.layout_grow) = (0.5, 1.0),
            _ => {}
        }
        // Only a component can have an instance.
        if node.id.as_str() != "holder.use" || kind == NodeKind::Component {
            doc.nodes.insert(node.id.clone(), node);
        }
    }
    let roots = ["holder", "home", "holder.use"].map(NodeId::new);
    doc.pages = vec![PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        background: None,
        background_token: None,
        root_children: roots
            .into_iter()
            .filter(|id| doc.nodes.contains_key(id))
            .collect(),
    }];
    doc
}

fn project(doc: &AkDesignDocument) -> TempDir {
    let plan = split_import(doc, &AssetStore::new(), &AkDesignFormatter::new()).expect("split");
    let dir = TempDir::new().expect("temp dir");
    for write in &plan.writes {
        let full = dir.path().join(&write.rel_path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(&full, &write.contents).expect("write");
    }
    dir
}

fn link(dir: &TempDir) -> AkDesignDocument {
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let graph = load_project_graph(
        &fs as &dyn WorkspaceFs,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    );
    link_project(graph.expect("load")).expect("link").document
}

/// What the place of a node is made of.
fn tree(doc: &AkDesignDocument) -> BTreeMap<String, String> {
    let place = |node: &NodeRecord| {
        let at = (node.transform.m02, node.transform.m12);
        let look = (node.opacity, node.layout_grow, node.kind);
        format!("{:?} {:?} {at:?} {look:?}", node.parent, node.children)
    };
    let nodes = doc.nodes.values();
    nodes
        .map(|node| (node.id.to_string(), place(node)))
        .collect()
}

fn holders() -> [(NodeKind, bool); 4] {
    [
        (NodeKind::Section, false),
        (NodeKind::Frame, false),
        (NodeKind::Frame, true),
        (NodeKind::Component, false),
    ]
}

#[test]
fn a_nested_component_comes_back_in_its_place() {
    for (kind, is_artboard) in holders() {
        let source = doc(kind, is_artboard);
        let dir = project(&source);
        // A component inside a component stays in its file.
        let own_file = dir.path().join("components/holder-card.akd").exists();
        assert_eq!(own_file, kind != NodeKind::Component, "{kind:?}");
        let linked = link(&dir);
        assert_eq!(tree(&linked), tree(&source), "{kind:?} {is_artboard}");
        assert_eq!(linked.pages[0].root_children, source.pages[0].root_children);
    }
}

#[test]
fn an_edited_stand_in_stays_an_instance() {
    let dir = project(&doc(NodeKind::Frame, true));
    let path = dir.path().join("screens/holder.akd");
    let body = std::fs::read_to_string(&path).expect("read");
    let is_stand_in = |line: &&str| line.contains("component=");
    let line = body.lines().find(is_stand_in).expect("stand-in");
    let edited = body.replace(line, &line.replace("w=10", "w=99"));
    assert_ne!(edited, body, "{line}");
    std::fs::write(&path, edited).expect("write");
    let linked = link(&dir);
    let holder = &linked.nodes[&NodeId::new("holder")];
    let stand_in = &linked.nodes[&holder.children[1]];
    assert_eq!((stand_in.kind, stand_in.width), (NodeKind::Instance, 99.0));
    assert_eq!(linked.nodes[&NodeId::new("holder.card")].parent, None);
}

#[test]
fn a_component_that_was_taken_away_is_not_missed() {
    let dir = project(&doc(NodeKind::Section, false));
    for file in ["components/holder-card.akd", "screens/home.akd"] {
        std::fs::remove_file(dir.path().join(file)).expect("remove");
    }
    let page = dir.path().join("pages/page.akd");
    let body = std::fs::read_to_string(&page).expect("read");
    let kept = body.lines().filter(|line| !line.contains("use \""));
    std::fs::write(&page, kept.collect::<Vec<_>>().join("\n")).expect("write");
    let holder = link(&dir).nodes[&NodeId::new("holder")].children.clone();
    assert_eq!(holder, ["holder.a", "holder.z"].map(NodeId::new));
}
