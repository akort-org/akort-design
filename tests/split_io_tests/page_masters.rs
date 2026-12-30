//! Masters with files of their own stay on the pages where the `.fig` has them.

use std::collections::BTreeMap;
use std::path::Path;

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, NodeId, NodeKind, PageMeta, ParseMode, PreservedFigData,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph, parse_manifest_toml};
use akort_design::split_io::split_import;
use tempfile::TempDir;

use crate::common::make_node;

fn page(id: &str, roots: &[&str]) -> PageMeta {
    PageMeta {
        id: NodeId::new(id),
        name: id.to_owned(),
        background: None,
        background_token: None,
        root_children: roots.iter().copied().map(NodeId::new).collect(),
    }
}

/// `library` has a single root, a master; `app` has one between a screen and a layer, and an instance of the other.
fn doc() -> AkDesignDocument {
    let mut doc = AkDesignDocument {
        name: "Masters".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    let nodes = [
        ("home", NodeKind::Frame),
        ("chip", NodeKind::Component),
        ("note", NodeKind::Rectangle),
        ("use", NodeKind::Instance),
        ("button", NodeKind::Component),
    ];
    for (id, kind) in nodes {
        let mut node = make_node(id, id, kind, id);
        (node.width, node.height) = (10.0, 20.0);
        node.is_artboard = id == "home";
        node.component_id = (id == "use").then(|| NodeId::new("button"));
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages = vec![
        page("library", &["button"]),
        page("app", &["home", "chip", "note", "use"]),
    ];
    doc.preserved = Some(PreservedFigData::default().into());
    doc
}

fn split(doc: &AkDesignDocument) -> TempDir {
    let plan = split_import(doc, &AssetStore::new(), &AkDesignFormatter::new()).expect("split");
    let dir = TempDir::new().expect("temp dir");
    for write in &plan.writes {
        let full = dir.path().join(&write.rel_path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(&full, &write.contents).expect("write");
    }
    dir
}

fn roots(root: &Path, entry: &str) -> BTreeMap<String, Vec<String>> {
    let fs = JailedFs::new(root).expect("jailed fs");
    let fs: &dyn WorkspaceFs = &fs;
    let graph = load_project_graph(fs, &AkDesignParser::new(), entry, ParseMode::Strict);
    let doc = link_project(graph.expect("load")).expect("link").document;
    let of = |page: &PageMeta| page.root_children.iter().map(NodeId::to_string).collect();
    let pages = doc.pages.iter();
    pages.map(|page| (page.name.clone(), of(page))).collect()
}

#[test]
fn a_split_import_keeps_masters_on_their_pages() {
    let source = doc();
    let dir = split(&source);
    assert!(dir.path().join("components/button.akd").exists());
    let manifest = std::fs::read_to_string(dir.path().join("akdesign.toml")).expect("manifest");
    let listed = parse_manifest_toml(&manifest).expect("parse").manifest;
    assert_eq!(listed.page_root_order["pages/library.akd"], ["button"]);

    let library = ("library".to_owned(), vec!["button".to_owned()]);
    let app = ["home", "chip", "note", "use"].map(str::to_owned).to_vec();
    let app = ("app".to_owned(), app);
    let both = BTreeMap::from([library.clone(), app.clone()]);
    assert_eq!(roots(dir.path(), "akdesign.toml"), both);
    let alone = roots(dir.path(), "pages/library.akd");
    assert_eq!(alone, BTreeMap::from([library]));
    let alone = roots(dir.path(), "pages/app.akd");
    assert_eq!(alone, BTreeMap::from([app]));
}

#[test]
fn a_new_page_in_an_imported_project_shows_no_master() {
    let dir = split(&doc());
    let body = "use \"components/button.akd\" as btn\npage \"New\" id=\"new\" {\n  artboard \"N\" id=\"n\" w=30 h=30 {\n    instance \"B\" id=\"nb\" component=\"btn.button\"\n  }\n}\n";
    std::fs::write(dir.path().join("pages/new.akd"), body).expect("write");
    let found = roots(dir.path(), "pages/new.akd");
    assert_eq!(found["New"], ["n"]);
    assert_eq!(roots(dir.path(), "akdesign.toml")["library"], ["button"]);
}
