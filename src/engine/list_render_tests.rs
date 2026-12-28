//! Unit tests for display-list cache render wiring, hooks, and live patching.

use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage as DynRgbaImage};
use tempfile::TempDir;

use super::test_hooks::{
    Counters, counters, on_before_hit_replay, on_before_store, reset_counters,
};
use crate::edit::{EditOp, FillValue};
use crate::engine::cache::list_entry::{CHECKSUM_BYTES, EntryHead, FrameEntry, HEADER_BYTES};
use crate::engine::cache::list_store::{
    DIAG_CACHE_CORRUPT, DIAG_CACHE_STALE, DIAG_CACHE_UNAVAILABLE, LIST_CACHE_DIR,
    LIST_CACHE_EXTENSION,
};
use crate::engine::filter::enforce_frame_surface_limits;
use crate::engine::{
    DesignEngine, DesignEngineConfig, ListCacheMode, ListCacheStatus, RenderRequest,
};
use crate::error::DesignError;
use crate::fixtures::JETBRAINS_MONO_FONT_TTF;
use crate::ir::{ColorRgba, NodeId, RenderBackend, ResolvedRenderBackend};
use crate::kiwi::convert::{FigImportSource, import_fig_for_render};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, MAX_CPU_RENDER_PIXELS, RequestMemoryBudget};
use crate::linker::sha256_hex;
use crate::raster::display_list::codec::DL_CACHE_FORMAT_VERSION;
use crate::raster::display_list::live::{LivePatch, patch_display_list};
use crate::raster::display_list::{MAX_FRAME_METADATA_BYTES, NodeNotes, record_node_frame};
use crate::raster::exact::noise_field::{with_noise_and_texture_enabled, with_seed_numbers};
use crate::raster::frame::{FrameHead, render_frame};
use crate::raster::{RasterOptions, Rasterizer};

fn make_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let mut img = DynRgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let shift = ((x + y) % 16) as u8;
        *px = Rgba([color[0].saturating_add(shift), color[1], color[2], color[3]]);
    }
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, bytes).expect("write file");
}

fn list_akdl_files(root: &Path) -> Vec<std::path::PathBuf> {
    let dir = root.join(LIST_CACHE_DIR);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(LIST_CACHE_EXTENSION))
        })
        .collect();
    out.sort();
    out
}

fn simple_akdesign_workspace() -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    let source = r##"design "Unit" version=1 {
  page "Main" id="p.main" {
    artboard "Root" id="root" x=0 y=0 w=160 h=120 fill=#f8fafc clip=true {
      rect "Move" id="rect.move" x=16 y=16 w=40 h=32 fill=#2563eb
      frame "Fade" id="grp.fade" x=80 y=24 w=48 h=48 opacity=0.5 {
        rect "FadeA" id="rect.fade.a" x=0 y=0 w=24 h=48 fill=#dc2626
        rect "FadeB" id="rect.fade.b" x=24 y=0 w=24 h=48 fill=#f59e0b
      }
      text "Hello unit" id="txt.1" x=16 y=72 w=120 h=24 size=14 fill=#0f172a
    }
  }
}
"##;
    write_file(dir.path(), "main.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn fixture_fig_workspace(name: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    fs::copy(&src, dir.path().join(name)).expect("copy fig fixture");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

#[test]
fn hit_skips_parsing_and_layout_for_fig_and_akdesign() {
    let req = RenderRequest::default();

    let (_fig_dir, fig_engine) = fixture_fig_workspace("kitchen_sink.fig");
    reset_counters();
    let stored = fig_engine
        .render("kitchen_sink.fig", Some("100:7"), &req)
        .expect("cold fig render");
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);
    assert_eq!(
        counters(),
        Counters {
            cold_loads: 1,
            layout_and_records: 1,
            hit_replays: 0,
        }
    );

    reset_counters();
    let hit = fig_engine
        .render("kitchen_sink.fig", Some("100:7"), &req)
        .expect("warm fig render");
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    assert_eq!(
        counters(),
        Counters {
            cold_loads: 0,
            layout_and_records: 0,
            hit_replays: 1,
        }
    );
    assert_eq!(hit.output.png_sha256, stored.output.png_sha256);

    let (_ak_dir, ak_engine) = simple_akdesign_workspace();
    reset_counters();
    let stored_ak = ak_engine
        .render("main.akdesign", Some("root"), &req)
        .expect("cold akdesign render");
    assert_eq!(stored_ak.list_cache, ListCacheStatus::Stored);
    assert_eq!(
        counters(),
        Counters {
            cold_loads: 1,
            layout_and_records: 1,
            hit_replays: 0,
        }
    );

    reset_counters();
    let hit_ak = ak_engine
        .render("main.akdesign", Some("root"), &req)
        .expect("warm akdesign render");
    assert_eq!(hit_ak.list_cache, ListCacheStatus::Hit);
    assert_eq!(
        counters(),
        Counters {
            cold_loads: 0,
            layout_and_records: 0,
            hit_replays: 1,
        }
    );
    assert_eq!(hit_ak.output.png_sha256, stored_ak.output.png_sha256);
}

#[test]
fn decoded_list_takes_live_patch_identically_to_recorded_list() {
    let (_dir, engine) = simple_akdesign_workspace();
    let req = RenderRequest::default();
    let drawn = engine
        .draw("main.akdesign", Some("root"), &req, None, true)
        .expect("draw with keep_entry");
    let entry = drawn.entry.expect("kept FrameEntry");

    let budget = RequestMemoryBudget::new(DesignLimits::default().max_peak_request_bytes);
    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    let mut decoded = entry
        .list_with_nodes(&budget, &metadata)
        .expect("decode list with nodes");

    // Record a fresh list from the same compiled `.fig` so both lists originate from the exact same document.
    let limits = DesignLimits::default();
    let section = engine
        .open_fig_section(&drawn.result.artifact.path, &limits)
        .expect("open compiled fig");
    let (mut doc, assets) = import_fig_for_render(
        FigImportSource::File(&section),
        RenderScope::for_targets(Some(&["root"]), false, Some(1.0)),
        &budget,
        &limits,
    )
    .expect("import compiled fig");
    doc.mark_compiled_from_akdesign();
    let resolved = engine
        .resolve_linked_view_scoped(&doc, None, None, &limits, Some(&["root"]))
        .expect("resolve view");
    let asset_store = crate::assets::WorkspaceAssetStore::from_asset_store(assets);

    let ops = [
        EditOp::MoveNode {
            node: NodeId::new("rect.move"),
            x: 32.0,
            y: 28.0,
        },
        EditOp::SetFill {
            node: NodeId::new("rect.move"),
            index: 0,
            value: FillValue::Color(ColorRgba::new(0.1, 0.7, 0.3, 1.0)),
        },
        EditOp::SetOpacity {
            node: NodeId::new("grp.fade"),
            opacity: 0.25,
        },
    ];

    let peeked = engine.peek_manifest_under_fence().expect("peek manifest");
    let linked = engine
        .load_and_link_with_peeked(
            "main.akdesign",
            crate::ir::ParseMode::LosslessImport,
            Some(&budget),
            &peeked,
        )
        .expect("link main.akdesign");
    let head = entry.head().frame;
    let halo_pad = entry.head().halo_pad;
    let record_fresh = |d: &crate::ir::AkDesignDocument, r: &crate::ir::ResolvedView| {
        let tgt = crate::raster::resolve_standalone_target(d, r, &NodeId::new("root"))
            .expect("standalone target");
        let rast =
            Rasterizer::new_with_cosmic_shaper(d, r, &asset_store, engine.shaper(), engine.icons());
        let (list, _) = record_node_frame(
            rast.record_inputs(budget.clone()),
            &tgt,
            None,
            Some(1.0),
            NodeNotes::Details {
                sources: Some(&linked.source_index.node_to_file),
            },
            &metadata,
        )
        .expect("record fresh list");
        list
    };

    let mut cur_doc: crate::ir::AkDesignDocument = (*doc).clone();
    let mut cur_resolved = resolved;
    let mut applied_count = 0usize;
    for op in &ops {
        let p_dec =
            patch_display_list(&mut decoded, &cur_doc, &cur_resolved, op).expect("patch decoded");
        let LivePatch::Applied { dirty } = p_dec else {
            panic!("expected Applied for {op:?}, got {p_dec:?}");
        };
        let before_doc = cur_doc.clone();
        let before_resolved = cur_resolved;
        crate::edit::apply_to_document(&mut cur_doc, op).expect("apply op to doc");
        cur_resolved = engine
            .resolve_linked_view_scoped(&cur_doc, None, None, &limits, Some(&["root"]))
            .expect("resolve edited view");
        let fresh = record_fresh(&cur_doc, &cur_resolved);

        assert_eq!(
            decoded.crop_bounds, fresh.crop_bounds,
            "crop mismatch for {op:?}"
        );
        assert_eq!(
            decoded.commands, fresh.commands,
            "commands mismatch for {op:?}"
        );
        assert_eq!(decoded.nodes(), fresh.nodes(), "nodes mismatch for {op:?}");
        assert_eq!(
            decoded.node_details(),
            fresh.node_details(),
            "details mismatch for {op:?}"
        );
        assert_eq!(
            decoded.clip_scopes(),
            fresh.clip_scopes(),
            "clip scopes mismatch for {op:?}"
        );

        for scale in [1.0_f32, 2.0_f32] {
            let opts = RasterOptions {
                scale,
                budget: budget.clone(),
                ..RasterOptions::default()
            };
            let before_list = record_fresh(&before_doc, &before_resolved);
            let after_list = record_fresh(&cur_doc, &cur_resolved);
            let before_frame =
                render_frame(head, &opts, &asset_store, || Ok(before_list), &|| halo_pad)
                    .expect("render before");
            let after_frame =
                render_frame(head, &opts, &asset_store, || Ok(after_list), &|| halo_pad)
                    .expect("render after");
            let [crop_x, crop_y, ..] = decoded.crop_bounds;
            let px0 = ((dirty[0] - crop_x) * scale).floor() as i64;
            let py0 = ((dirty[1] - crop_y) * scale).floor() as i64;
            let px1 = ((dirty[2] - crop_x) * scale).ceil() as i64;
            let py1 = ((dirty[3] - crop_y) * scale).ceil() as i64;
            for y in 0..before_frame.image.height {
                for x in 0..before_frame.image.width {
                    let at = ((y * before_frame.image.width + x) * 4) as usize;
                    if before_frame.image.pixels[at..at + 4] != after_frame.image.pixels[at..at + 4]
                    {
                        assert!(
                            i64::from(x) >= px0
                                && i64::from(x) < px1
                                && i64::from(y) >= py0
                                && i64::from(y) < py1,
                            "changed pixel ({x}, {y}) at scale {scale} outside dirty {dirty:?} for {op:?}"
                        );
                    }
                }
            }
        }
        applied_count += 1;
    }
    assert_eq!(applied_count, ops.len());

    let final_fresh = record_fresh(&cur_doc, &cur_resolved);
    let opts = RasterOptions {
        budget: budget.clone(),
        ..RasterOptions::default()
    };
    let fresh_frame = render_frame(head, &opts, &asset_store, || Ok(final_fresh), &|| halo_pad)
        .expect("replay fresh recorded");
    let dec_frame = render_frame(head, &opts, &drawn.assets, || Ok(decoded), &|| halo_pad)
        .expect("replay patched decoded");
    assert_eq!(dec_frame.image.width, fresh_frame.image.width);
    assert_eq!(dec_frame.image.height, fresh_frame.image.height);
    assert_eq!(dec_frame.image.pixels, fresh_frame.image.pixels);
}

#[test]
fn font_loaded_before_store_prevents_storing() {
    let (dir, engine) = simple_akdesign_workspace();
    let engine = Arc::new(engine);
    let hook_engine = Arc::clone(&engine);
    let _guard = on_before_store(move || {
        let _ = hook_engine
            .shaper()
            .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec());
    });

    let res = engine
        .render("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("render succeeds despite font race");
    assert_eq!(res.list_cache, ListCacheStatus::Unavailable);
    assert!(
        res.output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_UNAVAILABLE && d.message.contains("fonts changed")),
        "{:?}",
        res.output.diagnostics
    );
    assert!(
        list_akdl_files(dir.path()).is_empty(),
        "no entry should be written when fonts moved"
    );
}

#[test]
fn font_loaded_before_hit_replay_drops_hit_and_falls_back_cold() {
    let (_dir, engine) = simple_akdesign_workspace();
    let engine = Arc::new(engine);
    let req = RenderRequest::default();

    let first = engine
        .render("main.akdesign", Some("root"), &req)
        .expect("initial store");
    assert_eq!(first.list_cache, ListCacheStatus::Stored);

    let hook_engine = Arc::clone(&engine);
    let _guard = on_before_hit_replay(move || {
        let _ = hook_engine
            .shaper()
            .try_load_font_bytes(JETBRAINS_MONO_FONT_TTF.to_vec());
    });

    reset_counters();
    let second = engine
        .render("main.akdesign", Some("root"), &req)
        .expect("fallback cold render");
    assert_eq!(second.list_cache, ListCacheStatus::Unavailable);
    assert_eq!(counters().cold_loads, 1);
    assert_eq!(counters().hit_replays, 0);
    assert!(
        second
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_UNAVAILABLE && d.message.contains("fonts changed")),
        "{:?}",
        second.output.diagnostics
    );
    assert_eq!(second.output.image.pixels, first.output.image.pixels);
}

#[test]
fn container_mutated_before_store_is_not_stored() {
    use std::io::{Seek as _, SeekFrom, Write as _};

    let (dir, engine) = fixture_fig_workspace("kitchen_sink.fig");
    let fig_path = dir.path().join("kitchen_sink.fig");
    let orig_meta = fs::metadata(&fig_path).expect("stat fig");
    let orig_mtime = orig_meta.modified().expect("mtime");
    let orig_len = orig_meta.len();
    let orig_last = *fs::read(&fig_path).expect("read fig").last().unwrap();

    // Mutate the last byte in place with identical length and restored mtime so only the re-hash catches it.
    let hook_path = fig_path.clone();
    let _guard = on_before_store(move || {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .open(&hook_path)
            .expect("open fig in place");
        f.seek(SeekFrom::Start(orig_len - 1)).expect("seek");
        f.write_all(&[orig_last ^ 0xFF]).expect("overwrite byte");
        f.set_modified(orig_mtime).expect("restore mtime");
    });

    let res = engine
        .render("kitchen_sink.fig", Some("100:7"), &RenderRequest::default())
        .expect("render still succeeds");
    assert_eq!(res.list_cache, ListCacheStatus::Unavailable);
    assert!(
        res.output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_UNAVAILABLE && d.message.contains("changed before")),
        "{:?}",
        res.output.diagnostics
    );
    assert!(list_akdl_files(dir.path()).is_empty());
}

#[test]
fn hit_uses_copied_image_bytes_even_if_container_is_rewritten_before_replay() {
    let dir = TempDir::new().expect("tempdir");
    let png_a = make_png(32, 32, [220, 40, 40, 255]);
    let png_b = make_png(32, 32, [40, 40, 220, 255]);
    let hash_a = sha256_hex(&png_a);
    let hash_b = sha256_hex(&png_b);
    write_file(dir.path(), &format!("assets/{hash_a}.png"), &png_a);
    write_file(dir.path(), &format!("assets/{hash_b}.png"), &png_b);

    let doc_a = format!(
        r##"design "ImgA" version=1 {{
  page "p" id="p.main" {{
    artboard "Board" id="board" w=32 h=32 {{
      fill image "{hash_a}"
    }}
  }}
}}
"##
    );
    let doc_b = format!(
        r##"design "ImgB" version=1 {{
  page "p" id="p.main" {{
    artboard "Board" id="board" w=32 h=32 {{
      fill image "{hash_b}"
    }}
  }}
}}
"##
    );
    write_file(dir.path(), "a.akdesign", doc_a.as_bytes());
    write_file(dir.path(), "b.akdesign", doc_b.as_bytes());

    let engine = DesignEngine::new(dir.path()).expect("engine");
    let art_a = engine
        .compile_to_fig("a.akdesign", None, None)
        .expect("compile a");
    let art_b = engine
        .compile_to_fig("b.akdesign", None, None)
        .expect("compile b");
    let fig_a = fs::read(dir.path().join(&art_a.path)).expect("read fig a");
    let fig_b = fs::read(dir.path().join(&art_b.path)).expect("read fig b");
    let target_fig = dir.path().join("scene.fig");
    fs::write(&target_fig, &fig_a).expect("write scene.fig");

    let req = RenderRequest::default();
    let stored = engine
        .render("scene.fig", Some("board"), &req)
        .expect("store scene.fig");
    assert_eq!(stored.list_cache, ListCacheStatus::Stored);

    let hook_path = target_fig.clone();
    let hook_fig_b = fig_b.clone();
    let _guard = on_before_hit_replay(move || {
        fs::write(&hook_path, &hook_fig_b).expect("overwrite scene.fig before replay");
    });

    let hit = engine
        .render("scene.fig", Some("board"), &req)
        .expect("hit replays old verified copy");
    assert_eq!(hit.list_cache, ListCacheStatus::Hit);
    assert_eq!(hit.output.png_sha256, stored.output.png_sha256);

    drop(_guard);
    let rebuilt = engine
        .render("scene.fig", Some("board"), &req)
        .expect("next run detects changed container");
    assert_eq!(rebuilt.list_cache, ListCacheStatus::Rebuilt);
    assert!(
        rebuilt
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_STALE),
        "{:?}",
        rebuilt.output.diagnostics
    );
    assert_ne!(rebuilt.output.png_sha256, stored.output.png_sha256);
}

#[test]
fn surface_and_pixel_limits_match_cold_errors() {
    let head = FrameHead {
        size: [200.0, 200.0],
        background: None,
    };
    let req = RenderRequest {
        scale: 2.0,
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };

    let edge_limits = DesignLimits {
        max_render_edge: 300,
        ..DesignLimits::default()
    };
    let err = enforce_frame_surface_limits(head, &req, &edge_limits).unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_RENDER_EDGE",
            actual: 400,
            max: 300
        }
    ));

    let pixel_limits = DesignLimits {
        max_render_pixels: 100_000,
        ..DesignLimits::default()
    };
    let err = enforce_frame_surface_limits(head, &req, &pixel_limits).unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_RENDER_PIXELS",
            actual: 160_000,
            max: 100_000
        }
    ));

    let huge_head = FrameHead {
        size: [8000.0, 8000.0],
        background: None,
    };
    let err = enforce_frame_surface_limits(
        huge_head,
        &RenderRequest {
            scale: 1.0,
            backend: RenderBackend::Cpu,
            ..RenderRequest::default()
        },
        &DesignLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_CPU_RENDER_PIXELS",
            actual: 64_000_000,
            max
        } if max == MAX_CPU_RENDER_PIXELS
    ));
}

#[test]
fn an_entry_of_another_backend_is_replaced_once() {
    let (dir, engine) = simple_akdesign_workspace();
    let req = RenderRequest::default();
    let render = || engine.render("main.akdesign", Some("root"), &req).unwrap();
    let first = render();
    assert_eq!(first.list_cache, ListCacheStatus::Stored);

    let files = list_akdl_files(dir.path());
    let budget = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    let raw = fs::read(&files[0]).unwrap();
    let charge = budget.try_reserve(raw.len()).unwrap();
    let stored = FrameEntry::parse(raw, charge).unwrap();
    assert_eq!(stored.head().drawn_by, ResolvedRenderBackend::Cpu);
    let head = EntryHead {
        drawn_by: ResolvedRenderBackend::Gpu,
        ..stored.head().clone()
    };
    let list = stored.list_with_nodes(&budget, &budget).unwrap();
    let foreign = FrameEntry::encode(head, &list, &budget).unwrap();
    fs::write(&files[0], foreign.bytes()).unwrap();

    let second = render();
    assert_eq!(second.list_cache, ListCacheStatus::Rebuilt);
    let stale = |d: &&crate::ir::CapabilityDiagnostic| d.code == DIAG_CACHE_STALE;
    assert_eq!(second.output.diagnostics.iter().filter(stale).count(), 1);
    assert_eq!(second.output.image.pixels, first.output.image.pixels);

    let third = render();
    assert_eq!(third.list_cache, ListCacheStatus::Hit);
    assert_eq!(third.output, first.output);
}

#[test]
fn corrupt_list_section_with_valid_checksum_is_rebuilt() {
    let (dir, engine) = simple_akdesign_workspace();
    let req = RenderRequest::default();
    let first = engine
        .render("main.akdesign", Some("root"), &req)
        .expect("initial store");
    assert_eq!(first.list_cache, ListCacheStatus::Stored);

    let files = list_akdl_files(dir.path());
    assert_eq!(files.len(), 1);
    let raw = fs::read(&files[0]).expect("read akdl");
    let charge = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES)
        .try_reserve(raw.len())
        .expect("reserve");
    let parsed = FrameEntry::parse(raw, charge).expect("parse stored entry");
    let head: EntryHead = parsed.head().clone();

    // Assemble a valid checksum over a corrupt (truncated) list section.
    let bad_entry = FrameEntry::assemble(
        head,
        &[0xFF, 0x00, 0x13],
        &[],
        &RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES),
    )
    .expect("assemble corrupt-list entry");
    assert!(bad_entry.bytes().len() >= HEADER_BYTES + CHECKSUM_BYTES);
    assert_eq!(
        u32::from_le_bytes(bad_entry.bytes()[8..12].try_into().unwrap()),
        DL_CACHE_FORMAT_VERSION
    );
    fs::write(&files[0], bad_entry.bytes()).expect("overwrite akdl");

    let rebuilt = engine
        .render("main.akdesign", Some("root"), &req)
        .expect("corrupt hit falls back and rebuilds");
    assert_eq!(rebuilt.list_cache, ListCacheStatus::Rebuilt);
    assert_eq!(rebuilt.output.png_sha256, first.output.png_sha256);
    assert!(
        rebuilt
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_CORRUPT),
        "{:?}",
        rebuilt.output.diagnostics
    );

    let third = engine
        .render("main.akdesign", Some("root"), &req)
        .expect("hit after rebuild");
    assert_eq!(third.list_cache, ListCacheStatus::Hit);
    assert_eq!(third.output.png_sha256, first.output.png_sha256);
}

#[test]
fn noise_and_seed_overrides_bypass_cache_without_reading_or_writing() {
    let (dir, engine) = simple_akdesign_workspace();
    let req = RenderRequest::default();

    let res_noise = with_noise_and_texture_enabled(true, || {
        engine
            .render("main.akdesign", Some("root"), &req)
            .expect("render under noise override")
    });
    assert_eq!(res_noise.list_cache, ListCacheStatus::Unavailable);
    assert_eq!(
        res_noise
            .output
            .diagnostics
            .iter()
            .filter(|d| d.code == DIAG_CACHE_UNAVAILABLE)
            .count(),
        1
    );
    assert!(list_akdl_files(dir.path()).is_empty());

    let res_seed = with_seed_numbers(&[(1, 1, [0.0, 0.0, 0.0])], || {
        engine
            .render("main.akdesign", Some("root"), &req)
            .expect("render under seed override")
    });
    assert_eq!(res_seed.list_cache, ListCacheStatus::Unavailable);
    assert_eq!(
        res_seed
            .output
            .diagnostics
            .iter()
            .filter(|d| d.code == DIAG_CACHE_UNAVAILABLE)
            .count(),
        1
    );
    assert!(list_akdl_files(dir.path()).is_empty());
}

#[test]
fn budget_bound_cold_render_is_not_stored() {
    let dir = TempDir::new().expect("tempdir");
    let source = r##"design "Tight" version=1 {
  page "Main" id="p.main" {
    artboard "Big" id="big" x=0 y=0 w=1024 h=1024 fill=#ffffff {
      rect "Box" id="box" x=40 y=40 w=944 h=944 fill=#3b82f6 radius=12
    }
  }
}
"##;
    write_file(dir.path(), "tight.akdesign", source.as_bytes());
    let engine = DesignEngine::with_config(
        dir.path(),
        DesignEngineConfig {
            limits: DesignLimits {
                // 1024x1024 RGBA takes 4 MiB; with 6 MiB cap, offered band memory (~1 MiB) is below wanted (2 MiB).
                max_peak_request_bytes: 6 * 1024 * 1024,
                ..DesignLimits::default()
            },
            ..DesignEngineConfig::default()
        },
    )
    .expect("engine");
    let res = engine
        .render("tight.akdesign", Some("big"), &RenderRequest::default())
        .expect("tight render succeeds");
    assert_eq!(res.list_cache, ListCacheStatus::Unavailable);
    assert!(
        res.output
            .diagnostics
            .iter()
            .any(|d| d.code == DIAG_CACHE_UNAVAILABLE && d.message.contains("budget-bound")),
        "{:?}",
        res.output.diagnostics
    );
    assert!(list_akdl_files(dir.path()).is_empty());
}

#[test]
fn off_mode_never_touches_cache_and_direct_stays_off() {
    let (dir, engine) = simple_akdesign_workspace();
    let off = RenderRequest {
        list_cache: ListCacheMode::Off,
        ..RenderRequest::default()
    };
    let r_off = engine
        .render("main.akdesign", Some("root"), &off)
        .expect("off render");
    assert_eq!(r_off.list_cache, ListCacheStatus::Off);
    assert!(list_akdl_files(dir.path()).is_empty());

    let r_direct = engine
        .render_direct("main.akdesign", Some("root"), &RenderRequest::default())
        .expect("direct render");
    assert_eq!(r_direct.list_cache, ListCacheStatus::Off);
    assert!(list_akdl_files(dir.path()).is_empty());
}
