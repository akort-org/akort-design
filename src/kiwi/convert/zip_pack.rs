use std::collections::BTreeMap;
use std::io::Write;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{AkDesignDocument, AssetStore, AssetStream, ColorRgba, PreservedFigData};
use crate::kiwi::wire::{
    DeflatedEntry, FIG_KIWI_DEFAULT_VERSION, FigContainerKind, ZIP_EOCD_BYTES, ZipStreamWriter,
    ZipWriteEntry, encode_fig_container_with_budget, read_stream_budgeted, reserve_additional,
    write_zip_archive_with_limits, zip_entry_framing_bytes,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::MINIMAL_THUMBNAIL_PNG;

const CANVAS_ENTRY: &str = "canvas.fig";
const META_ENTRY: &str = "meta.json";
const THUMBNAIL_ENTRY: &str = "thumbnail.png";

#[derive(Serialize)]
struct FigMetaColor {
    a: f64,
    b: f64,
    g: f64,
    r: f64,
}

#[derive(Serialize)]
struct FigMetaRect {
    height: i32,
    width: i32,
    x: i32,
    y: i32,
}

#[derive(Serialize)]
struct FigMetaSize {
    height: u32,
    width: u32,
}

#[derive(Serialize)]
struct FigMetaClientMeta {
    background_color: FigMetaColor,
    render_coordinates: FigMetaRect,
    thumbnail_size: FigMetaSize,
}

#[derive(Serialize)]
struct FigMetaJson<'a> {
    client_meta: FigMetaClientMeta,
    developer_related_links: [(); 0],
    exported_at: &'static str,
    file_name: &'a str,
}

/// Size and digest of a `.fig` written by `compile_fig_to_writer_with_budget_and_limits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledFigStream {
    /// Lowercase hex digest of all bytes written.
    pub sha256: String,
    pub bytes_len: u64,
}

/// The encoded Kiwi message and what else packing needs from the export pass.
pub(super) struct CompiledMessage {
    pub(super) data_raw: Vec<u8>,
    pub(super) reservation: MemoryReservation,
    pub(super) background: Option<ColorRgba>,
}

fn encode_canvas(
    data_raw: Vec<u8>,
    mut reservation: MemoryReservation,
    preserved: Option<&PreservedFigData>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let schema_raw_bytes = preserved
        .filter(|p| !p.schema_blob.is_empty())
        .map_or(KIWI_SCHEMA_BIN, |p| p.schema_blob.as_slice());
    if schema_raw_bytes.len() > limits.max_kiwi_decompressed_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DECOMPRESSED_BYTES",
            actual: schema_raw_bytes.len() as u64,
            max: limits.max_kiwi_decompressed_bytes as u64,
        });
    }
    let container_version = preserved
        .map(|p| p.container_version)
        .filter(|&v| v > 0)
        .unwrap_or(FIG_KIWI_DEFAULT_VERSION);
    let canvas_fig = encode_fig_container_with_budget(
        FigContainerKind::Design,
        container_version,
        schema_raw_bytes,
        &data_raw,
        budget,
    )?;
    drop(data_raw);
    reservation.resize(canvas_fig.len())?;
    Ok((canvas_fig, reservation))
}

fn encode_meta(doc: &AkDesignDocument, background: Option<ColorRgba>) -> DesignResult<Vec<u8>> {
    let bg = background.unwrap_or_else(|| ColorRgba::new(0.96, 0.96, 0.96, 1.0));
    let meta_json = FigMetaJson {
        client_meta: FigMetaClientMeta {
            background_color: FigMetaColor {
                a: f64::from(bg.a),
                b: f64::from(bg.b),
                g: f64::from(bg.g),
                r: f64::from(bg.r),
            },
            render_coordinates: FigMetaRect {
                height: 0,
                width: 0,
                x: 0,
                y: 0,
            },
            thumbnail_size: FigMetaSize {
                height: 1,
                width: 1,
            },
        },
        developer_related_links: [],
        exported_at: "1980-01-01T00:00:00.000Z",
        file_name: if doc.name.is_empty() {
            "Untitled"
        } else {
            doc.name.as_str()
        },
    };
    serde_json::to_vec(&meta_json)
        .map_err(|err| DesignError::Codec(format!("failed to serialize meta.json: {err}")))
}

/// Visits every asset once per wire key; on equal entry names the last visit wins, so blobs come last.
fn for_each_image_entry<'a>(
    assets: &'a AssetStore,
    preserved: Option<&PreservedFigData>,
    mut visit: impl FnMut(String, &'a str) -> DesignResult<()>,
) -> DesignResult<()> {
    let mut wire_keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(p) = preserved {
        for (wk, sha) in &p.asset_wire_to_sha256 {
            wire_keys
                .entry(sha.to_ascii_lowercase())
                .or_default()
                .push(wk.to_ascii_lowercase());
        }
    }
    let lazy_keys = assets
        .lazy_sources
        .keys()
        .filter(|key| !assets.blobs.contains_key(*key));
    for hash in lazy_keys.chain(assets.blobs.keys()) {
        let lower = hash.to_ascii_lowercase();
        let fallback = [lower.clone()];
        let keys = wire_keys.get(&lower).map_or(&fallback[..], Vec::as_slice);
        for wire_key in keys {
            visit(format!("images/{wire_key}"), hash)?;
        }
    }
    Ok(())
}

fn open_asset<'a>(assets: &'a AssetStore, hash: &str) -> DesignResult<AssetStream<'a>> {
    assets
        .open(hash)?
        .ok_or_else(|| DesignError::NotFound(format!("asset `{hash}` has no bytes and no source")))
}

fn decode_video(
    path: &str,
    bytes_b64: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let max_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_add(3);
    let mut reservation = budget.try_reserve(max_decoded)?;
    let bytes = BASE64_STANDARD.decode(bytes_b64).map_err(|err| {
        DesignError::Codec(format!(
            "invalid preserved video base64 for `{path}`: {err}"
        ))
    })?;
    reservation.resize(bytes.len())?;
    Ok((bytes, reservation))
}

pub(super) fn pack_fig_to_vec(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    message: CompiledMessage,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
    let preserved = doc.preserved.as_deref();
    let CompiledMessage {
        data_raw,
        reservation,
        background,
    } = message;
    let (canvas_fig, mut reservation) =
        encode_canvas(data_raw, reservation, preserved, budget, limits)?;
    let meta_bytes = encode_meta(doc, background)?;
    reserve_additional(
        budget,
        &mut reservation,
        meta_bytes.len().saturating_add(MINIMAL_THUMBNAIL_PNG.len()),
    )?;

    let max_fig_bytes = limits.max_fig_input_bytes;
    let max_zip_entries = limits.max_zip_entries;
    let mut zip_entries = BTreeMap::new();
    let mut min_archive_bytes = ZIP_EOCD_BYTES;
    for (name, data, deflate) in [
        (CANVAS_ENTRY.to_owned(), canvas_fig, true),
        (META_ENTRY.to_owned(), meta_bytes, true),
        (
            THUMBNAIL_ENTRY.to_owned(),
            MINIMAL_THUMBNAIL_PNG.to_vec(),
            false,
        ),
    ] {
        min_archive_bytes = insert_zip_entry(
            min_archive_bytes,
            &mut zip_entries,
            name,
            data,
            deflate,
            max_fig_bytes,
            max_zip_entries,
        )?;
    }

    for_each_image_entry(assets, preserved, |entry_name, hash| {
        check_zip_entry_limit(&zip_entries, &entry_name, max_zip_entries)?;
        let stream = open_asset(assets, hash)?;
        let len = usize::try_from(stream.byte_len).map_err(|_| DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: stream.byte_len,
            max: max_fig_bytes as u64,
        })?;
        min_archive_bytes = check_min_stored_zip_bytes(
            min_archive_bytes,
            &zip_entries,
            &entry_name,
            len,
            max_fig_bytes,
        )?;
        let data = match assets.get(hash) {
            Some(blob) => {
                reserve_additional(budget, &mut reservation, blob.len())?;
                blob.to_vec()
            }
            None => read_stream_budgeted(&entry_name, stream, budget, &mut reservation)?,
        };
        zip_entries.insert(
            entry_name,
            ZipWriteEntry {
                data,
                deflate: false,
            },
        );
        Ok(())
    })?;
    if let Some(p) = preserved {
        for (video_path, bytes_b64) in &p.preserved_videos {
            check_zip_entry_limit(&zip_entries, video_path, max_zip_entries)?;
            let min_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_sub(2);
            let _ = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                min_decoded,
                max_fig_bytes,
            )?;
            let (bytes, video_reservation) = decode_video(video_path, bytes_b64, budget)?;
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                bytes.len(),
                max_fig_bytes,
            )?;
            reservation.absorb(video_reservation);
            zip_entries.insert(
                video_path.clone(),
                ZipWriteEntry {
                    data: bytes,
                    deflate: false,
                },
            );
        }
    }
    debug_assert!(min_archive_bytes <= max_fig_bytes);

    write_zip_archive_with_limits(&zip_entries, budget, limits)
}

enum StreamEntry<'a> {
    Deflated(DeflatedEntry),
    Thumbnail,
    Asset(&'a str),
    Video(&'a str),
}

fn plan_stream_entry<'a>(
    plan: &mut BTreeMap<String, StreamEntry<'a>>,
    name: String,
    entry: StreamEntry<'a>,
    max_zip_entries: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    check_zip_entry_limit(plan, &name, max_zip_entries)?;
    let slot_bytes = 2 * size_of::<(String, StreamEntry<'_>)>();
    reserve_additional(budget, reservation, slot_bytes.saturating_add(name.len()))?;
    plan.insert(name, entry);
    Ok(())
}

/// Same archive as [`pack_fig_to_vec`], but media is read and written one entry at a time.
pub(super) fn pack_fig_to_writer(
    doc: &AkDesignDocument,
    assets: &AssetStore,
    message: CompiledMessage,
    out: &mut dyn Write,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<CompiledFigStream> {
    let preserved = doc.preserved.as_deref();
    let CompiledMessage {
        data_raw,
        reservation,
        background,
    } = message;
    let (canvas_fig, canvas_reservation) =
        encode_canvas(data_raw, reservation, preserved, budget, limits)?;
    if canvas_fig.len() > limits.max_kiwi_decompressed_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DECOMPRESSED_BYTES",
            actual: canvas_fig.len() as u64,
            max: limits.max_kiwi_decompressed_bytes as u64,
        });
    }
    let canvas = DeflatedEntry::compress(canvas_fig, canvas_reservation, budget)?;
    let meta_bytes = encode_meta(doc, background)?;
    let meta_reservation = budget.try_reserve(meta_bytes.len())?;
    let meta = DeflatedEntry::compress(meta_bytes, meta_reservation, budget)?;
    meta.require_importable_ratio()?;

    let mut plan = BTreeMap::new();
    let mut plan_reservation = budget.try_reserve(0)?;
    let mut add = |name: String, entry| {
        plan_stream_entry(
            &mut plan,
            name,
            entry,
            limits.max_zip_entries,
            budget,
            &mut plan_reservation,
        )
    };
    add(CANVAS_ENTRY.to_owned(), StreamEntry::Deflated(canvas))?;
    add(META_ENTRY.to_owned(), StreamEntry::Deflated(meta))?;
    add(THUMBNAIL_ENTRY.to_owned(), StreamEntry::Thumbnail)?;
    for_each_image_entry(assets, preserved, |name, hash| {
        add(name, StreamEntry::Asset(hash))
    })?;
    if let Some(p) = preserved {
        for (video_path, bytes_b64) in &p.preserved_videos {
            add(video_path.clone(), StreamEntry::Video(bytes_b64))?;
        }
    }

    let mut writer = ZipStreamWriter::new(out, budget, limits)?;
    for (name, entry) in plan {
        match entry {
            StreamEntry::Deflated(deflated) => writer.write_deflated(&name, deflated)?,
            StreamEntry::Thumbnail => {
                writer.write_stored(&name, || Ok(AssetStream::from_slice(MINIMAL_THUMBNAIL_PNG)))?
            }
            StreamEntry::Asset(hash) => writer.write_stored(&name, || open_asset(assets, hash))?,
            StreamEntry::Video(bytes_b64) => {
                let (bytes, _reservation) = decode_video(&name, bytes_b64, budget)?;
                writer.write_stored(&name, || Ok(AssetStream::from_slice(&bytes)))?;
            }
        }
    }
    let (sha256, bytes_len) = writer.finish()?;
    Ok(CompiledFigStream { sha256, bytes_len })
}

fn check_zip_entry_limit<T>(
    entries: &BTreeMap<String, T>,
    name: &str,
    max_zip_entries: usize,
) -> DesignResult<()> {
    if !entries.contains_key(name) && entries.len() >= max_zip_entries {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            actual: (entries.len() + 1) as u64,
            max: max_zip_entries as u64,
        });
    }
    Ok(())
}

fn insert_zip_entry(
    current_min_bytes: usize,
    entries: &mut BTreeMap<String, ZipWriteEntry>,
    name: String,
    data: Vec<u8>,
    deflate: bool,
    max_fig_input_bytes: usize,
    max_zip_entries: usize,
) -> DesignResult<usize> {
    check_zip_entry_limit(entries, &name, max_zip_entries)?;
    let min_payload = if deflate { 0 } else { data.len() };
    let next = check_min_stored_zip_bytes(
        current_min_bytes,
        entries,
        &name,
        min_payload,
        max_fig_input_bytes,
    )?;
    entries.insert(name, ZipWriteEntry { data, deflate });
    Ok(next)
}

fn check_min_stored_zip_bytes(
    current_min_bytes: usize,
    entries: &BTreeMap<String, ZipWriteEntry>,
    name: &str,
    min_payload_len: usize,
    max_fig_input_bytes: usize,
) -> DesignResult<usize> {
    let framing = zip_entry_framing_bytes(name.len()).ok_or(DesignError::LimitExceeded {
        limit: "MAX_FIG_INPUT_BYTES",
        actual: u64::MAX,
        max: max_fig_input_bytes as u64,
    })?;
    let added = framing
        .checked_add(min_payload_len)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: max_fig_input_bytes as u64,
        })?;
    let existing = entries.get(name).map_or(0, |prev| {
        let prev_payload = if prev.deflate { 0 } else { prev.data.len() };
        framing.saturating_add(prev_payload)
    });
    let next = current_min_bytes
        .saturating_sub(existing)
        .checked_add(added)
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: u64::MAX,
            max: max_fig_input_bytes as u64,
        })?;
    if next > max_fig_input_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: next as u64,
            max: max_fig_input_bytes as u64,
        });
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::compile_pass::{
        compile_fig_to_writer_with_budget_and_limits, compile_fig_with_budget_and_limits,
    };
    use super::super::import_media::FigImportSource;
    use super::super::import_pass::import_fig_source_with_budget_and_limits;
    use super::*;
    use crate::fs_section::FileSection;
    use crate::ir::hash::sha256_hex;
    use crate::ir::{AssetSnapshot, AssetSourceHandle, AssetStreamSource};
    use crate::kiwi::wire::read_zip_archive;

    const LAZY: &[u8] = b"lazy image";
    const BLOB: &[u8] = b"blob image";
    const CLIP: &[u8] = b"clip";

    /// Serves `reads[n]` on the n-th open, and the last one from then on.
    struct Source {
        reads: Vec<&'static [u8]>,
        opens: AtomicUsize,
    }

    impl AssetStreamSource for Source {
        fn byte_len(&self) -> u64 {
            self.reads[0].len() as u64
        }

        fn open(&self) -> DesignResult<AssetStream<'_>> {
            let open = self.opens.fetch_add(1, Ordering::Relaxed);
            Ok(AssetStream::from_slice(
                self.reads[open.min(self.reads.len() - 1)],
            ))
        }
    }

    fn insert_lazy(assets: &mut AssetStore, sha: &str, reads: &[&'static [u8]]) {
        let source = AssetSourceHandle::new(Source {
            reads: reads.to_vec(),
            opens: AtomicUsize::new(0),
        });
        assets.insert_lazy(sha, source, AssetSnapshot::default());
    }

    fn document() -> AkDesignDocument {
        let wire_keys = [("wire-a", LAZY), ("wire-b", LAZY)]
            .map(|(key, bytes)| (key.to_owned(), sha256_hex(bytes)));
        let preserved = PreservedFigData {
            asset_wire_to_sha256: BTreeMap::from(wire_keys),
            preserved_videos: BTreeMap::from([(
                "videos/clip.mp4".to_owned(),
                BASE64_STANDARD.encode(CLIP),
            )]),
            ..Default::default()
        };
        AkDesignDocument {
            name: "Packed".to_owned(),
            version: 1,
            preserved: Some(preserved.into()),
            ..Default::default()
        }
    }

    fn mixed_assets() -> AssetStore {
        let mut assets = AssetStore::new();
        let blob_sha = sha256_hex(BLOB);
        assets.insert(blob_sha.clone(), BLOB.to_vec(), AssetSnapshot::default());
        insert_lazy(&mut assets, &blob_sha, &[b"shadowed"]);
        insert_lazy(&mut assets, &sha256_hex(LAZY), &[LAZY]);
        assets
    }

    fn compile_both(
        assets: &AssetStore,
        limits: &DesignLimits,
    ) -> (
        DesignResult<Vec<u8>>,
        DesignResult<CompiledFigStream>,
        Vec<u8>,
    ) {
        let doc = document();
        let budget = RequestMemoryBudget::default();
        let in_memory = compile_fig_with_budget_and_limits(&doc, assets, None, &budget, limits);
        assert_eq!(budget.current_bytes(), 0);
        let mut out = Vec::new();
        let streamed = compile_fig_to_writer_with_budget_and_limits(
            &doc, assets, None, &mut out, &budget, limits,
        );
        assert_eq!(budget.current_bytes(), 0);
        (in_memory, streamed, out)
    }

    #[test]
    fn both_outputs_are_identical_and_contain_lazy_assets() {
        let limits = DesignLimits::default();
        let (in_memory, streamed, out) = compile_both(&mixed_assets(), &limits);
        let in_memory = in_memory.unwrap();
        assert!(in_memory == out, "archives differ");
        assert_eq!(
            streamed.unwrap(),
            CompiledFigStream {
                sha256: sha256_hex(&out),
                bytes_len: out.len() as u64,
            }
        );

        let entries = read_zip_archive(&in_memory).unwrap();
        let blob_entry = format!("images/{}", sha256_hex(BLOB));
        for (name, bytes) in [
            ("images/wire-a", LAZY),
            ("images/wire-b", LAZY),
            (blob_entry.as_str(), BLOB),
            ("videos/clip.mp4", CLIP),
            (THUMBNAIL_ENTRY, MINIMAL_THUMBNAIL_PNG),
        ] {
            assert_eq!(entries.get(name).map(Vec::as_slice), Some(bytes), "{name}");
        }
        assert_eq!(entries.len(), 7);

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&out).unwrap();
        let section = FileSection::from_file(file, "packed.fig").unwrap();
        let (doc, imported) = import_fig_source_with_budget_and_limits(
            FigImportSource::File(&section),
            &RequestMemoryBudget::default(),
            &limits,
        )
        .unwrap();
        assert_eq!(imported.lazy_sources.len(), 2);
        let preserved = doc.preserved.unwrap();
        assert_eq!(
            preserved.preserved_videos["videos/clip.mp4"],
            BASE64_STANDARD.encode(CLIP)
        );
    }

    #[test]
    fn a_lazy_asset_that_changes_between_reads_fails_the_stream() {
        let mut assets = AssetStore::new();
        insert_lazy(&mut assets, "abc", &[b"first", b"first", b"other"]);
        let (in_memory, streamed, _) = compile_both(&assets, &DesignLimits::default());
        assert!(in_memory.is_ok());
        let err = streamed.unwrap_err();
        assert!(
            matches!(&err, DesignError::Codec(msg) if msg.contains("changed between two reads")),
            "{err:?}"
        );
    }

    #[test]
    fn streamed_output_ignores_the_input_cap_but_not_the_entry_cap() {
        let input_cap = DesignLimits {
            max_fig_input_bytes: 1,
            ..DesignLimits::default()
        };
        let (in_memory, streamed, out) = compile_both(&mixed_assets(), &input_cap);
        assert!(matches!(
            in_memory,
            Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                ..
            })
        ));
        assert_eq!(streamed.unwrap().bytes_len, out.len() as u64);

        let entry_cap = DesignLimits {
            max_zip_entries: 6,
            ..DesignLimits::default()
        };
        let (in_memory, streamed, out) = compile_both(&mixed_assets(), &entry_cap);
        for err in [in_memory.unwrap_err(), streamed.unwrap_err()] {
            assert!(
                matches!(
                    err,
                    DesignError::LimitExceeded {
                        limit: "MAX_ZIP_ENTRIES",
                        actual: 7,
                        max: 6,
                    }
                ),
                "{err:?}"
            );
        }
        assert!(out.is_empty(), "limit must fail before any output");
    }
}
