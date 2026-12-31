//! A page draws its own layers and imported screens, not the masters that it imports.

use std::fs;
use std::path::Path;

use akort_design::ir::{AkDesignDocument, NodeId, NodeKind};
use akort_design::kiwi::convert::import_fig;
use base64::Engine as _;
use image::RgbaImage;
use serde_json::json;
use tempfile::TempDir;

use crate::{McpClient, run_akort_ok, write_file};

const PAGE: &str = "pages/main.akd";
const RED: [u8; 4] = [255, 0, 0, 255];
const WHITE: [u8; 4] = [255; 4];
/// Where the master would lie, and where its instance does.
const MASTER_AT: (u32, u32) = (50, 20);
const INSTANCE_AT: (u32, u32) = (200, 140);

const INSTANCE: &str =
    "    instance \"B\" id=\"b\" component=\"btn.button\" x=150 y=120 w=100 h=40\n";
const USE_BUTTON: &str = "use \"components/button.akd\" as btn\n";
const USE_SCREEN: &str = "use \"screens/side.akd\" as side\n";
const USE_CARD: &str = "use \"components/card.akd\" as card\n";
const CARD: &str = "use \"components/button.akd\" as btn\ncomponent \"Card\" id=\"card\" x=0 y=0 w=100 h=40 {\n  instance \"In\" id=\"in\" component=\"btn.button\" x=0 y=0 w=100 h=40\n}\n";
const SIDE: &str = "use \"components/button.akd\" as btn\nartboard \"Side\" id=\"side\" x=300 y=0 w=100 h=200 fill=#ffffff {\n  instance \"S\" id=\"s\" component=\"btn.button\" x=0 y=100 w=100 h=40\n}\n";

fn page(uses: &str, body: &str) -> String {
    format!(
        "{uses}page \"Main\" id=\"main\" {{\n  artboard \"Home\" id=\"home\" x=0 y=0 w=300 h=200 fill=#ffffff {{\n{body}  }}\n}}\n"
    )
}

fn project(master_x: i32, page: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let button = format!(
        "component \"Button\" id=\"button\" x={master_x} y=0 w=100 h=40 fill=#ff0000 {{\n  rect \"Mark\" id=\"mark\" x=4 y=4 w=4 h=4 fill=#00ff00\n}}\n"
    );
    for (path, body) in [
        ("akdesign.toml", "name = \"app\"\n"),
        ("components/button.akd", &button),
        ("components/card.akd", CARD),
        ("screens/side.akd", SIDE),
        (PAGE, page),
    ] {
        write_file(dir.path(), path, body.as_bytes());
    }
    dir
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn akort(root: &Path, args: &[&str]) -> String {
    run_akort_ok(&[&["--root", utf8(root)], args].concat()).stdout
}

fn render(root: &Path, file: &str, backend: &str, extra: &[&str]) -> RgbaImage {
    let out = root.join("shot.png");
    let args = ["render", file, "--backend", backend, "-o", utf8(&out)];
    akort(root, &[&args[..], extra].concat());
    let png = fs::read(out).expect("png");
    image::load_from_memory(&png).expect("decode").to_rgba8()
}

fn built(root: &Path, file: &str) -> AkDesignDocument {
    let out = root.join("built.fig");
    akort(root, &["build", file, "-o", utf8(&out)]);
    import_fig(&fs::read(out).expect("fig")).expect("import").0
}

/// The default route twice, so that the second one is served from the caches.
const ROUTES: [&[&str]; 4] = [&[], &[], &["--direct"], &["--node", "main"]];

fn assert_draws_no_master(backend: &str) {
    let two_uses = format!("{USE_BUTTON}{USE_SCREEN}");
    let on_card = INSTANCE.replace("btn.button", "card.card");
    let cases = [
        ("instanced", page(USE_BUTTON, INSTANCE), 300, RED),
        ("not instanced", page(USE_BUTTON, ""), 300, WHITE),
        ("through a screen", page(USE_SCREEN, ""), 400, WHITE),
        ("also a screen", page(&two_uses, INSTANCE), 400, RED),
        ("through a component", page(USE_CARD, &on_card), 300, RED),
    ];
    for (name, source, width, at_instance) in cases {
        for master_x in [0, -200] {
            let dir = project(master_x, &source);
            for route in ROUTES {
                let label = format!("{backend}, {name}, x={master_x}, {route:?}");
                let shot = render(dir.path(), PAGE, backend, route);
                assert_eq!(shot.dimensions(), (width, 200), "{label}");
                let pixel = |(x, y)| shot.get_pixel(x, y).0;
                assert_eq!(pixel(MASTER_AT), WHITE, "{label}");
                assert_eq!(pixel(INSTANCE_AT), at_instance, "{label}");
                if width == 400 {
                    assert_eq!(pixel((350, 120)), RED, "{label}: the screen");
                }
            }
        }
    }
}

#[test]
fn a_page_draws_no_imported_master_on_the_cpu() {
    assert_draws_no_master("cpu");
}

#[cfg(feature = "gpu")]
#[test]
fn a_page_draws_no_imported_master_on_the_gpu() {
    use akort_design::raster::gpu::device::GpuContext;
    if GpuContext::new_headless_blocking().is_ok_and(|ctx| !ctx.is_software_adapter()) {
        assert_draws_no_master("gpu");
    } else {
        crate::skip::without_gpu("a_page_draws_no_imported_master_on_the_gpu", "no GPU");
    }
}

#[test]
fn the_master_is_drawn_when_it_is_asked_for() {
    for master_x in [0, -200] {
        let dir = project(master_x, &page(USE_BUTTON, INSTANCE));
        let asked: [(&str, &[&str]); 5] = [
            (PAGE, &["--node", "components/button.akd#button"]),
            (PAGE, &["--node", "button"]),
            (PAGE, &["--node", "button", "--direct"]),
            ("components/button.akd", &[]),
            ("components/button.akd", &["--direct"]),
        ];
        for (file, extra) in asked {
            let shot = render(dir.path(), file, "cpu", extra);
            assert_eq!(shot.dimensions(), (100, 40), "{file} {extra:?}");
            assert_eq!(shot.get_pixel(50, 20).0, RED, "{file} {extra:?}");
            assert_eq!(shot.get_pixel(6, 6).0, [0, 255, 0, 255]);
        }
    }
}

#[test]
fn a_build_keeps_every_master_off_the_page() {
    let dir = project(0, &page(&format!("{USE_BUTTON}{USE_CARD}"), INSTANCE));
    for (file, masters) in [
        (PAGE, &["button", "card"][..]),
        (".", &["button", "card"]),
        ("akdesign.toml", &["button", "card"]),
    ] {
        let doc = built(dir.path(), file);
        for master in masters {
            let node = doc.nodes.get(&NodeId::new(*master));
            let node = node.unwrap_or_else(|| panic!("{file}: no {master}"));
            assert_eq!(node.kind, NodeKind::Component, "{file}: {master}");
            let mut roots = doc.pages.iter().flat_map(|page| &page.root_children);
            assert!(!roots.any(|root| *root == node.id), "{file}: {master}");
        }
        let instance = &doc.nodes[&NodeId::new("b")];
        assert_eq!(instance.component_id, Some(NodeId::new("button")));
        // The master is found by what the .fig itself says.
        let shot = render(dir.path(), "built.fig", "cpu", &["--node", "home"]);
        assert_eq!(shot.get_pixel(200, 140).0, RED, "{file}");
        assert_eq!(shot.get_pixel(50, 20).0, WHITE, "{file}");
    }
}

#[test]
fn lint_and_mcp_do_not_see_the_master() {
    let dir = project(0, &page(USE_BUTTON, INSTANCE));
    let lint = akort(dir.path(), &["lint", PAGE]);
    assert!(!lint.contains("no-overlapping-siblings"), "{lint}");
    let mut mcp = McpClient::spawn(dir.path());
    mcp.init(1);
    let arguments = json!({ "file": PAGE, "nodeId": "main" });
    let (_, shot) = mcp.call(2, "get_screenshot", arguments.clone());
    let data = shot["result"]["content"][1]["data"].as_str();
    let data = data.unwrap_or_else(|| panic!("{shot}"));
    let png = base64::engine::general_purpose::STANDARD.decode(data);
    let shot = image::load_from_memory(&png.expect("base64")).expect("png");
    let shot = shot.to_rgba8();
    assert_eq!(shot.dimensions(), (300, 200));
    assert_eq!(shot.get_pixel(50, 20).0, WHITE);
    let (_, meta) = mcp.call(3, "get_metadata", arguments);
    let text = meta["result"]["content"][0]["text"].as_str().expect("text");
    assert!(
        text.contains("home") && !text.contains("\"button\""),
        "{text}"
    );
    mcp.finish_ok();
}

#[test]
fn a_split_import_draws_and_builds_the_same_page() {
    let source = "design \"D\" version=1 {\n  page \"Main\" id=\"main\" {\n    artboard \"Home\" id=\"home\" x=0 y=0 w=300 h=200 fill=#ffffff {\n      instance \"B\" id=\"b\" component=\"button\" x=150 y=120 w=100 h=40\n    }\n    component \"Button\" id=\"button\" x=-200 y=0 w=100 h=40 fill=#ff0000\n  }\n  page \"Library\" id=\"library\" {\n    component \"Chip\" id=\"chip\" x=0 y=0 w=60 h=20 fill=#0000ff\n  }\n}\n";
    let (dir, split) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    write_file(dir.path(), "d.akd", source.as_bytes());
    let before = built(dir.path(), "d.akd");
    let fig = dir.path().join("built.fig");
    run_akort_ok(&["import", utf8(&fig), "--split", "-o", utf8(split.path())]);
    assert!(split.path().join("components/chip.akd").exists());
    let after = built(split.path(), ".");
    assert_eq!(before.pages, after.pages);
    for (file, node, size) in [
        (PAGE, "main", (500, 200)),
        ("pages/library.akd", "library", (60, 20)),
    ] {
        let node = ["--node", node];
        let old = render(dir.path(), "built.fig", "cpu", &node);
        assert_eq!(old.dimensions(), size, "{file}");
        assert_eq!(old, render(split.path(), "built.fig", "cpu", &node));
        assert_eq!(old, render(split.path(), file, "cpu", &[]), "{file}");
        assert_eq!(old, render(split.path(), file, "cpu", &["--direct"]));
    }
}

/// v1.5.0 and older could leave the list of the roots out of the manifest.
#[test]
fn an_extract_in_a_project_without_a_list_puts_no_master_on_the_page() {
    let source = "design \"D\" version=1 {\n  page \"Main\" id=\"main\" {\n    section \"Box\" id=\"box\" x=0 y=0 w=100 h=50 {\n      frame \"Shell\" id=\"shell\" x=10 y=5 w=80 h=40 fill=#ffffff {\n        frame \"Loose\" id=\"loose\" x=10 y=5 w=60 h=20 fill=#ff0000\n      }\n    }\n    rect \"R\" id=\"r\" x=0 y=0 w=10 h=10 fill=#0000ff\n  }\n}\n";
    let (dir, split) = (TempDir::new().expect("dir"), TempDir::new().expect("dir"));
    write_file(dir.path(), "d.akd", source.as_bytes());
    built(dir.path(), "d.akd");
    let fig = dir.path().join("built.fig");
    let root = split.path();
    run_akort_ok(&["import", utf8(&fig), "--split", "-o", utf8(root)]);
    let manifest = fs::read_to_string(root.join("akdesign.toml")).expect("manifest");
    let (kept, _) = manifest.split_once("[page_root_order]").expect("a list");
    write_file(root, "akdesign.toml", kept.as_bytes());

    let before = render(root, PAGE, "cpu", &[]);
    let to = "components/loose-box.akd";
    akort(
        root,
        &["extract", "loose", "--to", to, "--name", "LooseBox"],
    );
    let page = fs::read_to_string(root.join(PAGE)).expect("page");
    assert!(page.contains("as ref_loose-box"), "{page}");
    let doc = built(root, ".");
    let roots = doc.pages[0].root_children.iter().map(|id| &doc.nodes[id]);
    let kinds: Vec<NodeKind> = roots.map(|node| node.kind).collect();
    assert_eq!(kinds, [NodeKind::Section, NodeKind::Rectangle]);
    assert_eq!(render(root, PAGE, "cpu", &[]), before);
}
