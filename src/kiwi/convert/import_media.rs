use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::{AssetSnapshot, AssetStore, FigMetaJson};
use crate::kiwi::wire::{
    FigContainer, FigContainerKind, decode_fig_container_with_limits, is_zip_archive,
    read_zip_archive_with_limits, reserve_additional,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::utf::{detect_image_ext, find_canvas_entry_name, sha256_hex};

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
    }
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
        let canvas_name = find_canvas_entry_name(&entries).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
        let canvas_owned = entries.remove(&canvas_name).ok_or_else(|| {
            DesignError::Codec("no canvas entry found in .fig ZIP archive".to_owned())
        })?;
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
        return Err(DesignError::Codec(
            "input is neither a ZIP .fig archive nor a fig-kiwi container".to_owned(),
        ));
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
