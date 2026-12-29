use std::collections::BTreeMap;
use std::io::Read;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs_section::{FileSection, STREAM_CHUNK_BYTES, design_from_io};
use crate::ir::{
    ArchiveEntry, AssetSnapshot, AssetSourceHandle, AssetStore, AssetStream, AssetStreamSource,
    CompactWireStore, FigMetaJson, UnloadedLayers,
};
use crate::kiwi::render_scan::{FileIndex, RenderScope, ScopedMessage, read_scoped_message};
use crate::kiwi::schema_table::{KiwiSchema, decode_binary_schema_with_limits};
use crate::kiwi::stream::build_compact_wire_store_requiring_node_changes;
use crate::kiwi::wire::stream_read::split_fig_container;
use crate::kiwi::wire::zip_dir::{
    ENTRY_EXPANSION_LIMIT, ZipDirectory, ZipEntry, budgeted_vec, read_range_budgeted,
};
use crate::kiwi::wire::{
    FigContainer, FigContainerKind, decode_fig_container_with_limits, is_zip_archive,
    read_zip_archive_with_limits, reserve_additional,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::blob_table::CaptureMode;
use super::utf::{detect_image_ext, find_canvas_entry_name, sha256_hex};

/// Most bytes of ZIP members, headers included, that a verified copy may keep.
pub(crate) const MAX_VERIFIED_IMAGE_BYTES: usize = 128 * 1024 * 1024;

const IMAGE_FOLDER: &str = "images/";
const SHA256_HEX_BYTES: usize = 64;
/// Retained bytes per streamed image besides its names: source, four digests, and map slots at half fill.
const IMAGE_INDEX_BYTES: usize = size_of::<ZipImageSource>()
    + 4 * SHA256_HEX_BYTES
    + 2 * (size_of::<(String, String)>()
        + size_of::<(String, AssetSourceHandle)>()
        + size_of::<(String, AssetSnapshot)>());

/// Map slots at half fill for one registered thumbnail.
const THUMBNAIL_INDEX_BYTES: usize = 2 * size_of::<(String, String)>();
/// Longest magic that `detect_image_ext` looks at.
const IMAGE_MAGIC_BYTES: usize = 12;

/// What the asset store of the import says about one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredImage {
    pub(crate) key: String,
    /// `None` if the source does not hold it.
    pub(crate) entry: Option<ArchiveEntry>,
    /// Independent of `entry`: an image that is absent may have a thumbnail, too.
    pub(crate) thumbnail: Option<String>,
}

pub(super) struct ImportedMedia {
    pub(super) assets: AssetStore,
    pub(super) wire_to_sha256: BTreeMap<String, String>,
    pub(super) videos: BTreeMap<String, String>,
    pub(super) meta_file_name: Option<String>,
    pub(super) reservation: MemoryReservation,
}

/// The message of a `.fig` file with its schema and the index of its records and blobs.
pub(super) struct ImportedMessage {
    pub(super) container_version: u32,
    pub(super) schema_raw: Vec<u8>,
    pub(super) schema: KiwiSchema,
    pub(super) schema_reservation: MemoryReservation,
    /// The whole message; empty for a render-only import, whose `store.render_only` holds what it kept.
    pub(super) data_raw: Vec<u8>,
    /// Covers `schema_raw` and `data_raw`.
    pub(super) container_reservation: MemoryReservation,
    pub(super) store: CompactWireStore,
    pub(super) store_reservation: MemoryReservation,
    /// Set for a render-only import.
    pub(super) file: Option<FileIndex>,
    pub(super) layers_below: Option<(UnloadedLayers, MemoryReservation)>,
}

impl ImportedMessage {
    fn whole(
        container: FigContainer,
        mut container_reservation: MemoryReservation,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let FigContainer {
            version: container_version,
            schema_deflated,
            schema_raw,
            data_raw,
            extra_chunks,
            ..
        } = container;
        drop((schema_deflated, extra_chunks));
        container_reservation.resize(schema_raw.len().saturating_add(data_raw.len()))?;
        let (schema, schema_reservation) =
            decode_binary_schema_with_limits(&schema_raw, budget, limits)?;
        let (store, store_reservation) =
            build_compact_wire_store_requiring_node_changes(&schema, &data_raw, budget, limits)?;
        if store.blob_slices.len() > limits.max_node_changes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual: store.blob_slices.len() as u64,
                max: limits.max_node_changes as u64,
            });
        }
        Ok(Self {
            container_version,
            schema_raw,
            schema,
            schema_reservation,
            data_raw,
            container_reservation,
            store,
            store_reservation,
            file: None,
            layers_below: None,
        })
    }

    /// Never holds the decompressed message whole; `canvas` is read twice.
    fn scoped(
        canvas: &[u8],
        scope: RenderScope<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let split = split_fig_container(canvas, budget, limits)?;
        let (schema, schema_reservation) =
            decode_binary_schema_with_limits(&split.schema_raw, budget, limits)?;
        let ScopedMessage {
            store,
            store_reservation,
            file,
            layers_below,
        } = read_scoped_message(split.data, &schema, scope, budget, limits)?;
        Ok(Self {
            container_version: split.version,
            schema_raw: split.schema_raw,
            schema,
            schema_reservation,
            data_raw: Vec::new(),
            container_reservation: split.reservation,
            store,
            store_reservation,
            file: Some(file),
            layers_below,
        })
    }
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

    fn archive_entry(&self) -> DesignResult<Option<ArchiveEntry>> {
        self.entry.archive_entry().map(Some)
    }
}

fn missing_canvas_err() -> DesignError {
    DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
}

fn unknown_container_err() -> DesignError {
    DesignError::Codec("input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned())
}

/// Reads what `scope` needs for rendering, or the whole file for an editable import when it is `None`.
pub(super) fn read_message_and_media(
    source: FigImportSource<'_>,
    scope: Option<RenderScope<'_>>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(ImportedMessage, ImportedMedia)> {
    let Some(scope) = scope else {
        let (container, media) = read_source(
            source,
            CaptureMode::Full,
            budget,
            limits,
            |canvas, limits| decode_fig_container_with_limits(canvas, budget, limits),
        )?;
        let (container, reservation) = container;
        let message = ImportedMessage::whole(container, reservation, budget, limits)?;
        return Ok((message, media));
    };
    let capture = CaptureMode::RenderOnly;
    read_source(source, capture, budget, limits, |canvas, limits| {
        ImportedMessage::scoped(canvas, scope, budget, limits)
    })
}

/// Lends the fig-kiwi container to `decode` and frees it before anything else is done with the result.
fn read_source<T>(
    source: FigImportSource<'_>,
    capture: CaptureMode,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    decode: impl FnOnce(&[u8], &DesignLimits) -> DesignResult<T>,
) -> DesignResult<(T, ImportedMedia)> {
    match source {
        FigImportSource::Bytes(fig_bytes) => {
            if fig_bytes.len() > limits.max_fig_input_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_FIG_INPUT_BYTES",
                    actual: fig_bytes.len() as u64,
                    max: limits.max_fig_input_bytes as u64,
                });
            }
            read_from_bytes(fig_bytes, capture, budget, limits, decode)
        }
        FigImportSource::File(file) => {
            file.preflight_fig(limits)?;
            read_from_file(file, capture, budget, limits, decode)
        }
    }
}

fn read_from_file<T>(
    file: &FileSection,
    capture: CaptureMode,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    decode: impl FnOnce(&[u8], &DesignLimits) -> DesignResult<T>,
) -> DesignResult<(T, ImportedMedia)> {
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
        let message = decode_canvas(canvas, budget, limits, decode)?;
        let entries = directory.entries();
        read_media_entries(entries, canvas.name(), capture, budget, &mut media)?;
        return Ok((message, media));
    }
    if FigContainerKind::from_magic(magic).is_none() {
        return Err(unknown_container_err());
    }
    let mut file_reservation = budget.try_reserve(0)?;
    let bytes = read_range_budgeted(file, 0, file.len(), budget, &mut file_reservation)?;
    Ok((decode(&bytes, limits)?, media))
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

fn decode_canvas<T>(
    canvas: &ZipEntry,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    decode: impl FnOnce(&[u8], &DesignLimits) -> DesignResult<T>,
) -> DesignResult<T> {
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
    decode(&bytes, &canvas_limits)
}

fn read_media_entries(
    entries: &[ZipEntry],
    canvas_name: &str,
    capture: CaptureMode,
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
        } else if let Some(hash_key) = name.strip_prefix(IMAGE_FOLDER)
            && !hash_key.is_empty()
        {
            register_lazy_image(entry, hash_key, &mut chunk, budget, media)?;
        } else if capture.keeps_export_data()
            && name.starts_with("videos/")
            && name.len() > "videos/".len()
        {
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
    let byte_len = admit_image(entry, hash_key, budget, &mut media.reservation)?;
    let (canonical_sha, ext) = hash_image(entry, chunk, budget)?;
    media
        .wire_to_sha256
        .insert(hash_key.to_ascii_lowercase(), canonical_sha.clone());
    insert_zip_image(
        &mut media.assets,
        entry.clone(),
        canonical_sha,
        ext,
        byte_len,
        budget,
    );
    Ok(())
}

/// Checks the declared size of an image, charges its place in the index and returns the size.
fn admit_image(
    entry: &ZipEntry,
    hash_key: &str,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<usize> {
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
        reservation,
        IMAGE_INDEX_BYTES.saturating_add(name_bytes),
    )?;
    Ok(byte_len)
}

fn insert_zip_image(
    assets: &mut AssetStore,
    entry: ZipEntry,
    sha256: String,
    ext: &str,
    byte_len: usize,
    budget: &RequestMemoryBudget,
) {
    let snapshot = AssetSnapshot {
        sha256: sha256.clone(),
        ext: ext.to_owned(),
        width: None,
        height: None,
        byte_len,
    };
    let source = AssetSourceHandle::new(ZipImageSource {
        entry,
        budget: budget.clone(),
    });
    assets.insert_lazy(sha256, source, snapshot);
}

/// The images and thumbnails of an import, read from `copy` alone, charged as the import charges them.
pub(crate) fn open_stored_images(
    copy: &FileSection,
    images: &[StoredImage],
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetStore> {
    let mut assets = AssetStore::new();
    let mut reservation = budget.try_reserve(0)?;
    for StoredImage {
        key,
        entry,
        thumbnail,
    } in images
    {
        if let Some(stored) = entry {
            let entry = ZipEntry::from_archive(copy.clone(), stored)?;
            let hash_key = entry
                .name()
                .strip_prefix(IMAGE_FOLDER)
                .filter(|hash_key| !hash_key.is_empty())
                .ok_or_else(|| {
                    DesignError::Codec(format!("ZIP entry `{}` is not an image", entry.name()))
                })?;
            let byte_len = admit_image(&entry, hash_key, budget, &mut reservation)?;
            let mut magic = [0_u8; IMAGE_MAGIC_BYTES];
            let filled = fill_chunk(&mut entry.open(budget)?, &mut magic)?;
            let ext = detect_image_ext(&magic[..filled]);
            insert_zip_image(&mut assets, entry, key.clone(), ext, byte_len, budget);
        }
        if let Some(thumbnail) = thumbnail {
            let bytes = THUMBNAIL_INDEX_BYTES + key.len() + thumbnail.len();
            reserve_additional(budget, &mut reservation, bytes)?;
            assets.register_thumbnail(key.clone(), thumbnail.clone());
        }
    }
    assets.attach_reservation(reservation);
    Ok(assets)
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

fn read_from_bytes<T>(
    fig_bytes: &[u8],
    capture: CaptureMode,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    decode: impl FnOnce(&[u8], &DesignLimits) -> DesignResult<T>,
) -> DesignResult<(T, ImportedMedia)> {
    let mut assets = AssetStore::new();
    let mut asset_wire_to_sha256: BTreeMap<String, String> = BTreeMap::new();
    let mut preserved_videos: BTreeMap<String, String> = BTreeMap::new();
    let mut meta_file_name: Option<String> = None;

    let (message, media_reservation) = if is_zip_archive(fig_bytes) {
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
            } else if capture.keeps_export_data()
                && name.starts_with("videos/")
                && name.len() > "videos/".len()
            {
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
        let message = decode(&canvas_owned, limits)?;
        drop(canvas_owned);
        zip_reservation.resize(kept_media_bytes)?;
        (message, zip_reservation)
    } else if FigContainerKind::from_magic(fig_bytes).is_some() {
        (decode(fig_bytes, limits)?, budget.try_reserve(0)?)
    } else {
        return Err(unknown_container_err());
    };

    Ok((
        message,
        ImportedMedia {
            assets,
            wire_to_sha256: asset_wire_to_sha256,
            videos: preserved_videos,
            meta_file_name,
            reservation: media_reservation,
        },
    ))
}

#[cfg(test)]
mod verified_tests;
