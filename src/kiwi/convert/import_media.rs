use std::collections::BTreeMap;
use std::io::Read;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::{FileSection, STREAM_CHUNK_BYTES, design_from_io};
use crate::ir::{
    AssetSnapshot, AssetSourceHandle, AssetStore, AssetStream, AssetStreamSource, FigMetaJson,
};
use crate::kiwi::wire::zip_dir::{
    ENTRY_EXPANSION_LIMIT, ZipDirectory, ZipEntry, budgeted_vec, read_range_budgeted,
};
use crate::kiwi::wire::{
    FigContainer, FigContainerKind, decode_fig_container_with_limits, is_zip_archive,
    read_zip_archive_with_limits, reserve_additional,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::utf::{detect_image_ext, find_canvas_entry_name, sha256_hex};

const SHA256_HEX_BYTES: usize = 64;
/// Retained bytes per streamed image besides its names: source, four digests, and map slots at half fill.
const IMAGE_INDEX_BYTES: usize = size_of::<ZipImageSource>()
    + 4 * SHA256_HEX_BYTES
    + 2 * (size_of::<(String, String)>()
        + size_of::<(String, AssetSourceHandle)>()
        + size_of::<(String, AssetSnapshot)>());

pub(super) struct ImportedMedia {
    pub(super) assets: AssetStore,
    pub(super) wire_to_sha256: BTreeMap<String, String>,
    pub(super) videos: BTreeMap<String, String>,
    pub(super) meta_file_name: Option<String>,
    pub(super) reservation: MemoryReservation,
}

/// Where the `.fig` input is read from.
#[derive(Clone, Copy)]
pub enum FigImportSource<'a> {
    Bytes(&'a [u8]),
    File(&'a FileSection),
}

/// An image that stays in the `.fig` archive and is inflated on every `open`.
struct ZipImageSource {
    entry: ZipEntry,
    budget: RequestMemoryBudget,
}

impl AssetStreamSource for ZipImageSource {
    fn byte_len(&self) -> u64 {
        self.entry.uncompressed_size()
    }

    fn open(&self) -> DesignResult<AssetStream<'_>> {
        Ok(AssetStream {
            byte_len: self.byte_len(),
            reader: Box::new(self.entry.open(&self.budget)?),
        })
    }
}

fn missing_canvas_err() -> DesignError {
    DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
}

fn unknown_container_err() -> DesignError {
    DesignError::Codec("input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned())
}

pub(super) fn read_container_and_media(
    source: FigImportSource<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(FigContainer, MemoryReservation, ImportedMedia)> {
    match source {
        FigImportSource::Bytes(fig_bytes) => {
            if fig_bytes.len() > limits.max_fig_input_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_FIG_INPUT_BYTES",
                    actual: fig_bytes.len() as u64,
                    max: limits.max_fig_input_bytes as u64,
                });
            }
            read_from_bytes(fig_bytes, budget, limits)
        }
        FigImportSource::File(file) => {
            file.preflight_fig(limits)?;
            read_from_file(file, budget, limits)
        }
    }
}

fn read_from_file(
    file: &FileSection,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(FigContainer, MemoryReservation, ImportedMedia)> {
    let mut media = ImportedMedia {
        assets: AssetStore::new(),
        wire_to_sha256: BTreeMap::new(),
        videos: BTreeMap::new(),
        meta_file_name: None,
        reservation: budget.try_reserve(0)?,
    };
    let mut magic = [0_u8; 8];
    let magic_len = file.len().min(magic.len() as u64) as usize;
    let magic = &mut magic[..magic_len];
    file.read_exact_at(0, magic)?;

    if is_zip_archive(magic) {
        let directory = ZipDirectory::open(file, budget, limits)?;
        let canvas = find_canvas_entry(directory.entries()).ok_or_else(missing_canvas_err)?;
        let (container, container_reservation) = decode_canvas(canvas, budget, limits)?;
        read_media_entries(directory.entries(), canvas.name(), budget, &mut media)?;
        return Ok((container, container_reservation, media));
    }
    if FigContainerKind::from_magic(magic).is_none() {
        return Err(unknown_container_err());
    }
    let mut file_reservation = budget.try_reserve(0)?;
    let bytes = read_range_budgeted(file, 0, file.len(), budget, &mut file_reservation)?;
    let (container, container_reservation) =
        decode_fig_container_with_limits(&bytes, budget, limits)?;
    Ok((container, container_reservation, media))
}

/// Same choice as `find_canvas_entry_name`, for entries sorted by name.
fn find_canvas_entry(entries: &[ZipEntry]) -> Option<&ZipEntry> {
    let named = |wanted: &str| entries.iter().find(|entry| entry.name() == wanted);
    named("canvas.fig").or_else(|| named("canvas")).or_else(|| {
        entries
            .iter()
            .filter(|entry| {
                let lower = entry.name().to_ascii_lowercase();
                !lower.ends_with(".png")
                    && !lower.ends_with(".jpg")
                    && !lower.ends_with(".jpeg")
                    && !lower.ends_with(".webp")
                    && !lower.ends_with(".json")
                    && !lower.starts_with("images/")
                    && !lower.starts_with("videos/")
            })
            .max_by_key(|entry| entry.uncompressed_size())
    })
}

fn decode_canvas(
    canvas: &ZipEntry,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(FigContainer, MemoryReservation)> {
    let mut canvas_reservation = budget.try_reserve(0)?;
    let bytes = canvas.read(
        limits.max_kiwi_decompressed_bytes as u64,
        "MAX_KIWI_DECOMPRESSED_BYTES",
        budget,
        &mut canvas_reservation,
    )?;
    let canvas_limits = DesignLimits {
        max_fig_input_bytes: limits.max_fig_input_bytes.max(bytes.len()),
        ..*limits
    };
    decode_fig_container_with_limits(&bytes, budget, &canvas_limits)
}

fn read_media_entries(
    entries: &[ZipEntry],
    canvas_name: &str,
    budget: &RequestMemoryBudget,
    media: &mut ImportedMedia,
) -> DesignResult<()> {
    let mut chunk_reservation = budget.try_reserve(0)?;
    let mut chunk = budgeted_vec(STREAM_CHUNK_BYTES, budget, &mut chunk_reservation)?;
    chunk.resize(STREAM_CHUNK_BYTES, 0_u8);
    for entry in entries {
        let name = entry.name();
        if name == canvas_name {
            continue;
        }
        if name == "meta.json" {
            let mut meta_reservation = budget.try_reserve(0)?;
            let data = read_small_entry(entry, budget, &mut meta_reservation)?;
            if let Ok(meta_json) = serde_json::from_slice::<FigMetaJson>(&data) {
                media.meta_file_name = meta_json.file_name;
            }
        } else if let Some(hash_key) = name.strip_prefix("images/")
            && !hash_key.is_empty()
        {
            register_lazy_image(entry, hash_key, &mut chunk, budget, media)?;
        } else if name.starts_with("videos/") && name.len() > "videos/".len() {
            let mut video_reservation = budget.try_reserve(0)?;
            let data = read_small_entry(entry, budget, &mut video_reservation)?;
            let est_b64 = data.len().div_ceil(3).saturating_mul(4);
            reserve_additional(budget, &mut media.reservation, est_b64)?;
            media
                .videos
                .insert(name.to_owned(), BASE64_STANDARD.encode(&data));
        }
    }
    Ok(())
}

fn read_small_entry(
    entry: &ZipEntry,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u8>> {
    entry.read(
        entry.expansion_limit(),
        ENTRY_EXPANSION_LIMIT,
        budget,
        reservation,
    )
}

fn register_lazy_image(
    entry: &ZipEntry,
    hash_key: &str,
    chunk: &mut [u8],
    budget: &RequestMemoryBudget,
    media: &mut ImportedMedia,
) -> DesignResult<()> {
    entry.require_size_within(entry.expansion_limit(), ENTRY_EXPANSION_LIMIT)?;
    let byte_len = usize::try_from(entry.uncompressed_size()).map_err(|_| {
        DesignError::Codec(format!(
            "ZIP entry `{}` is too large for this platform",
            entry.name()
        ))
    })?;
    let name_bytes = entry.name().len().saturating_add(hash_key.len());
    reserve_additional(
        budget,
        &mut media.reservation,
        IMAGE_INDEX_BYTES.saturating_add(name_bytes),
    )?;
    let (canonical_sha, ext) = hash_image(entry, chunk, budget)?;
    let snapshot = AssetSnapshot {
        sha256: canonical_sha.clone(),
        ext: ext.to_owned(),
        width: None,
        height: None,
        byte_len,
    };
    media
        .wire_to_sha256
        .insert(hash_key.to_ascii_lowercase(), canonical_sha.clone());
    let source = AssetSourceHandle::new(ZipImageSource {
        entry: entry.clone(),
        budget: budget.clone(),
    });
    media.assets.insert_lazy(canonical_sha, source, snapshot);
    Ok(())
}

/// Streams one image and returns its SHA-256 and the extension of its magic bytes.
fn hash_image(
    entry: &ZipEntry,
    chunk: &mut [u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<(String, &'static str)> {
    let mut reader = entry.open(budget)?;
    let mut hasher = Sha256::new();
    let mut filled = fill_chunk(&mut reader, chunk)?;
    let ext = detect_image_ext(&chunk[..filled]);
    while filled > 0 {
        hasher.update(&chunk[..filled]);
        filled = fill_chunk(&mut reader, chunk)?;
    }
    Ok((hex::encode(hasher.finalize()), ext))
}

/// Fills `chunk` unless the stream ends first, so the first chunk always holds the whole magic.
fn fill_chunk(reader: &mut impl Read, chunk: &mut [u8]) -> DesignResult<usize> {
    let mut filled = 0;
    while filled < chunk.len() {
        let read = reader.read(&mut chunk[filled..]).map_err(design_from_io)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

fn read_from_bytes(
    fig_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(FigContainer, MemoryReservation, ImportedMedia)> {
    let mut assets = AssetStore::new();
    let mut asset_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
    let mut preserved_videos: BTreeMap<String, String> = BTreeMap::new();
    let mut meta_file_name: Option<String> = None;

    let (container, container_reservation, media_reservation) = if is_zip_archive(fig_bytes) {
        let (mut entries, mut zip_reservation) =
            read_zip_archive_with_limits(fig_bytes, budget, limits)?;
        let canvas_name = find_canvas_entry_name(&entries).ok_or_else(missing_canvas_err)?;
        let canvas_owned = entries
            .remove(&canvas_name)
            .ok_or_else(missing_canvas_err)?;
        let mut video_b64_reservation = budget.try_reserve(0)?;
        for (name, data) in entries {
            if name == "meta.json" {
                if let Ok(meta_json) = serde_json::from_slice::<FigMetaJson>(&data) {
                    meta_file_name = meta_json.file_name;
                }
            } else if let Some(hash_key) = name.strip_prefix("images/")
                && !hash_key.is_empty()
            {
                let wire_key = hash_key.to_ascii_lowercase();
                let canonical_sha = sha256_hex(&data);
                let snapshot = AssetSnapshot {
                    sha256: canonical_sha.clone(),
                    ext: detect_image_ext(&data).to_owned(),
                    width: None,
                    height: None,
                    byte_len: data.len(),
                };
                asset_wire_to_sha256.insert(wire_key, canonical_sha.clone());
                assets.insert(canonical_sha, data, snapshot);
            } else if name.starts_with("videos/") && name.len() > "videos/".len() {
                let est_b64 = data.len().div_ceil(3).saturating_mul(4);
                reserve_additional(budget, &mut video_b64_reservation, est_b64)?;
                preserved_videos.insert(name, BASE64_STANDARD.encode(&data));
            }
        }
        let kept_media_bytes: usize = assets
            .blobs
            .values()
            .map(Vec::len)
            .fold(0_usize, usize::saturating_add)
            .saturating_add(
                preserved_videos
                    .values()
                    .map(String::len)
                    .fold(0_usize, usize::saturating_add),
            );
        drop(video_b64_reservation);
        zip_reservation.resize(canvas_owned.len().saturating_add(kept_media_bytes))?;
        let (container, container_res) =
            decode_fig_container_with_limits(&canvas_owned, budget, limits)?;
        drop(canvas_owned);
        zip_reservation.resize(kept_media_bytes)?;
        (container, container_res, zip_reservation)
    } else if FigContainerKind::from_magic(fig_bytes).is_some() {
        let (container, container_res) =
            decode_fig_container_with_limits(fig_bytes, budget, limits)?;
        let empty_res = budget.try_reserve(0)?;
        (container, container_res, empty_res)
    } else {
        return Err(unknown_container_err());
    };

    Ok((
        container,
        container_reservation,
        ImportedMedia {
            assets,
            wire_to_sha256: asset_wire_to_sha256,
            videos: preserved_videos,
            meta_file_name,
            reservation: media_reservation,
        },
    ))
}
