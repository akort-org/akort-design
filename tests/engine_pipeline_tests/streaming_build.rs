//! Streaming build pipeline tests.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use akort_design::engine::{DESIGN_CACHE_DIR, DesignEngine, DesignEngineConfig};
use akort_design::error::DesignResult;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AssetStore, CompiledFigArtifact, DerivedSymbolText, DerivedTextData, DerivedTextGlyph, NodeId,
    PluginDataRecord, PreservedFigData, SavedLayoutGeometry, WireGuid,
};
use akort_design::kiwi::convert::{FigImportSource, import_fig_source_with_budget_and_limits};
use akort_design::limits::{
    DesignLimits, MAX_FIG_INPUT_BYTES, MAX_IMAGE_ENCODED_BYTES, MAX_PEAK_REQUEST_BYTES,
    MAX_PROJECT_TOTAL_BYTES, RequestMemoryBudget,
};
use akort_design::linker::{
    load_preservation_sidecar, load_preservation_sidecar_with_budget,
    load_preservation_sidecar_with_budget_and_limits, sha256_hex, single_file_sidecar_path,
};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use crate::common::write_workspace_file;

const MIB: usize = 1024 * 1024;
/// Streaming must hold a 64 MiB peak even though `MAX_PEAK_REQUEST_BYTES` allows more.
const PEAK_CEILING_BYTES: usize = 64 * MIB;
const CHUNK: usize = 64 * 1024;
const PROJECTS_ENV: &str = "AKORT_STREAM_BUILD_PROJECTS";

struct Image {
    sha256: String,
    len: usize,
}

/// Stored (uncompressed) RGBA8 PNG of seeded noise, so the encoded size is predictable.
fn noise_png(seed: u64, width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0_u8; width as usize * height as usize * 4];
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    for chunk in data.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
    }
    let mut out = Vec::with_capacity(data.len() + data.len() / 1000 + 4096);
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::NoCompression);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(&data).expect("png data");
    writer.finish().expect("png end");
    out
}

fn write_asset(root: &Path, bytes: &[u8]) -> Image {
    let image = Image {
        sha256: sha256_hex(bytes),
        len: bytes.len(),
    };
    write_workspace_file(root, &format!("assets/{}.png", image.sha256), bytes);
    image
}

fn write_image_design(root: &Path, file: &str, images: &[Image]) {
    let mut nodes = String::new();
    for (i, image) in images.iter().enumerate() {
        nodes.push_str(&format!(
            "    image \"assets/{}.png\" id=\"board.img{i}\" x={} y=0 w=256 h=256\n",
            image.sha256,
            i * 260
        ));
    }
    let src = format!(
        "design \"Streaming\" version=1 {{\n  artboard \"Board\" id=\"board\" w=2048 h=512 fill=#111827 {{\n{nodes}  }}\n}}\n"
    );
    write_workspace_file(root, file, src.as_bytes());
}

fn hash_file(path: &Path) -> (String, usize) {
    let mut file = File::open(path).expect("open artifact");
    let mut sha = Sha256::new();
    let mut buf = vec![0_u8; CHUNK];
    let mut total = 0_usize;
    for _ in 0..=(1 << 20) {
        let n = file.read(&mut buf).expect("read artifact");
        if n == 0 {
            return (hex::encode(sha.finalize()), total);
        }
        sha.update(&buf[..n]);
        total += n;
    }
    panic!("artifact larger than the bounded read loop");
}

fn files_under(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let entry = entry.expect("dir entry");
            if entry.file_type().expect("file type").is_dir() {
                stack.push(entry.path());
            } else {
                out.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    out
}

fn assert_no_temp_files(root: &Path) {
    let left: Vec<String> = files_under(root)
        .into_iter()
        .filter(|path| path.contains(".akort-tmp-"))
        .collect();
    assert!(left.is_empty(), "temp files left behind: {left:?}");
}

fn assert_within_peak(stage: &str, budget: &RequestMemoryBudget) {
    assert!(
        budget.peak_bytes() <= PEAK_CEILING_BYTES,
        "{stage}: peak {} exceeds {PEAK_CEILING_BYTES}",
        budget.peak_bytes()
    );
}

/// Compiles under a fresh 64 MiB budget and checks the artifact against the file on disk.
fn compile_checked(engine: &DesignEngine, root: &Path, file: &str) -> CompiledFigArtifact {
    let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
    let artifact = engine
        .compile_to_fig_with_budget(file, None, None, &budget)
        .expect("compile");
    assert_within_peak("compile", &budget);
    assert_eq!(budget.current_bytes(), 0, "compile leaked reservations");
    let (sha256, len) = hash_file(&root.join(&artifact.path));
    assert_eq!(artifact.sha256, sha256);
    assert_eq!(artifact.bytes_len, len);
    assert_no_temp_files(root);
    artifact
}

fn drain_asset(assets: &AssetStore, sha256: &str) -> (String, usize) {
    let stream = assets
        .open(sha256)
        .expect("open imported asset")
        .expect("imported image is present");
    let mut reader = stream.reader;
    let mut sha = Sha256::new();
    let mut buf = vec![0_u8; CHUNK];
    let mut total = 0_usize;
    for _ in 0..=(1 << 20) {
        let n = reader.read(&mut buf).expect("read imported asset");
        if n == 0 {
            return (hex::encode(sha.finalize()), total);
        }
        sha.update(&buf[..n]);
        total += n;
    }
    panic!("asset larger than the bounded read loop");
}

// Expensive: writes, compiles and re-imports about 74 MiB of images.
#[test]
fn fig_over_64_mib_builds_under_peak_budget_and_reimports_every_image() {
    let dir = TempDir::new().expect("tempdir");
    let images: Vec<Image> = (0..5_u64)
        .map(|seed| {
            let png = noise_png(seed + 1, 1920, 1920);
            assert!(png.len() < MAX_IMAGE_ENCODED_BYTES);
            write_asset(dir.path(), &png)
        })
        .collect();
    let total: usize = images.iter().map(|image| image.len).sum();
    assert!(total > MAX_PROJECT_TOTAL_BYTES.max(64 * MIB));
    write_image_design(dir.path(), "big.akdesign", &images);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let artifact = compile_checked(&engine, dir.path(), "big.akdesign");
    assert!(!artifact.cache_hit);
    assert!(
        artifact.bytes_len > 64 * MIB,
        "fig is {}",
        artifact.bytes_len
    );

    let section = engine
        .fs()
        .open_section(&artifact.path)
        .expect("open fig section");
    let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
    let (doc, assets) = import_fig_source_with_budget_and_limits(
        FigImportSource::File(&section),
        &budget,
        &DesignLimits::default(),
    )
    .expect("import streamed fig");
    for image in &images {
        assert_eq!(
            drain_asset(&assets, &image.sha256),
            (image.sha256.clone(), image.len)
        );
    }
    assert_within_peak("import", &budget);
    drop((doc, assets));
    assert_eq!(budget.current_bytes(), 0, "import leaked reservations");
}

// Expensive: one PNG of about 17 MiB, compiled twice.
#[test]
fn png_over_16_mib_builds_deterministically_and_large_cached_fig_hits() {
    let dir = TempDir::new().expect("tempdir");
    let png = noise_png(77, 2048, 2176);
    assert!(png.len() > MAX_IMAGE_ENCODED_BYTES);
    let images = [write_asset(dir.path(), &png)];
    drop(png);
    write_image_design(dir.path(), "wide.akdesign", &images);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let cold = compile_checked(&engine, dir.path(), "wide.akdesign");
    assert!(!cold.cache_hit);
    assert!(cold.bytes_len > MAX_FIG_INPUT_BYTES);

    let warm = compile_checked(&engine, dir.path(), "wide.akdesign");
    assert!(warm.cache_hit);
    assert_eq!(
        (&warm.sha256, warm.bytes_len),
        (&cold.sha256, cold.bytes_len)
    );

    fs::remove_dir_all(dir.path().join(DESIGN_CACHE_DIR)).expect("delete design cache");
    let rebuilt = compile_checked(&engine, dir.path(), "wide.akdesign");
    assert!(!rebuilt.cache_hit);
    assert_eq!(
        (&rebuilt.sha256, rebuilt.bytes_len),
        (&cold.sha256, cold.bytes_len)
    );
}

#[test]
fn corrupt_asset_fails_compile_and_leaves_no_fig_or_temp_file() {
    let dir = TempDir::new().expect("tempdir");
    let images = [write_asset(dir.path(), &noise_png(3, 64, 64))];
    write_workspace_file(
        dir.path(),
        &format!("assets/{}.png", images[0].sha256),
        &noise_png(4, 64, 64),
    );
    write_image_design(dir.path(), "bad.akdesign", &images);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
    let result: DesignResult<CompiledFigArtifact> =
        engine.compile_to_fig_with_budget("bad.akdesign", None, None, &budget);
    let err = result.expect_err("content does not match the asset hash");
    println!("corrupt asset error: {err}");
    assert_eq!(budget.current_bytes(), 0);
    let figs: Vec<String> = files_under(dir.path())
        .into_iter()
        .filter(|path| path.ends_with(".fig"))
        .collect();
    assert!(figs.is_empty(), "failed compile left {figs:?}");
    assert_no_temp_files(dir.path());
}

/// Adds Umcode-scale preservation data under GUIDs the wire store does not use.
fn enlarge_to_umcode_scale(preserved: &mut PreservedFigData) {
    const SESSION: u32 = 900;
    let guid = |i: u32| WireGuid::new(SESSION, i);

    // 2,304 entries, 29,952 glyphs and about 2.5 MB of raw bytes.
    for i in 0..2_304_u32 {
        let glyphs = (0..13_u32)
            .map(|g| DerivedTextGlyph {
                commands_blob: g,
                position_x: Some(g as f32 * 7.375 + 0.125),
                position_y: Some(13.8125),
                rotation: 0.0,
                font_size: 14.0,
                first_character: Some(g),
                style_id: None,
                emoji_code_points: Vec::new(),
            })
            .collect();
        preserved.derived_text.insert(
            guid(i),
            DerivedTextData {
                glyphs,
                glyph_blobs: vec![0, 1, 2, 3],
                raw_kiwi_bytes: vec![0xab; 1_090],
                truncation_start_index: None,
                is_blank_layout: false,
                ..DerivedTextData::default()
            },
        );
    }
    for i in 0.. {
        if preserved.saved_geometry.len() >= 10_764 {
            break;
        }
        preserved.saved_geometry.insert(
            guid(i),
            SavedLayoutGeometry {
                size_x: 320.5,
                size_y: 48.25,
                ..Default::default()
            },
        );
    }
    for i in 0.. {
        if preserved.baseline_node_digests.len() >= 10_761 {
            break;
        }
        preserved
            .baseline_node_digests
            .insert(NodeId::new(format!("syn-node-{i}")), format!("{i:064x}"));
    }
    for i in 0.. {
        if preserved.source_to_wire.len() >= 10_762 {
            break;
        }
        preserved
            .source_to_wire
            .insert(NodeId::new(format!("syn-node-{i}")), guid(i));
    }
    // 7,713 guids carrying 10,000 records and about 1.28 MB of strings with escaped quotes.
    let pad = "p".repeat(92);
    for i in 0..7_713_u32 {
        let records = if i < 10_000 - 7_713 { 2 } else { 1 };
        preserved.plugin_data.insert(
            guid(i),
            (0..records)
                .map(|r| PluginDataRecord {
                    plugin_id: "akort.test".to_owned(),
                    key: format!("key-{r:04}"),
                    value: format!("{{\"id\":\"{i:05}\",\"v\":\"{pad}\"}}"),
                })
                .collect(),
        );
    }
}

fn seed_imported_workspace(work: &Path) -> DesignEngine {
    let seed = TempDir::new().expect("seed tempdir");
    let src = r#"design "Sidecar Scale" version=1 {
  artboard "Board" id="board" w=600 h=400 fill=#111827 {
    frame "Card" id="card" w=200 h=80 fill=#2563eb
    rect "Dot" id="dot" w=12 h=12 fill=#f3f4f6
  }
}
"#;
    write_workspace_file(seed.path(), "seed.akdesign", src.as_bytes());
    let seed_engine = DesignEngine::new(seed.path()).expect("seed engine");
    let compiled = seed_engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile seed");
    let fig = fs::read(seed.path().join(&compiled.path)).expect("read seed fig");
    write_workspace_file(work, "seed.fig", &fig);
    let engine = DesignEngine::new(work).expect("work engine");
    engine.import("seed.fig", "imported").expect("import seed");
    engine
}

// Expensive: serializes and parses a sidecar of 15 MB or more in a debug build.
#[test]
fn umcode_scale_sidecar_loads_and_compiles_under_peak_budget() {
    let work = TempDir::new().expect("work tempdir");
    let engine = seed_imported_workspace(work.path());
    let rel = single_file_sidecar_path("imported.akdesign");
    let (mut expected, _, _) = load_preservation_sidecar(engine.fs(), &rel)
        .expect("load imported sidecar")
        .expect("import writes a sidecar");
    assert_eq!(expected.schema_blob, KIWI_SCHEMA_BIN);
    assert!(!expected.wire_store.node_slices.is_empty());
    enlarge_to_umcode_scale(&mut expected);

    let raw = serde_json::to_vec_pretty(&expected).expect("serialize sidecar");
    let raw_len = raw.len();
    assert!(raw_len >= 15_000_000, "sidecar is only {raw_len} bytes");
    assert!(raw_len < MAX_PROJECT_TOTAL_BYTES);
    write_workspace_file(work.path(), &rel, &raw);
    drop(raw);

    let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
    let (loaded, _, byte_len) =
        load_preservation_sidecar_with_budget(engine.fs(), &rel, Some(&budget))
            .expect("load enlarged sidecar")
            .expect("sidecar exists");
    assert_eq!(byte_len, raw_len);
    assert!(
        loaded == expected,
        "enlarged sidecar did not load losslessly"
    );
    assert_within_peak("sidecar load", &budget);
    let retained = loaded.estimated_heap_bytes();
    assert!(
        budget.peak_bytes() < raw_len + retained,
        "load peak {} still includes a raw JSON buffer (raw {raw_len} + retained {retained})",
        budget.peak_bytes()
    );
    drop((loaded, expected));
    assert_eq!(budget.current_bytes(), 0);

    let artifact = compile_checked(&engine, work.path(), "imported.akdesign");
    assert!(!artifact.cache_hit);
}

#[test]
fn sidecar_with_backslash_value_keeps_plugin_data_and_derived_symbol_text() {
    let dir = TempDir::new().expect("tempdir");
    let mut expected = PreservedFigData::default();
    expected.plugin_data.insert(
        WireGuid::new(1, 2),
        vec![PluginDataRecord {
            plugin_id: "akort.test".to_owned(),
            key: "path".to_owned(),
            value: r#"C:\assets\"quoted"\n"#.to_owned(),
        }],
    );
    expected.derived_symbol_text.insert(
        "1:20/1:11".to_owned(),
        DerivedSymbolText {
            layout_width: Some(120.0),
            layout_height: Some(20.0),
            glyphs: vec![DerivedTextGlyph {
                commands_blob: 7,
                font_size: 16.0,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let raw = serde_json::to_vec_pretty(&expected).expect("serialize sidecar");
    let rel = single_file_sidecar_path("solo.akdesign");
    write_workspace_file(dir.path(), &rel, &raw);
    let engine = DesignEngine::new(dir.path()).expect("engine");

    let (loaded, digest, byte_len) = load_preservation_sidecar(engine.fs(), &rel)
        .expect("load sidecar")
        .expect("sidecar exists");
    assert_eq!(loaded.plugin_data, expected.plugin_data);
    assert_eq!(loaded.derived_symbol_text, expected.derived_symbol_text);
    assert_eq!((digest, byte_len), (sha256_hex(&raw), raw.len()));
}

fn copy_tree(from: &Path, to: &Path) {
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = stack.pop() {
        fs::create_dir_all(&dst).expect("create copy dir");
        for entry in fs::read_dir(&src).expect("read project dir") {
            let entry = entry.expect("dir entry");
            let target = dst.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                stack.push((entry.path(), target));
            } else {
                fs::copy(entry.path(), target).expect("copy project file");
            }
        }
    }
}

/// Copies the project into a fresh directory; the original is only read.
fn copy_project(source: &Path) -> (TempDir, String) {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .expect("project file name")
        .to_owned();
    let from = source.parent().expect("project dir");
    let dir = TempDir::new().expect("project copy");
    fs::copy(source, dir.path().join(&name)).expect("copy .akdesign");
    for extra in [single_file_sidecar_path(&name), "akdesign.toml".to_owned()] {
        if from.join(&extra).exists() {
            fs::copy(from.join(&extra), dir.path().join(&extra)).expect("copy project file");
        }
    }
    if from.join("assets").is_dir() {
        copy_tree(&from.join("assets"), &dir.path().join("assets"));
    }
    (dir, name)
}

fn report_stage(project: &Path, stage: &str, budget: &RequestMemoryBudget, detail: &str) {
    println!(
        "{}: {stage}: peak={} {detail}",
        project.display(),
        budget.peak_bytes()
    );
    assert_within_peak(stage, budget);
}

fn measure_project(source: &Path) {
    let (dir, file) = copy_project(source);
    let limits = DesignLimits::large_file();
    assert_eq!(limits.max_peak_request_bytes, MAX_PEAK_REQUEST_BYTES);
    let config = DesignEngineConfig {
        limits,
        ..DesignEngineConfig::default()
    };
    let engine = DesignEngine::with_config(dir.path(), config).expect("engine");

    let sidecar = single_file_sidecar_path(&file);
    if dir.path().join(&sidecar).exists() {
        let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
        let (loaded, _, byte_len) = load_preservation_sidecar_with_budget_and_limits(
            engine.fs(),
            &sidecar,
            Some(&budget),
            &limits,
        )
        .expect("load sidecar")
        .expect("sidecar exists");
        report_stage(source, "sidecar load", &budget, &format!("raw={byte_len}"));
        drop(loaded);
    } else {
        println!(
            "{}: sidecar load: NOT MEASURED, no sidecar",
            source.display()
        );
    }

    let mut cold = None;
    for (stage, expect_hit) in [("compile cold", false), ("compile warm", true)] {
        let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
        let artifact = engine
            .compile_to_fig_with_budget(&file, None, None, &budget)
            .expect(stage);
        assert_eq!(artifact.cache_hit, expect_hit, "{stage}");
        report_stage(
            source,
            stage,
            &budget,
            &format!("fig={}", artifact.bytes_len),
        );
        if let Some(previous) = &cold {
            assert_eq!(previous, &artifact.sha256);
        }
        cold = Some(artifact.sha256.clone());
        if expect_hit {
            let section = engine
                .fs()
                .open_section(&artifact.path)
                .expect("open fig section");
            let budget = RequestMemoryBudget::new(PEAK_CEILING_BYTES);
            let imported = import_fig_source_with_budget_and_limits(
                FigImportSource::File(&section),
                &budget,
                &limits,
            )
            .expect("import built fig");
            report_stage(
                source,
                "import",
                &budget,
                &format!("nodes={}", imported.0.nodes.len()),
            );
        }
    }
    assert_no_temp_files(dir.path());
}

#[test]
#[ignore = "needs AKORT_STREAM_BUILD_PROJECTS: colon-separated absolute .akdesign paths"]
fn measure_streaming_build_of_real_projects() {
    let raw = std::env::var(PROJECTS_ENV)
        .unwrap_or_else(|err| panic!("{PROJECTS_ENV} must be set: {err}"));
    let projects: Vec<&Path> = raw
        .split(':')
        .filter(|path| !path.is_empty())
        .map(Path::new)
        .collect();
    assert!(!projects.is_empty(), "{PROJECTS_ENV} names no project");
    for project in projects {
        assert!(project.is_absolute() && project.is_file(), "{project:?}");
        measure_project(project);
    }
}
