//! A master that lies on no page looks the same with `--direct` as through the compiled file.

use std::fs;
use std::path::Path;

use image::RgbaImage;
use tempfile::TempDir;

use crate::{run_akort_ok, write_file};

const PAGE: &str = "pages/main.akd";
const TOKENS: &str = "tokens \"Theme\" modes=[light, dark] {\n  color ink light=#ff0000 dark=#00ff00\n  number space light=10 dark=30\n}\n";
const DOT: &str = "component \"Dot\" id=\"dot\" w=20 h=20 layout=row p=5 fill=#0000ff {\n  rect \"In\" id=\"in\" w=fill h=fill fill=#ffff00\n}\n";
/// The `x` of the children are wrong on purpose: the layout must place them.
const CARD: &str = "use \"components/dot.akd\" as dot\nuse \"tokens/theme.akd\" as t\ncomponent \"Card\" id=\"card\" x=-300 y=40 w=200 h=60 layout=row gap=$t.space fill=#ffffff {\n  rect \"One\" id=\"one\" w=20 h=20 fill=#000000\n  rect \"Two\" id=\"two\" w=20 h=20 fill=$t.ink\n  frame \"Group\" id=\"group\" w=hug h=hug layout=row gap=4 {\n    rect \"Three\" id=\"three\" w=8 h=8 fill=#000000\n    instance \"Four\" id=\"four\" component=\"dot.dot\"\n  }\n}\n";
const MAIN: &str = "use \"components/card.akd\" as card\npage \"Main\" id=\"main\" {\n  artboard \"Home\" id=\"home\" w=220 h=80 fill=#eeeeee {\n    instance \"C\" id=\"c\" component=\"card.card\" x=10 y=10\n  }\n}\n";

fn project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    for (path, body) in [
        ("akdesign.toml", "name = \"app\"\n"),
        ("tokens/theme.akd", TOKENS),
        ("components/dot.akd", DOT),
        ("components/card.akd", CARD),
        (PAGE, MAIN),
    ] {
        write_file(dir.path(), path, body.as_bytes());
    }
    dir
}

fn render(root: &Path, extra: &[&str], out: &Path) {
    let (root, out) = (root.to_str().expect("utf-8"), out.to_str().expect("utf-8"));
    let args = ["--root", root, "render", PAGE, "-o", out];
    run_akort_ok(&[&args[..], extra].concat());
}

fn png(path: &Path) -> RgbaImage {
    image::open(path).expect("png").to_rgba8()
}

const NODES: [&str; 6] = ["card", "two", "group", "four", "dot", "home"];

fn assert_routes_agree(backend: &str) {
    let dir = project();
    let shot = dir.path().join("shot.png");
    for mode in [&[][..], &["--mode", "Theme=dark"]] {
        let mut alone = Vec::new();
        for node in NODES {
            let args = [&["--backend", backend, "--node", node][..], mode].concat();
            render(dir.path(), &args, &shot);
            let compiled = png(&shot);
            render(dir.path(), &[&args[..], &["--direct"]].concat(), &shot);
            assert_eq!(png(&shot), compiled, "{backend} {mode:?} {node}");
            alone.push(compiled);
        }
        let (x, ink) = if mode.is_empty() {
            (30, [255, 0, 0, 255])
        } else {
            (50, [0, 255, 0, 255])
        };
        let card = &alone[0];
        assert_eq!(card.dimensions(), (200, 60));
        assert_eq!(card.get_pixel(x + 10, 10).0, ink, "{backend} {mode:?}");
        assert_eq!(card.get_pixel(x - 5, 10).0, [255; 4], "{backend} {mode:?}");

        for route in [&[][..], &["--direct"]] {
            let out = dir.path().join("out");
            let nodes = NODES.iter().flat_map(|node| ["--node", node]);
            let nodes: Vec<&str> = nodes.collect();
            let args = [&["--backend", backend][..], &nodes, mode, route].concat();
            render(dir.path(), &args, &out);
            for (node, alone) in NODES.iter().zip(&alone) {
                let found = png(&out.join(format!("{node}.png")));
                assert_eq!(found, *alone, "{backend} {mode:?} {route:?} {node}");
            }
            fs::remove_dir_all(&out).expect("clear");
        }
    }
}

#[test]
fn an_unplaced_master_is_laid_out_on_the_cpu() {
    assert_routes_agree("cpu");
}

#[cfg(feature = "gpu")]
#[test]
fn an_unplaced_master_is_laid_out_on_the_gpu() {
    use akort_design::raster::gpu::device::GpuContext;
    if GpuContext::new_headless_blocking().is_ok_and(|ctx| !ctx.is_software_adapter()) {
        assert_routes_agree("gpu");
    } else {
        crate::skip::without_gpu("an_unplaced_master_is_laid_out_on_the_gpu", "no GPU");
    }
}

#[test]
fn an_unplaced_master_is_laid_out_in_svg() {
    let dir = project();
    let out = dir.path().join("shot.svg");
    let svg = |extra: &[&str]| {
        render(dir.path(), &[&["-f", "svg"][..], extra].concat(), &out);
        fs::read_to_string(&out).expect("svg")
    };
    for node in NODES {
        let compiled = svg(&["--node", node]);
        assert_eq!(svg(&["--node", node, "--direct"]), compiled, "{node}");
    }
    // Both routes could be wrong together.
    let card = svg(&["--node", "card"]);
    let two = "data-node-id=\"two\" transform=\"translate(30 0)\"";
    assert!(card.contains(two), "{card}");
}
