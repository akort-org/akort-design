use std::collections::BTreeSet;
use std::io::Cursor;

use image::{ImageError, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, NodeId, OverrideValue, Paint, PaintKind,
};
use crate::limits::{
    DesignLimits, ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE,
    MAX_IMAGE_ENCODED_BYTES, MemoryReservation, RequestMemoryBudget,
    estimate_image_decode_total_bytes,
};
use crate::traits::AssetLookup;

/// Target cap for decoded RGBA image bytes, matching `crate::limits::MAX_IMAGE_DECODED_BYTES` (16 MiB).
pub const RECOMMENDED_MAX_IMAGE_DECODED_BYTES: usize = MAX_IMAGE_DECODED_BYTES;

const ALLOWED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];
const DIGEST_DOMAIN: &[u8] = b"akort-design:assets:v1\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetReference {
    pub raw: String,
    pub normalized_hash: Option<String>,
    pub node_id: Option<NodeId>,
    pub location: String,
}

pub fn strict_asset_limits() -> DesignLimits {
    DesignLimits {
        max_image_decoded_bytes: RECOMMENDED_MAX_IMAGE_DECODED_BYTES,
        ..DesignLimits::default()
    }
}

#[derive(Debug, Default)]
pub struct WorkspaceAssetStore {
    inner: AssetStore,
    default_budget: Option<RequestMemoryBudget>,
}

impl PartialEq for WorkspaceAssetStore {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl Eq for WorkspaceAssetStore {}

impl WorkspaceAssetStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_asset_store(inner: AssetStore) -> Self {
        Self {
            inner,
            default_budget: None,
        }
    }

    pub fn as_asset_store(&self) -> &AssetStore {
        &self.inner
    }

    pub fn into_inner(self) -> AssetStore {
        self.inner
    }

    pub fn into_parts(self) -> (AssetStore, Vec<MemoryReservation>) {
        (self.inner, Vec::new())
    }

    pub fn put_asset(
        &mut self,
        fs: &dyn WorkspaceFs,
        bytes: &[u8],
        limits: &DesignLimits,
    ) -> DesignResult<AssetSnapshot> {
        let budget = self
            .default_budget
            .get_or_insert_with(|| RequestMemoryBudget::new(limits.max_peak_request_bytes))
            .clone();
        self.put_asset_with_budget(fs, bytes, limits, &budget)
    }

    pub fn put_asset_with_budget(
        &mut self,
        fs: &dyn WorkspaceFs,
        bytes: &[u8],
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<AssetSnapshot> {
        if bytes.len() > MAX_IMAGE_ENCODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: bytes.len() as u64,
                max: MAX_IMAGE_ENCODED_BYTES as u64,
            });
        }
        let snapshot = verify_image_bytes_with_budget(bytes, None, limits, budget)?;
        let rel_path = format!("assets/{}.{}", snapshot.sha256, snapshot.ext);
        if self.inner.blobs.contains_key(&snapshot.sha256) {
            fs.write_atomic(&rel_path, bytes)?;
            self.inner
                .meta
                .entry(snapshot.sha256.clone())
                .or_insert_with(|| snapshot.clone());
            return Ok(snapshot);
        }

        let existing_retained_bytes = self
            .inner
            .blobs
            .values()
            .fold(0usize, |acc, blob| acc.saturating_add(blob.len()));
        let projected_total = (existing_retained_bytes as u64).saturating_add(bytes.len() as u64);
        if projected_total > limits.max_project_total_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "max_project_total_bytes",
                actual: projected_total,
                max: limits.max_project_total_bytes as u64,
            });
        }
        if projected_total > limits.max_peak_request_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: projected_total,
                max: limits.max_peak_request_bytes as u64,
            });
        }

        let reservation = budget.try_reserve(bytes.len())?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: bytes.len() as u64,
                max: budget.limit_bytes() as u64,
            })?;
        owned.extend_from_slice(bytes);
        fs.write_atomic(&rel_path, &owned)?;
        self.inner.insert_with_reservation(
            snapshot.sha256.clone(),
            owned,
            snapshot.clone(),
            reservation,
        );
        Ok(snapshot)
    }

    pub fn load_from_fs(fs: &dyn WorkspaceFs, limits: &DesignLimits) -> DesignResult<Self> {
        let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
        Self::load_from_fs_with_budget(fs, limits, &budget)
    }

    pub fn load_from_fs_with_budget(
        fs: &dyn WorkspaceFs,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        load_from_fs_filtered(fs, None, limits, budget)
    }

    pub fn load_referenced_from_fs(
        fs: &dyn WorkspaceFs,
        doc: &AkDesignDocument,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let referenced = collect_referenced_asset_hashes(doc);
        load_from_fs_filtered(fs, Some(&referenced), limits, budget)
    }

    pub fn load_asset_on_demand(
        &mut self,
        fs: &dyn WorkspaceFs,
        raw_ref: &str,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Option<&[u8]>> {
        let Some(hash) = normalize_asset_hash(raw_ref) else {
            return Ok(None);
        };
        if self.inner.blobs.contains_key(&hash) {
            return Ok(self.inner.get(&hash));
        }

        let mut found: Option<(String, &str)> = None;
        for &ext in ALLOWED_EXTENSIONS {
            let candidate = format!("assets/{hash}.{ext}");
            if fs.exists(&candidate)? {
                found = Some((candidate, ext));
                break;
            }
        }
        let Some((rel_path, file_ext)) = found else {
            return Ok(None);
        };

        let mut existing_bytes = self
            .inner
            .blobs
            .values()
            .fold(0usize, |acc, blob| acc.saturating_add(blob.len()));
        let (bytes, snapshot, reservation) = load_single_asset_from_fs(
            fs,
            &rel_path,
            &hash,
            file_ext,
            &mut existing_bytes,
            limits,
            budget,
        )?;
        self.inner
            .insert_with_reservation(snapshot.sha256.clone(), bytes, snapshot, reservation);
        Ok(self.inner.get(&hash))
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
    let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    verify_image_bytes_with_budget(bytes, expected_sha256, limits, &budget)
}

pub fn verify_image_bytes_with_budget(
    bytes: &[u8],
    expected_sha256: Option<&str>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetSnapshot> {
    if bytes.is_empty() {
        return Err(DesignError::Validation("image asset is empty".to_owned()));
    }
    if bytes.len() > MAX_IMAGE_ENCODED_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual: bytes.len() as u64,
            max: MAX_IMAGE_ENCODED_BYTES as u64,
        });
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

    let header = probe_image_header(bytes, format)?;
    let width = header.width;
    let height = header.height;
    if width == 0 || height == 0 {
        return Err(DesignError::Validation(format!(
            "image dimensions must be non-zero, got {width}x{height}"
        )));
    }
    let max_image_edge = limits.max_image_edge.min(MAX_IMAGE_EDGE);
    let max_dim = width.max(height);
    if max_dim > max_image_edge {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: u64::from(max_dim),
            max: u64::from(max_image_edge),
        });
    }

    let max_decoded_bytes = limits.max_image_decoded_bytes.min(MAX_IMAGE_DECODED_BYTES);
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(header.decoded_bytes_per_pixel))
        .ok_or(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: u64::MAX,
            max: max_decoded_bytes as u64,
        })?;
    if decoded_bytes > max_decoded_bytes as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: decoded_bytes,
            max: max_decoded_bytes as u64,
        });
    }

    let base_total =
        estimate_image_decode_total_bytes(header.decode_format, width, height, bytes.len()).ok_or(
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            },
        )?;
    let rgba_output = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let extra_output = decoded_bytes.saturating_sub(rgba_output);
    let transient_bytes =
        (base_total as u64)
            .checked_add(extra_output)
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    let transient_bytes_usize =
        usize::try_from(transient_bytes).map_err(|_| DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: transient_bytes,
            max: budget.limit_bytes() as u64,
        })?;
    let _decode_reservation = budget.try_reserve(transient_bytes_usize)?;

    let mut img_limits = Limits::no_limits();
    img_limits.max_image_width = Some(max_image_edge);
    img_limits.max_image_height = Some(max_image_edge);
    img_limits.max_alloc = Some(max_decoded_bytes as u64);
    let mut decode_reader = ImageReader::with_format(Cursor::new(bytes), format);
    decode_reader.limits(img_limits);
    if let Err(err) = decode_reader.decode() {
        return Err(match err {
            ImageError::Limits(_) => DesignError::LimitExceeded {
                limit: "max_image_decoded_bytes",
                actual: decoded_bytes,
                max: max_decoded_bytes as u64,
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
                OverrideValue::Text(_)
                | OverrideValue::Icon(_)
                | OverrideValue::Visible(_)
                | OverrideValue::Property(_) => {}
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

struct ImageHeaderInfo {
    width: u32,
    height: u32,
    decode_format: ImageDecodeFormat,
    decoded_bytes_per_pixel: u64,
}

fn probe_image_header(bytes: &[u8], format: ImageFormat) -> DesignResult<ImageHeaderInfo> {
    match format {
        ImageFormat::Png => probe_png_header(bytes),
        ImageFormat::Jpeg => probe_jpeg_header(bytes),
        ImageFormat::WebP => probe_webp_header(bytes),
        other => Err(DesignError::UnsupportedFeature(format!(
            "unsupported image format `{other:?}`; only PNG, JPEG, and WebP are allowed"
        ))),
    }
}

fn png_has_trns_chunk(bytes: &[u8]) -> bool {
    let mut i = 8usize;
    while i <= bytes.len().saturating_sub(8) {
        let chunk_len =
            u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let chunk_type = &bytes[i + 4..i + 8];
        if chunk_type == b"tRNS" {
            return true;
        }
        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            return false;
        }
        let Some(next) = i
            .checked_add(8)
            .and_then(|end| end.checked_add(chunk_len))
            .and_then(|end| end.checked_add(4))
        else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        i = next;
    }
    false
}

fn probe_png_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let info = decoder
        .read_header_info()
        .map_err(|err| DesignError::Validation(format!("invalid PNG header: {err}")))?;
    let decoded_bytes_per_pixel = match info.bit_depth {
        png::BitDepth::Sixteen => {
            let channels: u64 = match info.color_type {
                png::ColorType::Grayscale => 1,
                png::ColorType::GrayscaleAlpha => 2,
                png::ColorType::Rgb if png_has_trns_chunk(bytes) => 4,
                png::ColorType::Rgb => 3,
                png::ColorType::Rgba | png::ColorType::Indexed => 4,
            };
            (channels * 2).max(4)
        }
        png::BitDepth::One | png::BitDepth::Two | png::BitDepth::Four | png::BitDepth::Eight => 4,
    };
    Ok(ImageHeaderInfo {
        width: info.width,
        height: info.height,
        decode_format: ImageDecodeFormat::Png,
        decoded_bytes_per_pixel,
    })
}

fn probe_jpeg_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(DesignError::Validation(
            "invalid JPEG header: missing SOI marker".to_owned(),
        ));
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            return Err(DesignError::Validation(
                "invalid JPEG header: expected marker prefix".to_owned(),
            ));
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        match marker {
            0x00 => {
                return Err(DesignError::Validation(
                    "invalid JPEG header: unexpected stuffed byte before SOF".to_owned(),
                ));
            }
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => break,
            _ => {}
        }

        if i + 2 > bytes.len() {
            return Err(DesignError::Validation(
                "invalid JPEG header: truncated segment length".to_owned(),
            ));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        let Some(seg_end) = i.checked_add(seg_len) else {
            return Err(DesignError::Validation(
                "invalid JPEG header: segment length overflow".to_owned(),
            ));
        };
        if seg_len < 2 || seg_end > bytes.len() {
            return Err(DesignError::Validation(
                "invalid JPEG header: truncated segment payload".to_owned(),
            ));
        }
        let seg = &bytes[i..seg_end];
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg.len() < 7 {
                return Err(DesignError::Validation(
                    "invalid JPEG header: truncated SOF segment".to_owned(),
                ));
            }
            let height = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
            let width = u32::from(u16::from_be_bytes([seg[5], seg[6]]));
            let progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
            return Ok(ImageHeaderInfo {
                width,
                height,
                decode_format: ImageDecodeFormat::Jpeg { progressive },
                decoded_bytes_per_pixel: 4,
            });
        }
        i = seg_end;
    }
    Err(DesignError::Validation(
        "invalid JPEG header: missing SOF marker".to_owned(),
    ))
}

fn webp_vp8x_has_alpha_chunk(bytes: &[u8], first_chunk_size: usize) -> bool {
    let Some(padded_first) = first_chunk_size.checked_add(first_chunk_size & 1) else {
        return false;
    };
    let Some(mut pos) = 20usize.checked_add(padded_first) else {
        return false;
    };
    while pos <= bytes.len().saturating_sub(8) {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let Some(payload_start) = pos.checked_add(8) else {
            return false;
        };
        let Some(padded_size) = chunk_size.checked_add(chunk_size & 1) else {
            return false;
        };
        let Some(next) = payload_start.checked_add(padded_size) else {
            return false;
        };
        if fourcc == b"ALPH" {
            return true;
        }
        if fourcc == b"VP8L" {
            let available = bytes.len().saturating_sub(payload_start);
            let vp8l_payload = &bytes[payload_start..payload_start + chunk_size.min(available)];
            if vp8l_payload.len() >= 5 && vp8l_payload[0] == 0x2f {
                let header = u32::from_le_bytes([
                    vp8l_payload[1],
                    vp8l_payload[2],
                    vp8l_payload[3],
                    vp8l_payload[4],
                ]);
                if (header >> 29) == 0 && ((header >> 28) & 1) != 0 {
                    return true;
                }
            }
        }
        pos = next;
    }
    false
}

fn probe_webp_header(bytes: &[u8]) -> DesignResult<ImageHeaderInfo> {
    if bytes.len() < 20 {
        return Err(DesignError::Validation(
            "invalid WebP header: truncated RIFF header".to_owned(),
        ));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(DesignError::Validation(
            "invalid WebP header: missing RIFF/WEBP signature".to_owned(),
        ));
    }
    let chunk_fourcc = &bytes[12..16];
    let chunk_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let available = bytes.len() - 20;
    let payload = &bytes[20..20 + chunk_size.min(available)];

    let (width, height, decode_format) = match chunk_fourcc {
        b"VP8 " => {
            if payload.len() < 10 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: truncated frame header".to_owned(),
                ));
            }
            if payload[0] & 1 != 0 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: expected keyframe".to_owned(),
                ));
            }
            if payload[3..6] != [0x9d, 0x01, 0x2a] {
                return Err(DesignError::Validation(
                    "invalid WebP VP8 header: invalid start code".to_owned(),
                ));
            }
            let width = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            (width, height, ImageDecodeFormat::WebP { has_alpha: false })
        }
        b"VP8L" => {
            if payload.len() < 5 || payload[0] != 0x2f {
                return Err(DesignError::Validation(
                    "invalid WebP VP8L header: missing lossless signature".to_owned(),
                ));
            }
            let header = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            if (header >> 29) != 0 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8L header: unsupported version".to_owned(),
                ));
            }
            let width = (header & 0x3FFF) + 1;
            let height = ((header >> 14) & 0x3FFF) + 1;
            let has_alpha = ((header >> 28) & 1) != 0;
            (width, height, ImageDecodeFormat::WebP { has_alpha })
        }
        b"VP8X" => {
            if payload.len() < 10 {
                return Err(DesignError::Validation(
                    "invalid WebP VP8X header: truncated extended header".to_owned(),
                ));
            }
            let width = u32::from_le_bytes([payload[4], payload[5], payload[6], 0]) + 1;
            let height = u32::from_le_bytes([payload[7], payload[8], payload[9], 0]) + 1;
            let has_alpha =
                (payload[0] & 0x10) != 0 || webp_vp8x_has_alpha_chunk(bytes, chunk_size);
            (width, height, ImageDecodeFormat::WebP { has_alpha })
        }
        _ => {
            return Err(DesignError::Validation(
                "invalid WebP header: unrecognized first chunk".to_owned(),
            ));
        }
    };

    Ok(ImageHeaderInfo {
        width,
        height,
        decode_format,
        decoded_bytes_per_pixel: 4,
    })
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InvalidAssetDiagnostic {
    pub sha256: String,
    pub rel_path: String,
    pub message: String,
}

pub(crate) fn load_referenced_from_fs_with_diagnostics(
    fs: &dyn WorkspaceFs,
    only_hashes: &BTreeSet<String>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<(WorkspaceAssetStore, Vec<InvalidAssetDiagnostic>)> {
    load_from_fs_core(fs, Some(only_hashes), limits, budget, true)
}

fn load_from_fs_filtered(
    fs: &dyn WorkspaceFs,
    only_hashes: Option<&BTreeSet<String>>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<WorkspaceAssetStore> {
    let (store, _invalid) = load_from_fs_core(fs, only_hashes, limits, budget, false)?;
    Ok(store)
}

fn load_from_fs_core(
    fs: &dyn WorkspaceFs,
    only_hashes: Option<&BTreeSet<String>>,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
    collect_invalid: bool,
) -> DesignResult<(WorkspaceAssetStore, Vec<InvalidAssetDiagnostic>)> {
    let entries = match fs.list_dir("assets") {
        Ok(entries) => entries,
        Err(DesignError::NotFound(_)) => return Ok((WorkspaceAssetStore::new(), Vec::new())),
        Err(err) => return Err(err),
    };

    let mut inner = AssetStore::new();
    let mut invalid = Vec::new();
    let mut file_count: usize = 0;
    let mut physical_bytes: usize = 0;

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
        let (stem, file_ext) = if let Some(allowed) = only_hashes {
            let Ok(parsed) = parse_asset_filename(filename) else {
                continue;
            };
            if !allowed.contains(parsed.0) {
                continue;
            }
            parsed
        } else {
            parse_asset_filename(filename)?
        };

        match load_single_asset_from_fs(
            fs,
            &entry.rel_path,
            stem,
            file_ext,
            &mut physical_bytes,
            limits,
            budget,
        ) {
            Ok((bytes, snapshot, reservation)) => {
                if !inner.blobs.contains_key(&snapshot.sha256) {
                    inner.insert_with_reservation(
                        snapshot.sha256.clone(),
                        bytes,
                        snapshot,
                        reservation,
                    );
                }
            }
            Err(err @ (DesignError::Validation(_) | DesignError::UnsupportedFeature(_)))
                if collect_invalid =>
            {
                invalid.push(InvalidAssetDiagnostic {
                    sha256: stem.to_owned(),
                    rel_path: entry.rel_path,
                    message: err.to_string(),
                });
            }
            Err(err) => return Err(err),
        }
    }

    Ok((
        WorkspaceAssetStore {
            inner,
            default_budget: None,
        },
        invalid,
    ))
}

pub fn read_to_end_peak_capacity(max_bytes: usize) -> Option<usize> {
    let with_probe = max_bytes.checked_add(1)?;
    with_probe.max(32).checked_next_power_of_two()
}

fn load_single_asset_from_fs(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    expected_stem: &str,
    file_ext: &str,
    physical_bytes: &mut usize,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, AssetSnapshot, MemoryReservation)> {
    let digest = match fs.stat_digest(rel_path) {
        Ok(digest) => digest,
        Err(DesignError::LimitExceeded { actual, .. })
            if actual > MAX_IMAGE_ENCODED_BYTES as u64 =>
        {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual,
                max: MAX_IMAGE_ENCODED_BYTES as u64,
            });
        }
        Err(err) => return Err(err),
    };
    if digest.len > MAX_IMAGE_ENCODED_BYTES as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual: digest.len,
            max: MAX_IMAGE_ENCODED_BYTES as u64,
        });
    }
    let current_physical = *physical_bytes;
    let projected_total = (current_physical as u64).saturating_add(digest.len);
    if projected_total > limits.max_project_total_bytes as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            actual: projected_total,
            max: limits.max_project_total_bytes as u64,
        });
    }

    let expected_len = digest.len as usize;
    let remaining = limits
        .max_project_total_bytes
        .saturating_sub(current_physical);
    let cap = expected_len.min(MAX_IMAGE_ENCODED_BYTES).min(remaining);

    // Reserve read_to_end's power-of-two doubling peak plus its +1 probe byte.
    let read_reserve = read_to_end_peak_capacity(cap).ok_or(DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    })?;
    let mut reservation = budget.try_reserve(read_reserve)?;
    let mut bytes = match fs.read_bytes(rel_path, cap) {
        Ok(bytes) => bytes,
        Err(DesignError::LimitExceeded { actual, .. }) => {
            if actual > MAX_IMAGE_ENCODED_BYTES as u64 {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_IMAGE_ENCODED_BYTES",
                    actual,
                    max: MAX_IMAGE_ENCODED_BYTES as u64,
                });
            }
            let next_total = (current_physical as u64).saturating_add(actual);
            if next_total > limits.max_project_total_bytes as u64 {
                return Err(DesignError::LimitExceeded {
                    limit: "max_project_total_bytes",
                    actual: next_total,
                    max: limits.max_project_total_bytes as u64,
                });
            }
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual,
                max: cap as u64,
            });
        }
        Err(err) => return Err(err),
    };

    if bytes.capacity() > reservation.bytes() {
        reservation.resize(bytes.capacity())?;
    }
    if bytes.capacity() > bytes.len() {
        let mut compacted = false;
        if let Ok(exact_res) = budget.try_reserve(bytes.len()) {
            let mut exact = Vec::new();
            if exact.try_reserve_exact(bytes.len()).is_ok() {
                exact.extend_from_slice(&bytes);
                bytes = exact;
                reservation = exact_res;
                compacted = true;
            }
        }
        if !compacted {
            bytes.shrink_to_fit();
        }
    }
    reservation.resize(bytes.capacity())?;

    *physical_bytes = current_physical.saturating_add(bytes.len());
    if *physical_bytes > limits.max_project_total_bytes {
        return Err(DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            actual: *physical_bytes as u64,
            max: limits.max_project_total_bytes as u64,
        });
    }

    let snapshot = verify_image_bytes_with_budget(&bytes, Some(expected_stem), limits, budget)?;
    let canonical_ext = canonical_extension(file_ext);
    if canonical_ext != snapshot.ext {
        return Err(DesignError::Validation(format!(
            "asset `{rel_path}` extension does not match detected format `{}`",
            snapshot.ext
        )));
    }
    Ok((bytes, snapshot, reservation))
}
