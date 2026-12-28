use std::fs;
use std::path::Path;

use image::RgbaImage;
use serde_json::Value;
use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, snapshot_tree, write_file};

const STACK_SOURCE: &[u8] = b"design \"Stack\" version=1 {\n  artboard \"A\" id=\"a\" w=80 h=60 fill=#102030 {\n    rect \"Back\" id=\"r1\" x=10 y=10 w=40 h=40 fill=#ff0000\n    rect \"Mid\" id=\"r2\" x=15 y=15 w=30 h=30 fill=#00ff00\n    rect \"Front\" id=\"r3\" x=20 y=20 w=20 h=20 fill=#0000ff\n  }\n}\n";

fn decode_png(path: &Path) -> RgbaImage {
    let bytes = fs::read(path).expect("read PNG");
    image::load_from_memory(&bytes)
        .expect("decode PNG")
        .to_rgba8()
}

fn find_pixel_near(img: &RgbaImage, target: [u8; 3]) -> (u32, u32) {
    let mut best = (0, 0, u32::MAX);
    for (x, y, px) in img.enumerate_pixels() {
        let dist = (px[0] as i32 - target[0] as i32).unsigned_abs()
            + (px[1] as i32 - target[1] as i32).unsigned_abs()
            + (px[2] as i32 - target[2] as i32).unsigned_abs();
        if dist < best.2 {
            best = (x, y, dist);
            if dist == 0 {
                break;
            }
        }
    }
    assert!(best.2 < 60, "no pixel close to {target:?}; best={best:?}");
    (best.0, best.1)
}

#[test]
fn inspect_help_lists_command_and_options() {
    let global = run_akort_ok(&["--help"]).stdout;
    assert!(global.contains("inspect-at"), "{global}");

    let help = run_akort_ok(&["inspect-at", "--help"]).stdout;
    assert_eq!(run_akort_ok(&["help", "inspect-at"]).stdout, help);
    for needle in [
        "Usage: akort-design inspect-at <file> --x <f32> --y <f32>",
        "--depth",
        "defaults to 1",
        "0 or `all`",
        "--pad",
        "--scale",
        "--max-edge",
        "--backend",
        "--rounding",
        "--blur-kernel",
        "--dither",
        "--mode",
        "--theme",
        "--set",
        "--viewport",
        "--no-cache",
        "--out",
        "context.png",
        "element_<idx>.png",
        "16 fixed samples",
    ] {
        assert!(help.contains(needle), "missing `{needle}` in:\n{help}");
    }

    let render_help = run_akort_ok(&["render", "--help"]).stdout;
    assert!(render_help.contains("--no-cache"), "{render_help}");
    assert!(
        render_help.contains("without the display-list cache"),
        "{render_help}"
    );
}

#[test]
fn inspect_usage_errors_and_negative_coordinates() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "stack.akdesign", STACK_SOURCE);
    let root = dir.path().to_str().expect("UTF-8 root");

    for bad in [
        vec!["--root", root, "inspect-at", "stack.akdesign", "--y", "10"],
        vec!["--root", root, "inspect-at", "stack.akdesign", "--x", "10"],
        vec![
            "--root",
            root,
            "inspect-at",
            "stack.akdesign",
            "--x",
            "abc",
            "--y",
            "10",
        ],
        vec![
            "--root",
            root,
            "inspect-at",
            "stack.akdesign",
            "--x",
            "10",
            "--y",
            "nan",
        ],
        vec![
            "--root",
            root,
            "inspect-at",
            "stack.akdesign",
            "--x",
            "10",
            "--y",
            "10",
            "--depth",
            "nope",
        ],
        vec!["--root", root, "inspect-at"],
    ] {
        let out = run_akort(&bad);
        assert_eq!(out.status.code(), Some(2), "{bad:?}: {}", out.stderr);
    }

    let svg_plain = run_akort_ok(&["--root", root, "render", "stack.akdesign", "-f", "svg"]);
    let svg_no_cache = run_akort_ok(&[
        "--root",
        root,
        "render",
        "stack.akdesign",
        "-f",
        "svg",
        "--no-cache",
    ]);
    assert_eq!(svg_no_cache.stdout, svg_plain.stdout);

    // Negative values must parse as numbers and reach the engine's out-of-picture error.
    for args in [
        vec![
            "--root",
            root,
            "inspect-at",
            "stack.akdesign",
            "--x",
            "-5",
            "--y",
            "10",
            "--backend",
            "cpu",
        ],
        vec![
            "--root",
            root,
            "inspect-at",
            "stack.akdesign",
            "--x=-5",
            "--y=-2",
            "--backend",
            "cpu",
        ],
    ] {
        let out = run_akort(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", out.stderr);
        assert!(
            !out.stderr.contains("unknown flag"),
            "negative coord parsed as flag: {}",
            out.stderr
        );
        assert!(
            out.stderr.contains("outside") || out.stderr.contains("picture"),
            "expected out-of-picture error, got: {}",
            out.stderr
        );
    }
}

#[test]
fn inspect_depths_out_files_and_pixel_parity_on_akdesign() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "stack.akdesign", STACK_SOURCE);
    let root = dir.path().to_str().expect("UTF-8 root");
    let full_png = dir.path().join("full.png");
    let full_arg = full_png.to_str().expect("UTF-8 path");

    let rendered = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "-o",
        full_arg,
    ]);
    let render_json: Value = serde_json::from_str(&rendered.stdout).expect("render JSON");
    assert_eq!(render_json["list_cache"], "stored");
    let full_img = decode_png(&full_png);

    let before_no_out = snapshot_tree(dir.path());
    let depth1_out = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "stack.akdesign",
        "--x",
        "25",
        "--y",
        "25",
        "--backend",
        "cpu",
    ]);
    let after_no_out = snapshot_tree(dir.path());
    assert_eq!(
        before_no_out, after_no_out,
        "inspect-at without --out must not write files beyond the existing cache"
    );

    let d1: Value = serde_json::from_str(&depth1_out.stdout).expect("depth 1 JSON");
    assert_eq!(d1["hits"].as_array().map(Vec::len), Some(1));
    assert_eq!(d1["has_more"], true);
    assert!(d1.get("files").is_none());
    assert!(
        !depth1_out.stdout.contains("png_bytes"),
        "JSON must omit picture bytes"
    );
    let expected_px = full_img.get_pixel(25, 25).0;
    assert_eq!(
        d1["rgba"],
        serde_json::json!([
            expected_px[0],
            expected_px[1],
            expected_px[2],
            expected_px[3]
        ])
    );

    let d3_out = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "stack.akdesign",
        "--x",
        "25",
        "--y",
        "25",
        "--depth",
        "3",
        "--backend",
        "cpu",
    ]);
    let d3: Value = serde_json::from_str(&d3_out.stdout).expect("depth 3 JSON");
    assert_eq!(d3["hits"].as_array().map(Vec::len), Some(3));
    assert_eq!(d3["has_more"], true);
    assert_eq!(d3["hits"][0]["node_id"], "r3");
    assert_eq!(d3["hits"][1]["node_id"], "r2");
    assert_eq!(d3["hits"][2]["node_id"], "r1");

    let out_dir = dir.path().join("inspect_out");
    let out_arg = out_dir.to_str().expect("UTF-8 out");
    for depth in ["0", "all"] {
        let res = run_akort_ok(&[
            "--root",
            root,
            "--json",
            "inspect-at",
            "stack.akdesign",
            "--x",
            "25",
            "--y",
            "25",
            "--depth",
            depth,
            "--backend",
            "cpu",
            "--out",
            out_arg,
        ]);
        let j: Value = serde_json::from_str(&res.stdout).expect("full depth JSON");
        assert_eq!(j["hits"].as_array().map(Vec::len), Some(4));
        assert_eq!(j["has_more"], false);
        assert_eq!(j["hits"][3]["node_id"], "a");

        let ctx_path = out_dir.join("context.png");
        assert_eq!(
            j["files"]["context"].as_str(),
            Some(ctx_path.to_string_lossy().as_ref())
        );
        let ctx_img = decode_png(&ctx_path);
        assert_eq!(
            ctx_img.width(),
            j["context"]["size"][0].as_u64().unwrap() as u32
        );
        assert_eq!(
            ctx_img.height(),
            j["context"]["size"][1].as_u64().unwrap() as u32
        );

        let elems = j["files"]["elements"].as_array().expect("elements array");
        assert_eq!(elems.len(), 4);
        for (idx, elem_path_val) in elems.iter().enumerate() {
            let expected_path = out_dir.join(format!("element_{idx}.png"));
            assert_eq!(
                elem_path_val.as_str(),
                Some(expected_path.to_string_lossy().as_ref())
            );
            let img = decode_png(&expected_path);
            let reported = &j["hits"][idx]["element"]["size"];
            assert_eq!(img.width(), reported[0].as_u64().unwrap() as u32);
            assert_eq!(img.height(), reported[1].as_u64().unwrap() as u32);
        }
    }

    let human = run_akort_ok(&[
        "--root",
        root,
        "inspect-at",
        "stack.akdesign",
        "--x",
        "25",
        "--y",
        "25",
        "--depth",
        "1",
        "--backend",
        "cpu",
    ]);
    assert!(human.stdout.contains("pixel (25, 25)"), "{}", human.stdout);
    assert!(human.stdout.contains("#0000ffff"), "{}", human.stdout);
    assert!(human.stdout.contains("80x60"), "{}", human.stdout);
    assert!(human.stdout.contains("backend cpu"), "{}", human.stdout);
    assert!(human.stdout.contains("id=r3"), "{}", human.stdout);
    assert!(
        human.stdout.contains("source: stack.akdesign:"),
        "{}",
        human.stdout
    );
    assert!(human.stdout.contains("world:"), "{}", human.stdout);
    assert!(human.stdout.contains("local:"), "{}", human.stdout);
    assert!(human.stdout.contains("fills:"), "{}", human.stdout);
    assert!(human.stdout.contains("ancestors:"), "{}", human.stdout);
    assert!(
        human.stdout.contains("more nodes lie below"),
        "{}",
        human.stdout
    );

    let miss_source = b"design \"Empty\" version=1 {\n  artboard \"E\" id=\"e\" w=40 h=40\n}\n";
    write_file(dir.path(), "empty.akdesign", miss_source);
    let miss = run_akort_ok(&[
        "--root",
        root,
        "inspect-at",
        "empty.akdesign",
        "--x",
        "10",
        "--y",
        "10",
        "--backend",
        "cpu",
    ]);
    assert!(miss.stdout.contains("(no hit)"), "{}", miss.stdout);
}

#[test]
fn inspect_minimal_akdesign_text_and_fig_fixture() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("UTF-8 root");

    let minimal = fs::read("tests/fixtures/minimal.akdesign").expect("read minimal.akdesign");
    write_file(dir.path(), "minimal.akdesign", &minimal);
    let min_png = dir.path().join("minimal.png");
    run_akort_ok(&[
        "--root",
        root,
        "render",
        "minimal.akdesign",
        "--backend",
        "cpu",
        "-o",
        min_png.to_str().expect("UTF-8 path"),
    ]);
    let min_img = decode_png(&min_png);
    let (tx, ty) = find_pixel_near(&min_img, [0xf3, 0xf4, 0xf6]);
    let tx_s = tx.to_string();
    let ty_s = ty.to_string();
    let human = run_akort_ok(&[
        "--root",
        root,
        "inspect-at",
        "minimal.akdesign",
        "--x",
        &tx_s,
        "--y",
        &ty_s,
        "--depth",
        "all",
        "--backend",
        "cpu",
    ]);
    assert!(human.stdout.contains("id=header.title"), "{}", human.stdout);
    assert!(human.stdout.contains("text:"), "{}", human.stdout);
    assert!(human.stdout.contains("ancestors:"), "{}", human.stdout);

    let fig_bytes = fs::read("tests/fixtures/openpencil_golden.fig").expect("read fig fixture");
    write_file(dir.path(), "golden.fig", &fig_bytes);
    let fig_png = dir.path().join("golden.png");
    let fig_render = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "golden.fig",
        "--backend",
        "cpu",
        "-o",
        fig_png.to_str().expect("UTF-8 path"),
    ]);
    let fig_rj: Value = serde_json::from_str(&fig_render.stdout).expect("fig render JSON");
    let fig_img = decode_png(&fig_png);
    let mut target = (fig_img.width() / 2, fig_img.height() / 2);
    for (x, y, px) in fig_img.enumerate_pixels() {
        if px[3] > 0 {
            target = (x, y);
            break;
        }
    }
    let fx = target.0.to_string();
    let fy = target.1.to_string();
    let fig_inspect = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "inspect-at",
        "golden.fig",
        "--x",
        &fx,
        "--y",
        &fy,
        "--depth",
        "all",
        "--backend",
        "cpu",
    ]);
    let fig_ij: Value = serde_json::from_str(&fig_inspect.stdout).expect("fig inspect JSON");
    let px = fig_img.get_pixel(target.0, target.1).0;
    assert_eq!(
        fig_ij["rgba"],
        serde_json::json!([px[0], px[1], px[2], px[3]])
    );
    assert_eq!(fig_ij["picture_size"][0], fig_rj["width"]);
    assert_eq!(fig_ij["picture_size"][1], fig_rj["height"]);
    assert!(!fig_ij["hits"].as_array().expect("hits").is_empty());

    let fig_human = run_akort_ok(&[
        "--root",
        root,
        "inspect-at",
        "golden.fig",
        "--x",
        &fx,
        "--y",
        &fy,
        "--backend",
        "cpu",
    ]);
    assert!(
        fig_human.stdout.contains(&format!("pixel ({fx}, {fy})")),
        "{}",
        fig_human.stdout
    );
    assert!(
        fig_human.stdout.contains("backend cpu"),
        "{}",
        fig_human.stdout
    );
}

#[test]
fn render_no_cache_second_hit_and_stale_note() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "stack.akdesign", STACK_SOURCE);
    let root = dir.path().to_str().expect("UTF-8 root");
    let out_png = dir.path().join("out.png");
    let out_arg = out_png.to_str().expect("UTF-8 path");
    let dl_dir = dir.path().join(".akort/design-cache/dl");

    let no_cache = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "--no-cache",
        "-o",
        out_arg,
    ]);
    let nc: Value = serde_json::from_str(&no_cache.stdout).expect("no-cache JSON");
    assert_eq!(nc["list_cache"], "off");
    assert!(
        !dl_dir.exists(),
        "--no-cache must not create .akort/design-cache/dl"
    );

    let first = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "-o",
        out_arg,
    ]);
    let j1: Value = serde_json::from_str(&first.stdout).expect("first JSON");
    assert_eq!(j1["list_cache"], "stored");
    assert!(dl_dir.is_dir());

    let second = run_akort_ok(&[
        "--root",
        root,
        "--json",
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "-o",
        out_arg,
    ]);
    let j2: Value = serde_json::from_str(&second.stdout).expect("second JSON");
    assert_eq!(j2["list_cache"], "hit");

    let second_human = run_akort_ok(&[
        "--root",
        root,
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "-o",
        out_arg,
    ]);
    assert!(
        second_human.stdout.contains("\"list_cache\":\"hit\""),
        "{}",
        second_human.stdout
    );

    // Mutate the source file so the stored display-list cache entry becomes stale.
    let updated = STACK_SOURCE.to_vec();
    let updated = String::from_utf8(updated)
        .expect("utf8")
        .replace("#0000ff", "#00ffff");
    write_file(dir.path(), "stack.akdesign", updated.as_bytes());

    let stale = run_akort_ok(&[
        "--root",
        root,
        "render",
        "stack.akdesign",
        "--backend",
        "cpu",
        "-o",
        out_arg,
    ]);
    assert!(
        stale.stderr.contains("note: [DisplayListCacheStale]"),
        "expected note: for stale cache, got stderr:\n{}",
        stale.stderr
    );
    assert!(
        stale.stdout.contains("\"list_cache\":\"rebuilt\""),
        "{}",
        stale.stdout
    );
}
