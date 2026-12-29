//! Wiring tests for `DesignEngine::render` display-list cache behavior.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;

use akort_design::engine::{
    DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::linker::sha256_hex;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;

const LIST_CACHE_DIR: &str = ".akort/design-cache/dl";

fn make_pattern_png(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x * 7 + y * 3) % 255) as u8;
        let g = ((x * 5 + y * 11) % 255) as u8;
        let b = ((x * 13 + y * 2) % 255) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(full, bytes).expect("write file");
}

fn list_akdl_files(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root.join(LIST_CACHE_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".akdl"))
        })
        .collect();
    out.sort();
    out
}

fn list_tmp_files(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root.join(LIST_CACHE_DIR)) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".akort-tmp-"))
        })
        .collect()
}

fn assert_results_equal_except_list_cache(left: &RenderResult, right: &RenderResult, label: &str) {
    assert_eq!(left.artifact, right.artifact, "{label}: artifact mismatch");
    assert_eq!(
        left.output.image.width, right.output.image.width,
        "{label}: width mismatch"
    );
    assert_eq!(
        left.output.image.height, right.output.image.height,
        "{label}: height mismatch"
    );
    assert_eq!(
        left.output.image.pixels, right.output.image.pixels,
        "{label}: pixel bytes mismatch"
    );
    assert_eq!(
        left.output.png_bytes, right.output.png_bytes,
        "{label}: png bytes mismatch"
    );
    assert_eq!(
        left.output.png_sha256, right.output.png_sha256,
        "{label}: png sha256 mismatch"
    );
    assert_eq!(
        left.output.scale_applied, right.output.scale_applied,
        "{label}: scale_applied mismatch"
    );
    assert_eq!(
        left.output.backend_used, right.output.backend_used,
        "{label}: backend_used mismatch"
    );
    assert_eq!(
        left.output.diagnostics, right.output.diagnostics,
        "{label}: diagnostics order/content mismatch"
    );
}

fn assert_pixels_and_png_equal(left: &RenderResult, right: &RenderResult, label: &str) {
    assert_eq!(
        left.output.image.pixels, right.output.image.pixels,
        "{label}: pixel bytes mismatch"
    );
    assert_eq!(
        left.output.png_bytes, right.output.png_bytes,
        "{label}: png bytes mismatch"
    );
    assert_eq!(
        left.output.png_sha256, right.output.png_sha256,
        "{label}: png sha256 mismatch"
    );
    assert_eq!(
        left.output.scale_applied, right.output.scale_applied,
        "{label}: scale mismatch"
    );
    assert_eq!(
        left.output.backend_used, right.output.backend_used,
        "{label}: backend mismatch"
    );
}

fn copy_kitchen_sink_workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    fs::copy(&fixture, dir.path().join("kitchen_sink.fig")).expect("copy kitchen_sink.fig");
    dir
}

fn make_split_project_with_emoji_and_image() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let png = make_pattern_png(48, 32);
    let img_hash = sha256_hex(&png);
    write_file(dir.path(), &format!("assets/{img_hash}.png"), &png);

    let manifest = r##"name = "split-cache"
color_profile = "Srgb"
pages = ["pages/home.akdesign"]

[rules]
strict_ids = false
forbid_placeholder_names = false
allow_orphan_assets = true
require_tokens = false

[page_root_order]
"pages/home.akdesign" = ["hero"]
"##;
    let tokens = r##"design "split-cache" version=1 {
  tokens "Palette" modes=[light, dark] {
    color surface = #f1f5f9 dark=#0f172a
    color accent = #2563eb dark=#60a5fa
  }
}
"##;
    let hero = format!(
        r##"use "tokens/theme.akdesign" as theme

design "split-cache" version=1 {{
  artboard "Hero" id="hero" x=0 y=0 w=240 h=160 fill=$theme.surface clip=true {{
    frame "Card" id="hero.card" x=16 y=16 w=208 h=128 fill=#ffffff radius=12 clip=true {{
      rect "Banner" id="hero.banner" x=12 y=12 w=48 h=32 {{
        fill image "{img_hash}"
      }}
      rect "Badge" id="hero.badge" x=72 y=12 w=120 h=32 fill=$theme.accent radius=8
      text "Ship 🚀✨" id="hero.emoji" x=12 y=60 w=184 h=40 size=18 fill=#111827
    }}
  }}
}}
"##
    );
    let page = r##"use "screens/hero.akdesign" as hero

design "split-cache" version=1 {
  page "Home" id="p.home" {
  }
}
"##;

    write_file(dir.path(), "akdesign.toml", manifest.as_bytes());
    write_file(dir.path(), "tokens/theme.akdesign", tokens.as_bytes());
    write_file(dir.path(), "screens/hero.akdesign", hero.as_bytes());
    write_file(dir.path(), "pages/home.akdesign", page.as_bytes());
    dir
}

#[test]
fn fig_with_images_off_stored_and_hit_from_new_engine_match_for_page_and_nested_node() {
    let dir = copy_kitchen_sink_workspace();
    let off_req = RenderRequest {
        list_cache: ListCacheMode::Off,
        ..RenderRequest::default()
    };
    let rw_req = RenderRequest::default();

    for (label, target) in [("fig page", None), ("fig nested artboard", Some("100:30"))] {
        let engine1 = DesignEngine::new(dir.path()).expect("engine1");
        let off = engine1
            .render("kitchen_sink.fig", target, &off_req)
            .expect("off render");
        assert_eq!(off.list_cache, ListCacheStatus::Off);

        let stored = engine1
            .render("kitchen_sink.fig", target, &rw_req)
            .expect("stored render");
        assert_eq!(stored.list_cache, ListCacheStatus::Stored);
        assert_results_equal_except_list_cache(&off, &stored, &format!("{label} off vs stored"));

        let engine2 = DesignEngine::new(dir.path()).expect("new engine2");
        let hit = engine2
            .render("kitchen_sink.fig", target, &rw_req)
            .expect("hit render from new engine");
        assert_eq!(hit.list_cache, ListCacheStatus::Hit);
        assert_results_equal_except_list_cache(&off, &hit, &format!("{label} off vs hit"));
    }
}

#[test]
fn split_akdesign_with_emoji_and_images_matches_off_stored_and_hit_from_new_engine() {
    let dir = make_split_project_with_emoji_and_image();
    let off_req = RenderRequest {
        list_cache: ListCacheMode::Off,
        ..RenderRequest::default()
    };
    let rw_req = RenderRequest::default();

    // First cold run on fresh workspace: verifies Stored keeps its own cache_hit=false while storing canonical cache_hit=true.
    let engine_first = DesignEngine::new(dir.path()).expect("engine_first");
    let first_stored = engine_first
        .render("pages/home.akdesign", Some("hero.card"), &rw_req)
        .expect("first cold nested node");
    assert_eq!(first_stored.list_cache, ListCacheStatus::Stored);
    assert!(
        !first_stored.artifact.cache_hit,
        "first cold run keeps its own compile cache_hit=false"
    );

    // Second engine hits the canonical entry (artifact.cache_hit=true) and equals an uncached Off run.
    let engine_second = DesignEngine::new(dir.path()).expect("engine_second");
    let hit_nested = engine_second
        .render("pages/home.akdesign", Some("hero.card"), &rw_req)
        .expect("hit nested node");
    assert_eq!(hit_nested.list_cache, ListCacheStatus::Hit);
    assert!(
        hit_nested.artifact.cache_hit,
        "hit returns canonical artifact with cache_hit=true"
    );

    let off_nested = engine_second
        .render("pages/home.akdesign", Some("hero.card"), &off_req)
        .expect("off nested node");
    assert_eq!(off_nested.list_cache, ListCacheStatus::Off);
    assert_pixels_and_png_equal(&first_stored, &off_nested, "nested stored vs off");
    assert_results_equal_except_list_cache(&off_nested, &hit_nested, "nested off vs hit");

    // Page target on the same split project.
    let off_page = engine_second
        .render("pages/home.akdesign", None, &off_req)
        .expect("off page");
    assert_eq!(off_page.list_cache, ListCacheStatus::Off);

    let stored_page = engine_second
        .render("pages/home.akdesign", None, &rw_req)
        .expect("stored page");
    assert_eq!(stored_page.list_cache, ListCacheStatus::Stored);
    assert_results_equal_except_list_cache(&off_page, &stored_page, "page off vs stored");

    let engine_third = DesignEngine::new(dir.path()).expect("engine_third");
    let hit_page = engine_third
        .render("pages/home.akdesign", None, &rw_req)
        .expect("hit page from new engine");
    assert_eq!(hit_page.list_cache, ListCacheStatus::Hit);
    assert_results_equal_except_list_cache(&off_page, &hit_page, "page off vs hit");
}

#[test]
fn edited_source_rebuilds_with_stale_diagnostic_then_hits() {
    let dir = make_split_project_with_emoji_and_image();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let rw_req = RenderRequest::default();
    let off_req = RenderRequest {
        list_cache: ListCacheMode::Off,
        ..RenderRequest::default()
    };

    let stored = engine
        .render("pages/home.akdesign", Some("hero.card"), &rw_req)
        .expect("initial store");
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);

    // Edit the nested module text and color.
    let hero_path = dir.path().join("screens/hero.akdesign");
    let updated = fs::read_to_string(&hero_path)
        .expect("read hero")
        .replace("Ship 🚀✨", "Done 🎉")
        .replace("#ffffff", "#fef3c7");
    fs::write(&hero_path, updated).expect("write updated hero");

    let rebuilt = engine
        .render("pages/home.akdesign", Some("hero.card"), &rw_req)
        .expect("rebuild after edit");
    assert_eq!(rebuilt.list_cache, ListCacheStatus::Rebuilt);
    assert_ne!(rebuilt.output.png_sha256, stored.output.png_sha256);
    assert_eq!(
        rebuilt.output.diagnostics.last().map(|d| d.code.as_str()),
        Some("DisplayListCacheStale"),
        "cache diagnostic must come after all others: {:?}",
        rebuilt.output.diagnostics
    );

    let off_after = engine
        .render("pages/home.akdesign", Some("hero.card"), &off_req)
        .expect("off after edit");
    assert_pixels_and_png_equal(&off_after, &rebuilt, "edited rebuilt vs off");

    let engine_new = DesignEngine::new(dir.path()).expect("new engine");
    let hit = engine_new
        .render("pages/home.akdesign", Some("hero.card"), &rw_req)
        .expect("hit after rebuild");
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    assert_results_equal_except_list_cache(&off_after, &hit, "edited hit vs off");
}

#[test]
fn damaged_cache_entry_rebuilds_with_corrupt_diagnostic_then_hits() {
    let dir = copy_kitchen_sink_workspace();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = RenderRequest::default();

    let stored = engine
        .render("kitchen_sink.fig", Some("100:7"), &req)
        .expect("store");
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);

    let entries = list_akdl_files(dir.path());
    assert_eq!(entries.len(), 1);
    let mut bytes = fs::read(&entries[0]).expect("read akdl");
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x5A;
    fs::write(&entries[0], bytes).expect("corrupt akdl");

    let rebuilt = engine
        .render("kitchen_sink.fig", Some("100:7"), &req)
        .expect("rebuild corrupt entry");
    assert_eq!(rebuilt.list_cache, ListCacheStatus::Rebuilt);
    assert_pixels_and_png_equal(&stored, &rebuilt, "corrupt rebuild pixels");
    assert_eq!(
        rebuilt.output.diagnostics.last().map(|d| d.code.as_str()),
        Some("DisplayListCacheCorrupt"),
        "cache diagnostic must come after all others: {:?}",
        rebuilt.output.diagnostics
    );

    let hit = engine
        .render("kitchen_sink.fig", Some("100:7"), &req)
        .expect("hit after corrupt rebuild");
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    assert_results_equal_except_list_cache(&stored, &hit, "hit after corrupt rebuild");
}

#[test]
fn caller_supplied_budget_stays_off_without_reading_or_writing() {
    let dir = copy_kitchen_sink_workspace();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let budget = RequestMemoryBudget::new(DesignLimits::default().max_peak_request_bytes);
    let rw_req = RenderRequest::default();

    let first = engine
        .render_with_budget("kitchen_sink.fig", Some("100:7"), &rw_req, &budget)
        .expect("render with budget on cold workspace");
    assert_eq!(first.list_cache, ListCacheStatus::Off);
    assert!(
        list_akdl_files(dir.path()).is_empty(),
        "render_with_budget must not write cache entries"
    );
    assert!(
        !first
            .output
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with("DisplayListCache")),
        "render_with_budget must emit no cache diagnostics: {:?}",
        first.output.diagnostics
    );

    // Populate the cache with regular `render`, then verify `render_with_budget` still reports Off.
    let stored = engine
        .render("kitchen_sink.fig", Some("100:7"), &rw_req)
        .expect("populate cache");
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);
    assert_eq!(list_akdl_files(dir.path()).len(), 1);

    let second = engine
        .render_with_budget("kitchen_sink.fig", Some("100:7"), &rw_req, &budget)
        .expect("render with budget on warm workspace");
    assert_eq!(second.list_cache, ListCacheStatus::Off);
    assert_results_equal_except_list_cache(&first, &second, "budgeted cold vs warm");
}

#[test]
fn two_engines_at_once_produce_equal_results_without_temp_files() {
    let dir = copy_kitchen_sink_workspace();
    let root = Arc::new(dir.path().to_path_buf());
    let barrier = Arc::new(Barrier::new(2));

    let handles: Vec<_> = (0..2)
        .map(|_| {
            let root = Arc::clone(&root);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let engine = DesignEngine::new(&*root).expect("concurrent engine");
                let req = RenderRequest::default();
                barrier.wait();
                let first = engine
                    .render("kitchen_sink.fig", Some("100:7"), &req)
                    .expect("concurrent first render");
                let second = engine
                    .render("kitchen_sink.fig", Some("100:7"), &req)
                    .expect("concurrent second render");
                (first, second)
            })
        })
        .collect();

    let results: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("thread join"))
        .collect();

    assert_pixels_and_png_equal(&results[0].0, &results[1].0, "two engines first");
    assert_pixels_and_png_equal(&results[0].1, &results[1].1, "two engines second");
    assert_pixels_and_png_equal(&results[0].0, &results[0].1, "first vs second");
    for (_, second) in &results {
        assert_eq!(second.list_cache, ListCacheStatus::Hit);
    }
    assert!(
        list_tmp_files(dir.path()).is_empty(),
        "no temporary files may remain in cache dir"
    );
}

#[cfg(unix)]
#[test]
fn read_only_workspace_returns_same_picture_with_one_unavailable_diagnostic() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = copy_kitchen_sink_workspace();
    let engine_rw = DesignEngine::new(dir.path()).expect("engine");
    let baseline = engine_rw
        .render(
            "kitchen_sink.fig",
            Some("100:7"),
            &RenderRequest {
                list_cache: ListCacheMode::Off,
                ..RenderRequest::default()
            },
        )
        .expect("baseline off render");

    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).expect("chmod 555");
    // Skip when running as root (or CAP_DAC_OVERRIDE), where mode 0o555 still permits writes.
    let probe = dir.path().join(".write-probe");
    let still_writable = fs::write(&probe, b"x").is_ok();
    if still_writable {
        let _ = fs::remove_file(&probe);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");
        return;
    }

    let engine_ro = DesignEngine::new(dir.path()).expect("read-only engine");
    let res = engine_ro
        .render("kitchen_sink.fig", Some("100:7"), &RenderRequest::default())
        .expect("read-only render must not error");

    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");

    assert_eq!(res.list_cache, ListCacheStatus::Unavailable);
    assert_pixels_and_png_equal(&baseline, &res, "read-only vs baseline");
    let unavail_count = res
        .output
        .diagnostics
        .iter()
        .filter(|d| d.code == "DisplayListCacheUnavailable")
        .count();
    assert_eq!(
        unavail_count, 1,
        "expected exactly one DisplayListCacheUnavailable, got {:?}",
        res.output.diagnostics
    );
    assert_eq!(
        res.output.diagnostics.last().map(|d| d.code.as_str()),
        Some("DisplayListCacheUnavailable")
    );
}
