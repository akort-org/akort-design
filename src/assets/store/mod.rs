mod inventory;
mod verify;

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::assets::png_budget::PNG_SIGNATURE;
use crate::assets::reduce::verify_png_stream;
use crate::error::{DesignError, DesignResult};
use crate::fs::{FileSection, JailedFs, SectionReader, WorkspaceFs};
use crate::fs_section::io_from_design;
use crate::ir::{
    AkDesignDocument, AssetSnapshot, AssetSourceHandle, AssetStore, AssetStream, AssetStreamSource,
    NodeId,
};
use crate::limits::{
    DesignLimits, HARD_MAX_PROJECT_TOTAL_BYTES, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_ENCODED_BYTES,
    MemoryReservation, RequestMemoryBudget,
};
use crate::traits::AssetLookup;

pub use inventory::{
    AssetInventory, MalformedAssetEntry, canonical_assets_digest, collect_asset_references,
    collect_referenced_asset_hashes, find_orphan_assets, find_orphan_assets_in_store,
    inspect_asset_inventory,
};
pub use verify::{verify_image_bytes, verify_image_bytes_with_budget};

use inventory::{
    canonical_extension, is_ascii_sha256_hex, parse_asset_filename, strip_supported_extension,
};

/// Target cap for decoded RGBA image bytes, matching `crate::limits::MAX_IMAGE_DECODED_BYTES` (128 MiB).
pub const RECOMMENDED_MAX_IMAGE_DECODED_BYTES: usize = MAX_IMAGE_DECODED_BYTES;

pub(super) const ALLOWED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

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
        let limits = limits.clamped_to_hard_ceilings();
        let budget = self
            .default_budget
            .get_or_insert_with(|| RequestMemoryBudget::new(limits.max_peak_request_bytes))
            .clone();
        self.put_asset_with_budget(fs, bytes, &limits, &budget)
    }

    pub fn put_asset_with_budget(
        &mut self,
        fs: &dyn WorkspaceFs,
        bytes: &[u8],
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<AssetSnapshot> {
        let limits = limits.clamped_to_hard_ceilings();
        let snapshot = verify_image_bytes_with_budget(bytes, None, &limits, budget)?;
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
        let limits = limits.clamped_to_hard_ceilings();
        let budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
        Self::load_from_fs_with_budget(fs, &limits, &budget)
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
        let mut store = load_from_fs_filtered(fs, Some(&referenced), limits, budget)?;
        register_thumbnails(&mut store.inner, doc);
        Ok(store)
    }

    /// Verifies every referenced image one at a time and registers it as a streamed asset, so no image bytes stay in memory.
    pub fn open_referenced_lazy(
        fs: &JailedFs,
        doc: &AkDesignDocument,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let limits = limits.clamped_to_hard_ceilings();
        let referenced = collect_referenced_asset_hashes(doc);
        let jail = Arc::new(reopen_jail(fs)?);
        let mut inner = AssetStore::new();
        visit_asset_files(
            fs,
            Some(&referenced),
            &limits,
            |rel_path, stem, file_ext| {
                let section = jail.open_section(rel_path)?;
                let snapshot = verify_asset_section(&section, stem, &limits, budget)?;
                ensure_extension_matches(rel_path, file_ext, &snapshot)?;
                if !inner.contains(&snapshot.sha256) {
                    let source = JailedAssetSource {
                        jail: Arc::clone(&jail),
                        rel_path: rel_path.to_owned(),
                        byte_len: section.len(),
                        sha256: snapshot.sha256.clone(),
                    };
                    inner.insert_lazy(
                        snapshot.sha256.clone(),
                        AssetSourceHandle::new(source),
                        snapshot,
                    );
                }
                Ok(())
            },
        )?;
        register_thumbnails(&mut inner, doc);
        Ok(Self::from_asset_store(inner))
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

    fn open_asset(&self, hash: &str) -> DesignResult<Option<AssetStream<'_>>> {
        match (self.inner.open(hash)?, normalize_asset_hash(hash)) {
            (None, Some(key)) => self.inner.open(&key),
            (found, _) => Ok(found),
        }
    }

    fn thumbnail_of(&self, sha256: &str) -> Option<&str> {
        self.inner
            .thumbnail_of(sha256)
            .or_else(|| normalize_asset_hash(sha256).and_then(|key| self.inner.thumbnail_of(&key)))
    }
}

/// Pairs the loaded images with the reduced ones that their file held beside them.
fn register_thumbnails(assets: &mut AssetStore, doc: &AkDesignDocument) {
    let pairs = doc.preserved.iter().flat_map(|p| &p.image_thumbnails);
    for (image, thumbnail) in pairs {
        if assets.contains(image) && assets.contains(thumbnail) {
            assets.register_thumbnail(image, thumbnail);
        }
    }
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
    let limits = limits.clamped_to_hard_ceilings();
    let mut inner = AssetStore::new();
    let mut invalid = Vec::new();
    let mut physical_bytes: usize = 0;

    visit_asset_files(fs, only_hashes, &limits, |rel_path, stem, file_ext| {
        match load_single_asset_from_fs(
            fs,
            rel_path,
            stem,
            file_ext,
            &mut physical_bytes,
            &limits,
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
                Ok(())
            }
            Err(err @ (DesignError::Validation(_) | DesignError::UnsupportedFeature(_)))
                if collect_invalid =>
            {
                invalid.push(InvalidAssetDiagnostic {
                    sha256: stem.to_owned(),
                    rel_path: rel_path.to_owned(),
                    message: err.to_string(),
                });
                Ok(())
            }
            Err(err) => Err(err),
        }
    })?;

    Ok((WorkspaceAssetStore::from_asset_store(inner), invalid))
}

/// Calls `visit(rel_path, stem, ext)` for each selected file in `assets/`, in listing order; a missing directory has none.
fn visit_asset_files(
    fs: &dyn WorkspaceFs,
    only_hashes: Option<&BTreeSet<String>>,
    limits: &DesignLimits,
    mut visit: impl FnMut(&str, &str, &str) -> DesignResult<()>,
) -> DesignResult<()> {
    let entries = match fs.list_dir("assets") {
        Ok(entries) => entries,
        Err(DesignError::NotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    };
    let mut file_count: usize = 0;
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
        visit(&entry.rel_path, stem, file_ext)?;
    }
    Ok(())
}

fn ensure_extension_matches(
    rel_path: &str,
    file_ext: &str,
    snapshot: &AssetSnapshot,
) -> DesignResult<()> {
    if canonical_extension(file_ext) == snapshot.ext {
        return Ok(());
    }
    Err(DesignError::Validation(format!(
        "asset `{rel_path}` extension does not match detected format `{}`",
        snapshot.ext
    )))
}

fn encoded_limit_err(actual: u64) -> DesignError {
    DesignError::LimitExceeded {
        limit: "MAX_IMAGE_ENCODED_BYTES",
        actual,
        max: MAX_IMAGE_ENCODED_BYTES as u64,
    }
}

/// Only a PNG may exceed `MAX_IMAGE_ENCODED_BYTES`, because only PNGs are verified row by row.
fn ensure_oversized_section_is_png(section: &FileSection) -> DesignResult<()> {
    let mut head = [0_u8; PNG_SIGNATURE.len()];
    section.read_exact_at(0, &mut head)?;
    if &head == PNG_SIGNATURE {
        return Ok(());
    }
    Err(encoded_limit_err(section.len()))
}

fn verify_asset_section(
    section: &FileSection,
    expected_stem: &str,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<AssetSnapshot> {
    let byte_len = section.len();
    if byte_len > MAX_IMAGE_ENCODED_BYTES as u64 {
        ensure_oversized_section_is_png(section)?;
        let stream = AssetStream {
            byte_len,
            reader: Box::new(section.reader(0, byte_len)?),
        };
        return verify_png_stream(stream, Some(expected_stem), limits, budget);
    }
    // Streamed images are never retained, so the project byte total does not apply to them.
    let limits = DesignLimits {
        max_project_total_bytes: HARD_MAX_PROJECT_TOTAL_BYTES,
        ..*limits
    };
    let len = byte_len as usize;
    let _reservation = budget.try_reserve(len)?;
    let mut bytes = vec![0_u8; len];
    section.read_exact_at(0, &mut bytes)?;
    verify_image_bytes_with_budget(&bytes, Some(expected_stem), &limits, budget)
}

#[cfg(unix)]
fn reopen_jail(fs: &JailedFs) -> DesignResult<JailedFs> {
    let jail = JailedFs::from_root_fd(fs.root_display(), fs.clone_root_fd()?)?;
    Ok(jail.with_limits(fs.limits()))
}

#[cfg(not(unix))]
fn reopen_jail(_fs: &JailedFs) -> DesignResult<JailedFs> {
    Err(DesignError::UnsupportedPlatformJail)
}

/// A verified workspace image that is reopened on every read, so a store holds one directory handle and no file handles.
struct JailedAssetSource {
    jail: Arc<JailedFs>,
    rel_path: String,
    byte_len: u64,
    sha256: String,
}

impl JailedAssetSource {
    fn changed_err(&self) -> DesignError {
        DesignError::Merge(format!(
            "asset `{}` changed after it was verified",
            self.rel_path
        ))
    }
}

impl AssetStreamSource for JailedAssetSource {
    fn byte_len(&self) -> u64 {
        self.byte_len
    }

    fn open(&self) -> DesignResult<AssetStream<'_>> {
        let section = self.jail.open_section(&self.rel_path)?;
        if section.len() != self.byte_len {
            return Err(self.changed_err());
        }
        Ok(AssetStream {
            byte_len: self.byte_len,
            reader: Box::new(VerifiedReader {
                inner: section.reader(0, self.byte_len)?,
                source: self,
                hasher: Sha256::new(),
                remaining: self.byte_len,
                changed: false,
            }),
        })
    }
}

/// Fails the read that delivers the last byte when the content differs, so callers that never poll for EOF notice too.
struct VerifiedReader<'a> {
    inner: SectionReader,
    source: &'a JailedAssetSource,
    hasher: Sha256,
    remaining: u64,
    changed: bool,
}

impl Read for VerifiedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.changed {
            let read_n = self.inner.read(buf)?;
            if read_n == 0 {
                return Ok(0);
            }
            self.hasher.update(&buf[..read_n]);
            self.remaining -= read_n as u64;
            if self.remaining > 0 {
                return Ok(read_n);
            }
            let digest = std::mem::take(&mut self.hasher).finalize();
            if hex::encode(digest) == self.source.sha256 {
                return Ok(read_n);
            }
            self.changed = true;
        }
        Err(io_from_design(self.source.changed_err()))
    }
}

pub fn read_to_end_peak_capacity(max_bytes: usize) -> Option<usize> {
    let with_probe = max_bytes.checked_add(1)?;
    with_probe.max(32).checked_next_power_of_two()
}

/// Rejects an oversized file before it is read into memory, unless its signature says PNG.
fn ensure_encoded_len_allowed(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    byte_len: u64,
) -> DesignResult<()> {
    if byte_len <= MAX_IMAGE_ENCODED_BYTES as u64 {
        return Ok(());
    }
    match fs.open_stream(rel_path)? {
        Some(section) => ensure_oversized_section_is_png(&section),
        None => Err(encoded_limit_err(byte_len)),
    }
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
    let limits = limits.clamped_to_hard_ceilings();
    let digest = match fs.stat_digest(rel_path) {
        Ok(digest) => digest,
        Err(err) => {
            if let DesignError::LimitExceeded { actual, .. } = &err {
                ensure_encoded_len_allowed(fs, rel_path, *actual)?;
            }
            return Err(err);
        }
    };
    ensure_encoded_len_allowed(fs, rel_path, digest.len)?;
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
    let cap = expected_len.min(remaining);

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
            if cap <= MAX_IMAGE_ENCODED_BYTES && actual > MAX_IMAGE_ENCODED_BYTES as u64 {
                return Err(encoded_limit_err(actual));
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

    let snapshot = verify_image_bytes_with_budget(&bytes, Some(expected_stem), &limits, budget)?;
    ensure_extension_matches(rel_path, file_ext, &snapshot)?;
    Ok((bytes, snapshot, reservation))
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::{Path, PathBuf};

    use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};

    use super::*;
    use crate::fs::{DirEntryMeta, FileDigest};
    use crate::fs_section::design_from_io;
    use crate::ir::NodeRecord;

    /// Hides `open_stream`, like a backend that can only read files whole.
    struct NoStreamFs<'a>(&'a JailedFs);

    impl WorkspaceFs for NoStreamFs<'_> {
        fn root_display(&self) -> String {
            self.0.root_display()
        }
        fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
            self.0.read_bytes(rel_path, max_bytes)
        }
        fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
            self.0.read_to_string(rel_path, max_bytes)
        }
        fn exists(&self, rel_path: &str) -> DesignResult<bool> {
            self.0.exists(rel_path)
        }
        fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
            self.0.list_dir(rel_path)
        }
        fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
            self.0.write_atomic(rel_path, contents)
        }
        fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
            self.0.stat_digest(rel_path)
        }
    }

    fn small_png() -> Vec<u8> {
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&[0x5A; 4 * 4 * 4], 4, 4, ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    /// Bytes after the image data are ignored, so padding makes a cheap PNG over the encoded cap.
    fn oversized_png() -> Vec<u8> {
        let mut out = small_png();
        out.resize(MAX_IMAGE_ENCODED_BYTES + 1, 0);
        out
    }

    fn write_asset(root: &Path, bytes: &[u8], ext: &str) -> (String, PathBuf) {
        let hash = hex::encode(Sha256::digest(bytes));
        let path = root.join("assets").join(format!("{hash}.{ext}"));
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        (hash, path)
    }

    fn doc_with_images(hashes: &[&str]) -> AkDesignDocument {
        let mut doc = AkDesignDocument::default();
        for (index, hash) in hashes.iter().enumerate() {
            let node = NodeRecord {
                id: NodeId::new(format!("image{index}")),
                image_asset: Some((*hash).to_owned()),
                ..NodeRecord::default()
            };
            doc.nodes.insert(node.id.clone(), node);
        }
        doc
    }

    fn read_asset(store: &WorkspaceAssetStore, hash: &str) -> DesignResult<Vec<u8>> {
        let mut stream = store.open_asset(hash)?.unwrap();
        let mut out = Vec::new();
        stream
            .reader
            .read_to_end(&mut out)
            .map_err(design_from_io)?;
        assert_eq!(stream.byte_len, out.len() as u64);
        Ok(out)
    }

    fn assert_changed(err: DesignError) {
        assert!(
            matches!(&err, DesignError::Merge(msg) if msg.contains("changed after it was verified")),
            "{err:?}"
        );
    }

    fn assert_encoded_limit(err: DesignError) {
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_IMAGE_ENCODED_BYTES",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn thumbnails_are_found_by_any_spelling_of_the_hash() {
        let hash = "ab".repeat(32);
        let mut inner = AssetStore::new();
        assert!(inner.register_thumbnail(hash.clone(), "thumb"));
        let store = WorkspaceAssetStore::from_asset_store(inner);
        for spelling in [hash.clone(), format!("assets/{}.png", hash.to_uppercase())] {
            assert_eq!(store.thumbnail_of(&spelling), Some("thumb"), "{spelling}");
        }
        assert_eq!(store.thumbnail_of(&"cd".repeat(32)), None);
    }

    #[test]
    fn lazy_store_streams_identical_bytes_and_retains_none() {
        let dir = tempfile::tempdir().unwrap();
        let (small, large) = (small_png(), oversized_png());
        let (small_hash, _) = write_asset(dir.path(), &small, "png");
        let (large_hash, _) = write_asset(dir.path(), &large, "png");
        let (orphan_hash, _) = write_asset(dir.path(), b"not an image", "png");
        let fs = JailedFs::new(dir.path()).unwrap();
        let limits = DesignLimits {
            max_project_total_bytes: 1,
            ..DesignLimits::default()
        };
        let budget = RequestMemoryBudget::new(MAX_IMAGE_ENCODED_BYTES / 4);
        let doc = doc_with_images(&[&small_hash, &large_hash]);

        let store = WorkspaceAssetStore::open_referenced_lazy(&fs, &doc, &limits, &budget).unwrap();
        drop(fs);
        assert_eq!(budget.current_bytes(), 0);
        let inner = store.as_asset_store();
        assert!(inner.blobs.is_empty());
        assert!(!inner.contains(&orphan_hash));
        assert_eq!(inner.meta[&large_hash].byte_len, large.len());
        for (hash, bytes) in [(&small_hash, &small), (&large_hash, &large)] {
            for _ in 0..2 {
                assert!(read_asset(&store, hash).unwrap() == *bytes, "{hash}");
            }
        }
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn lazy_asset_altered_after_verification_fails_to_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = small_png();
        let (hash, path) = write_asset(dir.path(), &bytes, "png");
        let fs = JailedFs::new(dir.path()).unwrap();
        let store = WorkspaceAssetStore::open_referenced_lazy(
            &fs,
            &doc_with_images(&[&hash]),
            &DesignLimits::default(),
            &RequestMemoryBudget::default(),
        )
        .unwrap();
        assert_eq!(read_asset(&store, &hash).unwrap(), bytes);

        bytes[20] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        assert_changed(read_asset(&store, &hash).unwrap_err());

        // A caller that reads exactly `byte_len` bytes and never polls for EOF must fail too.
        let mut stream = store.open_asset(&hash).unwrap().unwrap();
        let mut exact = vec![0_u8; bytes.len()];
        let err = stream.reader.read_exact(&mut exact).unwrap_err();
        assert_changed(design_from_io(err));
        let err = stream.reader.read(&mut exact).unwrap_err();
        assert_changed(design_from_io(err));
        drop(stream);

        bytes.push(0);
        std::fs::write(&path, &bytes).unwrap();
        assert_changed(store.open_asset(&hash).unwrap_err());
    }

    #[test]
    fn oversized_png_round_trips_through_the_in_memory_store() {
        let dir = tempfile::tempdir().unwrap();
        let fs = JailedFs::new(dir.path()).unwrap();
        let limits = DesignLimits::default();
        let png = oversized_png();
        let snapshot = WorkspaceAssetStore::new()
            .put_asset(&fs, &png, &limits)
            .unwrap();
        assert_eq!(snapshot.byte_len, png.len());

        let loaded = WorkspaceAssetStore::load_from_fs(&fs, &limits).unwrap();
        assert!(loaded.get_asset(&snapshot.sha256) == Some(png.as_slice()));

        let budget = RequestMemoryBudget::default();
        let err = WorkspaceAssetStore::load_from_fs_with_budget(&NoStreamFs(&fs), &limits, &budget)
            .unwrap_err();
        assert_encoded_limit(err);
        assert_eq!(budget.peak_bytes(), 0);
    }

    #[test]
    fn oversized_non_png_is_rejected_without_being_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF];
        jpeg.resize(MAX_IMAGE_ENCODED_BYTES + 1, 0);
        let (hash, _) = write_asset(dir.path(), &jpeg, "jpg");
        let fs = JailedFs::new(dir.path()).unwrap();
        let limits = DesignLimits::default();
        let doc = doc_with_images(&[&hash]);
        let budget = RequestMemoryBudget::default();

        let err =
            WorkspaceAssetStore::open_referenced_lazy(&fs, &doc, &limits, &budget).unwrap_err();
        assert_encoded_limit(err);
        let err =
            WorkspaceAssetStore::load_referenced_from_fs(&fs, &doc, &limits, &budget).unwrap_err();
        assert_encoded_limit(err);
        assert_eq!(budget.peak_bytes(), 0);
    }
}
