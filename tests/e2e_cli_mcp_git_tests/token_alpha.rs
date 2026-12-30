//! `--mode`, `--all-modes` and `--set` with colour tokens and alphas.

use std::fs;

use image::RgbaImage;

use crate::run_akort_ok;
use crate::token_alpha_fixtures::{paints, workspace};

const SOLID: (u32, u32) = (10, 10);
const SHADOW: (u32, u32) = (10, 54);
const PINNED: (u32, u32) = (90, 150);

fn colors(image: &RgbaImage) -> [[u8; 3]; 3] {
    [SOLID, SHADOW, PINNED].map(|(x, y)| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        [r, g, b]
    })
}

fn open(path: &std::path::Path) -> RgbaImage {
    image::open(path).expect("png").to_rgba8()
}

const LIGHT: [[u8; 3]; 3] = [[200, 160, 160], [160, 160, 160], [160, 160, 200]];
const DARK: [[u8; 3]; 3] = [[32, 32, 72], [72, 72, 72], [32, 32, 72]];

#[test]
fn mode_all_modes_and_set_reach_faded_and_shadow_tokens() {
    let dir = workspace(&[("p.akd", &paints())]);
    let root = dir.path().to_str().expect("UTF-8 root");
    let render = |extra: &[&str], out: &str| {
        let out = dir.path().join(out);
        let mut args = vec!["--root", root, "render", "p.akd", "--node", "root"];
        args.extend(["--backend", "cpu", "-o", out.to_str().expect("UTF-8 out")]);
        args.extend(extra);
        run_akort_ok(&args);
        out
    };
    assert_eq!(colors(&open(&render(&[], "default.png"))), LIGHT);
    assert_eq!(
        colors(&open(&render(&["--mode", "Theme=light"], "l.png"))),
        LIGHT
    );
    assert_eq!(
        colors(&open(&render(&["--mode", "Theme=dark"], "d.png"))),
        DARK
    );

    let all = render(&["--all-modes"], "all");
    let mut cells: Vec<_> = fs::read_dir(&all)
        .expect("matrix directory")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|x| x == "png"))
        .collect();
    cells.sort();
    let names: Vec<_> = cells
        .iter()
        .filter_map(|p| p.file_name()?.to_str())
        .collect();
    assert_eq!(cells.len(), 2, "{names:?}");
    assert!(
        names[0].contains("dark") && names[1].contains("light"),
        "{names:?}"
    );
    assert_eq!(colors(&open(&cells[0])), DARK);
    assert_eq!(colors(&open(&cells[1])), LIGHT);

    // brand = (0,200,0): 20% over 200 is (160,200,160); the pinned frame has the same light bg below.
    let set = render(
        &["--set", "Theme.brand=#00c800", "--set", "Theme.ink=#c80000"],
        "s.png",
    );
    let got = colors(&open(&set));
    assert_eq!(got[0], [160, 200, 160]);
    assert_eq!(got[1], [200, 160, 160]);
}
