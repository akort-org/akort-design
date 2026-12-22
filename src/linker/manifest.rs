use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    FilePrecondition, PreservedFigData, ProjectLimitsConfig, ProjectManifest,
    SharedPreservedFigData, is_valid_spacing_grid,
};
use crate::limits::{DesignLimits, RequestMemoryBudget, ReservationHandle};

pub const MANIFEST_FILE: &str = "akdesign.toml";
pub const PRESERVATION_SIDECAR_PATH: &str = "preservation/fig-envelope.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidecarSection {
    Conservative,
    Flat,
    DerivedText,
}

#[derive(Debug, Default, Clone, Copy)]
struct SidecarTokenCounts {
    non_empty_objects: u64,
    empty_objects: u64,
    arrays: u64,
    elements: u64,
    strings: u64,
    plain_string_bytes: u64,
    escaped_string_bytes: u64,
}

impl SidecarTokenCounts {
    fn absorb(&mut self, other: Self) {
        self.non_empty_objects = self
            .non_empty_objects
            .saturating_add(other.non_empty_objects);
        self.empty_objects = self.empty_objects.saturating_add(other.empty_objects);
        self.arrays = self.arrays.saturating_add(other.arrays);
        self.elements = self.elements.saturating_add(other.elements);
        self.strings = self.strings.saturating_add(other.strings);
        self.plain_string_bytes = self
            .plain_string_bytes
            .saturating_add(other.plain_string_bytes);
        self.escaped_string_bytes = self
            .escaped_string_bytes
            .saturating_add(other.escaped_string_bytes);
    }

    fn conservative_bytes(self) -> u64 {
        const BYTES_PER_ELEMENT: u64 = 160;
        const BYTES_PER_NON_EMPTY_OBJECT: u64 = 1024;
        const BYTES_PER_EMPTY_OBJECT: u64 = 64;
        const BYTES_PER_ARRAY: u64 = 384;
        const BYTES_PER_STRING_HEADER: u64 = 64;
        const BYTES_PER_PLAIN_STRING_BYTE: u64 = 2;
        const BYTES_PER_ESCAPED_STRING_BYTE: u64 = 4;

        self.elements
            .saturating_mul(BYTES_PER_ELEMENT)
            .saturating_add(
                self.non_empty_objects
                    .saturating_mul(BYTES_PER_NON_EMPTY_OBJECT),
            )
            .saturating_add(self.empty_objects.saturating_mul(BYTES_PER_EMPTY_OBJECT))
            .saturating_add(self.arrays.saturating_mul(BYTES_PER_ARRAY))
            .saturating_add(self.strings.saturating_mul(BYTES_PER_STRING_HEADER))
            .saturating_add(
                self.plain_string_bytes
                    .saturating_mul(BYTES_PER_PLAIN_STRING_BYTE),
            )
            .saturating_add(
                self.escaped_string_bytes
                    .saturating_mul(BYTES_PER_ESCAPED_STRING_BYTE),
            )
    }

    fn flat_struct_bytes(self) -> u64 {
        const BYTES_PER_FLAT_OBJECT: u64 = 128;
        const BYTES_PER_FLAT_ARRAY: u64 = 192;
        const BYTES_PER_FLAT_ELEMENT: u64 = 16;
        const BYTES_PER_FLAT_PLAIN_STRING_BYTE: u64 = 1;
        const BYTES_PER_FLAT_ESCAPED_STRING_BYTE: u64 = 4;

        self.non_empty_objects
            .saturating_add(self.empty_objects)
            .saturating_mul(BYTES_PER_FLAT_OBJECT)
            .saturating_add(self.arrays.saturating_mul(BYTES_PER_FLAT_ARRAY))
            .saturating_add(self.elements.saturating_mul(BYTES_PER_FLAT_ELEMENT))
            .saturating_add(
                self.plain_string_bytes
                    .saturating_mul(BYTES_PER_FLAT_PLAIN_STRING_BYTE),
            )
            .saturating_add(
                self.escaped_string_bytes
                    .saturating_mul(BYTES_PER_FLAT_ESCAPED_STRING_BYTE),
            )
    }
}

fn classify_top_level_section(key: &[u8]) -> SidecarSection {
    match key {
        b"wire_store" | b"saved_geometry" | b"source_to_wire" | b"resource_guids" => {
            SidecarSection::Flat
        }
        b"derived_text" | b"derived_symbol_text" => SidecarSection::DerivedText,
        _ => SidecarSection::Conservative,
    }
}

fn select_bucket<'a>(
    section: SidecarSection,
    conservative: &'a mut SidecarTokenCounts,
    flat: &'a mut SidecarTokenCounts,
    derived_text: &'a mut SidecarTokenCounts,
) -> &'a mut SidecarTokenCounts {
    match section {
        SidecarSection::Conservative => conservative,
        SidecarSection::Flat => flat,
        SidecarSection::DerivedText => derived_text,
    }
}

/// Estimates the conservative parse-time heap peak in bytes for a JSON preservation sidecar in one zero-allocation pass.
pub fn estimate_sidecar_json_parse_peak_bytes(raw: &[u8]) -> u64 {
    const MAX_TRACKED_DEPTH: usize = 128;
    const FLAT_SECTION_BTREE_BASE: u64 = 1024;
    const DERIVED_TEXT_SECTION_BTREE_BASE: u64 = 1536;

    let mut conservative = SidecarTokenCounts::default();
    let mut flat = SidecarTokenCounts::default();
    let mut derived_text = SidecarTokenCounts::default();

    let mut stack_is_array = [false; MAX_TRACKED_DEPTH];
    let mut depth: usize = 0;
    let mut has_content = false;
    let mut root_is_object = false;
    let mut root_closed = false;
    let mut malformed = false;

    let mut active_section = SidecarSection::Conservative;
    let mut pending_section = SidecarSection::Conservative;
    let mut expect_top_key = false;
    let mut await_top_colon = false;
    let mut capturing_top_key = false;

    let mut in_string = false;
    let mut escaped = false;
    let mut cur_string_start: usize = 0;
    let mut cur_string_bytes: u64 = 0;
    let mut cur_string_has_escape = false;
    let mut cur_string_section = SidecarSection::Conservative;

    let mut expect_container_first = false;
    let mut prev_was_lbrace = false;
    let mut prev_lbrace_section = SidecarSection::Conservative;
    let mut prev_lbrace_depth: usize = 0;

    let mut flat_non_empty_sections: u64 = 0;
    let mut derived_text_non_empty_sections: u64 = 0;
    let mut derived_text_has_legacy_or_escape = false;

    for (idx, &b) in raw.iter().enumerate() {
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
                let bucket = select_bucket(
                    cur_string_section,
                    &mut conservative,
                    &mut flat,
                    &mut derived_text,
                );
                if cur_string_has_escape {
                    bucket.escaped_string_bytes =
                        bucket.escaped_string_bytes.saturating_add(cur_string_bytes);
                } else {
                    bucket.plain_string_bytes =
                        bucket.plain_string_bytes.saturating_add(cur_string_bytes);
                }
                let slice = raw.get(cur_string_start..idx).unwrap_or(&[]);
                if capturing_top_key {
                    capturing_top_key = false;
                    expect_top_key = false;
                    await_top_colon = true;
                    // Escaped top-level keys fall back to conservative accounting.
                    pending_section = if cur_string_has_escape {
                        SidecarSection::Conservative
                    } else {
                        classify_top_level_section(slice)
                    };
                } else if cur_string_section == SidecarSection::DerivedText
                    && (cur_string_has_escape || slice == b"raw_json")
                {
                    derived_text_has_legacy_or_escape = true;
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
        let is_first_token = !has_content;
        has_content = true;
        if is_first_token {
            root_is_object = b == b'{';
            if !root_is_object && b != b'[' {
                malformed = true;
            }
        } else if root_closed {
            malformed = true;
        }

        let was_empty_object = prev_was_lbrace && b == b'}';
        if prev_was_lbrace {
            let bucket = select_bucket(
                prev_lbrace_section,
                &mut conservative,
                &mut flat,
                &mut derived_text,
            );
            if b == b'}' {
                bucket.empty_objects = bucket.empty_objects.saturating_add(1);
            } else {
                bucket.non_empty_objects = bucket.non_empty_objects.saturating_add(1);
                if prev_lbrace_depth == 2 {
                    match prev_lbrace_section {
                        SidecarSection::Flat => {
                            flat_non_empty_sections = flat_non_empty_sections.saturating_add(1);
                        }
                        SidecarSection::DerivedText => {
                            derived_text_non_empty_sections =
                                derived_text_non_empty_sections.saturating_add(1);
                        }
                        SidecarSection::Conservative => {}
                    }
                }
            }
            prev_was_lbrace = false;
        }

        if depth == 1
            && root_is_object
            && !root_closed
            && !malformed
            && ((expect_top_key && b != b'"' && !was_empty_object)
                || (await_top_colon != (b == b':')))
        {
            malformed = true;
        }

        let cur_section = if malformed {
            SidecarSection::Conservative
        } else {
            active_section
        };

        if expect_container_first && !matches!(b, b']' | b'}') {
            let bucket =
                select_bucket(cur_section, &mut conservative, &mut flat, &mut derived_text);
            bucket.elements = bucket.elements.saturating_add(1);
            expect_container_first = false;
        }

        match b {
            b'"' => {
                in_string = true;
                cur_string_start = idx.saturating_add(1);
                cur_string_bytes = 0;
                cur_string_has_escape = false;
                capturing_top_key =
                    depth == 1 && root_is_object && !root_closed && !malformed && expect_top_key;
                cur_string_section = if capturing_top_key {
                    SidecarSection::Conservative
                } else {
                    cur_section
                };
                let bucket = select_bucket(
                    cur_string_section,
                    &mut conservative,
                    &mut flat,
                    &mut derived_text,
                );
                bucket.strings = bucket.strings.saturating_add(1);
            }
            b'{' => {
                if let Some(slot) = stack_is_array.get_mut(depth) {
                    *slot = false;
                    depth += 1;
                    if depth == 1 && root_is_object {
                        expect_top_key = true;
                        await_top_colon = false;
                        active_section = SidecarSection::Conservative;
                    }
                } else {
                    malformed = true;
                }
                prev_was_lbrace = true;
                prev_lbrace_section = if depth == 1 || malformed {
                    SidecarSection::Conservative
                } else {
                    cur_section
                };
                prev_lbrace_depth = depth;
                expect_container_first = true;
            }
            b'[' => {
                let bucket =
                    select_bucket(cur_section, &mut conservative, &mut flat, &mut derived_text);
                bucket.arrays = bucket.arrays.saturating_add(1);
                if let Some(slot) = stack_is_array.get_mut(depth) {
                    *slot = true;
                    depth += 1;
                } else {
                    malformed = true;
                }
                expect_container_first = true;
            }
            b'}' => {
                expect_container_first = false;
                if let Some(prev_depth) = depth.checked_sub(1)
                    && !stack_is_array[prev_depth]
                {
                    depth = prev_depth;
                    if depth <= 1 {
                        active_section = SidecarSection::Conservative;
                    }
                    if depth == 0 {
                        pending_section = SidecarSection::Conservative;
                        expect_top_key = false;
                        await_top_colon = false;
                        root_closed = true;
                    }
                } else {
                    malformed = true;
                }
            }
            b']' => {
                expect_container_first = false;
                if let Some(prev_depth) = depth.checked_sub(1)
                    && stack_is_array[prev_depth]
                {
                    depth = prev_depth;
                    if depth <= 1 {
                        active_section = SidecarSection::Conservative;
                    }
                    if depth == 0 {
                        root_closed = true;
                    }
                } else {
                    malformed = true;
                }
            }
            b':' => {
                if depth == 1 && root_is_object && !root_closed && !malformed && await_top_colon {
                    await_top_colon = false;
                    active_section = pending_section;
                }
            }
            b',' => {
                if depth == 1 && root_is_object && !root_closed && !malformed {
                    active_section = SidecarSection::Conservative;
                    pending_section = SidecarSection::Conservative;
                    expect_top_key = true;
                    await_top_colon = false;
                }
                let elem_section = if depth == 1 || malformed {
                    SidecarSection::Conservative
                } else {
                    active_section
                };
                let bucket = select_bucket(
                    elem_section,
                    &mut conservative,
                    &mut flat,
                    &mut derived_text,
                );
                bucket.elements = bucket.elements.saturating_add(1);
            }
            _ => {}
        }
    }

    if in_string || depth != 0 {
        malformed = true;
    }

    if prev_was_lbrace {
        let bucket = select_bucket(
            prev_lbrace_section,
            &mut conservative,
            &mut flat,
            &mut derived_text,
        );
        bucket.non_empty_objects = bucket.non_empty_objects.saturating_add(1);
    }

    if in_string {
        let bucket = select_bucket(
            cur_string_section,
            &mut conservative,
            &mut flat,
            &mut derived_text,
        );
        if cur_string_has_escape {
            bucket.escaped_string_bytes =
                bucket.escaped_string_bytes.saturating_add(cur_string_bytes);
        } else {
            bucket.plain_string_bytes = bucket.plain_string_bytes.saturating_add(cur_string_bytes);
        }
    }

    if has_content {
        conservative.elements = conservative.elements.saturating_add(1);
    }

    if malformed {
        conservative.absorb(flat);
        conservative.absorb(derived_text);
        return conservative.conservative_bytes().max(raw.len() as u64);
    }

    let mut total = conservative
        .conservative_bytes()
        .saturating_add(flat.flat_struct_bytes())
        .saturating_add(flat_non_empty_sections.saturating_mul(FLAT_SECTION_BTREE_BASE));

    if derived_text_has_legacy_or_escape {
        total = total.saturating_add(derived_text.conservative_bytes());
    } else {
        total = total
            .saturating_add(derived_text.flat_struct_bytes())
            .saturating_add(
                derived_text_non_empty_sections.saturating_mul(DERIVED_TEXT_SECTION_BTREE_BASE),
            );
    }

    total.max(raw.len() as u64)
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

#[cfg(test)]
mod tests {
    use super::*;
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
        let peak_with_raw = preflight.saturating_add(json.len() as u64);
        assert!(
            peak_with_raw < MAX_PEAK_REQUEST_BYTES as u64,
            "Sunrise-scale sidecar raw ({}) + preflight ({preflight}) = {peak_with_raw} must stay well below 64 MiB ({MAX_PEAK_REQUEST_BYTES})",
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
}
