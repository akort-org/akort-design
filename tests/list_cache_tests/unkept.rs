//! Renders whose compiled `.fig` cannot be kept: same limits, same memory and same status as with a writable folder.

use std::fs;
use std::path::Path;

use akort_design::engine::{
    DesignEngine, DesignEngineConfig, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
use akort_design::error::{DesignError, DesignResult};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;

use crate::common::{add_asset, brief, engine, off, picture_difference, write_file};

const LIST_UNAVAILABLE: &str = "DisplayListCacheUnavailable";
const FIG_UNAVAILABLE: &str = "CompiledFigCacheUnavailable";

/// A file in place of the cache folder also stops a user who may write everywhere.
fn block_cache(root: &Path) {
    write_file(root, ".akort/design-cache", b"blocking file");
}

fn small_design() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "app.akdesign",
        br##"design "Small" version=1 {
  artboard "Card" id="card" x=0 y=0 w=16 h=16 fill=#2563eb
}
"##,
    );
    dir
}

/// Pixels that no codec makes smaller.
fn noise_png(seed: u32) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32 ^ seed.wrapping_mul(0x85eb_ca6b);
    let image = RgbaImage::from_fn(256, 256, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let [r, g, b, _] = state.to_le_bytes();
        Rgba([r, g, b, 255])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

fn design_with_unused_images() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let mut source = String::from(
        "design \"Pictures\" version=1 {\n  artboard \"Card\" id=\"card\" x=0 y=0 w=16 h=16 fill=#2563eb\n",
    );
    for i in 0..12_u32 {
        let hash = add_asset(dir.path(), &noise_png(i), "png");
        source.push_str(&format!(
            "  artboard \"P{i}\" id=\"p{i}\" x={} y=0 w=256 h=256 {{\n    rect \"I\" id=\"p{i}.i\" x=0 y=0 w=256 h=256 {{\n      fill image \"{hash}\"\n    }}\n  }}\n",
            100 + i * 300
        ));
    }
    source.push_str("}\n");
    write_file(dir.path(), "app.akdesign", source.as_bytes());
    dir
}

fn render_with(
    root: &Path,
    limits: DesignLimits,
    list_cache: ListCacheMode,
) -> DesignResult<RenderResult> {
    let config = DesignEngineConfig {
        limits,
        ..DesignEngineConfig::default()
    };
    let req = RenderRequest {
        list_cache,
        ..RenderRequest::default()
    };
    DesignEngine::with_config(root, config)
        .expect("engine")
        .render("app.akdesign", Some("card"), &req)
}

fn cache_codes(res: &RenderResult) -> Vec<&str> {
    let codes = res.output.diagnostics.iter().map(|d| d.code.as_str());
    codes
        .filter(|code| [LIST_UNAVAILABLE, FIG_UNAVAILABLE].contains(code))
        .collect()
}

/// Renders the same design with a writable and a blocked cache folder.
fn both(
    make: fn() -> TempDir,
    limits: DesignLimits,
    mode: ListCacheMode,
) -> [DesignResult<RenderResult>; 2] {
    let (writable, blocked) = (make(), make());
    block_cache(blocked.path());
    [writable, blocked].map(|dir| render_with(dir.path(), limits, mode))
}

#[test]
fn the_container_limit_refuses_the_same_file_with_and_without_a_cache_folder() {
    let limits = DesignLimits {
        max_fig_container_bytes: Some(64),
        ..DesignLimits::default()
    };
    for mode in [ListCacheMode::Off, ListCacheMode::ReadWrite] {
        let [kept, unkept] = both(small_design, limits, mode).map(|res| match res {
            Err(DesignError::LimitExceeded { limit, actual, max }) => (limit, actual, max),
            Err(other) => panic!("{mode:?}: {other}"),
            Ok(res) => panic!("{mode:?}: rendered, {:?}", brief(&res.output.diagnostics)),
        });
        assert_eq!(kept.0, "MAX_FIG_CONTAINER_BYTES");
        assert_eq!(unkept, kept, "{mode:?}");
    }
}

#[test]
fn the_input_limit_of_files_in_memory_does_not_apply_to_the_compiled_file() {
    let limits = DesignLimits {
        max_fig_input_bytes: 64,
        ..DesignLimits::default()
    };
    for mode in [ListCacheMode::Off, ListCacheMode::ReadWrite] {
        let [kept, unkept] = both(small_design, limits, mode).map(|res| res.expect("render"));
        assert_eq!(picture_difference(&kept, &unkept), Vec::<&str>::new());
        assert_eq!(unkept.artifact.sha256, kept.artifact.sha256, "{mode:?}");
        assert_eq!(unkept.artifact.bytes_len, kept.artifact.bytes_len);
    }
}

#[test]
fn images_that_are_not_drawn_need_no_more_memory_without_a_cache_folder() {
    let limits = DesignLimits {
        max_peak_request_bytes: 5_000_000,
        ..DesignLimits::default()
    };
    let [kept, unkept] = both(design_with_unused_images, limits, ListCacheMode::Off)
        .map(|res| res.expect("render under 5,000,000 bytes"));
    assert!(kept.artifact.bytes_len > 2_000_000, "the images are in it");
    assert_eq!(picture_difference(&kept, &unkept), Vec::<&str>::new());
}

#[test]
fn a_render_with_the_cache_off_says_off_and_reports_the_compiled_file_on_its_own() {
    let dir = small_design();
    block_cache(dir.path());
    let engine = engine(dir.path());
    let req = RenderRequest::default();
    let no_cache = engine
        .render("app.akdesign", Some("card"), &off(&req))
        .expect("off");
    let own_budget = engine
        .render_with_budget(
            "app.akdesign",
            Some("card"),
            &req,
            &RequestMemoryBudget::default(),
        )
        .expect("own budget");
    for (label, res) in [("off", &no_cache), ("own budget", &own_budget)] {
        assert_eq!(res.list_cache, ListCacheStatus::Off, "{label}");
        assert_eq!(cache_codes(res), [FIG_UNAVAILABLE], "{label}");
    }

    let cached = engine
        .render("app.akdesign", Some("card"), &req)
        .expect("cache on");
    assert_eq!(cached.list_cache, ListCacheStatus::Unavailable);
    assert_eq!(cache_codes(&cached), [LIST_UNAVAILABLE]);
    assert!(
        fs::metadata(dir.path().join(".akort/design-cache"))
            .expect("blocker")
            .is_file()
    );
}

#[test]
fn a_build_without_memory_for_its_buffer_opens_nothing() {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "app.akdesign",
        br##"design "T" version=1 {
  artboard "Card" id="card" x=0 y=0 w=200 h=60 {
    text "Hello" id="t" x=0 y=0 size=14
  }
}
"##,
    );
    let build = |cap: usize| {
        let limits = DesignLimits {
            max_peak_request_bytes: cap,
            ..DesignLimits::default()
        };
        let config = DesignEngineConfig {
            limits,
            ..DesignEngineConfig::default()
        };
        DesignEngine::with_config(dir.path(), config)
            .expect("engine")
            .compile_to_fig("app.akdesign", None, None)
    };
    // Everything before the writer fits into this, its buffer of 64 KiB does not.
    for cap in (840_000..=920_000).step_by(20_000) {
        let err = build(cap).expect_err("too little memory");
        assert!(matches!(err, DesignError::LimitExceeded { .. }), "{err}");
        assert!(!dir.path().join(".akort/design-cache").exists(), "{err}");
    }
}
