use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{PreservedFigData, ProjectManifest, SharedPreservedFigData};
use crate::limits::{
    MAX_ARTBOARDS, MAX_PROJECT_TOTAL_BYTES, MAX_SOURCE_BYTES, RequestMemoryBudget,
    ReservationHandle,
};

pub const MANIFEST_FILE: &str = "akdesign.toml";
pub const PRESERVATION_SIDECAR_PATH: &str = "preservation/fig-envelope.json";
pub const SIDECAR_PARSE_EXPANSION_FACTOR: usize = 6;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedManifest {
    pub manifest: ProjectManifest,
    pub max_artboards_per_screen: usize,
    pub require_tokens: bool,
    pub manifest_path: Option<String>,
    pub manifest_sha256: Option<String>,
    pub is_single_file: bool,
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

pub(crate) fn load_manifest_with_size(
    fs: &dyn WorkspaceFs,
    entrypoint: &str,
) -> DesignResult<(LoadedManifest, usize)> {
    if fs.exists(MANIFEST_FILE)? {
        let raw = fs.read_to_string(MANIFEST_FILE, MAX_SOURCE_BYTES)?;
        let byte_len = raw.len();
        let loaded = parse_manifest_toml(&raw)?;
        return Ok((loaded, byte_len));
    }

    let name = derive_single_file_name(entrypoint);
    let mut manifest = ProjectManifest {
        name,
        ..Default::default()
    };
    manifest.rules.max_artboards_per_screen = MAX_ARTBOARDS;
    Ok((
        LoadedManifest {
            manifest,
            max_artboards_per_screen: MAX_ARTBOARDS,
            require_tokens: false,
            manifest_path: None,
            manifest_sha256: None,
            is_single_file: true,
        },
        0,
    ))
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

pub fn load_preservation_sidecar_with_budget(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    budget: Option<&RequestMemoryBudget>,
) -> DesignResult<Option<(SharedPreservedFigData, String, usize)>> {
    if !fs.exists(rel_path)? {
        return Ok(None);
    }
    if let Some(budget) = budget {
        let (bytes, raw_res) =
            crate::assets::read_bytes_budgeted(fs, rel_path, MAX_PROJECT_TOTAL_BYTES, budget)?;
        let byte_len = bytes.len();
        let digest = sha256_hex(&bytes);
        let parse_ceiling = byte_len
            .checked_mul(SIDECAR_PARSE_EXPANSION_FACTOR)
            .ok_or_else(|| DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?
            .max(byte_len);
        let mut parsed_res = budget.try_reserve(parse_ceiling)?;
        let preserved: PreservedFigData = serde_json::from_slice(&bytes).map_err(|err| {
            DesignError::Validation(format!("invalid preservation sidecar `{rel_path}`: {err}"))
        })?;
        drop((bytes, raw_res));
        let resident = preserved.estimated_heap_bytes().max(byte_len);
        parsed_res.resize(resident)?;
        return Ok(Some((
            SharedPreservedFigData::with_budget_guard(
                preserved,
                ReservationHandle::from_reservation(parsed_res),
            ),
            digest,
            byte_len,
        )));
    }
    let bytes = fs.read_bytes(rel_path, MAX_PROJECT_TOTAL_BYTES)?;
    let byte_len = bytes.len();
    let digest = sha256_hex(&bytes);
    let preserved: PreservedFigData = serde_json::from_slice(&bytes).map_err(|err| {
        DesignError::Validation(format!("invalid preservation sidecar `{rel_path}`: {err}"))
    })?;
    Ok(Some((
        SharedPreservedFigData::new(preserved),
        digest,
        byte_len,
    )))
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
