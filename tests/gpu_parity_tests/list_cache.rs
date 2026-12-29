//! A GPU render from the display-list cache equals an uncached GPU render in every byte.

use std::ffi::OsStr;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use akort_design::engine::{
    DesignEngine, DesignEngineConfig, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
use akort_design::ir::{BlurKernel, BlurLook, FigmaRounding};
use akort_design::limits::DesignLimits;
use akort_design::linker::sha256_hex;
use akort_design::raster::{RenderBackend, ResolvedRenderBackend};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;

use crate::{assert_same_bytes, require_gpu_or_skip, skip::notice};

const FILE: &str = "main.akdesign";
const SLICED_DIR: &str = "AKORT_LIST_CACHE_TEST_SLICED_DIR";
const CHILD_DIR: &str = "AKORT_LIST_CACHE_TEST_CHILD_DIR";

fn request(backend: RenderBackend, list_cache: ListCacheMode) -> RenderRequest {
    RenderRequest {
        backend,
        list_cache,
        ..RenderRequest::default()
    }
}

/// Both scales, both roundings, both kernels.
fn variants() -> [RenderRequest; 2] {
    let first = request(RenderBackend::Gpu, ListCacheMode::ReadWrite);
    let second = RenderRequest {
        scale: 2.0,
        rounding: FigmaRounding::Plugin,
        look: BlurLook {
            kernel: BlurKernel::Gaussian,
            ..BlurLook::DEFAULT
        },
        ..first.clone()
    };
    [first, second]
}

fn off(req: &RenderRequest) -> RenderRequest {
    RenderRequest {
        list_cache: ListCacheMode::Off,
        ..req.clone()
    }
}

fn render(root: &Path, file: &str, node: Option<&str>, req: &RenderRequest) -> RenderResult {
    DesignEngine::new(root)
        .expect("engine")
        .render(file, node, req)
        .unwrap_or_else(|error| panic!("{file} {node:?} {:?}: {error}", req.backend))
}

fn entries(root: &Path) -> usize {
    let Ok(dir) = fs::read_dir(root.join(".akort/design-cache/dl")) else {
        return 0;
    };
    dir.filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "akdl"))
        .count()
}

fn assert_equal(label: &str, got: &RenderResult, want: &RenderResult) {
    let (g, w) = (&got.output, &want.output);
    assert_same_bytes(label, &g.image, &w.image);
    assert_eq!(g.png_sha256, w.png_sha256, "{label}: png_sha256");
    assert_eq!(g.png_bytes, w.png_bytes, "{label}: png bytes");
    assert_eq!(g.scale_applied, w.scale_applied, "{label}: scale");
    assert_eq!(g.backend_used, w.backend_used, "{label}: backend");
    assert_eq!(g.diagnostics, w.diagnostics, "{label}: diagnostics");
    assert_eq!(got.artifact, want.artifact, "{label}: artifact");
}

/// Off, first store and a hit from a new engine; returns the uncached and the hit.
fn off_store_hit(
    label: &str,
    root: &Path,
    file: &str,
    node: Option<&str>,
    req: &RenderRequest,
) -> (RenderResult, RenderResult) {
    // The source is compiled once before, so that `Off` answers `cache_hit: true` too.
    render(root, file, node, &off(req));
    let uncached = render(root, file, node, &off(req));
    assert_eq!(uncached.list_cache, ListCacheStatus::Off, "{label}");
    assert_eq!(
        uncached.output.backend_used,
        ResolvedRenderBackend::Gpu,
        "{label}: {:?}",
        uncached.output.diagnostics
    );
    let stored = render(root, file, node, req);
    assert_eq!(
        stored.list_cache,
        ListCacheStatus::Stored,
        "{label}: {:?}",
        stored.output.diagnostics
    );
    assert_equal(&format!("{label} stored"), &stored, &uncached);
    let hit = render(root, file, node, req);
    assert_eq!(
        hit.list_cache,
        ListCacheStatus::Hit,
        "{label}: {:?}",
        hit.output.diagnostics
    );
    assert_equal(&format!("{label} hit"), &hit, &uncached);
    let mut codes: Vec<_> = uncached
        .output
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect();
    codes.dedup();
    notice(&format!("list_cache HIT {label} {codes:?}"));
    (uncached, hit)
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let v = |a: u32, b: u32| ((x * a + y * b) % 251) as u8;
        *px = Rgba([v(7, 3), v(5, 11), v(13, 2), 255 - v(1, 1) / 3]);
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

/// A single-file design; `{IMG}` in `body` names a stored image of `image` pixels.
fn design(size: [u32; 2], image: [u32; 2], body: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let bytes = png(image[0], image[1]);
    let hash = sha256_hex(&bytes);
    fs::create_dir_all(dir.path().join("assets")).expect("assets dir");
    fs::write(dir.path().join(format!("assets/{hash}.png")), bytes).expect("asset");
    let [w, h] = size;
    let source = format!(
        "design \"T2\" version=1 {{\n page \"P\" id=\"p\" {{\n artboard \"A\" id=\"a\" x=0 y=0 w={w} h={h} fill=#f8fafc {{\n{}\n }}\n }}\n}}\n",
        body.replace("{IMG}", &hash)
    );
    fs::write(dir.path().join(FILE), source).expect("source");
    dir
}

/// The page and each of `nodes`, under both variants.
fn case(name: &str, dir: &TempDir, nodes: &[&str]) {
    let targets = std::iter::once(None).chain(nodes.iter().copied().map(Some));
    for node in targets {
        for req in variants() {
            let label = format!("{name} {} @{}", node.unwrap_or("page"), req.scale);
            off_store_hit(&label, dir.path(), FILE, node, &req);
        }
    }
}

const BACKDROP: &str = r##"
  rect "r1" id="bg.r" x=10 y=10 w=150 h=200 fill=#ef4444
  ellipse "e1" id="bg.e" x=90 y=60 w=200 h=160 fill=#2563eb
  text "Backdrop text 0123456789" id="bg.t" x=20 y=100 w=280 h=30 size=22 fill=#111827
"##;

#[test]
fn list_cache_text_fills_and_missing_glyphs() {
    if !require_gpu_or_skip("list_cache_text_fills_and_missing_glyphs") {
        return;
    }
    let body = r##"
  text "Ship it 🚀✨ fil AVATAR" id="t1" x=8 y=8 w=300 h=40 size=24 fill=#111827
  text "Gradient 👩‍👩‍👧 text" id="t2" x=8 y=60 w=300 h=50 size=30 {
    fill linear(#ff0000 0, #0000ff 1)
  }
  rect "grad" id="g" x=8 y=130 w=140 h=90 radius=14 {
    fill radial(#ffff00 0, #00ff88 0.5, #4400aa 1)
    fill #ff000040 blend=multiply
    stroke #0f172a weight=3
  }
  ellipse "ang" id="g2" x=160 y=130 w=90 h=90 {
    fill angular(#000000 0, #ffffff 1)
  }
"##;
    case("text", &design([320, 240], [8, 8], body), &["t1", "g"]);
}

#[test]
fn list_cache_images_tiled_and_filtered() {
    if !require_gpu_or_skip("list_cache_images_tiled_and_filtered") {
        return;
    }
    let body = r##"
  rect "fill" id="i1" x=8 y=8 w=140 h=100 radius=12 {
    fill image "{IMG}"
  }
  rect "tile" id="i2" x=160 y=8 w=150 h=100 {
    fill image "{IMG}" scale=tile scaling-factor=0.5
  }
  rect "filtered" id="i3" x=8 y=120 w=140 h=100 {
    fill image "{IMG}" filters=[0.3, -0.2, 0.5, 0.2, -0.1, 0.1, -0.3] opacity=0.8
  }
  ellipse "fit" id="i4" x=160 y=120 w=150 h=100 {
    fill image "{IMG}" scale=fit rotation=90
  }
"##;
    case("images", &design([320, 240], [96, 64], body), &["i2", "i3"]);
}

#[test]
fn list_cache_images_very_large() {
    if !require_gpu_or_skip("list_cache_images_very_large") {
        return;
    }
    let body = r##"
  rect "big" id="big" x=4 y=4 w=4592 h=892 {
    fill image "{IMG}"
  }
  frame "blurred" id="veil" x=200 y=100 w=4200 h=700 fill=#ffffff30 {
    backdrop-blur 24
  }
"##;
    case("sliced", &design([4600, 900], [4600, 900], body), &[]);
}

#[test]
fn list_cache_shadows_and_blurs() {
    if !require_gpu_or_skip("list_cache_shadows_and_blurs") {
        return;
    }
    let body = format!(
        "{BACKDROP}{}",
        r##"
  rect "drop" id="s1" x=20 y=20 w=90 h=60 fill=#ffffff radius=10 {
    shadow x=4 y=8 blur=14 spread=2 color=#00000080
  }
  rect "inner" id="s2" x=130 y=20 w=90 h=60 fill=#fde68a radius=10 {
    inner-shadow x=3 y=5 blur=10 color=#000000a0
  }
  rect "layer" id="b1" x=230 y=20 w=70 h=60 fill=#10b981 {
    blur 9
  }
  rect "back" id="b2" x=30 y=100 w=120 h=80 fill=#ffffff40 {
    backdrop-blur 12
  }
  rect "prog" id="b3" x=170 y=100 w=120 h=120 fill=#8b5cf6 {
    blur 16 start-radius=0 start=[0.5, 0] end=[0.5, 1]
  }
  rect "progback" id="b4" x=30 y=185 w=130 h=50 fill=#ffffff20 {
    backdrop-blur 20 start-radius=2 start=[0, 0.5] end=[1, 0.5]
  }
"##
    );
    case("effects", &design([320, 240], [8, 8], &body), &["s1", "b3"]);
}

#[test]
fn list_cache_glass_noise_and_texture() {
    if !require_gpu_or_skip("list_cache_glass_noise_and_texture") {
        return;
    }
    let body = format!(
        "{BACKDROP}{}",
        r##"
  frame "glass" id="gl" x=40 y=40 w=150 h=110 fill=#ffffff22 radius=30 {
    glass depth=16 refraction=0.9 light=0.7 angle=30 dispersion=0.6 frost=4
  }
  rect "mono" id="n1" x=200 y=10 w=100 h=60 fill=#64748b {
    noise mono size=2 density=0.6 color=#000000
  }
  rect "duo" id="n2" x=200 y=80 w=100 h=60 fill=#f97316 {
    noise duo size=1 density=0.5 color=#000000 secondary-color=#00ff00
  }
  rect "multi" id="n3" x=200 y=150 w=100 h=60 fill=#0ea5e9 {
    noise multi size=3 density=0.7 opacity=0.8
  }
  rect "tex" id="tx" x=40 y=160 w=130 h=70 fill=#a855f7 radius=16 {
    texture size=3 radius=6 clip=false
  }
"##
    );
    case("glass", &design([320, 240], [8, 8], &body), &["gl", "tx"]);
}

#[test]
fn list_cache_patterns() {
    if !require_gpu_or_skip("list_cache_patterns") {
        return;
    }
    let body = r##"
  frame "src" id="src" x=0 y=0 w=24 h=24 fill=#fde047 {
    ellipse "dot" id="dot" x=4 y=4 w=14 h=14 fill=#be123c
    rect "img" id="pimg" x=12 y=12 w=12 h=12 {
      fill image "{IMG}"
    }
  }
  rect "grid" id="pa" x=30 y=10 w=130 h=100 radius=12 {
    fill pattern "src" tile=grid scale=0.75 spacing=[4, 6]
  }
  ellipse "hex" id="pb" x=170 y=10 w=140 h=100 {
    fill pattern "src" tile=horizontal-hexagonal align-x=center align-y=end
  }
  text "PATTERN" id="pt" x=10 y=130 w=300 h=80 size=64 weight=800 {
    fill pattern "src" scale=0.5
  }
"##;
    case("patterns", &design([320, 240], [8, 8], body), &["pa"]);
}

#[test]
fn list_cache_clips_and_masks() {
    if !require_gpu_or_skip("list_cache_clips_and_masks") {
        return;
    }
    let mut body = String::from(
        r##"
  frame "clip" id="cl" x=8 y=8 w=90 h=90 radius=20 clip=true fill=#e2e8f0 {
    ellipse "over" id="cl.e" x=40 y=40 w=90 h=90 fill=#dc2626
  }
"##,
    );
    for (i, kind) in ["alpha", "vector", "luminance"].into_iter().enumerate() {
        let x = 8 + i * 104;
        body.push_str(&format!(
            r##"
  group "g{kind}" id="g.{kind}" x={x} y=110 w=96 h=96 {{
    ellipse "mask" id="m.{kind}" x=6 y=6 w=80 h=80 fill=#80c040c0 mask={kind}
    rect "content" id="c.{kind}" x=0 y=0 w=96 h=96 {{
      fill linear(#000000 0, #00aaff 1)
      blur 2
    }}
  }}
"##
        ));
    }
    let dir = design([320, 240], [8, 8], &body);
    case("masks", &dir, &["cl", "g.alpha", "g.luminance"]);
}

#[test]
fn list_cache_booleans_and_instances() {
    if !require_gpu_or_skip("list_cache_booleans_and_instances") {
        return;
    }
    let mut body = String::from(
        r##"
  component "Chip" id="chip" x=8 y=8 w=120 h=34 fill=#2563eb radius=8 {
    text "Label" id="chip.label" x=8 y=6 w=100 h=22 size=14 fill=#ffffff
    rect "dot" id="chip.dot" x=104 y=12 w=10 h=10 fill=#22c55e
  }
  instance "Chip" id="i1" component="chip" x=140 y=8 w=120 h=34 {
    override "chip.label" text="Other 🎉"
    override "chip.dot" fill=#ef4444
  }
  instance "Chip" id="i2" component="chip" x=140 y=50 w=120 h=34 {
    override "chip.dot" visible=false
  }
"##,
    );
    for (i, op) in ["union", "subtract", "intersect", "exclude"]
        .into_iter()
        .enumerate()
    {
        let x = 8 + i * 78;
        body.push_str(&format!(
            r##"
  boolean "b{op}" id="b.{op}" op={op} x={x} y=110 w=70 h=70 fill=#7c3aed {{
    rect "r" id="br.{op}" x=0 y=0 w=45 h=45
    ellipse "e" id="be.{op}" x=22 y=22 w=45 h=45
  }}
"##
        ));
    }
    let dir = design([320, 200], [8, 8], &body);
    case("shapes", &dir, &["i1", "b.subtract", "chip.label"]);
}

#[test]
fn list_cache_fixtures() {
    if !require_gpu_or_skip("list_cache_fixtures") {
        return;
    }
    let dir = TempDir::new().expect("tempdir");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let files: [(&str, &[Option<&str>]); 4] = [
        ("kitchen_sink.fig", &[None, Some("100:30"), Some("100:7")]),
        ("openpencil_golden.fig", &[None]),
        ("mode_override_ref.fig", &[None]),
        ("minimal.akdesign", &[None, Some("header")]),
    ];
    for (file, nodes) in files {
        fs::copy(fixtures.join(file), dir.path().join(file)).expect("copy fixture");
        for node in nodes {
            for req in variants() {
                let label = format!("{file} {} @{}", node.unwrap_or("page"), req.scale);
                off_store_hit(&label, dir.path(), file, *node, &req);
            }
        }
    }
}

const PLAIN: &str = r##"
  rect "r" id="r" x=8 y=8 w=120 h=80 fill=#ef4444 radius=16
  ellipse "e" id="e" x=100 y=50 w=120 h=90 fill=#2563eb80
  rect "s" id="s" x=30 y=130 w=200 h=60 fill=#ffffff radius=8 {
    shadow y=6 blur=12 color=#00000070
  }
"##;

#[test]
fn list_cache_hit_equals_the_uncached_cpu_picture() {
    if !require_gpu_or_skip("list_cache_hit_equals_the_uncached_cpu_picture") {
        return;
    }
    let dir = design([256, 200], [8, 8], PLAIN);
    for req in variants() {
        let label = format!("cpu parity @{}", req.scale);
        let (_, hit) = off_store_hit(&label, dir.path(), FILE, None, &req);
        let cpu_req = RenderRequest {
            backend: RenderBackend::Cpu,
            ..off(&req)
        };
        let cpu = render(dir.path(), FILE, None, &cpu_req);
        assert_same_bytes(&label, &hit.output.image, &cpu.output.image);
    }
}

#[test]
fn list_cache_entry_of_one_requested_backend_is_not_used_by_another() {
    if !require_gpu_or_skip("list_cache_entry_of_one_requested_backend_is_not_used_by_another") {
        return;
    }
    let backends = [RenderBackend::Cpu, RenderBackend::Gpu, RenderBackend::Auto];
    for first in 0..backends.len() {
        let dir = design([256, 200], [8, 8], PLAIN);
        let order: Vec<_> = (0..3).map(|i| backends[(first + i) % 3]).collect();
        for (i, backend) in order.iter().enumerate() {
            let req = request(*backend, ListCacheMode::ReadWrite);
            let stored = render(dir.path(), FILE, None, &req);
            assert_eq!(stored.list_cache, ListCacheStatus::Stored, "{backend:?}");
            assert_eq!(entries(dir.path()), i + 1, "{backend:?}");
        }
        for backend in order {
            let req = request(backend, ListCacheMode::ReadWrite);
            let hit = render(dir.path(), FILE, None, &req);
            assert_eq!(hit.list_cache, ListCacheStatus::Hit, "{backend:?}");
            let want = match backend {
                RenderBackend::Cpu => ResolvedRenderBackend::Cpu,
                _ => ResolvedRenderBackend::Gpu,
            };
            assert_eq!(hit.output.backend_used, want, "{backend:?}");
            notice(&format!("list_cache HIT backend {backend:?}"));
        }
    }
}

/// Runs in a process of its own without a GPU, started by the test below.
#[test]
fn list_cache_auto_child_without_adapter() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = Path::new(&dir);
    let req = request(RenderBackend::Auto, ListCacheMode::ReadWrite);
    let cold = render(dir, FILE, None, &off(&req));
    assert_eq!(
        cold.output.backend_used,
        ResolvedRenderBackend::Cpu,
        "the adapter is not hidden"
    );
    let rebuilt = render(dir, FILE, None, &req);
    assert_eq!(
        rebuilt.list_cache,
        ListCacheStatus::Rebuilt,
        "{:?}",
        rebuilt.output.diagnostics
    );
    let mut diagnostics = rebuilt.output.diagnostics.clone();
    let last = diagnostics.pop().expect("a diagnostic");
    assert_eq!(last.code, "DisplayListCacheStale", "{last:?}");
    assert!(last.message.contains("Gpu"), "{last:?}");
    assert_eq!(diagnostics, cold.output.diagnostics);
    assert_same_bytes("drawn cold", &rebuilt.output.image, &cold.output.image);
    assert_eq!(rebuilt.output.png_sha256, cold.output.png_sha256);
    let hit = render(dir, FILE, None, &req);
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    assert_equal("cpu hit", &hit, &cold);
    notice("list_cache CHILD done");
}

#[test]
fn list_cache_auto_stores_by_gpu_and_is_drawn_cold_without_it() {
    let test = "list_cache_auto_stores_by_gpu_and_is_drawn_cold_without_it";
    if !require_gpu_or_skip(test) {
        return;
    }
    let dir = design([256, 200], [8, 8], PLAIN);
    for req in variants() {
        let req = RenderRequest {
            backend: RenderBackend::Auto,
            ..req
        };
        off_store_hit("auto", dir.path(), FILE, None, &req);
    }
    let hidden: &OsStr = "/nonexistent".as_ref();
    run_child(
        "list_cache::list_cache_auto_child_without_adapter",
        &[
            (CHILD_DIR, dir.path().as_os_str()),
            ("VK_ICD_FILENAMES", hidden),
            ("VK_DRIVER_FILES", hidden),
            ("__EGL_VENDOR_LIBRARY_FILENAMES", hidden),
        ],
    );
}

/// Runs in a process of its own that cuts every 2x frame, started by the test below.
#[test]
fn list_cache_sliced_child() {
    let Some(dir) = std::env::var_os(SLICED_DIR) else {
        return;
    };
    for req in variants() {
        let label = format!("forced slices @{}", req.scale);
        let (uncached, _) = off_store_hit(&label, Path::new(&dir), FILE, None, &req);
        let codes = &uncached.output.diagnostics;
        assert!(codes.iter().any(|d| d.code == "GpuTestSlices"), "{codes:?}");
    }
    notice("list_cache CHILD done");
}

#[test]
fn list_cache_frames_drawn_in_slices() {
    if !require_gpu_or_skip("list_cache_frames_drawn_in_slices") {
        return;
    }
    let body = r##"
  rect "img" id="i" x=8 y=8 w=600 h=440 {
    fill image "{IMG}"
  }
  rect "soft" id="s" x=80 y=60 w=420 h=300 fill=#2563eb80 {
    shadow y=12 blur=30 color=#000000a0
    backdrop-blur 14
  }
"##;
    let dir = design([640, 480], [600, 440], body);
    run_child(
        "list_cache::list_cache_sliced_child",
        &[
            (SLICED_DIR, dir.path().as_os_str()),
            ("AKORT_TEST_GPU_SLICE_BYTES", "4000000".as_ref()),
        ],
    );
}

fn run_child(test: &str, env: &[(&str, &OsStr)]) {
    let out = Command::new(std::env::current_exe().expect("test binary"))
        .args([test, "--exact", "--nocapture"])
        .envs(env.iter().copied())
        .env_remove("AKORT_REQUIRE_GPU")
        .output()
        .expect("child process");
    let text =
        String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("list_cache CHILD done"), "{text}");
    for line in text.lines().filter(|l| l.starts_with("list_cache HIT")) {
        notice(line);
    }
}

fn limited(root: &Path, budget: usize) -> DesignEngine {
    let config = DesignEngineConfig {
        limits: DesignLimits {
            max_peak_request_bytes: budget,
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    DesignEngine::with_config(root, config).expect("engine")
}

/// Every budget from too small to ample; returns what broke and how many 1x GPU frames were refused storage.
fn sweep(root: &Path, file: &str) -> (Vec<String>, usize) {
    let (mut broken, mut reduced) = (Vec::new(), 0);
    let mut budget = 4_usize << 20;
    while budget <= 400 << 20 {
        let mib = budget as f64 / f64::from(1 << 20);
        for scale in [1.0, 2.0] {
            let req = RenderRequest {
                scale,
                ..request(RenderBackend::Gpu, ListCacheMode::ReadWrite)
            };
            let at = format!("{file} {mib:.1} MiB @{scale}");
            let engine = limited(root, budget);
            let before = entries(root);
            let uncached = engine.render(file, Some("a"), &off(&req));
            let cached = engine.render(file, Some("a"), &req);
            let (uncached, cached) = match (uncached, cached) {
                (Ok(u), Ok(c)) => (u, c),
                (Err(_), Err(_)) => continue,
                (u, c) => {
                    broken.push(format!(
                        "{at}: Off {:?}, ReadWrite {:?}",
                        u.map(|r| r.output.backend_used).map_err(|e| e.to_string()),
                        c.map(|r| r.list_cache).map_err(|e| e.to_string())
                    ));
                    continue;
                }
            };
            let fallback = uncached
                .output
                .diagnostics
                .iter()
                .any(|d| d.code == "GpuSupersampleFallback");
            let mut diagnostics = cached.output.diagnostics.clone();
            if fallback || cached.list_cache == ListCacheStatus::Unavailable {
                notice(&format!(
                    "list_cache BUDGET {at}: {:?} 1x={fallback} {:?}",
                    cached.list_cache,
                    cached
                        .output
                        .diagnostics
                        .iter()
                        .map(|d| d.code.as_str())
                        .collect::<Vec<_>>()
                ));
            }
            if cached.list_cache == ListCacheStatus::Unavailable {
                let why = diagnostics.pop().expect("a diagnostic");
                assert_eq!(why.code, "DisplayListCacheUnavailable", "{at}: {why:?}");
                if entries(root) != before {
                    broken.push(format!("{at}: Unavailable but an entry was written"));
                }
                if fallback && why.message.contains("budget-bound") {
                    reduced += 1;
                }
            } else if fallback {
                broken.push(format!(
                    "{at}: a 1x fallback frame was {:?}",
                    cached.list_cache
                ));
            }
            if cached.output.png_sha256 != uncached.output.png_sha256
                || diagnostics != uncached.output.diagnostics
            {
                broken.push(format!(
                    "{at}: {:?} differs from Off: {:?} / {:?}",
                    cached.list_cache, diagnostics, uncached.output.diagnostics
                ));
            }
            if cached.list_cache == ListCacheStatus::Stored {
                let hit = limited(root, budget)
                    .render(file, Some("a"), &req)
                    .expect("hit");
                if hit.list_cache != ListCacheStatus::Hit
                    || hit.output.png_sha256 != uncached.output.png_sha256
                    || hit.output.diagnostics != uncached.output.diagnostics
                {
                    broken.push(format!(
                        "{at}: second run {:?} {:?}",
                        hit.list_cache, hit.output.diagnostics
                    ));
                }
                notice(&format!("list_cache HIT {at}"));
            }
        }
        budget += budget / 10;
    }
    (broken, reduced)
}

#[test]
fn list_cache_memory_limited_gpu_render_is_not_stored() {
    if !require_gpu_or_skip("list_cache_memory_limited_gpu_render_is_not_stored") {
        return;
    }
    // A tinted shadow over the whole frame and a blurred layer take textures of the size of the frame.
    let big = r##"
  ellipse "tinted" id="t" x=12 y=12 w=776 h=576 fill=#ffffff {
    shadow y=2 blur=4 color=#33803399
  }
  group "veil" id="v" x=40 y=40 w=700 h=500 opacity=0.6 {
    rect "soft" id="v.r" x=0 y=0 w=700 h=500 fill=#2563eb {
      blur 8
    }
  }
"##;
    let dir = design([800, 600], [8, 8], big);
    let compiled = render(
        dir.path(),
        FILE,
        Some("a"),
        &request(RenderBackend::Gpu, ListCacheMode::Off),
    );
    fs::copy(
        dir.path().join(&compiled.artifact.path),
        dir.path().join("compiled.fig"),
    )
    .expect("copy compiled fig");
    let mut broken = Vec::new();
    let mut reduced = 0;
    for file in [FILE, "compiled.fig"] {
        let (found, count) = sweep(dir.path(), file);
        notice(&format!(
            "list_cache sweep {file}: {count} 1x frames refused"
        ));
        broken.extend(found);
        reduced += count;
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
    assert!(reduced > 0, "no budget made the GPU draw at 1x");
}
