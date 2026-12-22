mod inventory;
mod verify;

use std::collections::BTreeSet;

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{AkDesignDocument, AssetSnapshot, AssetStore, AssetStream, NodeId};
use crate::limits::{
    DesignLimits, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_ENCODED_BYTES, MemoryReservation,
    RequestMemoryBudget,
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

/// Target cap for decoded RGBA image bytes, matching `crate::limits::MAX_IMAGE_DECODED_BYTES` (16 MiB).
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
        if bytes.len() > MAX_IMAGE_ENCODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_ENCODED_BYTES",
                actual: bytes.len() as u64,
                max: MAX_IMAGE_ENCODED_BYTES as u64,
            });
        }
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

    fn open_asset(&self, hash: &str) -> DesignResult<Option<AssetStream<'_>>> {
        match (self.inner.open(hash)?, normalize_asset_hash(hash)) {
            (None, Some(key)) => self.inner.open(&key),
            (found, _) => Ok(found),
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
    let limits = limits.clamped_to_hard_ceilings();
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

    let snapshot = verify_image_bytes_with_budget(&bytes, Some(expected_stem), &limits, budget)?;
    let canonical_ext = canonical_extension(file_ext);
    if canonical_ext != snapshot.ext {
        return Err(DesignError::Validation(format!(
            "asset `{rel_path}` extension does not match detected format `{}`",
            snapshot.ext
        )));
    }
    Ok((bytes, snapshot, reservation))
}
