use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::KIWI_SCHEMA_BIN;
use crate::ir::{AkDesignDocument, AssetStore, ColorRgba, PageMeta, PreservedFigData};
use crate::kiwi::wire::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, ZIP_EOCD_BYTES, ZipWriteEntry,
    encode_fig_container_with_budget, reserve_additional, write_zip_archive_with_limits,
    zip_entry_framing_bytes,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::MINIMAL_THUMBNAIL_PNG;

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

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_fig_container_and_zip(
    doc: &AkDesignDocument,
    effective_pages: &[PageMeta],
    assets: &AssetStore,
    preserved: Option<&PreservedFigData>,
    data_raw: Vec<u8>,
    export_reservation: &mut MemoryReservation,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Vec<u8>> {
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
    let mut sha256_to_wire_all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(p) = preserved {
        for (wk, sha) in &p.asset_wire_to_sha256 {
            sha256_to_wire_all
                .entry(sha.to_ascii_lowercase())
                .or_default()
                .push(wk.to_ascii_lowercase());
        }
    }
    let canvas_fig = encode_fig_container_with_budget(
        FigContainerKind::Design,
        container_version,
        schema_raw_bytes,
        &data_raw,
        budget,
    )?;
    drop(data_raw);
    export_reservation.resize(canvas_fig.len())?;
    let bg = effective_pages
        .first()
        .and_then(|p| p.background)
        .unwrap_or_else(|| ColorRgba::new(0.96, 0.96, 0.96, 1.0));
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
    let meta_bytes = serde_json::to_vec(&meta_json)
        .map_err(|err| DesignError::Codec(format!("failed to serialize meta.json: {err}")))?;
    reserve_additional(
        budget,
        export_reservation,
        meta_bytes.len().saturating_add(MINIMAL_THUMBNAIL_PNG.len()),
    )?;

    let max_fig_bytes = limits.max_fig_input_bytes;
    let max_zip_entries = limits.max_zip_entries;
    let mut zip_entries = BTreeMap::new();
    let mut min_archive_bytes = ZIP_EOCD_BYTES;
    for (name, data, deflate) in [
        ("canvas.fig".to_owned(), canvas_fig, true),
        ("meta.json".to_owned(), meta_bytes, true),
        (
            "thumbnail.png".to_owned(),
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

    for (hash, data) in &assets.blobs {
        let lower = hash.to_ascii_lowercase();
        let fallback = [lower.clone()];
        let keys = sha256_to_wire_all
            .get(&lower)
            .map_or(&fallback[..], Vec::as_slice);
        for wire_key in keys {
            let entry_name = format!("images/{wire_key}");
            check_zip_entry_limit(&zip_entries, &entry_name, max_zip_entries)?;
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                &entry_name,
                data.len(),
                max_fig_bytes,
            )?;
            reserve_additional(budget, export_reservation, data.len())?;
            zip_entries.insert(
                entry_name,
                ZipWriteEntry {
                    data: data.clone(),
                    deflate: false,
                },
            );
        }
    }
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
            let est_decoded = (bytes_b64.len() / 4).saturating_mul(3).saturating_add(3);
            if est_decoded > budget.remaining_bytes() {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual: budget.current_bytes().saturating_add(est_decoded) as u64,
                    max: budget.limit_bytes() as u64,
                });
            }
            let bytes = BASE64_STANDARD.decode(bytes_b64).map_err(|err| {
                DesignError::Codec(format!(
                    "invalid preserved video base64 for `{video_path}`: {err}"
                ))
            })?;
            min_archive_bytes = check_min_stored_zip_bytes(
                min_archive_bytes,
                &zip_entries,
                video_path,
                bytes.len(),
                max_fig_bytes,
            )?;
            reserve_additional(budget, export_reservation, bytes.len())?;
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

    let zip_out = write_zip_archive_with_limits(&zip_entries, budget, limits)?;
    drop(zip_entries);
    Ok(zip_out)
}

fn check_zip_entry_limit(
    entries: &BTreeMap<String, ZipWriteEntry>,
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
