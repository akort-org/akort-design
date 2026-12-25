use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use super::{ALLOWED_EXTENSIONS, AssetReference, normalize_asset_hash};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, AssetSourceHandle, AssetStore, NodeId, OverrideValue, Paint, PaintKind,
};

const DIGEST_DOMAIN: &[u8] = b"akort-design:assets:v1\0";
const LAZY_DIGEST_DOMAIN: &[u8] = b"akort-design:assets:lazy:v1\0";

pub fn collect_asset_references(doc: &AkDesignDocument) -> Vec<AssetReference> {
    let mut refs = Vec::new();
    for (node_id, node) in &doc.nodes {
        if let Some(raw) = &node.image_asset {
            refs.push(AssetReference {
                raw: raw.clone(),
                normalized_hash: normalize_asset_hash(raw),
                node_id: Some(node_id.clone()),
                location: "image_asset".to_owned(),
            });
        }
        for (i, paint) in node.fills.iter().enumerate() {
            collect_paint_references(paint, Some(node_id), &format!("fills[{i}]"), &mut refs);
        }
        for (i, stroke) in node.strokes.iter().enumerate() {
            collect_paint_references(
                &stroke.paint,
                Some(node_id),
                &format!("strokes[{i}]"),
                &mut refs,
            );
        }
        for (i, ov) in node.instance_overrides.iter().enumerate() {
            match &ov.value {
                OverrideValue::ImageAsset(raw) => {
                    refs.push(AssetReference {
                        raw: raw.clone(),
                        normalized_hash: normalize_asset_hash(raw),
                        node_id: Some(node_id.clone()),
                        location: format!("instance_overrides[{i}]"),
                    });
                }
                OverrideValue::Fills(paints) => {
                    for (j, paint) in paints.iter().enumerate() {
                        collect_paint_references(
                            paint,
                            Some(node_id),
                            &format!("instance_overrides[{i}].fills[{j}]"),
                            &mut refs,
                        );
                    }
                }
                OverrideValue::StrokePaints(paints) => {
                    for (j, paint) in paints.iter().enumerate() {
                        collect_paint_references(
                            paint,
                            Some(node_id),
                            &format!("instance_overrides[{i}].stroke_paints[{j}]"),
                            &mut refs,
                        );
                    }
                }
                OverrideValue::Text(_)
                | OverrideValue::Icon(_)
                | OverrideValue::Visible(_)
                | OverrideValue::Property(_)
                | OverrideValue::ComponentSwap(_)
                | OverrideValue::Opacity(_)
                | OverrideValue::Size { .. }
                | OverrideValue::Layer(_) => {}
            }
        }
    }
    for (style_key, style) in &doc.styles {
        for (i, paint) in style.paints.iter().enumerate() {
            collect_paint_references(
                paint,
                None,
                &format!("style.{style_key}.paints[{i}]"),
                &mut refs,
            );
        }
    }
    if let Some(preserved) = &doc.preserved {
        let thumbnails: Vec<_> = refs
            .iter()
            .filter_map(|image| {
                let hash = image.normalized_hash.as_ref()?;
                let thumbnail = preserved.image_thumbnails.get(hash)?;
                Some(AssetReference {
                    raw: thumbnail.clone(),
                    normalized_hash: normalize_asset_hash(thumbnail),
                    node_id: image.node_id.clone(),
                    location: format!("{}.thumbnail", image.location),
                })
            })
            .collect();
        refs.extend(thumbnails);
    }
    refs
}

fn collect_paint_references(
    paint: &Paint,
    node_id: Option<&NodeId>,
    location: &str,
    out: &mut Vec<AssetReference>,
) {
    match &paint.kind {
        PaintKind::Image { asset_hash, .. } => {
            out.push(AssetReference {
                raw: asset_hash.clone(),
                normalized_hash: normalize_asset_hash(asset_hash),
                node_id: node_id.cloned(),
                location: location.to_owned(),
            });
        }
        PaintKind::Video {
            poster_hash: Some(poster),
            ..
        } => {
            out.push(AssetReference {
                raw: poster.clone(),
                normalized_hash: normalize_asset_hash(poster),
                node_id: node_id.cloned(),
                location: format!("{location}.poster"),
            });
        }
        PaintKind::Solid { .. }
        | PaintKind::GradientLinear { .. }
        | PaintKind::GradientRadial { .. }
        | PaintKind::GradientAngular { .. }
        | PaintKind::GradientDiamond { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video {
            poster_hash: None, ..
        }
        | PaintKind::Custom { .. } => {}
    }
}

pub fn collect_referenced_asset_hashes(doc: &AkDesignDocument) -> BTreeSet<String> {
    collect_asset_references(doc)
        .into_iter()
        .filter_map(|reference| reference.normalized_hash)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MalformedAssetEntry {
    pub rel_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetInventory {
    pub orphans: Vec<String>,
    pub malformed_entries: Vec<MalformedAssetEntry>,
}

pub fn inspect_asset_inventory(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
) -> DesignResult<AssetInventory> {
    let entries = match fs.list_dir("assets") {
        Ok(entries) => entries,
        Err(DesignError::NotFound(_)) => return Ok(AssetInventory::default()),
        Err(err) => return Err(err),
    };
    let referenced = collect_referenced_asset_hashes(doc);
    let mut orphans = Vec::new();
    let mut malformed_entries = Vec::new();
    for entry in entries {
        if entry.is_dir {
            malformed_entries.push(MalformedAssetEntry {
                rel_path: entry.rel_path,
                reason: "unexpected subdirectory in `assets/`: only flat `<64-hex>.<ext>` image files are allowed".to_owned(),
            });
            continue;
        }
        let Some(filename) = entry.rel_path.strip_prefix("assets/") else {
            malformed_entries.push(MalformedAssetEntry {
                rel_path: entry.rel_path,
                reason: "unexpected asset entry path outside `assets/`".to_owned(),
            });
            continue;
        };
        match parse_asset_filename(filename) {
            Ok((stem, _ext)) => {
                if !referenced.contains(stem) {
                    orphans.push(entry.rel_path);
                }
            }
            Err(err) => {
                malformed_entries.push(MalformedAssetEntry {
                    rel_path: entry.rel_path,
                    reason: err.to_string(),
                });
            }
        }
    }
    orphans.sort();
    malformed_entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(AssetInventory {
        orphans,
        malformed_entries,
    })
}

pub fn find_orphan_assets(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
) -> DesignResult<Vec<String>> {
    let inventory = inspect_asset_inventory(fs, doc)?;
    let mut orphans = inventory.orphans;
    orphans.extend(
        inventory
            .malformed_entries
            .into_iter()
            .map(|entry| entry.rel_path),
    );
    orphans.sort();
    Ok(orphans)
}

fn lazy_only_sources(store: &AssetStore) -> impl Iterator<Item = (&String, &AssetSourceHandle)> {
    store
        .lazy_sources
        .iter()
        .filter(|(hash, _)| !store.blobs.contains_key(*hash))
}

pub fn find_orphan_assets_in_store(store: &AssetStore, doc: &AkDesignDocument) -> Vec<String> {
    let referenced = collect_referenced_asset_hashes(doc);
    let mut orphans = Vec::new();
    let lazy_keys = lazy_only_sources(store).map(|(hash, _)| hash);
    for hash in store.blobs.keys().chain(lazy_keys) {
        let lower = hash.to_ascii_lowercase();
        if !referenced.contains(lower.as_str()) {
            let ext = store.meta.get(hash).map_or("bin", |meta| meta.ext.as_str());
            orphans.push(format!("assets/{hash}.{ext}"));
        }
    }
    orphans.sort();
    orphans
}

pub fn canonical_assets_digest(store: &AssetStore) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DIGEST_DOMAIN);
    hasher.update((store.blobs.len() as u64).to_le_bytes());
    for (sha256, bytes) in &store.blobs {
        let ext = store.meta.get(sha256).map_or("", |meta| meta.ext.as_str());
        hasher.update((sha256.len() as u64).to_le_bytes());
        hasher.update(sha256.as_bytes());
        hasher.update((ext.len() as u64).to_le_bytes());
        hasher.update(ext.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let lazy_count = lazy_only_sources(store).count() as u64;
    if lazy_count > 0 {
        hasher.update(LAZY_DIGEST_DOMAIN);
        hasher.update(lazy_count.to_le_bytes());
        // Keys are content SHA-256 digests, so the bytes need not be read.
        for (sha256, source) in lazy_only_sources(store) {
            let ext = store.meta.get(sha256).map_or("", |meta| meta.ext.as_str());
            hasher.update((sha256.len() as u64).to_le_bytes());
            hasher.update(sha256.as_bytes());
            hasher.update((ext.len() as u64).to_le_bytes());
            hasher.update(ext.as_bytes());
            hasher.update(source.byte_len().to_le_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

pub(super) fn is_lowercase_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn is_ascii_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn parse_asset_filename(filename: &str) -> DesignResult<(&str, &str)> {
    let Some((stem, ext)) = filename.rsplit_once('.') else {
        return Err(DesignError::Validation(format!(
            "invalid asset filename `{filename}`: expected `<64-hex>.<ext>`"
        )));
    };
    if !is_lowercase_sha256_hex(stem) {
        return Err(DesignError::Validation(format!(
            "invalid asset filename `{filename}`: stem must be 64 lowercase hex characters"
        )));
    }
    if !ALLOWED_EXTENSIONS.contains(&ext) {
        return Err(DesignError::Validation(format!(
            "invalid asset filename `{filename}`: unsupported extension `.{ext}`"
        )));
    }
    Ok((stem, ext))
}

pub(super) fn canonical_extension(ext: &str) -> &str {
    match ext {
        "jpeg" => "jpg",
        other => other,
    }
}

pub(super) fn strip_supported_extension(s: &str) -> &str {
    if let Some((stem, ext)) = s.rsplit_once('.')
        && ALLOWED_EXTENSIONS
            .iter()
            .any(|&allowed| ext.eq_ignore_ascii_case(allowed))
    {
        stem
    } else {
        s
    }
}
