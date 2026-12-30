use std::io::Read as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::assets::{enforce_budget_ceiling, read_bytes_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::fs_section::{FileSection, STREAM_CHUNK_BYTES, design_from_io};
use crate::ir::{
    CapabilityDiagnostic, FilePrecondition, PreservedFigData, ProjectLimitsConfig,
    ProjectLintConfig, ProjectManifest, SharedPreservedFigData, is_valid_spacing_grid,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget, ReservationHandle};
use crate::lint::ALL_RULE_IDS;
use crate::source_path::{strip_source_ext, twin_error, twin_path};

mod sidecar_scan;

use sidecar_scan::SidecarScanner;
pub use sidecar_scan::estimate_sidecar_json_parse_peak_bytes;
pub(crate) use sidecar_scan::{SidecarScan, map_heap_bytes, scan_sidecar_slice};

pub const MANIFEST_FILE: &str = "akdesign.toml";
pub const PRESERVATION_SIDECAR_PATH: &str = "preservation/fig-envelope.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeekedManifestSnapshot {
    /// `FilePrecondition::Absent` if `akdesign.toml` was absent at peek time, or `FilePrecondition::Existing` if present.
    pub manifest_precondition: FilePrecondition,
    /// Exact lowercase SHA-256 of `akdesign.toml` at peek time, or `None` when absent.
    pub manifest_sha256: Option<String>,
    pub effective_limits: DesignLimits,
    /// Limits of the manifest that do not hold, because the caller has raised them.
    pub raised_limits: Option<CapabilityDiagnostic>,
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
        if let Some(val) = rules_table.get("spacing_grid")
            && !matches!(val, toml::Value::Integer(_) | toml::Value::Float(_))
        {
            return Err(DesignError::Validation(
                "project manifest `rules.spacing_grid` must be a number > 0".to_owned(),
            ));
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
    if let Some(grid) = manifest.rules.spacing_grid
        && !is_valid_spacing_grid(grid)
    {
        return Err(DesignError::Validation(format!(
            "project manifest `rules.spacing_grid` must be finite and > 0, got {grid}"
        )));
    }
    validate_lint_table(&manifest.lint)?;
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

fn validate_lint_table(lint: &ProjectLintConfig) -> DesignResult<()> {
    if let Some(id) = lint
        .disabled
        .iter()
        .find(|id| !ALL_RULE_IDS.contains(&id.as_str()))
    {
        return Err(DesignError::Validation(format!(
            "project manifest `lint.disabled` has unknown rule `{id}`; valid rules: {}",
            ALL_RULE_IDS.join(", ")
        )));
    }
    for (key, value) in [
        ("min_repeated_siblings", lint.min_repeated_siblings),
        ("min_repeated_paints", lint.min_repeated_paints),
    ] {
        if let Some(count) = value
            && count < 2
        {
            return Err(DesignError::Validation(format!(
                "project manifest `lint.{key}` must be >= 2, got {count}"
            )));
        }
    }
    Ok(())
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

/// The envelope of `entrypoint`, which may still carry the other source extension after the source was renamed.
pub(super) fn existing_single_file_sidecar(
    fs: &dyn WorkspaceFs,
    entrypoint: &str,
) -> DesignResult<String> {
    let own = single_file_sidecar_path(entrypoint);
    let Some(twin) = twin_path(&own) else {
        return Ok(own);
    };
    match (fs.exists(&own)?, fs.exists(&twin)?) {
        (true, true) => Err(twin_error(&own, &twin)),
        (false, true) => Ok(twin),
        (_, false) => Ok(own),
    }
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

/// Sidecar JSON that can be parsed more than once; its parser lives in `kiwi::convert::legacy_upgrade`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SidecarJson<'a> {
    Slice(&'a [u8]),
    /// `sha256` is the digest seen by the scan; `buffer_bytes` must already be charged by the caller.
    Section {
        section: &'a FileSection,
        sha256: &'a str,
        buffer_bytes: usize,
    },
}

struct LoadedSidecar {
    preserved: PreservedFigData,
    reservation: MemoryReservation,
    digest: String,
    byte_len: usize,
}

fn scan_sidecar_section(
    section: &FileSection,
    buffer_bytes: usize,
) -> DesignResult<(SidecarScan, String)> {
    let mut reader = section.reader(0, section.len())?;
    let mut buffer = vec![0u8; buffer_bytes];
    let mut hasher = Sha256::new();
    let mut scanner = SidecarScanner::new();
    loop {
        let read_n = reader.read(&mut buffer).map_err(design_from_io)?;
        if read_n == 0 {
            break;
        }
        let chunk = &buffer[..read_n];
        hasher.update(chunk);
        scanner.push(chunk);
    }
    Ok((scanner.finish(), hex::encode(hasher.finalize())))
}

/// Two passes over the file, so the raw JSON is never held in memory.
fn load_sidecar_section(
    section: &FileSection,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<LoadedSidecar> {
    enforce_budget_ceiling(budget)?;
    let max_total = limits.max_project_total_bytes;
    let byte_len = usize::try_from(section.len())
        .ok()
        .filter(|len| *len <= max_total)
        .ok_or(DesignError::LimitExceeded {
            limit: "read_bytes",
            actual: section.len(),
            max: max_total as u64,
        })?;
    // The passes run one after the other, so one buffer charge covers both.
    let buffer_bytes = byte_len.clamp(1, STREAM_CHUNK_BYTES);
    let buffer_res = budget.try_reserve(buffer_bytes)?;
    let (scan, digest) = scan_sidecar_section(section, buffer_bytes)?;
    let source = SidecarJson::Section {
        section,
        sha256: &digest,
        buffer_bytes,
    };
    let (preserved, reservation) = source.load_preserved(&scan, budget, limits)?;
    drop(buffer_res);
    Ok(LoadedSidecar {
        preserved,
        reservation,
        digest,
        byte_len,
    })
}

/// For custom backends without [`WorkspaceFs::open_stream`]: the raw JSON is held and charged.
fn load_sidecar_in_memory(
    fs: &dyn WorkspaceFs,
    rel_path: &str,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<LoadedSidecar> {
    let (bytes, raw_res) =
        read_bytes_budgeted(fs, rel_path, limits.max_project_total_bytes, budget)?;
    let scan = scan_sidecar_slice(&bytes);
    let (preserved, reservation) =
        SidecarJson::Slice(&bytes).load_preserved(&scan, budget, limits)?;
    let (digest, byte_len) = (sha256_hex(&bytes), bytes.len());
    drop((bytes, raw_res));
    Ok(LoadedSidecar {
        preserved,
        reservation,
        digest,
        byte_len,
    })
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
    let limits = limits.clamped_to_hard_ceilings();
    let local_budget = RequestMemoryBudget::new(limits.max_peak_request_bytes);
    let active_budget = budget.unwrap_or(&local_budget);
    let loaded = match fs.open_stream(rel_path)? {
        Some(section) => load_sidecar_section(&section, active_budget, &limits),
        None => load_sidecar_in_memory(fs, rel_path, active_budget, &limits),
    }
    .map_err(|err| annotate_sidecar_error(rel_path, err))?;
    let shared = if budget.is_some() {
        SharedPreservedFigData::with_budget_guard(
            loaded.preserved,
            ReservationHandle::from(loaded.reservation),
        )
    } else {
        SharedPreservedFigData::new(loaded.preserved)
    };
    Ok(Some((shared, loaded.digest, loaded.byte_len)))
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
    let stem = strip_source_ext(file_name)
        .or_else(|| file_name.rsplit_once('.').map(|(s, _)| s))
        .unwrap_or(file_name);
    if stem.trim().is_empty() {
        "untitled".to_owned()
    } else {
        stem.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{DirEntryMeta, FileDigest, JailedFs};
    use crate::ir::node::Transform2D;
    use crate::ir::{
        DerivedTextData, DerivedTextGlyph, NodeId, PropertyValue, SavedLayoutGeometry,
        WireBlobSlice, WireByteRange, WireGuid, WireNodeSlice,
    };
    use crate::limits::MAX_PEAK_REQUEST_BYTES;

    #[test]
    fn sunrise_scale_typed_sidecar_preflight_bounds_heap_and_fits_64mib() {
        let mut preserved = PreservedFigData::default();
        preserved.wire_store.message_deflated = vec![0x5a; 1_160_000];
        preserved.wire_store.message_uncompressed_len = 3_500_000;
        preserved.wire_store.data_sha256 = "a".repeat(64);
        for i in 0..7_724u32 {
            let guid = WireGuid::new(1, i);
            preserved.wire_store.node_slices.insert(
                guid,
                vec![WireNodeSlice {
                    range: WireByteRange::new(i * 128, 128),
                    record_order: i,
                    is_removed: false,
                }],
            );
            preserved.saved_geometry.insert(
                guid,
                SavedLayoutGeometry {
                    size_x: 100.0,
                    size_y: 50.0,
                    transform: Transform2D::default(),
                },
            );
            preserved
                .source_to_wire
                .insert(NodeId::new(format!("1:{i}")), guid);
        }
        for i in 0..1_904u32 {
            preserved.wire_store.blob_slices.push(WireBlobSlice {
                entry_range: WireByteRange::new(i * 64, 64),
                payload_range: WireByteRange::new(i * 64 + 4, 60),
            });
        }
        // Distribute 20,000 glyphs across 1,000 derived_text entries.
        for entry_idx in 0..1_000u32 {
            let glyphs = (0..20u32)
                .map(|g| DerivedTextGlyph {
                    commands_blob: g,
                    position_x: Some(g as f32 * 8.0),
                    position_y: Some(12.0),
                    rotation: 0.0,
                    font_size: 16.0,
                    first_character: Some(g),
                    style_id: None,
                    emoji_code_points: Vec::new(),
                })
                .collect();
            preserved.derived_text.insert(
                WireGuid::new(2, entry_idx),
                DerivedTextData {
                    glyphs,
                    glyph_blobs: vec![0, 1, 2, 3],
                    raw_kiwi_bytes: vec![0xab; 512],
                    truncation_start_index: None,
                    is_blank_layout: false,
                    ..DerivedTextData::default()
                },
            );
        }

        let json = serde_json::to_vec_pretty(&preserved).unwrap();
        let parsed: PreservedFigData = serde_json::from_slice(&json).unwrap();
        let retained = parsed.estimated_heap_bytes() as u64;
        let preflight = estimate_sidecar_json_parse_peak_bytes(&json);

        assert!(
            preflight >= retained,
            "preflight ({preflight}) must strictly bound retained heap ({retained})"
        );
        const SIDECAR_BUDGET: u64 = 64 * 1024 * 1024;
        const { assert!(SIDECAR_BUDGET <= MAX_PEAK_REQUEST_BYTES as u64) };
        let peak_with_raw = preflight.saturating_add(json.len() as u64);
        assert!(
            peak_with_raw < SIDECAR_BUDGET,
            "Sunrise-scale sidecar raw ({}) + preflight ({preflight}) = {peak_with_raw} must stay below {SIDECAR_BUDGET} bytes",
            json.len()
        );
    }

    #[test]
    fn legacy_derived_text_raw_json_plain_and_escaped_use_conservative_accounting() {
        let elems = std::iter::repeat_n("0", 12_000)
            .collect::<Vec<_>>()
            .join(",");
        let prop: PropertyValue = serde_json::from_str(&format!("[{elems}]")).unwrap();
        let prop_heap = prop.estimated_heap_bytes() as u64;

        let plain_legacy = format!(r#"{{"derived_text":{{"1:2":{{"raw_json":[{elems}]}}}}}}"#);
        let escaped_legacy =
            format!(r#"{{"derived_text":{{"1:2":{{"\u0072aw_json":[{elems}]}}}}}}"#);
        let escaped_top_key =
            format!(r#"{{"\u0064erived_text":{{"1:2":{{"glyph_blobs":[{elems}]}}}}}}"#);

        for (label, payload) in [
            ("plain raw_json", plain_legacy.as_bytes()),
            ("escaped raw_json", escaped_legacy.as_bytes()),
            ("escaped top-level derived_text", escaped_top_key.as_bytes()),
        ] {
            let preflight = estimate_sidecar_json_parse_peak_bytes(payload);
            assert!(
                preflight >= prop_heap,
                "{label}: preflight ({preflight}) must bound PropertyValue heap ({prop_heap})"
            );
            assert!(
                preflight >= 12_000 * 160,
                "{label}: preflight ({preflight}) must use conservative element rate (160 B/elem)"
            );
        }

        // Typed glyph_blobs (u32 vec) without raw_json or escapes uses flat accounting.
        let typed = format!(r#"{{"derived_text":{{"1:2":{{"glyph_blobs":[{elems}]}}}}}}"#);
        let typed_preflight = estimate_sidecar_json_parse_peak_bytes(typed.as_bytes());
        let plain_preflight = estimate_sidecar_json_parse_peak_bytes(plain_legacy.as_bytes());
        assert!(
            typed_preflight * 5 < plain_preflight,
            "typed derived_text ({typed_preflight}) should be much tighter than legacy raw_json ({plain_preflight})"
        );
    }

    /// A custom backend: same files as the jail, but no `open_stream`.
    struct NoStreamFs(JailedFs);

    impl WorkspaceFs for NoStreamFs {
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

    #[test]
    fn streamed_and_in_memory_loads_agree() {
        let mut preserved = PreservedFigData::default();
        preserved.wire_store.message_deflated = vec![0x5a; 300_000];
        for i in 0..2_000u32 {
            preserved
                .baseline_node_digests
                .insert(NodeId::new(format!("1:{i}")), "d".repeat(64));
        }
        let json = serde_json::to_vec_pretty(&preserved).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("s.json"), &json).unwrap();
        let jail = JailedFs::new(dir.path()).unwrap();
        let custom = NoStreamFs(JailedFs::new(dir.path()).unwrap());
        let backends: [&dyn WorkspaceFs; 2] = [&jail, &custom];

        let mut peaks = Vec::new();
        for fs in backends {
            let budget = RequestMemoryBudget::default();
            let (loaded, digest, byte_len) =
                load_preservation_sidecar_with_budget(fs, "s.json", Some(&budget))
                    .unwrap()
                    .unwrap();
            assert_eq!(loaded, preserved);
            assert_eq!((digest, byte_len), (sha256_hex(&json), json.len()));
            assert_eq!(budget.current_bytes(), loaded.estimated_heap_bytes());
            drop(loaded);
            assert_eq!(budget.current_bytes(), 0);
            peaks.push(budget.peak_bytes());

            let (unbudgeted, _, _) = load_preservation_sidecar(fs, "s.json").unwrap().unwrap();
            assert_eq!(unbudgeted, preserved);
        }
        let scan = scan_sidecar_slice(&json);
        assert_eq!(
            peaks,
            [
                STREAM_CHUNK_BYTES + scan.reader_peak_bytes() as usize,
                json.len() + scan.slice_peak_bytes() as usize
            ]
        );
    }

    #[test]
    fn sidecar_load_errors_release_the_budget_on_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bad.json"), br#"{"mode_order":{"m":["a"]}"#).unwrap();
        let jail = JailedFs::new(dir.path()).unwrap();
        let custom = NoStreamFs(JailedFs::new(dir.path()).unwrap());
        let backends: [&dyn WorkspaceFs; 2] = [&jail, &custom];
        let tiny_file = DesignLimits {
            max_project_total_bytes: 4,
            ..DesignLimits::default()
        };
        for fs in backends {
            let budget = RequestMemoryBudget::default();
            let load = |limits: &DesignLimits| {
                load_preservation_sidecar_with_budget_and_limits(
                    fs,
                    "bad.json",
                    Some(&budget),
                    limits,
                )
                .unwrap_err()
            };
            let err = load(&DesignLimits::default());
            assert!(
                matches!(&err, DesignError::Validation(msg) if msg.starts_with("invalid preservation sidecar `bad.json`: ")),
                "{err:?}"
            );
            let err = load(&tiny_file);
            assert!(
                matches!(
                    err,
                    DesignError::LimitExceeded {
                        limit: "read_bytes",
                        actual: 25,
                        max: 4,
                    }
                ),
                "{err:?}"
            );
            assert_eq!(budget.current_bytes(), 0);
        }
    }

    #[test]
    #[ignore = "needs AKORT_SIDECAR_PATHS=<colon-separated sidecar files>"]
    fn real_sidecars_load_within_the_request_budget() {
        let paths = std::env::var("AKORT_SIDECAR_PATHS").expect("AKORT_SIDECAR_PATHS must be set");
        let paths: Vec<_> = std::env::split_paths(&paths)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        assert!(!paths.is_empty(), "AKORT_SIDECAR_PATHS names no file");
        for path in paths {
            let fs = JailedFs::new(path.parent().unwrap()).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            let budget = RequestMemoryBudget::default();
            let (loaded, _, byte_len) =
                load_preservation_sidecar_with_budget(&fs, name, Some(&budget))
                    .unwrap()
                    .expect("sidecar must exist");
            println!(
                "{}: json={byte_len} peak_bytes={} retained={}",
                path.display(),
                budget.peak_bytes(),
                budget.current_bytes()
            );
            assert!(budget.peak_bytes() <= MAX_PEAK_REQUEST_BYTES);
            assert_eq!(budget.current_bytes(), loaded.estimated_heap_bytes());
        }
    }
}
