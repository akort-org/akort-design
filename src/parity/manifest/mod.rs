use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use toml::{Table as TomlTable, Value};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{ParityManifest, ParityTarget, ViewportSpec};
use crate::limits::{MAX_IMAGE_EDGE, MAX_SOURCE_BYTES};

mod parse;

pub use parse::parse_parity_manifest_str;

pub const PARITY_MANIFEST_FILE: &str = "parity.toml";
pub const DEFAULT_LEGACY_PARITY_PATH: &str = "design/parity.toml";
pub const AKDESIGN_MANIFEST_FILE: &str = "akdesign.toml";
pub const LEGACY_MIN_CAPTURE_DIM: u32 = 320;
pub const SSIM_CHECK_DISABLED: f64 = -1.0;

const DEFAULT_SCALE: f32 = 1.0;
const DEFAULT_MAX_DIFF_PCT: f64 = 2.0;
const DEFAULT_COLOR_THRESHOLD: f32 = 0.1;
const DEFAULT_MIN_SSIM: f64 = 0.96;
const LEGACY_DEFAULT_MIN_SSIM: f64 = 0.95;
const LEGACY_DEFAULT_MODE: &str = "dense";
const DEFAULT_IGNORE_AA: bool = true;
const DEFAULT_BACKEND: &str = "shadow";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParityManifestSource {
    ParityToml,
    AkDesignToml,
    LegacyScreenToml,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedParityManifest {
    pub path: String,
    pub source_kind: ParityManifestSource,
    pub manifest: ParityManifest,
}

#[derive(Debug, Clone)]
struct ParityDefaults {
    scale: f32,
    max_diff_pct: f64,
    color_threshold: f32,
    min_ssim: f64,
    ignore_aa: bool,
    mode: Option<String>,
    theme: Option<String>,
    backend: String,
    enabled: bool,
}

impl ParityDefaults {
    fn for_source(source_kind: ParityManifestSource) -> Self {
        let (mode, min_ssim) = match source_kind {
            ParityManifestSource::LegacyScreenToml => (
                Some(LEGACY_DEFAULT_MODE.to_owned()),
                LEGACY_DEFAULT_MIN_SSIM,
            ),
            ParityManifestSource::ParityToml | ParityManifestSource::AkDesignToml => {
                (None, DEFAULT_MIN_SSIM)
            }
        };
        Self {
            scale: DEFAULT_SCALE,
            max_diff_pct: DEFAULT_MAX_DIFF_PCT,
            color_threshold: DEFAULT_COLOR_THRESHOLD,
            min_ssim,
            ignore_aa: DEFAULT_IGNORE_AA,
            mode,
            theme: None,
            backend: DEFAULT_BACKEND.to_owned(),
            enabled: true,
        }
    }
}

fn path_outside(path: &str, reason: &str) -> DesignError {
    DesignError::PathOutsideRoot {
        path: path.to_owned(),
        reason: reason.to_owned(),
    }
}

pub fn validate_workspace_rel_path(rel_path: &str) -> DesignResult<()> {
    if rel_path.trim().is_empty() {
        return Err(path_outside(rel_path, "empty relative path"));
    }
    if rel_path.contains('\0') {
        return Err(path_outside(rel_path, "contains NUL byte"));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err(path_outside(rel_path, "absolute path is forbidden"));
    }
    if rel_path.contains('\\') {
        return Err(path_outside(rel_path, "backslash separator is forbidden"));
    }
    let bytes = rel_path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(path_outside(rel_path, "Windows drive prefix is forbidden"));
    }
    for segment in rel_path.split('/') {
        if segment.is_empty() {
            return Err(path_outside(rel_path, "empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(path_outside(rel_path, "dot path segment is forbidden"));
        }
    }
    Ok(())
}

pub fn parse_size_spec(raw: &str, scale: f32) -> DesignResult<ViewportSpec> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(DesignError::Validation(format!(
            "invalid viewport scale {scale}: expected finite positive number"
        )));
    }
    let Some((w_str, h_str)) = raw.split_once('x') else {
        return Err(DesignError::Validation(format!(
            "invalid size spec `{raw}`: expected `<width>x<height>`"
        )));
    };
    if w_str.is_empty()
        || h_str.is_empty()
        || !w_str.bytes().all(|b| b.is_ascii_digit())
        || !h_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(DesignError::Validation(format!(
            "invalid size spec `{raw}`: dimensions must contain ASCII digits only"
        )));
    }
    let width = w_str
        .parse::<u32>()
        .map_err(|_| DesignError::Validation(format!("size width out of range in `{raw}`")))?;
    let height = h_str
        .parse::<u32>()
        .map_err(|_| DesignError::Validation(format!("size height out of range in `{raw}`")))?;
    validate_viewport_dims_with_min(width, height, scale, 1, raw)?;
    let mut vp = ViewportSpec {
        name: None,
        width,
        height,
        scale,
    };
    vp.normalize();
    Ok(vp)
}

fn validate_viewport_dims_with_min(
    width: u32,
    height: u32,
    scale: f32,
    min_dim: u32,
    context: &str,
) -> DesignResult<()> {
    if width < min_dim || width > MAX_IMAGE_EDGE {
        return Err(DesignError::Validation(format!(
            "{context}: viewport width {width} out of range {min_dim}..={MAX_IMAGE_EDGE}"
        )));
    }
    if height < min_dim || height > MAX_IMAGE_EDGE {
        return Err(DesignError::Validation(format!(
            "{context}: viewport height {height} out of range {min_dim}..={MAX_IMAGE_EDGE}"
        )));
    }
    if !scale.is_finite() || scale <= 0.0 {
        return Err(DesignError::Validation(format!(
            "{context}: viewport scale {scale} must be finite and > 0.0"
        )));
    }
    Ok(())
}

fn validate_optional_text_field(
    value: Option<&str>,
    field: &str,
    target_name: &str,
) -> DesignResult<()> {
    let Some(text) = value else {
        return Ok(());
    };
    if text.is_empty() || text != text.trim() {
        return Err(DesignError::Validation(format!(
            "target `{target_name}`: `{field}` must be non-empty and trimmed"
        )));
    }
    if text.contains('\0') {
        return Err(DesignError::Validation(format!(
            "target `{target_name}`: `{field}` must not contain NUL bytes"
        )));
    }
    Ok(())
}

fn validate_target_name(name: &str) -> DesignResult<()> {
    if name.is_empty() || name != name.trim() {
        return Err(DesignError::Validation(format!(
            "invalid target name `{name}`: must be non-empty and trimmed"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(DesignError::Validation(format!(
            "invalid target name `{name}`: must not contain control characters"
        )));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(DesignError::Validation(format!(
            "invalid target name `{name}`: must not contain path separators"
        )));
    }
    Ok(())
}

pub fn validate_parity_target(target: &ParityTarget) -> DesignResult<()> {
    validate_target_name(&target.name)?;
    validate_workspace_rel_path(&target.source)?;
    if let Some(target_png) = target.target_png.as_deref() {
        validate_workspace_rel_path(target_png)?;
    }
    if let Some(theme) = target.theme.as_deref() {
        validate_workspace_rel_path(theme)?;
    }
    validate_optional_text_field(target.node_id.as_deref(), "node_id", &target.name)?;
    validate_optional_text_field(target.mode.as_deref(), "mode", &target.name)?;
    validate_optional_text_field(target.capture_cmd.as_deref(), "capture_cmd", &target.name)?;
    if let Some(vp) = &target.viewport {
        validate_viewport_dims_with_min(
            vp.width,
            vp.height,
            vp.scale,
            1,
            &format!("target `{}`", target.name),
        )?;
    }
    if !target.scale.is_finite() || target.scale <= 0.0 {
        return Err(DesignError::Validation(format!(
            "target `{}`: scale {} must be finite and > 0.0",
            target.name, target.scale
        )));
    }
    if !target.max_diff_pct.is_finite() || !(0.0..=100.0).contains(&target.max_diff_pct) {
        return Err(DesignError::Validation(format!(
            "target `{}`: max_diff_pct {} must be finite and within 0.0..=100.0",
            target.name, target.max_diff_pct
        )));
    }
    if !target.color_threshold.is_finite() || !(0.0..=1.0).contains(&target.color_threshold) {
        return Err(DesignError::Validation(format!(
            "target `{}`: color_threshold {} must be finite and within 0.0..=1.0",
            target.name, target.color_threshold
        )));
    }
    if !target.min_ssim.is_finite()
        || (!(0.0..=1.0).contains(&target.min_ssim) && target.min_ssim != SSIM_CHECK_DISABLED)
    {
        return Err(DesignError::Validation(format!(
            "target `{}`: min_ssim {} must be finite and within 0.0..=1.0 (or SSIM_CHECK_DISABLED)",
            target.name, target.min_ssim
        )));
    }
    Ok(())
}

pub fn validate_parity_manifest(manifest: &ParityManifest) -> DesignResult<()> {
    if manifest.targets.is_empty() {
        return Err(DesignError::Validation(
            "parity manifest defines zero targets".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for target in &manifest.targets {
        validate_parity_target(target)?;
        if !seen.insert(target.name.clone()) {
            return Err(DesignError::Validation(format!(
                "duplicate parity target name `{}`",
                target.name
            )));
        }
    }
    Ok(())
}

fn reject_unknown_keys(table: &TomlTable, allowed: &[&str], context: &str) -> DesignResult<()> {
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(DesignError::Validation(format!(
                "{context}: unknown key `{key}`"
            )));
        }
    }
    Ok(())
}

fn expect_table<'a>(value: &'a Value, context: &str) -> DesignResult<&'a TomlTable> {
    value
        .as_table()
        .ok_or_else(|| DesignError::Validation(format!("{context}: expected TOML table")))
}

fn expect_string<'a>(value: &'a Value, context: &str) -> DesignResult<&'a str> {
    value
        .as_str()
        .ok_or_else(|| DesignError::Validation(format!("{context}: expected string")))
}

fn expect_bool(value: &Value, context: &str) -> DesignResult<bool> {
    value
        .as_bool()
        .ok_or_else(|| DesignError::Validation(format!("{context}: expected boolean")))
}

fn expect_f64(value: &Value, context: &str) -> DesignResult<f64> {
    match value {
        Value::Float(v) => Ok(*v),
        Value::Integer(v) => Ok(*v as f64),
        _ => Err(DesignError::Validation(format!(
            "{context}: expected number"
        ))),
    }
}

fn expect_u32(value: &Value, context: &str) -> DesignResult<u32> {
    let Some(i) = value.as_integer() else {
        return Err(DesignError::Validation(format!(
            "{context}: expected integer"
        )));
    };
    u32::try_from(i)
        .map_err(|_| DesignError::Validation(format!("{context}: integer {i} out of u32 range")))
}

fn parse_scale(value: &Value, context: &str) -> DesignResult<f32> {
    let v = expect_f64(value, context)?;
    let scale = v as f32;
    if !v.is_finite() || v <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return Err(DesignError::Validation(format!(
            "{context}: scale {v} must be finite and > 0.0"
        )));
    }
    Ok(scale)
}

fn parse_max_diff_pct(value: &Value, context: &str) -> DesignResult<f64> {
    let v = expect_f64(value, context)?;
    if !v.is_finite() || !(0.0..=100.0).contains(&v) {
        return Err(DesignError::Validation(format!(
            "{context}: max_diff_pct {v} must be finite and within 0.0..=100.0"
        )));
    }
    Ok(v)
}

fn parse_color_threshold(value: &Value, context: &str) -> DesignResult<f32> {
    let v = expect_f64(value, context)?;
    let threshold = v as f32;
    if !v.is_finite() || !(0.0..=1.0).contains(&v) || !threshold.is_finite() {
        return Err(DesignError::Validation(format!(
            "{context}: color_threshold {v} must be finite and within 0.0..=1.0"
        )));
    }
    Ok(threshold)
}

fn parse_min_ssim(value: &Value, context: &str) -> DesignResult<f64> {
    match value {
        Value::Boolean(false) => Ok(SSIM_CHECK_DISABLED),
        Value::Boolean(true) => Err(DesignError::Validation(format!(
            "{context}: min_ssim must be a number in 0.0..=1.0 or false"
        ))),
        _ => {
            let v = expect_f64(value, context)?;
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err(DesignError::Validation(format!(
                    "{context}: min_ssim {v} must be finite and within 0.0..=1.0"
                )));
            }
            Ok(v)
        }
    }
}

fn parse_optional_mode(value: &Value, context: &str) -> DesignResult<Option<String>> {
    match value {
        Value::Boolean(false) => Ok(None),
        Value::Boolean(true) => Err(DesignError::Validation(format!(
            "{context}: mode must be a string or false"
        ))),
        Value::String(s) => {
            if s.is_empty() || s != s.trim() || s.contains('\0') {
                return Err(DesignError::Validation(format!(
                    "{context}: mode must be non-empty, trimmed, and free of NUL bytes"
                )));
            }
            Ok(Some(s.clone()))
        }
        _ => Err(DesignError::Validation(format!(
            "{context}: mode must be a string or false"
        ))),
    }
}

fn validate_backend(raw: &str, context: &str) -> DesignResult<()> {
    if raw == DEFAULT_BACKEND {
        return Ok(());
    }
    let Some(rest) = raw.strip_prefix("grpc://") else {
        return Err(DesignError::Validation(format!(
            "{context}: invalid backend `{raw}` (expected `shadow` or loopback `grpc://<host>:<port>`)"
        )));
    };
    if rest.chars().any(|c| c.is_whitespace() || c.is_control())
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('@')
    {
        return Err(DesignError::Validation(format!(
            "{context}: invalid loopback gRPC backend `{raw}`"
        )));
    }
    let port_str = rest
        .strip_prefix("[::1]:")
        .or_else(|| rest.strip_prefix("127.0.0.1:"))
        .or_else(|| rest.strip_prefix("localhost:"))
        .ok_or_else(|| {
            DesignError::Validation(format!(
                "{context}: backend `{raw}` must target loopback (127.0.0.1, localhost, or [::1])"
            ))
        })?;
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DesignError::Validation(format!(
            "{context}: backend `{raw}` has invalid port `{port_str}`"
        )));
    }
    let port = port_str.parse::<u16>().map_err(|_| {
        DesignError::Validation(format!(
            "{context}: backend `{raw}` port `{port_str}` out of range 1..=65535"
        ))
    })?;
    if port == 0 {
        return Err(DesignError::Validation(format!(
            "{context}: backend `{raw}` port must be in 1..=65535"
        )));
    }
    Ok(())
}

fn validate_font_policy(raw: &str, context: &str) -> DesignResult<()> {
    if matches!(raw, "warn" | "strict" | "allow") {
        Ok(())
    } else {
        Err(DesignError::Validation(format!(
            "{context}: invalid font_policy `{raw}` (expected `warn`, `strict`, or `allow`)"
        )))
    }
}

pub fn load_parity_manifest(
    fs: &dyn WorkspaceFs,
    manifest_path: Option<&str>,
) -> DesignResult<LoadedParityManifest> {
    if let Some(rel_path) = manifest_path {
        validate_workspace_rel_path(rel_path)?;
        let raw = fs.read_to_string(rel_path, MAX_SOURCE_BYTES)?;
        return parse_parity_manifest_str(&raw, rel_path);
    }

    if fs.exists(PARITY_MANIFEST_FILE)? {
        let raw = fs.read_to_string(PARITY_MANIFEST_FILE, MAX_SOURCE_BYTES)?;
        return parse_parity_manifest_str(&raw, PARITY_MANIFEST_FILE);
    }

    let mut saw_akdesign_without_parity = false;
    if fs.exists(AKDESIGN_MANIFEST_FILE)? {
        let raw = fs.read_to_string(AKDESIGN_MANIFEST_FILE, MAX_SOURCE_BYTES)?;
        let parsed: Value = toml::from_str(&raw).map_err(|err| {
            DesignError::Validation(format!("invalid TOML in `{AKDESIGN_MANIFEST_FILE}`: {err}"))
        })?;
        let root = expect_table(&parsed, AKDESIGN_MANIFEST_FILE)?;
        if root.contains_key("parity") {
            return parse_parity_manifest_str(&raw, AKDESIGN_MANIFEST_FILE);
        }
        saw_akdesign_without_parity = true;
    }

    if fs.exists(DEFAULT_LEGACY_PARITY_PATH)? {
        let raw = fs.read_to_string(DEFAULT_LEGACY_PARITY_PATH, MAX_SOURCE_BYTES)?;
        return parse_parity_manifest_str(&raw, DEFAULT_LEGACY_PARITY_PATH);
    }

    if saw_akdesign_without_parity {
        return Err(DesignError::Validation(format!(
            "`{AKDESIGN_MANIFEST_FILE}` is missing required `[parity]` table and no fallback `{DEFAULT_LEGACY_PARITY_PATH}` exists"
        )));
    }

    Err(DesignError::NotFound(format!(
        "no parity manifest found (checked `{PARITY_MANIFEST_FILE}`, `{AKDESIGN_MANIFEST_FILE}`, `{DEFAULT_LEGACY_PARITY_PATH}`)"
    )))
}
