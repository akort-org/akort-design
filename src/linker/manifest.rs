use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    FilePrecondition, PreservedFigData, ProjectLimitsConfig, ProjectManifest,
    SharedPreservedFigData,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};

pub const MANIFEST_FILE: &str = "akdesign.toml";
pub const PRESERVATION_SIDECAR_PATH: &str = "preservation/fig-envelope.json";

/// Estimates the conservative parse-time heap peak in bytes for a JSON preservation sidecar in one zero-allocation pass.
pub fn estimate_sidecar_json_parse_peak_bytes(raw: &[u8]) -> u64 {
    // Rust's BTreeMap allocates ~632 bytes for its first leaf node (11-entry leaf);
    // charge 1024 bytes per JSON object container to cover the leaf + map/node slack,
    // 256 bytes per JSON array container, 160 bytes per element slot, 64 bytes per
    // string header, 2x bytes for plain strings, and 4x bytes for escaped strings
    // (where serde_json's scratch Vec<u8> and owned String coexist during unescaping).
    const BYTES_PER_ELEMENT: u64 = 160;
    const BYTES_PER_NON_EMPTY_OBJECT: u64 = 1024;
    const BYTES_PER_EMPTY_OBJECT: u64 = 64;
    const BYTES_PER_ARRAY: u64 = 384;
    const BYTES_PER_STRING_HEADER: u64 = 64;
    const BYTES_PER_PLAIN_STRING_BYTE: u64 = 2;
    const BYTES_PER_ESCAPED_STRING_BYTE: u64 = 4;

    let mut in_string = false;
    let mut escaped = false;
    let mut has_content = false;
    let mut expect_container_first = false;
    let mut prev_was_lbrace = false;
    let mut cur_string_bytes: u64 = 0;
    let mut cur_string_has_escape = false;
    let mut plain_string_bytes: u64 = 0;
    let mut escaped_string_bytes: u64 = 0;
    let mut string_count: u64 = 0;
    let mut non_empty_objects: u64 = 0;
    let mut empty_objects: u64 = 0;
    let mut arrays: u64 = 0;
    let mut elements: u64 = 0;

    for &b in raw {
        if in_string {
            if escaped {
                escaped = false;
                cur_string_bytes = cur_string_bytes.saturating_add(1);
            } else if b == b'\\' {
                escaped = true;
                cur_string_has_escape = true;
                cur_string_bytes = cur_string_bytes.saturating_add(1);
            } else if b == b'"' {
                in_string = false;
                if cur_string_has_escape {
                    escaped_string_bytes = escaped_string_bytes.saturating_add(cur_string_bytes);
                } else {
                    plain_string_bytes = plain_string_bytes.saturating_add(cur_string_bytes);
                }
                cur_string_bytes = 0;
                cur_string_has_escape = false;
            } else {
                cur_string_bytes = cur_string_bytes.saturating_add(1);
            }
            continue;
        }

        if b.is_ascii_whitespace() {
            continue;
        }
        has_content = true;

        if prev_was_lbrace {
            if b == b'}' {
                empty_objects = empty_objects.saturating_add(1);
            } else {
                non_empty_objects = non_empty_objects.saturating_add(1);
            }
            prev_was_lbrace = false;
        }

        if expect_container_first && !matches!(b, b']' | b'}') {
            elements = elements.saturating_add(1);
            expect_container_first = false;
        }

        match b {
            b'"' => {
                in_string = true;
                cur_string_bytes = 0;
                cur_string_has_escape = false;
                string_count = string_count.saturating_add(1);
            }
            b'{' => {
                prev_was_lbrace = true;
                expect_container_first = true;
            }
            b'[' => {
                arrays = arrays.saturating_add(1);
                expect_container_first = true;
            }
            b']' | b'}' => {
                expect_container_first = false;
            }
            b',' => {
                elements = elements.saturating_add(1);
            }
            _ => {}
        }
    }

    if prev_was_lbrace {
        non_empty_objects = non_empty_objects.saturating_add(1);
    }

    if in_string {
        if cur_string_has_escape {
            escaped_string_bytes = escaped_string_bytes.saturating_add(cur_string_bytes);
        } else {
            plain_string_bytes = plain_string_bytes.saturating_add(cur_string_bytes);
        }
    }

    if has_content {
        elements = elements.saturating_add(1);
    }

    elements
        .saturating_mul(BYTES_PER_ELEMENT)
        .saturating_add(non_empty_objects.saturating_mul(BYTES_PER_NON_EMPTY_OBJECT))
        .saturating_add(empty_objects.saturating_mul(BYTES_PER_EMPTY_OBJECT))
        .saturating_add(arrays.saturating_mul(BYTES_PER_ARRAY))
        .saturating_add(string_count.saturating_mul(BYTES_PER_STRING_HEADER))
        .saturating_add(plain_string_bytes.saturating_mul(BYTES_PER_PLAIN_STRING_BYTE))
        .saturating_add(escaped_string_bytes.saturating_mul(BYTES_PER_ESCAPED_STRING_BYTE))
        .max(raw.len() as u64)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeekedManifestSnapshot {
    /// `FilePrecondition::Absent` if `akdesign.toml` was absent at peek time, or `FilePrecondition::Existing` if present.
    pub manifest_precondition: FilePrecondition,
    /// Exact lowercase SHA-256 of `akdesign.toml` at peek time, or `None` when absent.
    pub manifest_sha256: Option<String>,
    pub effective_limits: DesignLimits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedManifest {
    pub manifest: ProjectManifest,
    pub max_artboards_per_screen: usize,
    pub require_tokens: bool,
    pub manifest_path: Option<String>,
    pub manifest_sha256: Option<String>,
    pub is_single_file: bool,
}

impl LoadedManifest {
    pub fn validated_limits(&self) -> DesignResult<Option<DesignLimits>> {
        self.manifest
            .limits
            .as_ref()
            .map(ProjectLimitsConfig::to_validated_limits)
            .transpose()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn parse_manifest_toml(raw: &str) -> DesignResult<LoadedManifest> {
    let raw_value: toml::Value = toml::from_str(raw)
        .map_err(|err| DesignError::Validation(format!("invalid {MANIFEST_FILE}: {err}")))?;

    if let Some(rules_table) = raw_value.get("rules").and_then(toml::Value::as_table) {
        if let Some(val) = rules_table.get("max_artboards_per_screen") {
            let count = val.as_integer().ok_or_else(|| {
                DesignError::Validation(
                    "project manifest `rules.max_artboards_per_screen` must be an integer >= 1"
                        .to_owned(),
                )
            })?;
            if count < 1 {
                return Err(DesignError::Validation(format!(
                    "project manifest `rules.max_artboards_per_screen` must be >= 1, got {count}"
                )));
            }
            usize::try_from(count).map_err(|_| {
                DesignError::Validation(format!(
                    "project manifest `rules.max_artboards_per_screen` out of range: {count}"
                ))
            })?;
        }
        if let Some(val) = rules_table.get("require_tokens") {
            val.as_bool().ok_or_else(|| {
                DesignError::Validation(
                    "project manifest `rules.require_tokens` must be a boolean".to_owned(),
                )
            })?;
        }
    }

    let manifest: ProjectManifest = toml::from_str(raw)
        .map_err(|err| DesignError::Validation(format!("invalid {MANIFEST_FILE}: {err}")))?;
    if manifest.name.trim().is_empty() {
        return Err(DesignError::Validation(
            "project manifest `name` must not be empty".to_owned(),
        ));
    }
    if manifest.rules.max_matrix < 1 {
        return Err(DesignError::Validation(
            "project manifest `rules.max_matrix` must be >= 1".to_owned(),
        ));
    }
    if let Some(limits_cfg) = &manifest.limits {
        limits_cfg.to_validated_limits()?;
    }

    let max_artboards_per_screen = manifest.rules.max_artboards_per_screen;
    let require_tokens = manifest.rules.require_tokens;

    Ok(LoadedManifest {
        manifest,
        max_artboards_per_screen,
        require_tokens,
        manifest_path: Some(MANIFEST_FILE.to_owned()),
        manifest_sha256: Some(sha256_hex(raw.as_bytes())),
        is_single_file: false,
    })
}

fn manifest_changed_err() -> DesignError {
    DesignError::Merge("manifest `akdesign.toml` changed concurrently after limits peek".to_owned())
}

pub(crate) fn load_manifest_with_size_and_expected(
    fs: &dyn WorkspaceFs,
    entrypoint: &str,
    limits: &DesignLimits,
    expected_manifest_sha256: Option<Option<&str>>,
) -> DesignResult<(LoadedManifest, usize)> {
    let limits = limits.clamped_to_hard_ceilings();
    let exists = fs.exists(MANIFEST_FILE)?;
    if exists {
        if matches!(expected_manifest_sha256, Some(None)) {
            return Err(manifest_changed_err());
        }
        match fs.read_bytes(MANIFEST_FILE, limits.max_source_bytes) {
            Ok(raw_bytes) => {
                // Verify raw manifest digest before UTF-8 conversion or TOML parsing.
                let actual_sha = sha256_hex(&raw_bytes);
                if let Some(expected) = expected_manifest_sha256
                    && expected != Some(actual_sha.as_str())
                {
                    return Err(manifest_changed_err());
                }
                let byte_len = raw_bytes.len();
                let raw = String::from_utf8(raw_bytes).map_err(|err| {
                    DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
                })?;
                let loaded = parse_manifest_toml(&raw)?;
                return Ok((loaded, byte_len));
            }
            Err(DesignError::NotFound(missing)) => {
                if matches!(expected_manifest_sha256, Some(Some(_))) {
                    return Err(manifest_changed_err());
                }
                return Err(DesignError::NotFound(missing));
            }
            Err(err @ DesignError::LimitExceeded { .. }) => {
                if let Some(Some(expected)) = expected_manifest_sha256 {
                    match fs.stat_digest_with_limit(MANIFEST_FILE, limits.max_project_total_bytes) {
                        Ok(digest) if digest.sha256 == expected => return Err(err),
                        Ok(_)
                        | Err(DesignError::LimitExceeded { .. })
                        | Err(DesignError::NotFound(_)) => return Err(manifest_changed_err()),
                        Err(stat_err) => return Err(stat_err),
                    }
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    } else if matches!(expected_manifest_sha256, Some(Some(_))) {
        return Err(manifest_changed_err());
    }

    let name = derive_single_file_name(entrypoint);
    let mut manifest = ProjectManifest {
        name,
        ..Default::default()
    };
    manifest.rules.max_artboards_per_screen = limits.max_artboards;
    Ok((
        LoadedManifest {
            manifest,
            max_artboards_per_screen: limits.max_artboards,
            require_tokens: false,
            manifest_path: None,
            manifest_sha256: None,
            is_single_file: true,
        },
        0,
    ))
}

pub(crate) fn load_manifest_with_size(
    fs: &dyn WorkspaceFs,
    entrypoint: &str,
) -> DesignResult<(LoadedManifest, usize)> {
    load_manifest_with_size_and_expected(fs, entrypoint, &DesignLimits::default(), None)
}

pub fn load_manifest_or_fallback(
    fs: &dyn WorkspaceFs,
    entrypoint: &str,
) -> DesignResult<LoadedManifest> {
    let (loaded, _) = load_manifest_with_size(fs, entrypoint)?;
    Ok(loaded)
}

pub fn single_file_sidecar_path(entrypoint: &str) -> String {
    format!("{entrypoint}.fig-envelope.json")
}

fn annotate_sidecar_error(rel_path: &str, err: DesignError) -> DesignError {
    match err {
        DesignError::Validation(msg) => match msg.strip_prefix("invalid preservation sidecar: ") {
            Some(rest) => DesignError::Validation(format!(
                "invalid preservation sidecar `{rel_path}`: {rest}"
            )),
            None => DesignError::Validation(msg),
        },
        other => other,
    }
}

pub fn load_preservation_sidecar_with_budget_and_limits(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    budget: Option<&RequestMemoryBudget>,
    limits: &DesignLimits,
) -> DesignResult<Option<(SharedPreservedFigData, String, usize)>> {
    if !fs.exists(rel_path)? {
        return Ok(None);
    }
    let clamped_limits = limits.clamped_to_hard_ceilings();
    let max_total = clamped_limits.max_project_total_bytes;
    if let Some(budget) = budget {
        let (bytes, raw_res) = crate::assets::read_bytes_budgeted(fs, rel_path, max_total, budget)?;
        let byte_len = bytes.len();
        let digest = sha256_hex(&bytes);
        let (preserved, preserved_res) =
            crate::kiwi::convert::upgrade_legacy_preserved_envelope_with_budget(
                &bytes,
                budget,
                &clamped_limits,
            )
            .map_err(|err| annotate_sidecar_error(rel_path, err))?;
        drop((bytes, raw_res));
        return Ok(Some((
            SharedPreservedFigData::with_budget_guard(
                preserved,
                ReservationHandle::from(preserved_res),
            ),
            digest,
            byte_len,
        )));
    }
    let bytes = fs.read_bytes(rel_path, max_total)?;
    let byte_len = bytes.len();
    let digest = sha256_hex(&bytes);
    let local_budget = RequestMemoryBudget::new(clamped_limits.max_peak_request_bytes);
    let (preserved, local_res) =
        crate::kiwi::convert::upgrade_legacy_preserved_envelope_with_budget(
            &bytes,
            &local_budget,
            &clamped_limits,
        )
        .map_err(|err| annotate_sidecar_error(rel_path, err))?;
    drop((bytes, local_res));
    Ok(Some((
        SharedPreservedFigData::new(preserved),
        digest,
        byte_len,
    )))
}

pub fn load_preservation_sidecar_with_budget(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    budget: Option<&RequestMemoryBudget>,
) -> DesignResult<Option<(SharedPreservedFigData, String, usize)>> {
    load_preservation_sidecar_with_budget_and_limits(fs, rel_path, budget, &DesignLimits::default())
}

pub fn load_preservation_sidecar(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
) -> DesignResult<Option<(PreservedFigData, String, usize)>> {
    Ok(load_preservation_sidecar_with_budget(fs, rel_path, None)?
        .map(|(preserved, digest, byte_len)| (preserved.into_inner(), digest, byte_len)))
}

fn derive_single_file_name(entrypoint: &str) -> String {
    let file_name = entrypoint.rsplit('/').next().unwrap_or(entrypoint);
    let stem = file_name
        .strip_suffix(".akdesign")
        .or_else(|| file_name.rsplit_once('.').map(|(s, _)| s))
        .unwrap_or(file_name);
    if stem.trim().is_empty() {
        "untitled".to_owned()
    } else {
        stem.to_owned()
    }
}
