//! Invalidation: each changed input of a request must miss, and unrelated changes must not.

use std::fs::{self, File};
use std::path::Path;

use akort_design::engine::{
    DesignEngine, DesignEngineConfig, ListCacheStatus, RenderRequest, RenderResult,
};
use akort_design::ir::{
    BlurKernel, BlurLook, ColorRgba, FigmaRounding, RenderBackend, ThemeOverlay, ViewportSpec,
};
use akort_design::kiwi::read_zip_archive;
use akort_design::raster::exact::noise_field::{with_noise_and_texture_enabled, with_seed_numbers};
use tempfile::TempDir;

use crate::common::{
    add_asset, brief, cache_diag_codes, clear_entries, engine, entries, off, picture,
    picture_difference, without_cache_diags, write_file,
};
use crate::designs::{FEATURES, features_workspace, split_workspace};

const STALE: &str = "DisplayListCacheStale";
const PAGE: &str = "pages/home.akdesign";

fn render(root: &Path, file: &str, target: Option<&str>, req: &RenderRequest) -> RenderResult {
    engine(root).render(file, target, req).expect("render")
}

fn prime(root: &Path, file: &str, target: Option<&str>) -> RenderResult {
    let req = RenderRequest::default();
    if file.ends_with(".akdesign") {
        engine(root)
            .compile_to_fig(file, None, None)
            .expect("compile");
    }
    let stored = render(root, file, target, &req);
    assert_eq!(stored.list_cache, ListCacheStatus::Stored, "prime");
    let hit = render(root, file, target, &req);
    assert_eq!(hit.list_cache, ListCacheStatus::Hit, "prime hit");
    hit
}

/// After `change` the entry must not be used; returns the pictures before and after.
fn must_miss(
    root: &Path,
    file: &str,
    target: Option<&str>,
    change: impl FnOnce(),
) -> (RenderResult, RenderResult) {
    let before = prime(root, file, target);
    change();
    let after = must_rebuild(root, file, target);
    (before, after)
}

/// The next run sees the change, equals an uncached run and leaves an entry that hits.
fn must_rebuild(root: &Path, file: &str, target: Option<&str>) -> RenderResult {
    let req = RenderRequest::default();
    let after = render(root, file, target, &req);
    assert_eq!(
        after.list_cache,
        ListCacheStatus::Rebuilt,
        "after the change: {:?}",
        brief(&after.output.diagnostics)
    );
    assert_eq!(cache_diag_codes(&after), [STALE]);
    let uncached = render(root, file, target, &off(&req));
    assert_eq!(picture_difference(&uncached, &after), Vec::<&str>::new());
    assert_eq!(
        without_cache_diags(&after.output.diagnostics),
        uncached.output.diagnostics
    );
    let next = render(root, file, target, &req);
    assert_eq!(next.list_cache, ListCacheStatus::Hit, "after the rebuild");
    assert_eq!(picture_difference(&uncached, &next), Vec::<&str>::new());
    assert_eq!(next.output.diagnostics, uncached.output.diagnostics);
    after
}

fn replace_in(root: &Path, rel: &str, from: &str, to: &str) {
    let text = fs::read_to_string(root.join(rel)).expect("read source");
    assert!(text.contains(from), "`{from}` not in {rel}");
    write_file(root, rel, text.replace(from, to).as_bytes());
}

#[test]
fn edited_source_misses() {
    let (dir, _) = features_workspace();
    let (before, after) = must_miss(dir.path(), FEATURES, Some("fx.drop"), || {
        replace_in(dir.path(), FEATURES, "radius=8 {", "radius=20 {");
    });
    assert_ne!(before.output.png_sha256, after.output.png_sha256);
}

#[test]
fn edited_imported_module_misses() {
    let dir = split_workspace("");
    let (before, after) = must_miss(dir.path(), PAGE, Some("hero.card"), || {
        replace_in(dir.path(), "components/chip.akdesign", "#e5e7eb", "#f97316");
    });
    assert_ne!(before.output.png_sha256, after.output.png_sha256);
}

#[test]
fn new_module_in_a_listed_folder_misses() {
    // Only the project entry lists the module folders.
    let dir = split_workspace("");
    must_miss(dir.path(), "akdesign.toml", Some("hero.card"), || {
        write_file(
            dir.path(),
            "screens/new.akdesign",
            b"design \"split\" version=1 {\n  artboard \"New\" id=\"new\" x=900 w=10 h=10\n}\n",
        );
    });
}

#[test]
fn new_asset_in_a_listed_folder_misses() {
    let dir = split_workspace("");
    must_miss(dir.path(), PAGE, Some("hero.card"), || {
        add_asset(
            dir.path(),
            &picture(5, 5, 99, image::ImageFormat::Png),
            "png",
        );
    });
}

/// Renames or removes the asset of `img.png`: no hit, and the cache changes nothing about the outcome.
fn assert_not_served_after(change: impl FnOnce(&Path, &str)) {
    let (dir, images) = features_workspace();
    let req = RenderRequest::default();
    prime(dir.path(), FEATURES, Some("img.png"));
    change(dir.path(), &images.png);
    let cached = engine(dir.path()).render(FEATURES, Some("img.png"), &req);
    let uncached = engine(dir.path()).render(FEATURES, Some("img.png"), &off(&req));
    match (cached, uncached) {
        (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
        (Ok(a), Ok(b)) => {
            assert_ne!(a.list_cache, ListCacheStatus::Hit);
            assert_eq!(picture_difference(&a, &b), Vec::<&str>::new());
        }
        (a, b) => panic!(
            "cached {:?} but uncached {:?}",
            a.map(|r| r.list_cache).map_err(|e| e.to_string()),
            b.map(|r| r.list_cache).map_err(|e| e.to_string())
        ),
    }
}

#[test]
fn renamed_asset_is_not_served_from_the_entry() {
    assert_not_served_after(|root, hash| {
        let from = root.join(format!("assets/{hash}.png"));
        fs::rename(from, root.join(format!("assets/{hash}.jpg"))).expect("rename");
    });
    assert_not_served_after(|root, hash| {
        fs::create_dir(root.join("assets/moved")).expect("folder");
        let from = root.join(format!("assets/{hash}.png"));
        fs::rename(from, root.join(format!("assets/moved/{hash}.png"))).expect("rename");
    });
}

#[test]
fn removed_asset_is_not_served_from_the_entry() {
    assert_not_served_after(|root, hash| {
        fs::remove_file(root.join(format!("assets/{hash}.png"))).expect("remove");
    });
}

#[test]
fn absent_sidecar_that_now_exists_misses_and_so_does_an_edited_one() {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    fs::copy(fixture, dir.path().join("in.fig")).expect("copy");
    engine(dir.path()).import("in.fig", "doc").expect("import");
    let sidecar = dir.path().join("doc.akdesign.fig-envelope.json");
    let envelope = fs::read_to_string(&sidecar).expect("sidecar");
    fs::remove_file(&sidecar).expect("remove sidecar");

    must_miss(dir.path(), "doc.akdesign", Some("100:7"), || {
        fs::write(&sidecar, &envelope).expect("restore sidecar");
    });
    // Same meaning, other bytes.
    fs::write(&sidecar, format!("{envelope}\n\n")).expect("edit sidecar");
    must_rebuild(dir.path(), "doc.akdesign", Some("100:7"));
}

#[test]
fn manifest_that_appears_and_manifest_that_changes_miss() {
    let (dir, _) = features_workspace();
    let file = "pages/features.akdesign";
    fs::create_dir(dir.path().join("pages")).expect("folder");
    fs::copy(dir.path().join(FEATURES), dir.path().join(file)).expect("copy");
    let req = RenderRequest::default();
    prime(dir.path(), file, Some("fx"));
    let manifest = "name = \"f\"\ncolor_profile = \"Srgb\"\n";
    for text in [manifest.to_owned(), format!("{manifest}# touched\n")] {
        write_file(dir.path(), "akdesign.toml", text.as_bytes());
        let res = render(dir.path(), file, Some("fx"), &req);
        assert_ne!(res.list_cache, ListCacheStatus::Hit, "served a hit");
        let uncached = render(dir.path(), file, Some("fx"), &off(&req));
        assert_eq!(picture_difference(&uncached, &res), Vec::<&str>::new());
    }
}

#[test]
fn edited_theme_file_misses() {
    let dir = split_workspace("");
    let req = RenderRequest {
        overlay: Some(ThemeOverlay {
            theme_file: Some("themes/red.akdesign".to_owned()),
            ..ThemeOverlay::default()
        }),
        ..RenderRequest::default()
    };
    engine(dir.path())
        .compile_to_fig(PAGE, req.overlay.as_ref(), None)
        .expect("compile");
    let stored = render(dir.path(), PAGE, Some("hero"), &req);
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);
    replace_in(dir.path(), "themes/red.akdesign", "#fee2e2", "#22c55e");
    let after = render(dir.path(), PAGE, Some("hero"), &req);
    assert_eq!(after.list_cache, ListCacheStatus::Rebuilt);
    assert_eq!(cache_diag_codes(&after), [STALE]);
    assert_ne!(after.output.png_sha256, stored.output.png_sha256);
    let uncached = render(dir.path(), PAGE, Some("hero"), &off(&req));
    assert_eq!(picture_difference(&uncached, &after), Vec::<&str>::new());
}

fn compiled_and_sidecar(
    root: &Path,
    res: &RenderResult,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let fig = root.join(&res.artifact.path);
    let diag = fig.with_extension("diag.json");
    assert!(fig.is_file(), "no compiled fig at {}", fig.display());
    (fig, diag)
}

fn list_dir(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn changed_damaged_and_deleted_compile_diagnostics_miss() {
    let changes: [Option<&str>; 3] = [
        Some("[{\"code\":\"Added\",\"node_id\":null,\"message\":\"by hand\"}]"),
        Some("{ not json"),
        None,
    ];
    for change in changes {
        let dir = TempDir::new().expect("tempdir");
        // Without ids the compiler has something to say, so the sidecar file exists.
        write_file(
            dir.path(),
            "a.akdesign",
            b"design \"a\" version=1 {\n  artboard \"A\" id=\"a\" w=40 h=40 fill=#ff0000 {\n    text \"hang\" id=\"t\" w=30 h=12 size=10 fill=#000000 hanging-punctuation=true\n  }\n}\n",
        );
        let before = prime(dir.path(), "a.akdesign", None);
        let (fig, diag) = compiled_and_sidecar(dir.path(), &before);
        assert!(
            diag.is_file(),
            "no sidecar beside {}: {:?}",
            fig.display(),
            list_dir(fig.parent().expect("parent"))
        );
        match change {
            Some(text) => fs::write(&diag, text).expect("change sidecar"),
            None => fs::remove_file(&diag).expect("remove sidecar"),
        }
        must_rebuild(dir.path(), "a.akdesign", None);
    }
}

#[test]
fn changed_and_deleted_compiled_fig_miss() {
    for delete in [false, true] {
        let (dir, _) = features_workspace();
        let before = prime(dir.path(), FEATURES, Some("fx"));
        let (fig, _) = compiled_and_sidecar(dir.path(), &before);
        if delete {
            fs::remove_file(&fig).expect("remove compiled fig");
        } else {
            let mut bytes = fs::read(&fig).expect("read compiled fig");
            let at = bytes.len() / 2;
            bytes[at] ^= 0x55;
            fs::write(&fig, bytes).expect("damage compiled fig");
        }
        let req = RenderRequest::default();
        let cached = engine(dir.path()).render(FEATURES, Some("fx"), &req);
        let uncached = engine(dir.path()).render(FEATURES, Some("fx"), &off(&req));
        match (cached, uncached) {
            (Ok(a), Ok(b)) => {
                assert_ne!(
                    a.list_cache,
                    ListCacheStatus::Hit,
                    "served a hit (delete={delete})"
                );
                assert_eq!(picture_difference(&a, &b), Vec::<&str>::new());
            }
            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
            (a, b) => panic!(
                "delete={delete}: cached {:?}, uncached {:?}",
                a.map(|r| r.list_cache),
                b.map(|r| r.list_cache)
            ),
        }
    }
}

#[test]
fn fig_rewritten_in_place_with_same_length_and_restored_mtime_misses() {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    let path = dir.path().join("k.fig");
    fs::copy(fixture, &path).expect("copy");
    let mtime = fs::metadata(&path)
        .expect("metadata")
        .modified()
        .expect("mtime");
    must_miss(dir.path(), "k.fig", Some("100:7"), || {
        let mut bytes = fs::read(&path).expect("read");
        // A byte of the file's own preview, which no render reads.
        let preview = read_zip_archive(&bytes).expect("zip")["thumbnail.png"].clone();
        let at = bytes
            .windows(preview.len())
            .position(|w| w == preview.as_slice())
            .expect("preview is stored");
        bytes[at + preview.len() / 2] ^= 1;
        fs::write(&path, &bytes).expect("rewrite");
        let file = File::options().write(true).open(&path).expect("open");
        file.set_modified(mtime).expect("restore mtime");
        assert_eq!(
            fs::metadata(&path).expect("metadata").modified().ok(),
            Some(mtime)
        );
    });
}

#[test]
fn font_loaded_at_run_time_misses() {
    let (dir, _) = features_workspace();
    let req = RenderRequest::default();
    prime(dir.path(), FEATURES, Some("text"));
    let loaded = engine(dir.path());
    let font =
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter-Regular.ttf"))
            .expect("font");
    assert!(
        !loaded
            .shaper()
            .try_load_font_bytes(font)
            .expect("load font")
            .is_empty()
    );
    let res = loaded
        .render(FEATURES, Some("text"), &req)
        .expect("render with the font");
    assert_eq!(
        res.list_cache,
        ListCacheStatus::Stored,
        "{:?}",
        brief(&res.output.diagnostics)
    );
    let uncached = loaded
        .render(FEATURES, Some("text"), &off(&req))
        .expect("uncached with the font");
    assert_eq!(picture_difference(&uncached, &res), Vec::<&str>::new());
}

#[test]
fn every_key_input_of_the_request_misses_and_the_first_entry_still_hits() {
    let (dir, _) = features_workspace();
    let base = RenderRequest::default;
    let mut overlay = ThemeOverlay::default();
    overlay
        .active_modes
        .insert("Theme".to_owned(), "dark".to_owned());
    let variants: Vec<(&str, RenderRequest)> = vec![
        (
            "scale",
            RenderRequest {
                scale: 1.25,
                ..base()
            },
        ),
        (
            "max_edge",
            RenderRequest {
                max_edge: Some(100),
                ..base()
            },
        ),
        (
            "background",
            RenderRequest {
                background: Some(ColorRgba::new(0.0, 0.0, 0.0, 1.0)),
                ..base()
            },
        ),
        (
            "rounding",
            RenderRequest {
                rounding: FigmaRounding::Plugin,
                ..base()
            },
        ),
        (
            "kernel",
            RenderRequest {
                look: BlurLook {
                    kernel: match BlurLook::DEFAULT.kernel {
                        BlurKernel::Tent => BlurKernel::Gaussian,
                        BlurKernel::Gaussian => BlurKernel::Tent,
                    },
                    ..BlurLook::DEFAULT
                },
                ..base()
            },
        ),
        (
            "dither",
            RenderRequest {
                look: BlurLook {
                    dither: !BlurLook::DEFAULT.dither,
                    ..BlurLook::DEFAULT
                },
                ..base()
            },
        ),
        (
            "backend",
            RenderRequest {
                backend: RenderBackend::Auto,
                ..base()
            },
        ),
        (
            "overlay",
            RenderRequest {
                overlay: Some(overlay),
                ..base()
            },
        ),
        (
            "viewport",
            RenderRequest {
                viewport: Some(ViewportSpec {
                    name: None,
                    width: 500,
                    height: 400,
                    scale: 1.0,
                }),
                ..base()
            },
        ),
    ];
    prime(dir.path(), FEATURES, Some("fx"));
    let mut wrong = Vec::new();
    for (label, req) in &variants {
        let res = render(dir.path(), FEATURES, Some("fx"), req);
        if res.list_cache != ListCacheStatus::Stored {
            wrong.push(format!("{label}: {:?}", res.list_cache));
        }
    }
    let other_node = render(dir.path(), FEATURES, Some("fx.drop"), &base());
    assert_eq!(other_node.list_cache, ListCacheStatus::Stored, "node_id");
    assert_eq!(
        render(dir.path(), FEATURES, None, &base()).list_cache,
        ListCacheStatus::Stored,
        "no node_id"
    );
    fs::copy(dir.path().join(FEATURES), dir.path().join("copy.akdesign")).expect("copy");
    assert_eq!(
        render(dir.path(), "copy.akdesign", Some("fx"), &base()).list_cache,
        ListCacheStatus::Stored,
        "file path"
    );
    assert!(wrong.is_empty(), "{wrong:?}");
    assert_eq!(
        render(dir.path(), FEATURES, Some("fx"), &base()).list_cache,
        ListCacheStatus::Hit
    );
}

#[test]
fn engine_limits_budget_cap_and_raised_limits_miss() {
    // The manifest states a limit, so that a caller above it is reported as raised.
    let dir = split_workspace("\n[limits]\nmax_project_files = 100\n");
    let req = RenderRequest::default();
    prime(dir.path(), PAGE, Some("hero.card"));
    let mut lower_limit = DesignEngineConfig::default();
    lower_limit.limits.max_nodes -= 1;
    let mut lower_cap = DesignEngineConfig::default();
    lower_cap.limits.max_peak_request_bytes -= 1;
    let mut raised = DesignEngineConfig::default();
    raised.limits.max_project_files += 100;
    let not_allowed = DesignEngineConfig {
        allow_manifest_limits: false,
        ..DesignEngineConfig::default()
    };
    // Refusing the manifest's limits changes nothing here: its lower limit does not hold either way.
    for (label, config, expected) in [
        ("limit", lower_limit, ListCacheStatus::Stored),
        ("budget cap", lower_cap, ListCacheStatus::Stored),
        ("raised limits", raised, ListCacheStatus::Stored),
        ("manifest limits refused", not_allowed, ListCacheStatus::Hit),
    ] {
        let res = DesignEngine::with_config(dir.path(), config)
            .expect("engine")
            .render(PAGE, Some("hero.card"), &req)
            .expect("render");
        assert_eq!(res.list_cache, expected, "{label}");
    }
}

#[test]
fn unrelated_new_files_still_hit() {
    let (dir, _) = features_workspace();
    let dir2 = split_workspace("");
    for (root, file, target) in [
        (dir.path(), FEATURES, "fx"),
        (dir2.path(), PAGE, "hero.card"),
    ] {
        let first = prime(root, file, Some(target));
        write_file(root, "out.png", &first.output.png_bytes);
        write_file(root, ".gitignore", b".akort/\n");
        write_file(root, "notes.md", b"notes\n");
        write_file(root, "themes/unused.akdesign", b"not even a design");
        let res = render(root, file, Some(target), &RenderRequest::default());
        assert_eq!(
            res.list_cache,
            ListCacheStatus::Hit,
            "{file}: {:?}",
            brief(&res.output.diagnostics)
        );
    }
}

#[test]
fn noise_overrides_bypass_the_cache() {
    let (dir, _) = features_workspace();
    let req = RenderRequest::default();
    let plain = prime(dir.path(), FEATURES, Some("grain"));
    let stored: Vec<Vec<u8>> = entries(dir.path())
        .iter()
        .map(|p| fs::read(p).expect("entry"))
        .collect();
    let eng = engine(dir.path());
    type Wrap<'a> = &'a dyn Fn(&dyn Fn() -> RenderResult) -> RenderResult;
    let noise: Wrap = &|f| with_noise_and_texture_enabled(false, f);
    let noise_on: Wrap = &|f| with_noise_and_texture_enabled(true, f);
    let seeds: Wrap = &|f| with_seed_numbers(&[(0, 0, [1.0, 2.0, 3.0])], f);
    for (label, wrap) in [
        ("noise off", noise),
        ("noise on", noise_on),
        ("seeds", seeds),
    ] {
        let res = wrap(&|| eng.render(FEATURES, Some("grain"), &req).expect("render"));
        let uncached = wrap(&|| {
            eng.render(FEATURES, Some("grain"), &off(&req))
                .expect("render")
        });
        assert_eq!(res.list_cache, ListCacheStatus::Unavailable, "{label}");
        assert_eq!(
            cache_diag_codes(&res),
            ["DisplayListCacheUnavailable"],
            "{label}"
        );
        assert_eq!(
            picture_difference(&uncached, &res),
            Vec::<&str>::new(),
            "{label}"
        );
    }
    let now: Vec<Vec<u8>> = entries(dir.path())
        .iter()
        .map(|p| fs::read(p).expect("entry"))
        .collect();
    assert_eq!(stored, now, "an override wrote an entry");
    let again = render(dir.path(), FEATURES, Some("grain"), &req);
    assert_eq!(again.list_cache, ListCacheStatus::Hit);
    assert_eq!(picture_difference(&plain, &again), Vec::<&str>::new());
    clear_entries(dir.path());
}

#[test]
fn sidecar_diagnostics_over_effective_project_cap_are_not_stored() {
    let dir = TempDir::new().expect("tempdir");
    let source = concat!(
        "design \"cap\" version=1 {\n",
        "  artboard \"A\" id=\"a\" w=80 h=80 fill=#ffffff {\n",
        "    text \"1\" id=\"t1\" w=20 h=10 size=10 fill=#000000 hanging-punctuation=true\n",
        "    text \"2\" id=\"t2\" w=20 h=10 size=10 fill=#000000 hanging-punctuation=true\n",
        "    text \"3\" id=\"t3\" w=20 h=10 size=10 fill=#000000 hanging-punctuation=true\n",
        "    text \"4\" id=\"t4\" w=20 h=10 size=10 fill=#000000 hanging-punctuation=true\n",
        "    text \"5\" id=\"t5\" w=20 h=10 size=10 fill=#000000 hanging-punctuation=true\n",
        "  }\n",
        "}\n",
    );
    assert!(
        source.len() < 600,
        "source must fit under 600-byte cap: {}",
        source.len()
    );
    write_file(dir.path(), "cap.akdesign", source.as_bytes());

    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_project_total_bytes = 600;
    let eng = DesignEngine::with_config(dir.path(), cfg.clone()).expect("engine");
    let req = RenderRequest::default();

    let first = eng
        .render("cap.akdesign", None, &req)
        .expect("first cold render");
    let (_, diag_path) = compiled_and_sidecar(dir.path(), &first);
    let sidecar_len = fs::metadata(&diag_path).expect("sidecar metadata").len();
    assert!(
        sidecar_len > 600,
        "sidecar must exceed 600-byte project cap, got {sidecar_len}"
    );
    assert_eq!(
        first.list_cache,
        ListCacheStatus::Unavailable,
        "frame must not be stored when uncached sidecar reader rejects it: {:?}",
        brief(&first.output.diagnostics)
    );
    assert_eq!(cache_diag_codes(&first), ["DisplayListCacheUnavailable"]);
    assert!(
        first.output.diagnostics.iter().any(|d| {
            d.code == "DisplayListCacheUnavailable" && d.message.contains("MAX_PROJECT_TOTAL_BYTES")
        }),
        "expected reason naming MAX_PROJECT_TOTAL_BYTES: {:?}",
        brief(&first.output.diagnostics)
    );
    assert!(
        entries(dir.path()).is_empty(),
        "no display-list cache entry may be written"
    );

    let eng2 = DesignEngine::with_config(dir.path(), cfg).expect("engine2");
    let second_err = eng2
        .render("cap.akdesign", None, &req)
        .expect_err("second render must match uncached limit failure");
    let off_err = eng2
        .render("cap.akdesign", None, &off(&req))
        .expect_err("uncached render must fail project total bytes cap");
    assert_eq!(second_err.to_string(), off_err.to_string());
    assert!(second_err.to_string().contains("MAX_PROJECT_TOTAL_BYTES"));
}
