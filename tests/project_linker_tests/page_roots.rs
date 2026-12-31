//! Which layers of the files that a page imports lie on the page.

use akort_design::fs::{JailedFs, WorkspaceFs as _};
use akort_design::ir::{AkDesignDocument, NodeId, PageMeta, ParseMode, PreservedFigData};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{
    MANIFEST_FILE, PRESERVATION_SIDECAR_PATH, link_project, load_project_graph,
};
use tempfile::TempDir;

const PAGE: &str = "pages/main.akd";
const BUTTON: &str = "component \"Button\" id=\"button\" x=-200 w=100 h=40 fill=#ff0000\n";
const BADGE: &str = "component \"Badge\" id=\"badge\" w=20 h=20 fill=#00ff00\n";
const CARD: &str = "use \"components/button.akd\" as btn\ncomponent \"Card\" id=\"card\" w=120 h=60 {\n  instance \"In\" id=\"in\" component=\"btn.button\"\n}\n";
const SETTINGS: &str = "use \"components/card.akd\" as card\nartboard \"Settings\" id=\"settings\" x=400 w=300 h=200 {\n  instance \"C\" id=\"c\" component=\"card.card\"\n}\n";

/// A page that has an instance of `button` and none of `badge`.
fn page(uses: &str, button: &str) -> String {
    format!(
        "{uses}page \"Main\" id=\"main\" {{\n  artboard \"Home\" id=\"home\" w=300 h=200 {{\n    instance \"B\" id=\"b\" component=\"{button}.button\"\n  }}\n}}\n"
    )
}

const ALL_USES: &str = "use \"components/badge.akd\" as badge\nuse \"components/button.akd\" as btn\nuse \"screens/settings.akd\" as settings\n";

fn link(manifest: &str, page: &str, entry: &str, is_preserved: bool) -> AkDesignDocument {
    let files = [
        (MANIFEST_FILE, manifest),
        ("components/button.akd", BUTTON),
        ("components/badge.akd", BADGE),
        ("components/card.akd", CARD),
        ("screens/settings.akd", SETTINGS),
        (PAGE, page),
    ];
    link_files(&files, entry, is_preserved)
}

fn link_files(files: &[(&str, &str)], entry: &str, is_preserved: bool) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    for (path, body) in files.iter().copied() {
        fs.write_atomic(path, body.as_bytes()).expect("write");
    }
    if is_preserved {
        let envelope = serde_json::to_vec(&PreservedFigData::default()).expect("envelope");
        fs.write_atomic(PRESERVATION_SIDECAR_PATH, &envelope)
            .expect("write envelope");
    }
    let graph = load_project_graph(&fs, &AkDesignParser::new(), entry, ParseMode::Strict);
    link_project(graph.expect("load")).expect("link").document
}

fn roots(doc: &AkDesignDocument) -> Vec<&str> {
    assert_eq!(doc.pages.len(), 1);
    let roots = doc.pages[0].root_children.iter();
    roots.map(NodeId::as_str).collect()
}

const PLAIN: &str = "name = \"app\"\n";

#[test]
fn a_plain_use_places_screens_but_no_masters() {
    for entry in [PAGE, MANIFEST_FILE] {
        let doc = link(PLAIN, &page(ALL_USES, "btn"), entry, false);
        assert_eq!(roots(&doc), ["home", "settings"], "{entry}");
        for master in ["button", "badge", "card"] {
            let node = &doc.nodes[&NodeId::new(master)];
            assert_eq!(node.parent, None, "{entry}: {master}");
        }
    }
}

#[test]
fn the_manifest_places_the_masters_that_it_lists_in_its_order() {
    for key in [PAGE, "main", "Main"] {
        let manifest =
            format!("{PLAIN}[page_root_order]\n\"{key}\" = [\"button\", \"settings\", \"home\"]\n");
        for entry in [PAGE, MANIFEST_FILE] {
            let doc = link(&manifest, &page(ALL_USES, "btn"), entry, false);
            let found = roots(&doc);
            assert_eq!(found, ["button", "settings", "home"], "{key} {entry}");
        }
    }
}

#[test]
fn a_list_for_another_page_places_nothing_here() {
    let manifest = format!("{PLAIN}[page_root_order]\n\"pages/other.akd\" = [\"button\"]\n");
    for is_preserved in [false, true] {
        let doc = link(&manifest, &page(ALL_USES, "btn"), PAGE, is_preserved);
        assert_eq!(roots(&doc), ["home", "settings"], "{is_preserved}");
    }
}

/// v1.5.0 and older left the list out of the manifest when a sync did not need it for the order.
#[test]
fn aliases_place_masters_in_a_synced_project_without_a_list() {
    let doc = link(PLAIN, &page(ALL_USES, "btn"), PAGE, true);
    assert_eq!(roots(&doc), ["home", "badge", "settings", "button"]);
    let uses = ALL_USES.replace("as btn", "as ref_button");
    let doc = link(PLAIN, &page(&uses, "ref_button"), PAGE, true);
    assert_eq!(roots(&doc), ["home", "badge", "settings"]);
}

/// Two pages that both import `badge`; `uses` tells which of them have an instance of it.
fn two_pages(uses: [bool; 2], is_preserved: bool) -> Vec<Vec<String>> {
    let body = |id: &str, has_instance: bool| {
        let instance = if has_instance {
            format!("  instance \"I\" id=\"{id}-i\" component=\"badge.badge\"\n")
        } else {
            String::new()
        };
        format!(
            "use \"components/badge.akd\" as badge\npage \"{id}\" id=\"{id}\" {{\n  rect \"R\" id=\"{id}-r\" w=5 h=5\n{instance}}}\n"
        )
    };
    let [first, second] = [body("a", uses[0]), body("b", uses[1])];
    let files = [
        (
            MANIFEST_FILE,
            "name = \"app\"\npages = [\"pages/a.akd\", \"pages/b.akd\"]\n",
        ),
        ("components/badge.akd", BADGE),
        ("pages/a.akd", &first),
        ("pages/b.akd", &second),
    ];
    let doc = link_files(&files, MANIFEST_FILE, is_preserved);
    let roots = |page: &PageMeta| page.root_children.iter().map(NodeId::to_string).collect();
    doc.pages.iter().map(roots).collect()
}

#[test]
fn by_alias_a_page_without_an_instance_takes_the_master_first() {
    assert_eq!(
        two_pages([true, false], true),
        [vec!["a-r", "a-i"], vec!["b-r", "badge"]]
    );
    assert_eq!(
        two_pages([true, true], true),
        [vec!["a-r", "a-i", "badge"], vec!["b-r", "b-i"]]
    );
    assert_eq!(
        two_pages([true, false], false),
        [vec!["a-r", "a-i"], vec!["b-r"]]
    );
}

#[test]
fn the_manifest_orders_a_page_in_a_screen_file() {
    let manifest = "name = \"app\"\n[rules]\nmax_artboards_per_screen = 2\n[page_root_order]\nscreen = [\"b\", \"a\"]\n";
    let screen = "page \"Screen\" id=\"screen\" {\n  artboard \"A\" id=\"a\" w=10 h=10\n  artboard \"B\" id=\"b\" w=10 h=10\n}\n";
    let files = [(MANIFEST_FILE, manifest), ("screens/two.akd", screen)];
    for entry in ["screens/two.akd", MANIFEST_FILE] {
        assert_eq!(roots(&link_files(&files, entry, false)), ["b", "a"]);
    }
}
