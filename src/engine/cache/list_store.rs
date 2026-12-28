//! Looks up, writes and trims the entries of the display-list cache.

use std::fmt;

use crate::engine::cache::deps::{Dependency, first_change};
use crate::engine::cache::list_entry::{
    FrameEntry, MAX_LIST_ENTRY_BYTES, container_dependency, verified_image_ranges,
};
use crate::engine::cache::list_key::{build_identity, key_hex};
use crate::error::{DesignError, DesignResult};
use crate::fs::{JailedFs, WorkspaceFs as _};
use crate::ir::{AssetStore, CapabilityDiagnostic};
use crate::kiwi::convert::{MAX_VERIFIED_IMAGE_BYTES, open_stored_images};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::codec::ListDecodeError;
use crate::raster::exact::noise_field::has_test_override;
use crate::text_icons::emoji::installed_emoji_fingerprint;

pub(crate) const LIST_CACHE_DIR: &str = ".akort/design-cache/dl";
pub(crate) const CACHE_GITIGNORE_PATH: &str = ".akort/design-cache/.gitignore";
pub(crate) const LIST_CACHE_EXTENSION: &str = ".akdl";
pub(crate) const LIST_CACHE_MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const LIST_CACHE_TRIM_TARGET_BYTES: u64 = 768 * 1024 * 1024;
pub(crate) const STALE_TMP_MAX_AGE_SECS: u64 = 3_600;

pub(crate) const DIAG_CACHE_UNAVAILABLE: &str = "DisplayListCacheUnavailable";
pub(crate) const DIAG_CACHE_STALE: &str = "DisplayListCacheStale";
pub(crate) const DIAG_CACHE_CORRUPT: &str = "DisplayListCacheCorrupt";

const TMP_FILE_PREFIX: &str = ".akort-tmp-";
const CACHE_GITIGNORE_CONTENT: &[u8] = b"*\n";
const STALE_TMP_MAX_AGE_NANOS: i128 = (STALE_TMP_MAX_AGE_SECS as i128) * 1_000_000_000;

/// Verified display-list entry paired with its in-memory verified image reader.
#[derive(Debug)]
pub(crate) struct CacheHit {
    pub(crate) entry: FrameEntry,
    pub(crate) assets: AssetStore,
    pub(crate) image_budget: RequestMemoryBudget,
    pub(crate) copied_image_bytes: u64,
}

/// Outcome of looking up one display-list cache entry.
#[derive(Debug)]
pub(crate) enum LookupOutcome {
    Hit(CacheHit),
    /// Entry does not exist on disk; emits no diagnostic.
    Miss,
    /// A dependency, container, or emoji font changed.
    Stale(CapabilityDiagnostic),
    /// Entry bytes, checksum, key, or image metadata are damaged.
    Corrupt(CapabilityDiagnostic),
    /// Cache cannot be read or used for this request.
    Unavailable(CapabilityDiagnostic),
}

/// Summary of files deleted by a cache trim pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TrimReport {
    pub(crate) removed_entries: usize,
    pub(crate) removed_bytes: u64,
    pub(crate) removed_temp_files: usize,
}

/// Outcome of writing a display-list cache entry to disk.
#[derive(Debug)]
pub(crate) enum StoreOutcome {
    Stored {
        trim: TrimReport,
        trim_warning: Option<CapabilityDiagnostic>,
    },
    Unavailable(CapabilityDiagnostic),
}

pub(crate) fn list_entry_rel_path(key: &[u8; 32]) -> String {
    format!("{LIST_CACHE_DIR}/{}{LIST_CACHE_EXTENSION}", key_hex(key))
}

pub(crate) fn cache_unavailable_diag(reason: impl fmt::Display) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: DIAG_CACHE_UNAVAILABLE.to_owned(),
        node_id: None,
        message: format!("display-list cache unavailable: {reason}"),
    }
}

pub(crate) fn cache_stale_diag(changed_path: &str, detail: Option<&str>) -> CapabilityDiagnostic {
    let message = match detail {
        Some(detail) => format!("display-list cache entry is stale (`{changed_path}`: {detail})"),
        None => format!("display-list cache entry is stale (`{changed_path}` changed)"),
    };
    CapabilityDiagnostic {
        code: DIAG_CACHE_STALE.to_owned(),
        node_id: None,
        message,
    }
}

pub(crate) fn cache_corrupt_diag(reason: impl fmt::Display) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: DIAG_CACHE_CORRUPT.to_owned(),
        node_id: None,
        message: format!("display-list cache entry is corrupt: {reason}"),
    }
}

/// Looks up, verifies, and opens images for a cached display-list entry under the caller's read lock.
pub(crate) fn lookup_list_entry(
    fs: &JailedFs,
    key: &[u8; 32],
    request_budget: &RequestMemoryBudget,
    metadata_budget: &RequestMemoryBudget,
) -> LookupOutcome {
    lookup_list_entry_with(
        fs,
        key,
        request_budget,
        metadata_budget,
        build_identity(),
        installed_emoji_fingerprint,
    )
}

/// Testable lookup core taking explicit program identity and emoji fingerprint providers.
pub(crate) fn lookup_list_entry_with(
    fs: &JailedFs,
    key: &[u8; 32],
    request_budget: &RequestMemoryBudget,
    metadata_budget: &RequestMemoryBudget,
    program_identity: Result<[u8; 32], String>,
    emoji_fingerprint: impl FnOnce() -> DesignResult<String>,
) -> LookupOutcome {
    if has_test_override() {
        return LookupOutcome::Unavailable(cache_unavailable_diag(
            "noise or seed test override is active",
        ));
    }
    if let Err(reason) = program_identity {
        return LookupOutcome::Unavailable(cache_unavailable_diag(reason));
    }

    let rel_path = list_entry_rel_path(key);
    let section = match fs.open_section(&rel_path) {
        Ok(section) => section,
        Err(DesignError::NotFound(_)) => return LookupOutcome::Miss,
        Err(err) => return LookupOutcome::Unavailable(cache_unavailable_diag(err)),
    };

    let raw_len = section.len();
    if raw_len > MAX_LIST_ENTRY_BYTES as u64 {
        return LookupOutcome::Unavailable(cache_unavailable_diag(DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: raw_len,
            max: MAX_LIST_ENTRY_BYTES as u64,
        }));
    }
    let Ok(entry_len) = usize::try_from(raw_len) else {
        return LookupOutcome::Unavailable(cache_unavailable_diag(DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: raw_len,
            max: MAX_LIST_ENTRY_BYTES as u64,
        }));
    };
    let charge = match metadata_budget.try_reserve(entry_len) {
        Ok(res) => res,
        Err(err) => return LookupOutcome::Unavailable(cache_unavailable_diag(err)),
    };
    let mut bytes = vec![0u8; entry_len];
    if let Err(err) = section.read_exact_at(0, &mut bytes) {
        return LookupOutcome::Unavailable(cache_unavailable_diag(err));
    }

    let entry = match FrameEntry::parse(bytes, charge) {
        Ok(entry) => entry,
        Err(ListDecodeError::Limit(err)) => {
            return LookupOutcome::Unavailable(cache_unavailable_diag(err));
        }
        Err(err) => return LookupOutcome::Corrupt(cache_corrupt_diag(err)),
    };
    if entry.head().key != *key {
        return LookupOutcome::Corrupt(cache_corrupt_diag("entry key does not match request key"));
    }

    // Re-check non-container dependencies and emoji fonts before copying any image bytes.
    let other_deps: Vec<Dependency> = entry
        .head()
        .dependencies
        .iter()
        .filter(|dep| dep.path != entry.head().container)
        .cloned()
        .collect();
    if !other_deps.is_empty() {
        match first_change(fs, &other_deps) {
            Ok(Some(changed)) => return LookupOutcome::Stale(cache_stale_diag(&changed, None)),
            Ok(None) => {}
            Err(err) => return LookupOutcome::Unavailable(cache_unavailable_diag(err)),
        }
    }

    if let Some(expected_emoji) = &entry.head().emoji_fonts {
        match emoji_fingerprint() {
            Ok(actual) if actual == *expected_emoji => {}
            Ok(_) => {
                return LookupOutcome::Stale(cache_stale_diag(
                    "emoji-fonts",
                    Some("installed color emoji fonts changed"),
                ));
            }
            Err(err) => return LookupOutcome::Unavailable(cache_unavailable_diag(err)),
        }
    }

    let Some((expected_len, expected_sha256)) = container_dependency(entry.head()) else {
        return LookupOutcome::Corrupt(cache_corrupt_diag(
            "entry is missing container content dependency",
        ));
    };
    let container_path = entry.head().container.as_str();
    let container = match fs.open_section(container_path) {
        Ok(section) => section,
        Err(err @ DesignError::UnsupportedPlatformJail) => {
            return LookupOutcome::Unavailable(cache_unavailable_diag(err));
        }
        Err(err) => {
            return LookupOutcome::Stale(cache_stale_diag(container_path, Some(&err.to_string())));
        }
    };
    if container.len() != expected_len {
        return LookupOutcome::Stale(cache_stale_diag(
            container_path,
            Some("file length changed"),
        ));
    }

    let (ranges, copied_image_bytes) =
        match verified_image_ranges(&entry.head().images, expected_len) {
            Ok(pair) => pair,
            Err(ListDecodeError::Limit(err)) => {
                return LookupOutcome::Unavailable(cache_unavailable_diag(err));
            }
            Err(err) => return LookupOutcome::Corrupt(cache_corrupt_diag(err)),
        };

    let image_budget = RequestMemoryBudget::new(MAX_VERIFIED_IMAGE_BYTES);
    let (digest, copy) = match container.digest_and_copy(&ranges, &image_budget) {
        Ok(pair) => pair,
        Err(err @ DesignError::LimitExceeded { .. }) => {
            return LookupOutcome::Unavailable(cache_unavailable_diag(err));
        }
        Err(DesignError::InvalidParams(msg)) => {
            return LookupOutcome::Corrupt(cache_corrupt_diag(msg));
        }
        Err(err) => {
            return LookupOutcome::Stale(cache_stale_diag(container_path, Some(&err.to_string())));
        }
    };
    if digest.len != expected_len || digest.sha256 != expected_sha256 {
        return LookupOutcome::Stale(cache_stale_diag(container_path, None));
    }

    let assets = match open_stored_images(&copy, &entry.head().images, request_budget) {
        Ok(assets) => assets,
        Err(err @ DesignError::LimitExceeded { .. }) => {
            return LookupOutcome::Unavailable(cache_unavailable_diag(err));
        }
        Err(err) => return LookupOutcome::Corrupt(cache_corrupt_diag(err)),
    };

    LookupOutcome::Hit(CacheHit {
        entry,
        assets,
        image_budget,
        copied_image_bytes,
    })
}

/// Atomically writes `entry`, ensures `.akort/design-cache/.gitignore`, and trims the cache directory.
pub(crate) fn store_list_entry(fs: &JailedFs, entry: &FrameEntry) -> StoreOutcome {
    store_list_entry_with(
        fs,
        entry,
        build_identity(),
        LIST_CACHE_MAX_BYTES,
        LIST_CACHE_TRIM_TARGET_BYTES,
        current_time_nanos(),
    )
}

/// Testable store helper with explicit program identity, trim caps, and wall-clock timestamp.
pub(crate) fn store_list_entry_with(
    fs: &JailedFs,
    entry: &FrameEntry,
    program_identity: Result<[u8; 32], String>,
    max_bytes: u64,
    target_bytes: u64,
    now_nanos: i128,
) -> StoreOutcome {
    if has_test_override() {
        return StoreOutcome::Unavailable(cache_unavailable_diag(
            "noise or seed test override is active",
        ));
    }
    if let Err(reason) = program_identity {
        return StoreOutcome::Unavailable(cache_unavailable_diag(reason));
    }
    if entry.bytes().len() > MAX_LIST_ENTRY_BYTES {
        return StoreOutcome::Unavailable(cache_unavailable_diag(DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: entry.bytes().len() as u64,
            max: MAX_LIST_ENTRY_BYTES as u64,
        }));
    }

    if let Err(err) = ensure_cache_gitignore(fs) {
        return StoreOutcome::Unavailable(cache_unavailable_diag(err));
    }

    let rel_path = list_entry_rel_path(&entry.head().key);
    if let Err(err) = fs.write_atomic(&rel_path, entry.bytes()) {
        return StoreOutcome::Unavailable(cache_unavailable_diag(err));
    }

    match trim_list_cache_with_limits(fs, Some(&rel_path), max_bytes, target_bytes, now_nanos) {
        Ok(trim) => StoreOutcome::Stored {
            trim,
            trim_warning: None,
        },
        Err(err) => StoreOutcome::Stored {
            trim: TrimReport::default(),
            trim_warning: Some(cache_unavailable_diag(format!(
                "stored entry but failed to trim cache: {err}"
            ))),
        },
    }
}

fn ensure_cache_gitignore(fs: &JailedFs) -> DesignResult<()> {
    if !fs.exists(CACHE_GITIGNORE_PATH)? {
        fs.write_atomic(CACHE_GITIGNORE_PATH, CACHE_GITIGNORE_CONTENT)?;
    }
    Ok(())
}

/// Trims `.akort/design-cache/dl/` over 1 GiB down to 768 MiB, oldest first, never deleting `keep_rel_path`.
pub(crate) fn trim_list_cache(
    fs: &JailedFs,
    keep_rel_path: Option<&str>,
) -> DesignResult<TrimReport> {
    trim_list_cache_with_limits(
        fs,
        keep_rel_path,
        LIST_CACHE_MAX_BYTES,
        LIST_CACHE_TRIM_TARGET_BYTES,
        current_time_nanos(),
    )
}

/// Trims `.akort/design-cache/dl/` using explicit byte thresholds and clock time.
pub(crate) fn trim_list_cache_with_limits(
    fs: &JailedFs,
    keep_rel_path: Option<&str>,
    max_bytes: u64,
    target_bytes: u64,
    now_nanos: i128,
) -> DesignResult<TrimReport> {
    let files = match fs.cache_files(LIST_CACHE_DIR) {
        Ok(files) => files,
        Err(DesignError::NotFound(_)) => return Ok(TrimReport::default()),
        Err(err) => return Err(err),
    };

    let mut report = TrimReport::default();
    let mut entries: Vec<(String, u64, i128)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for (rel_path, len, mtime_nanos) in files {
        let Some(leaf) = rel_path.rsplit('/').next() else {
            continue;
        };
        if is_list_entry_filename(leaf) {
            total_bytes = total_bytes.saturating_add(len);
            entries.push((rel_path, len, mtime_nanos));
        } else if leaf.starts_with(TMP_FILE_PREFIX)
            && now_nanos.saturating_sub(mtime_nanos) >= STALE_TMP_MAX_AGE_NANOS
            && fs.remove_cache_file(&rel_path)?
        {
            report.removed_temp_files += 1;
        }
    }

    if total_bytes <= max_bytes {
        return Ok(report);
    }

    let target = target_bytes.min(max_bytes);
    entries.retain(|(rel_path, _, _)| keep_rel_path != Some(rel_path.as_str()));
    entries.sort_unstable_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

    for (rel_path, len, _) in entries {
        if total_bytes <= target {
            break;
        }
        let removed = fs.remove_cache_file(&rel_path)?;
        total_bytes = total_bytes.saturating_sub(len);
        if removed {
            report.removed_entries += 1;
            report.removed_bytes = report.removed_bytes.saturating_add(len);
        }
    }

    Ok(report)
}

fn is_list_entry_filename(leaf: &str) -> bool {
    leaf.strip_suffix(LIST_CACHE_EXTENSION).is_some_and(|stem| {
        stem.len() == 64
            && stem
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn current_time_nanos() -> i128 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

#[cfg(target_arch = "wasm32")]
fn current_time_nanos() -> i128 {
    0
}

#[cfg(all(test, unix))]
#[path = "list_store_tests.rs"]
mod tests;
