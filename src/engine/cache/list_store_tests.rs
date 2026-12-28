use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::{Duration, SystemTime};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use tiny_skia::{PathBuilder, Rect};

use super::{
    CACHE_GITIGNORE_PATH, DIAG_CACHE_CORRUPT, DIAG_CACHE_STALE, DIAG_CACHE_UNAVAILABLE,
    LIST_CACHE_DIR, LookupOutcome, StoreOutcome, list_entry_rel_path, lookup_list_entry,
    lookup_list_entry_with, store_list_entry, store_list_entry_with, trim_list_cache,
    trim_list_cache_with_limits,
};
use crate::engine::cache::deps::{Dependency, DependencyState};
use crate::engine::cache::list_entry::{EntryHead, FrameEntry, MAX_LIST_ENTRY_BYTES};
use crate::fs::{JailedFs, WorkspaceFs as _};
use crate::ir::{
    ArchiveEntry, BlendMode, ColorRgba, CompiledFigArtifact, ResolvedRenderBackend, Transform2D,
};
use crate::kiwi::convert::StoredImage;
use crate::kiwi::wire::zip_dir::ZipDirectory;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
};
use crate::raster::exact::noise_field::{with_noise_and_texture_enabled, with_seed_numbers};
use crate::raster::frame::FrameHead;

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-payload-for-cache-test";
const JPEG_BYTES: &[u8] = b"\xff\xd8\xff\xe0fake-jpeg-payload-repeated-for-deflate-0000000000";

fn build_zip(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data, deflate) in members {
        let local_offset = out.len() as u32;
        let crc = crc32fast::hash(data);
        let (method, compressed): (u16, Vec<u8>) = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            (8, enc.finish().unwrap())
        } else {
            (0, data.to_vec())
        };
        let name_bytes = name.as_bytes();
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&compressed);

        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0_u32.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

fn minimal_list(budget: &RequestMemoryBudget) -> DisplayList {
    let mut b = DisplayListBuilder::new([0.0, 0.0, 32.0, 32.0], None, budget.clone()).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 32.0, 32.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [32.0, 32.0],
        paint: ResolvedPaint::Solid(ColorRgba {
            r: 0.5,
            g: 0.25,
            b: 0.75,
            a: 1.0,
        }),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.finish()
}

struct TestWorkspace {
    dir: tempfile::TempDir,
    jail: JailedFs,
    key: [u8; 32],
    entry: FrameEntry,
    req_budget: RequestMemoryBudget,
    meta_budget: RequestMemoryBudget,
}

impl TestWorkspace {
    fn new(key: [u8; 32]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let zip_bytes = build_zip(&[
            ("canvas.fig", b"fig-kiwi-body", false),
            ("images/png_one", PNG_BYTES, false),
            ("images/jpg_two", JPEG_BYTES, true),
        ]);
        std::fs::write(dir.path().join("source.fig"), &zip_bytes).unwrap();
        std::fs::write(dir.path().join("theme.akdesign"), b"theme v1").unwrap();
        std::fs::write(dir.path().join(".gitignore"), b"user-entry\n").unwrap();

        let jail = JailedFs::new(dir.path()).unwrap();
        let req_budget = RequestMemoryBudget::new(32 * 1024 * 1024);
        let meta_budget = RequestMemoryBudget::new(32 * 1024 * 1024);
        let section = jail.open_section("source.fig").unwrap();
        let zip_dir = ZipDirectory::open(&section, &req_budget, &DesignLimits::default()).unwrap();
        let png_entry: ArchiveEntry = zip_dir
            .entries()
            .iter()
            .find(|e| e.name() == "images/png_one")
            .unwrap()
            .archive_entry()
            .unwrap();
        let jpg_entry: ArchiveEntry = zip_dir
            .entries()
            .iter()
            .find(|e| e.name() == "images/jpg_two")
            .unwrap()
            .archive_entry()
            .unwrap();
        let fig_digest = section.digest().unwrap();
        let theme_digest = jail.stat_digest("theme.akdesign").unwrap();

        let head = EntryHead {
            key,
            dependencies: vec![
                Dependency {
                    path: "source.fig".to_owned(),
                    state: DependencyState::Content {
                        len: fig_digest.len,
                        sha256: fig_digest.sha256.clone(),
                    },
                },
                Dependency {
                    path: "theme.akdesign".to_owned(),
                    state: DependencyState::Content {
                        len: theme_digest.len,
                        sha256: theme_digest.sha256,
                    },
                },
                Dependency {
                    path: "optional_absent.akdesign".to_owned(),
                    state: DependencyState::Exists(false),
                },
            ],
            container: "source.fig".to_owned(),
            images: vec![
                StoredImage {
                    key: "png_key".to_owned(),
                    entry: Some(png_entry.clone()),
                    thumbnail: Some("jpg_key".to_owned()),
                },
                // Duplicate archive range to verify deduplication before digest_and_copy.
                StoredImage {
                    key: "png_alias".to_owned(),
                    entry: Some(png_entry),
                    thumbnail: None,
                },
                StoredImage {
                    key: "jpg_key".to_owned(),
                    entry: Some(jpg_entry),
                    thumbnail: None,
                },
                StoredImage {
                    key: "missing_with_thumb".to_owned(),
                    entry: None,
                    thumbnail: Some("jpg_key".to_owned()),
                },
            ],
            emoji_fonts: Some("emoji-v1".to_owned()),
            frame: FrameHead {
                size: [32.0, 32.0],
                background: None,
            },
            halo_pad: 4,
            drawn_by: ResolvedRenderBackend::Cpu,
            outside: Vec::new(),
            artifact: CompiledFigArtifact {
                path: "source.fig".to_owned(),
                sha256: fig_digest.sha256,
                bytes_len: fig_digest.len as usize,
                cache_hit: false,
            },
            load_diagnostics: Vec::new(),
        };
        let list = minimal_list(&req_budget);
        let entry = FrameEntry::encode(head, &list, &meta_budget).unwrap();
        Self {
            dir,
            jail,
            key,
            entry,
            req_budget,
            meta_budget,
        }
    }
}

fn read_asset_bytes(assets: &crate::ir::AssetStore, key: &str) -> Vec<u8> {
    let mut stream = assets.open(key).unwrap().expect("asset present");
    let mut buf = Vec::new();
    stream.reader.read_to_end(&mut buf).unwrap();
    buf
}

fn set_mtime_secs(path: &Path, secs: u64) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn list_store_miss_store_gitignore_and_verified_image_hit() {
    let ws = TestWorkspace::new([0x22; 32]);

    // Plain miss produces no diagnostic.
    assert!(matches!(
        lookup_list_entry_with(
            &ws.jail,
            &ws.key,
            &ws.req_budget,
            &ws.meta_budget,
            Ok([1; 32]),
            || Ok("emoji-v1".to_owned()),
        ),
        LookupOutcome::Miss
    ));

    // Store writes `.akort/design-cache/.gitignore` with `*` and leaves the root `.gitignore` untouched.
    match store_list_entry(&ws.jail, &ws.entry) {
        StoreOutcome::Stored { trim, trim_warning } => {
            assert_eq!(trim.removed_entries, 0);
            assert!(trim_warning.is_none());
        }
        other => panic!("expected Stored, got {other:?}"),
    }
    assert_eq!(trim_list_cache(&ws.jail, None).unwrap().removed_entries, 0);
    assert_eq!(
        std::fs::read_to_string(ws.dir.path().join(CACHE_GITIGNORE_PATH)).unwrap(),
        "*\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.dir.path().join(".gitignore")).unwrap(),
        "user-entry\n"
    );

    let LookupOutcome::Hit(hit) = lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) else {
        panic!("expected cache hit");
    };
    assert!(hit.copied_image_bytes > 0);
    assert!(hit.image_budget.peak_bytes() as u64 >= hit.copied_image_bytes);
    assert_eq!(read_asset_bytes(&hit.assets, "png_key"), PNG_BYTES);
    assert_eq!(read_asset_bytes(&hit.assets, "png_alias"), PNG_BYTES);
    assert_eq!(read_asset_bytes(&hit.assets, "jpg_key"), JPEG_BYTES);
    assert_eq!(
        hit.assets.thumbnail_of("missing_with_thumb"),
        Some("jpg_key")
    );
    assert!(hit.entry.list(&ws.req_budget).is_ok());
}

#[test]
fn list_store_detects_fig_rewritten_in_place_with_old_mtime() {
    let ws = TestWorkspace::new([0x33; 32]);
    assert!(matches!(
        store_list_entry(&ws.jail, &ws.entry),
        StoreOutcome::Stored { .. }
    ));

    let fig_path = ws.dir.path().join("source.fig");
    let old_mtime = std::fs::metadata(&fig_path).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&fig_path).unwrap();
    let orig_len = bytes.len();
    // Flip a byte inside the canvas payload, preserving exact file length and original mtime.
    let needle = b"fig-kiwi-body";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    bytes[pos] ^= 0x01;
    let mut file = File::options().write(true).open(&fig_path).unwrap();
    file.write_all(&bytes).unwrap();
    file.set_modified(old_mtime).unwrap();
    drop(file);
    assert_eq!(
        std::fs::metadata(&fig_path).unwrap().len() as usize,
        orig_len
    );

    let outcome = lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    );
    match outcome {
        LookupOutcome::Stale(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_STALE);
            assert!(diag.message.contains("source.fig"), "{}", diag.message);
        }
        other => panic!("expected Stale for in-place rewrite, got {other:?}"),
    }
}

#[test]
fn list_store_detects_stale_dependencies_and_emoji_fingerprint_changes() {
    let ws = TestWorkspace::new([0x44; 32]);
    assert!(matches!(
        store_list_entry(&ws.jail, &ws.entry),
        StoreOutcome::Stored { .. }
    ));

    // Emoji font change produces Stale.
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v2".to_owned()),
    ) {
        LookupOutcome::Stale(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_STALE);
            assert!(diag.message.contains("emoji"), "{}", diag.message);
        }
        other => panic!("expected Stale on emoji change, got {other:?}"),
    }

    // Absent file appearing produces Stale naming that path.
    std::fs::write(ws.dir.path().join("optional_absent.akdesign"), b"new").unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Stale(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_STALE);
            assert!(
                diag.message.contains("optional_absent.akdesign"),
                "{}",
                diag.message
            );
        }
        other => panic!("expected Stale on new absent file, got {other:?}"),
    }

    // Non-container file content change produces Stale naming that path.
    std::fs::remove_file(ws.dir.path().join("optional_absent.akdesign")).unwrap();
    std::fs::write(ws.dir.path().join("theme.akdesign"), b"theme v2").unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Stale(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_STALE);
            assert!(diag.message.contains("theme.akdesign"), "{}", diag.message);
        }
        other => panic!("expected Stale on theme change, got {other:?}"),
    }
}

#[test]
fn list_store_reports_corrupt_for_flipped_byte_and_wrong_key_and_unavailable_for_oversized() {
    let ws = TestWorkspace::new([0x55; 32]);
    assert!(matches!(
        store_list_entry(&ws.jail, &ws.entry),
        StoreOutcome::Stored { .. }
    ));
    let entry_path = ws.dir.path().join(list_entry_rel_path(&ws.key));

    // Wrong key stored under this filename (valid entry checksum for a different key).
    let other_ws = TestWorkspace::new([0x66; 32]);
    std::fs::write(&entry_path, other_ws.entry.bytes()).unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Corrupt(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_CORRUPT);
            assert!(diag.message.contains("key"), "{}", diag.message);
        }
        other => panic!("expected Corrupt for wrong key, got {other:?}"),
    }

    // Flipped byte on disk -> Corrupt.
    let mut damaged = ws.entry.bytes().to_vec();
    damaged[30] ^= 0x80;
    std::fs::write(&entry_path, &damaged).unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Corrupt(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_CORRUPT);
        }
        other => panic!("expected Corrupt for flipped byte, got {other:?}"),
    }

    // Entry over 64 MiB -> Unavailable (sparse file avoids allocating 64 MiB on tmpfs/disk).
    let oversized = File::create(&entry_path).unwrap();
    oversized
        .set_len((MAX_LIST_ENTRY_BYTES as u64) + 1)
        .unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Unavailable(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_UNAVAILABLE);
        }
        other => panic!("expected Unavailable for >64 MiB entry, got {other:?}"),
    }

    // Valid checksummed entry whose image ranges exceed 128 MiB -> Unavailable (not Corrupt).
    let over_img_len = (crate::kiwi::convert::MAX_VERIFIED_IMAGE_BYTES as u64) + 64;
    let mut over_img_head = ws.entry.head().clone();
    over_img_head.dependencies = vec![Dependency {
        path: "source.fig".to_owned(),
        state: DependencyState::Content {
            len: over_img_len,
            sha256: "a".repeat(64),
        },
    }];
    over_img_head.images = vec![StoredImage {
        key: "huge".to_owned(),
        entry: Some(ArchiveEntry {
            name: "images/huge".to_owned(),
            method: 0,
            crc32: 0,
            compressed_size: over_img_len - 30,
            uncompressed_size: over_img_len - 30,
            bytes: 0..over_img_len,
        }),
        thumbnail: None,
    }];
    let raw_over_img =
        crate::engine::cache::list_entry::encode_entry_unchecked(&over_img_head, b"", b"");
    std::fs::write(&entry_path, &raw_over_img).unwrap();
    match lookup_list_entry_with(
        &ws.jail,
        &ws.key,
        &ws.req_budget,
        &ws.meta_budget,
        Ok([1; 32]),
        || Ok("emoji-v1".to_owned()),
    ) {
        LookupOutcome::Unavailable(diag) => {
            assert_eq!(diag.code, DIAG_CACHE_UNAVAILABLE);
        }
        other => panic!("expected Unavailable for >128 MiB images, got {other:?}"),
    }
}

#[test]
fn list_store_bypasses_cache_on_noise_seed_override_missing_identity_and_file_in_place_of_dir() {
    let ws = TestWorkspace::new([0x77; 32]);

    with_noise_and_texture_enabled(true, || {
        assert!(matches!(
            store_list_entry(&ws.jail, &ws.entry),
            StoreOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
        ));
        assert!(matches!(
            lookup_list_entry(&ws.jail, &ws.key, &ws.req_budget, &ws.meta_budget),
            LookupOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
        ));
    });
    assert!(!ws.dir.path().join(list_entry_rel_path(&ws.key)).exists());

    with_seed_numbers(&[(0, 0, [1.0, 2.0, 3.0])], || {
        assert!(matches!(
            store_list_entry(&ws.jail, &ws.entry),
            StoreOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
        ));
        assert!(matches!(
            lookup_list_entry(&ws.jail, &ws.key, &ws.req_budget, &ws.meta_budget),
            LookupOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
        ));
    });
    assert!(!ws.dir.path().join(list_entry_rel_path(&ws.key)).exists());

    assert!(matches!(
        lookup_list_entry_with(
            &ws.jail,
            &ws.key,
            &ws.req_budget,
            &ws.meta_budget,
            Err("no exe".to_owned()),
            || Ok("emoji-v1".to_owned()),
        ),
        LookupOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
    ));
    assert!(matches!(
        store_list_entry_with(
            &ws.jail,
            &ws.entry,
            Err("no exe".to_owned()),
            1024,
            512,
            0,
        ),
        StoreOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
    ));

    // File in place of `dl/` gives Unavailable on both lookup and store.
    std::fs::create_dir_all(ws.dir.path().join(".akort/design-cache")).unwrap();
    std::fs::write(ws.dir.path().join(LIST_CACHE_DIR), b"blocking file").unwrap();
    assert!(matches!(
        lookup_list_entry(&ws.jail, &ws.key, &ws.req_budget, &ws.meta_budget),
        LookupOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
    ));
    assert!(matches!(
        store_list_entry(&ws.jail, &ws.entry),
        StoreOutcome::Unavailable(d) if d.code == DIAG_CACHE_UNAVAILABLE
    ));
}

#[test]
fn list_store_read_only_folder_gives_unavailable() {
    let ws = TestWorkspace::new([0x88; 32]);
    let akort = ws.dir.path().join(".akort");
    std::fs::create_dir_all(&akort).unwrap();
    std::fs::set_permissions(&akort, std::fs::Permissions::from_mode(0o555)).unwrap();

    // Skip when running as root (or CAP_DAC_OVERRIDE), where 0o555 still allows creating files.
    let probe = akort.join(".root-write-probe");
    if File::create(&probe).is_ok() {
        let _ = std::fs::remove_file(&probe);
        std::fs::set_permissions(&akort, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }

    let result = store_list_entry(&ws.jail, &ws.entry);

    // Restore permissions before assertions so TempDir cleanup always succeeds.
    std::fs::set_permissions(&akort, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        matches!(result, StoreOutcome::Unavailable(ref d) if d.code == DIAG_CACHE_UNAVAILABLE),
        "expected Unavailable on read-only .akort, got {result:?}"
    );
}

#[test]
fn list_store_trim_removes_oldest_and_stale_tmps_and_preserves_keep_and_compiled_fig() {
    let dir = tempfile::tempdir().unwrap();
    let cache_root = dir.path().join(".akort/design-cache");
    let dl_dir = cache_root.join("dl");
    std::fs::create_dir_all(&dl_dir).unwrap();

    // Compiled .fig and .diag.json in parent dir and foreign files inside dl/ must never be counted or removed.
    let compiled_fig = cache_root.join("abc123.fig");
    let compiled_diag = cache_root.join("abc123.diag.json");
    let foreign_in_dl = dl_dir.join("foreign.fig");
    std::fs::write(&compiled_fig, vec![b'F'; 50_000]).unwrap();
    std::fs::write(&compiled_diag, b"[]").unwrap();
    std::fs::write(&foreign_in_dl, vec![b'X'; 50_000]).unwrap();

    // Four 1,000-byte .akdl entries with increasing timestamps; oldest is key 0, newest is key 3.
    let keys: Vec<String> = (0u8..4).map(|i| list_entry_rel_path(&[i; 32])).collect();
    for (idx, rel) in keys.iter().enumerate() {
        let abs = dir.path().join(rel);
        std::fs::write(&abs, vec![idx as u8; 1_000]).unwrap();
        set_mtime_secs(&abs, 10_000 + idx as u64 * 100);
    }

    // One stale temp file (>1h old) and one fresh temp file (<1h old).
    let stale_tmp = dl_dir.join(".akort-tmp-123-0");
    let fresh_tmp = dl_dir.join(".akort-tmp-123-1");
    std::fs::write(&stale_tmp, b"old tmp").unwrap();
    std::fs::write(&fresh_tmp, b"active tmp").unwrap();
    set_mtime_secs(&stale_tmp, 1_000);
    set_mtime_secs(&fresh_tmp, 19_500);

    let jail = JailedFs::new(dir.path()).unwrap();
    let now_nanos = 20_000_i128 * 1_000_000_000;
    // Mark the oldest entry (keys[0]) as the just-written entry to verify keep_rel_path is never deleted.
    let report =
        trim_list_cache_with_limits(&jail, Some(&keys[0]), 3_500, 2_000, now_nanos).unwrap();

    assert_eq!(report.removed_temp_files, 1);
    assert_eq!(report.removed_entries, 2);
    assert_eq!(report.removed_bytes, 2_000);
    assert!(
        dir.path().join(&keys[0]).exists(),
        "kept entry must survive"
    );
    assert!(
        !dir.path().join(&keys[1]).exists(),
        "oldest removable trimmed"
    );
    assert!(!dir.path().join(&keys[2]).exists(), "second oldest trimmed");
    assert!(
        dir.path().join(&keys[3]).exists(),
        "newest stays under target"
    );
    assert!(!stale_tmp.exists(), "stale tmp removed");
    assert!(fresh_tmp.exists(), "fresh tmp kept");
    assert!(compiled_fig.exists(), "compiled .fig untouched");
    assert!(compiled_diag.exists(), "compiled .diag.json untouched");
    assert!(foreign_in_dl.exists(), "foreign file untouched");
}

#[test]
fn list_store_eight_threads_concurrent_on_one_key_leave_no_temp_files() {
    let ws = Arc::new(TestWorkspace::new([0x99; 32]));
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();

    for tid in 0..8 {
        let ws = Arc::clone(&ws);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let jail = JailedFs::new(ws.dir.path()).unwrap();
            let req_budget = RequestMemoryBudget::new(32 * 1024 * 1024);
            let meta_budget = RequestMemoryBudget::new(32 * 1024 * 1024);
            barrier.wait();
            for iter in 0..5 {
                if (tid + iter) % 2 == 0 {
                    assert!(matches!(
                        store_list_entry(&jail, &ws.entry),
                        StoreOutcome::Stored {
                            trim_warning: None,
                            ..
                        }
                    ));
                } else {
                    match lookup_list_entry_with(
                        &jail,
                        &ws.key,
                        &req_budget,
                        &meta_budget,
                        Ok([1; 32]),
                        || Ok("emoji-v1".to_owned()),
                    ) {
                        LookupOutcome::Hit(hit) => {
                            assert_eq!(hit.entry.head().key, ws.key);
                            assert_eq!(read_asset_bytes(&hit.assets, "png_key"), PNG_BYTES);
                            assert!(hit.entry.list(&req_budget).is_ok());
                        }
                        LookupOutcome::Miss => {}
                        other => panic!("unexpected concurrent outcome: {other:?}"),
                    }
                }
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    // Final lookup must hit cleanly and no temp files may remain.
    assert!(matches!(
        lookup_list_entry_with(
            &ws.jail,
            &ws.key,
            &ws.req_budget,
            &ws.meta_budget,
            Ok([1; 32]),
            || Ok("emoji-v1".to_owned()),
        ),
        LookupOutcome::Hit(_)
    ));
    let remaining = ws.jail.cache_files(LIST_CACHE_DIR).unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "expected only the single entry: {remaining:?}"
    );
    assert_eq!(remaining[0].0, list_entry_rel_path(&ws.key));
}
