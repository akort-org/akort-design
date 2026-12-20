use std::collections::BTreeSet;
use std::io::Cursor;

use image::{ImageError, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{AkDesignDocument, AssetSnapshot, AssetStore, OverrideValue, Paint, PaintKind};
use crate::limits::DesignLimits;
use crate::traits::AssetLookup;

/// SPEC §1 target cap for decoded RGBA image bytes (Seam 0 `DesignLimits::default()` uses 64 MiB).
pub const RECOMMENDED_MAX_IMAGE_DECODED_BYTES: usize = 16 * 1024 * 1024;

const ALLOWED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];
const DIGEST_DOMAIN: &[u8] = b"akort-design:assets:v1\0";

pub fn strict_asset_limits() -> DesignLimits {
    DesignLimits {
        max_image_decoded_bytes: RECOMMENDED_MAX_IMAGE_DECODED_BYTES,
        ..DesignLimits::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceAssetStore {
    inner: AssetStore,
}

impl WorkspaceAssetStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_asset_store(inner: AssetStore) -> Self {
        Self { inner }
    }

    pub fn as_asset_store(&self) -> &AssetStore {
        &self.inner
    }

    pub fn into_inner(self) -> AssetStore {
        self.inner
    }

    pub fn put_asset(
        &mut self,
        fs: &dyn WorkspaceFs,
        bytes: &[u8],
        limits: &DesignLimits,
    ) -> DesignResult<AssetSnapshot> {
        let snapshot = verify_image_bytes(bytes, None, limits)?;
        let rel_path = format!("assets/{}.{}", snapshot.sha256, snapshot.ext);
        fs.write_atomic(&rel_path, bytes)?;
        self.inner
            .insert(snapshot.sha256.clone(), bytes.to_vec(), snapshot.clone());
        Ok(snapshot)
    }

    pub fn load_from_fs(fs: &dyn WorkspaceFs, limits: &DesignLimits) -> DesignResult<Self> {
        let entries = match fs.list_dir("assets") {
            Ok(entries) => entries,
            Err(DesignError::NotFound(_)) => return Ok(Self::new()),
            Err(err) => return Err(err),
        };

        let mut inner = AssetStore::new();
        let mut file_count: usize = 0;
        let mut total_bytes: usize = 0;

        for entry in entries {
            if entry.is_dir {
                continue;
            }
            file_count = file_count.saturating_add(1);
            if file_count > limits.max_project_files {
                return Err(DesignError::LimitExceeded {
                    limit: "max_project_files",
                    actual: file_count as u64,
                    max: limits.max_project_files as u64,
                });
            }

            let filename = entry.rel_path.strip_prefix("assets/").ok_or_else(|| {
                DesignError::Validation(format!("unexpected asset entry path `{}`", entry.rel_path))
            })?;
            let (stem, file_ext) = parse_asset_filename(filename)?;
            let remaining = limits.max_project_total_bytes.saturating_sub(total_bytes);
            let bytes = match fs.read_bytes(&entry.rel_path, remaining) {
                Ok(bytes) => bytes,
                Err(DesignError::LimitExceeded { actual, .. }) => {
                    return Err(DesignError::LimitExceeded {
                        limit: "max_project_total_bytes",
                        actual: (total_bytes as u64).saturating_add(actual),
                        max: limits.max_project_total_bytes as u64,
                    });
                }
                Err(err) => return Err(err),
            };
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > limits.max_project_total_bytes {
                return Err(DesignError::LimitExceeded {
                    limit: "max_project_total_bytes",
                    actual: total_bytes as u64,
                    max: limits.max_project_total_bytes as u64,
                });
            }

            let snapshot = verify_image_bytes(&bytes, Some(stem), limits)?;
            let canonical_ext = canonical_extension(file_ext);
            if canonical_ext != snapshot.ext {
                return Err(DesignError::Validation(format!(
                    "asset `{}` extension does not match detected format `{}`",
                    entry.rel_path, snapshot.ext
                )));
            }
            inner.insert(snapshot.sha256.clone(), bytes, snapshot);
        }

        Ok(Self { inner })
    }
}

impl AssetLookup for WorkspaceAssetStore {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        self.inner
            .get(hash)
            .or_else(|| normalize_asset_hash(hash).and_then(|key| self.inner.get(&key)))
    }
}

pub fn verify_image_bytes(
    bytes: &[u8],
    expected_sha256: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<AssetSnapshot> {
    if bytes.is_empty() {
        return Err(DesignError::Validation("image asset is empty".to_owned()));
    }
    if bytes.len() > limits.max_project_total_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            actual: bytes.len() as u64,
            max: limits.max_project_total_bytes as u64,
        });
    }

    let sha256 = sha256_hex(bytes);
    if let Some(expected) = expected_sha256 {
        if !is_lowercase_sha256_hex(expected) {
            return Err(DesignError::Validation(format!(
                "invalid expected SHA-256 digest `{expected}`: expected 64 lowercase hex characters"
            )));
        }
        if expected != sha256 {
            return Err(DesignError::Validation(format!(
                "asset SHA-256 mismatch: expected `{expected}`, computed `{sha256}`"
            )));
        }
    }

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| DesignError::Validation(format!("failed to sniff image format: {err}")))?;
    let format = reader.format().ok_or_else(|| {
        DesignError::UnsupportedFeature("unrecognized image asset format".to_owned())
    })?;
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        other => {
            return Err(DesignError::UnsupportedFeature(format!(
                "unsupported image format `{other:?}`; only PNG, JPEG, and WebP are allowed"
            )));
        }
    };

    let (width, height) = probe_image_dimensions(bytes, format, ext)?;
    if width == 0 || height == 0 {
        return Err(DesignError::Validation(format!(
            "image dimensions must be non-zero, got {width}x{height}"
        )));
    }
    let max_dim = width.max(height);
    if max_dim > limits.max_image_edge {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: u64::from(max_dim),
            max: u64::from(limits.max_image_edge),
        });
    }

    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: u64::MAX,
            max: limits.max_image_decoded_bytes as u64,
        })?;
    if decoded_bytes > limits.max_image_decoded_bytes as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: decoded_bytes,
            max: limits.max_image_decoded_bytes as u64,
        });
    }

    let mut img_limits = Limits::no_limits();
    img_limits.max_image_width = Some(limits.max_image_edge);
    img_limits.max_image_height = Some(limits.max_image_edge);
    img_limits.max_alloc = Some(limits.max_image_decoded_bytes as u64);
    let mut decode_reader = ImageReader::with_format(Cursor::new(bytes), format);
    decode_reader.limits(img_limits);
    if let Err(err) = decode_reader.decode() {
        return Err(match err {
            ImageError::Limits(_) => DesignError::LimitExceeded {
                limit: "max_image_decoded_bytes",
                actual: decoded_bytes,
                max: limits.max_image_decoded_bytes as u64,
            },
            other => DesignError::Validation(format!("corrupt or truncated {ext} image: {other}")),
        });
    }

    Ok(AssetSnapshot {
        sha256,
        ext: ext.to_owned(),
        width: Some(width),
        height: Some(height),
        byte_len: bytes.len(),
    })
}

pub fn normalize_asset_hash(raw: &str) -> Option<String> {
    let trimmed = raw.strip_prefix("assets/").unwrap_or(raw);
    let stem = strip_supported_extension(trimmed);
    if is_ascii_sha256_hex(stem) {
        Some(stem.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn collect_referenced_asset_hashes(doc: &AkDesignDocument) -> BTreeSet<String> {
    let mut referenced = BTreeSet::new();
    for node in doc.nodes.values() {
        if let Some(raw) = &node.image_asset
            && let Some(hash) = normalize_asset_hash(raw)
        {
            referenced.insert(hash);
        }
        collect_paints_hashes(&node.fills, &mut referenced);
        for stroke in &node.strokes {
            collect_paint_hash(&stroke.paint, &mut referenced);
        }
        for ov in &node.instance_overrides {
            match &ov.value {
                OverrideValue::ImageAsset(raw) => {
                    if let Some(hash) = normalize_asset_hash(raw) {
                        referenced.insert(hash);
                    }
                }
                OverrideValue::Fills(paints) => collect_paints_hashes(paints, &mut referenced),
                OverrideValue::Text(_)
                | OverrideValue::Icon(_)
                | OverrideValue::Visible(_)
                | OverrideValue::Property(_) => {}
            }
        }
    }
    for style in doc.styles.values() {
        collect_paints_hashes(&style.paints, &mut referenced);
    }
    referenced
}

pub fn find_orphan_assets(
    fs: &dyn WorkspaceFs,
    doc: &AkDesignDocument,
) -> DesignResult<Vec<String>> {
    let entries = match fs.list_dir("assets") {
        Ok(entries) => entries,
        Err(DesignError::NotFound(_)) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let referenced = collect_referenced_asset_hashes(doc);
    let mut orphans = Vec::new();
    for entry in entries {
        if entry.is_dir {
            continue;
        }
        let Some(filename) = entry.rel_path.strip_prefix("assets/") else {
            continue;
        };
        if let Ok((stem, _ext)) = parse_asset_filename(filename)
            && !referenced.contains(stem)
        {
            orphans.push(entry.rel_path);
        }
    }
    orphans.sort();
    Ok(orphans)
}

pub fn find_orphan_assets_in_store(store: &AssetStore, doc: &AkDesignDocument) -> Vec<String> {
    let referenced = collect_referenced_asset_hashes(doc);
    let mut orphans = Vec::new();
    for hash in store.blobs.keys() {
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
    hex::encode(hasher.finalize())
}

fn probe_image_dimensions(
    bytes: &[u8],
    format: ImageFormat,
    ext: &str,
) -> DesignResult<(u32, u32)> {
    // Read PNG IHDR directly so oversized headers fail with LimitExceeded before UnfilteringBuffer allocation.
    if format == ImageFormat::Png {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        let info = decoder
            .read_header_info()
            .map_err(|err| DesignError::Validation(format!("invalid PNG header: {err}")))?;
        return Ok((info.width, info.height));
    }
    let mut probe = ImageReader::with_format(Cursor::new(bytes), format);
    probe.no_limits();
    probe
        .into_dimensions()
        .map_err(|err| DesignError::Validation(format!("invalid image header for `{ext}`: {err}")))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn is_lowercase_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_ascii_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_asset_filename(filename: &str) -> DesignResult<(&str, &str)> {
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

fn canonical_extension(ext: &str) -> &str {
    match ext {
        "jpeg" => "jpg",
        other => other,
    }
}

fn strip_supported_extension(s: &str) -> &str {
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

fn collect_paints_hashes(paints: &[Paint], out: &mut BTreeSet<String>) {
    for paint in paints {
        collect_paint_hash(paint, out);
    }
}

fn collect_paint_hash(paint: &Paint, out: &mut BTreeSet<String>) {
    if let PaintKind::Image { asset_hash, .. } = &paint.kind
        && let Some(hash) = normalize_asset_hash(asset_hash)
    {
        out.insert(hash);
    }
}
