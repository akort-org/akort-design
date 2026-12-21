use std::collections::BTreeSet;

use toml::{Table as TomlTable, Value};

use super::{
    AKDESIGN_MANIFEST_FILE, LEGACY_MIN_CAPTURE_DIM, LoadedParityManifest, ParityDefaults,
    ParityManifestSource, expect_bool, expect_string, expect_table, expect_u32,
    parse_color_threshold, parse_max_diff_pct, parse_min_ssim, parse_optional_mode, parse_scale,
    parse_size_spec, reject_unknown_keys, validate_backend, validate_font_policy,
    validate_parity_manifest, validate_parity_target, validate_target_name,
    validate_viewport_dims_with_min, validate_workspace_rel_path,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{ParityManifest, ParityTarget, ViewportSpec};

const ALLOWED_AKDESIGN_PARITY_SECTION_KEYS: &[&str] = &["targets"];
const ALLOWED_CANONICAL_TARGET_KEYS: &[&str] = &[
    "name",
    "source",
    "node_id",
    "mode",
    "theme",
    "viewport",
    "target_png",
    "capture_cmd",
    "scale",
    "max_diff_pct",
    "color_threshold",
    "min_ssim",
    "ignore_aa",
];
const ALLOWED_LEGACY_TOP_KEYS: &[&str] = &["defaults", "screen"];
const ALLOWED_PARITY_TOP_KEYS: &[&str] = &["defaults", "targets"];
const ALLOWED_DEFAULTS_KEYS: &[&str] = &[
    "scale",
    "max_diff_pct",
    "color_threshold",
    "min_ssim",
    "ignore_aa",
    "mode",
    "theme",
    "backend",
    "seed_atlas",
    "font_policy",
    "enabled",
];
const ALLOWED_VIEWPORT_KEYS: &[&str] = &["width", "height", "scale", "name"];
const ALLOWED_TARGET_KEYS: &[&str] = &[
    "name",
    "id",
    "source",
    "fig",
    "node_id",
    "node",
    "page",
    "page_id",
    "mode",
    "theme",
    "viewport",
    "size",
    "target_png",
    "target",
    "capture_cmd",
    "view",
    "scale",
    "max_diff_pct",
    "color_threshold",
    "min_ssim",
    "ignore_aa",
    "backend",
    "seed_atlas",
    "font_policy",
    "enabled",
];

fn parse_defaults_table(
    table: &TomlTable,
    source_kind: ParityManifestSource,
    context: &str,
) -> DesignResult<ParityDefaults> {
    reject_unknown_keys(table, ALLOWED_DEFAULTS_KEYS, context)?;
    let mut defaults = ParityDefaults::for_source(source_kind);
    if let Some(v) = table.get("scale") {
        defaults.scale = parse_scale(v, &format!("{context}.scale"))?;
    }
    if let Some(v) = table.get("max_diff_pct") {
        defaults.max_diff_pct = parse_max_diff_pct(v, &format!("{context}.max_diff_pct"))?;
    }
    if let Some(v) = table.get("color_threshold") {
        defaults.color_threshold = parse_color_threshold(v, &format!("{context}.color_threshold"))?;
    }
    if let Some(v) = table.get("min_ssim") {
        defaults.min_ssim = parse_min_ssim(v, &format!("{context}.min_ssim"))?;
    }
    if let Some(v) = table.get("ignore_aa") {
        defaults.ignore_aa = expect_bool(v, &format!("{context}.ignore_aa"))?;
    }
    if let Some(v) = table.get("mode") {
        defaults.mode = parse_optional_mode(v, &format!("{context}.mode"))?;
    }
    if let Some(v) = table.get("theme") {
        let theme = expect_string(v, &format!("{context}.theme"))?;
        validate_workspace_rel_path(theme)?;
        defaults.theme = Some(theme.to_owned());
    }
    if let Some(v) = table.get("backend") {
        let backend = expect_string(v, &format!("{context}.backend"))?;
        validate_backend(backend, context)?;
        defaults.backend = backend.to_owned();
    }
    if let Some(v) = table.get("seed_atlas")
        && expect_bool(v, &format!("{context}.seed_atlas"))?
    {
        return Err(DesignError::Validation(format!(
            "{context}: `seed_atlas = true` is forbidden"
        )));
    }
    if let Some(v) = table.get("font_policy") {
        let policy = expect_string(v, &format!("{context}.font_policy"))?;
        validate_font_policy(policy, context)?;
    }
    if let Some(v) = table.get("enabled") {
        defaults.enabled = expect_bool(v, &format!("{context}.enabled"))?;
    }
    Ok(defaults)
}

fn parse_viewport_table(
    table: &TomlTable,
    default_scale: f32,
    min_dim: u32,
    context: &str,
) -> DesignResult<ViewportSpec> {
    reject_unknown_keys(table, ALLOWED_VIEWPORT_KEYS, context)?;
    let width_val = table
        .get("width")
        .ok_or_else(|| DesignError::Validation(format!("{context}: missing `width`")))?;
    let height_val = table
        .get("height")
        .ok_or_else(|| DesignError::Validation(format!("{context}: missing `height`")))?;
    let width = expect_u32(width_val, &format!("{context}.width"))?;
    let height = expect_u32(height_val, &format!("{context}.height"))?;
    let scale = match table.get("scale") {
        Some(v) => parse_scale(v, &format!("{context}.scale"))?,
        None => default_scale,
    };
    let name = match table.get("name") {
        Some(v) => {
            let s = expect_string(v, &format!("{context}.name"))?;
            if s.is_empty() || s != s.trim() || s.contains('\0') {
                return Err(DesignError::Validation(format!(
                    "{context}.name: must be non-empty, trimmed, and free of NUL bytes"
                )));
            }
            Some(s.to_owned())
        }
        None => None,
    };
    validate_viewport_dims_with_min(width, height, scale, min_dim, context)?;
    let mut vp = ViewportSpec {
        name,
        width,
        height,
        scale,
    };
    vp.normalize();
    Ok(vp)
}

fn reject_mutually_exclusive(table: &TomlTable, keys: &[&str], context: &str) -> DesignResult<()> {
    let present: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|k| table.contains_key(*k))
        .collect();
    if present.len() > 1 {
        return Err(DesignError::Validation(format!(
            "{context}: mutually exclusive keys set: {}",
            present.join(", ")
        )));
    }
    Ok(())
}

fn pick_alias<'a>(
    table: &'a TomlTable,
    keys: &[&'static str],
) -> Option<(&'static str, &'a Value)> {
    for &key in keys {
        if let Some(value) = table.get(key) {
            return Some((key, value));
        }
    }
    None
}

fn parse_target_entry(
    table: &TomlTable,
    index: usize,
    source_kind: ParityManifestSource,
    defaults: &ParityDefaults,
) -> DesignResult<(ParityTarget, bool)> {
    let context = format!("target[{index}]");
    reject_unknown_keys(table, ALLOWED_TARGET_KEYS, &context)?;
    reject_mutually_exclusive(table, &["name", "id"], &context)?;
    reject_mutually_exclusive(table, &["source", "fig"], &context)?;
    reject_mutually_exclusive(table, &["target_png", "target"], &context)?;
    reject_mutually_exclusive(table, &["viewport", "size"], &context)?;
    reject_mutually_exclusive(table, &["node_id", "node", "page", "page_id"], &context)?;

    let (name_key, name_val) = pick_alias(table, &["name", "id"])
        .ok_or_else(|| DesignError::Validation(format!("{context}: missing `name` (or `id`)")))?;
    let name = expect_string(name_val, &format!("{context}.{name_key}"))?.to_owned();
    validate_target_name(&name)?;
    let named_context = format!("target `{name}`");

    let (source_key, source_val) = pick_alias(table, &["source", "fig"]).ok_or_else(|| {
        DesignError::Validation(format!("{named_context}: missing `source` (or `fig`)"))
    })?;
    let source = expect_string(source_val, &format!("{named_context}.{source_key}"))?.to_owned();
    validate_workspace_rel_path(&source)?;

    let node_id = match pick_alias(table, &["node_id", "node", "page", "page_id"]) {
        Some((k, v)) => Some(expect_string(v, &format!("{named_context}.{k}"))?.to_owned()),
        None => None,
    };

    let mode = match table.get("mode") {
        Some(v) => parse_optional_mode(v, &format!("{named_context}.mode"))?,
        None => defaults.mode.clone(),
    };

    let theme = match table.get("theme") {
        Some(v) => {
            let t = expect_string(v, &format!("{named_context}.theme"))?;
            validate_workspace_rel_path(t)?;
            Some(t.to_owned())
        }
        None => defaults.theme.clone(),
    };

    let target_png = match pick_alias(table, &["target_png", "target"]) {
        Some((k, v)) => {
            let p = expect_string(v, &format!("{named_context}.{k}"))?;
            validate_workspace_rel_path(p)?;
            Some(p.to_owned())
        }
        None => None,
    };

    let backend = match table.get("backend") {
        Some(v) => {
            let b = expect_string(v, &format!("{named_context}.backend"))?;
            validate_backend(b, &named_context)?;
            b.to_owned()
        }
        None => defaults.backend.clone(),
    };

    if let Some(v) = table.get("seed_atlas")
        && expect_bool(v, &format!("{named_context}.seed_atlas"))?
    {
        return Err(DesignError::Validation(format!(
            "{named_context}: `seed_atlas = true` is forbidden"
        )));
    }

    if let Some(v) = table.get("font_policy") {
        let policy = expect_string(v, &format!("{named_context}.font_policy"))?;
        validate_font_policy(policy, &named_context)?;
    }

    let enabled = match table.get("enabled") {
        Some(v) => expect_bool(v, &format!("{named_context}.enabled"))?,
        None => defaults.enabled,
    };

    let scale = match table.get("scale") {
        Some(v) => parse_scale(v, &format!("{named_context}.scale"))?,
        None => defaults.scale,
    };

    let max_diff_pct = match table.get("max_diff_pct") {
        Some(v) => parse_max_diff_pct(v, &format!("{named_context}.max_diff_pct"))?,
        None => defaults.max_diff_pct,
    };

    let color_threshold = match table.get("color_threshold") {
        Some(v) => parse_color_threshold(v, &format!("{named_context}.color_threshold"))?,
        None => defaults.color_threshold,
    };

    let min_ssim = match table.get("min_ssim") {
        Some(v) => parse_min_ssim(v, &format!("{named_context}.min_ssim"))?,
        None => defaults.min_ssim,
    };

    let ignore_aa = match table.get("ignore_aa") {
        Some(v) => expect_bool(v, &format!("{named_context}.ignore_aa"))?,
        None => defaults.ignore_aa,
    };

    let capture_cmd = if let Some(cmd_val) = table.get("capture_cmd") {
        Some(expect_string(cmd_val, &format!("{named_context}.capture_cmd"))?.to_owned())
    } else if let Some(view_val) = table.get("view") {
        let view = expect_string(view_val, &format!("{named_context}.view"))?;
        if view.is_empty() || view.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(DesignError::Validation(format!(
                "{named_context}.view: must be non-empty without whitespace or control characters"
            )));
        }
        let mut cmd = format!("akort-desktop --backend {backend}");
        if let Some(m) = mode.as_deref() {
            if m.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(DesignError::Validation(format!(
                    "{named_context}.mode: must not contain whitespace or control characters when synthesizing capture_cmd"
                )));
            }
            cmd.push_str(" --mode ");
            cmd.push_str(m);
        }
        cmd.push_str(&format!(
            " --view {view} --size {{size}} --screenshot {{out}}"
        ));
        Some(cmd)
    } else {
        None
    };

    let min_dim = if source_kind == ParityManifestSource::LegacyScreenToml {
        LEGACY_MIN_CAPTURE_DIM
    } else {
        1
    };

    let viewport = if let Some(vp_val) = table.get("viewport") {
        match vp_val {
            Value::Table(vp_table) => Some(parse_viewport_table(
                vp_table,
                scale,
                min_dim,
                &format!("{named_context}.viewport"),
            )?),
            Value::String(s) => {
                let vp = parse_size_spec(s, scale)?;
                validate_viewport_dims_with_min(
                    vp.width,
                    vp.height,
                    vp.scale,
                    min_dim,
                    &format!("{named_context}.viewport"),
                )?;
                Some(vp)
            }
            _ => {
                return Err(DesignError::Validation(format!(
                    "{named_context}.viewport: expected table or string"
                )));
            }
        }
    } else if let Some(size_val) = table.get("size") {
        let raw_size = expect_string(size_val, &format!("{named_context}.size"))?;
        let vp = parse_size_spec(raw_size, scale)?;
        validate_viewport_dims_with_min(
            vp.width,
            vp.height,
            vp.scale,
            min_dim,
            &format!("{named_context}.size"),
        )?;
        Some(vp)
    } else {
        None
    };

    let mut target = ParityTarget {
        name,
        source,
        node_id,
        mode,
        theme,
        viewport,
        target_png,
        capture_cmd,
        scale,
        max_diff_pct,
        color_threshold,
        min_ssim,
        ignore_aa,
    };
    target.normalize();
    validate_parity_target(&target)?;
    Ok((target, enabled))
}

fn path_basename(path_hint: &str) -> &str {
    path_hint.rsplit(['/', '\\']).next().unwrap_or(path_hint)
}

fn parse_canonical_akdesign_parity(
    parity_val: &Value,
    path_hint: &str,
) -> DesignResult<ParityManifest> {
    let parity_table = expect_table(parity_val, "[parity]")?;
    reject_unknown_keys(
        parity_table,
        ALLOWED_AKDESIGN_PARITY_SECTION_KEYS,
        "[parity]",
    )?;
    let targets_val = parity_table.get("targets").ok_or_else(|| {
        DesignError::Validation("parity manifest defines zero targets".to_owned())
    })?;
    let entries = targets_val.as_array().ok_or_else(|| {
        DesignError::Validation("expected `targets` to be an array of tables".to_owned())
    })?;
    if entries.is_empty() {
        return Err(DesignError::Validation(
            "parity manifest defines zero targets".to_owned(),
        ));
    }
    for (idx, entry_val) in entries.iter().enumerate() {
        let entry_ctx = format!("parity.targets[{idx}]");
        let entry_table = expect_table(entry_val, &entry_ctx)?;
        reject_unknown_keys(entry_table, ALLOWED_CANONICAL_TARGET_KEYS, &entry_ctx)?;
        if let Some(vp_val) = entry_table.get("viewport") {
            let vp_ctx = format!("{entry_ctx}.viewport");
            let vp_table = expect_table(vp_val, &vp_ctx)?;
            reject_unknown_keys(vp_table, ALLOWED_VIEWPORT_KEYS, &vp_ctx)?;
        }
    }
    let mut manifest: ParityManifest = parity_val.clone().try_into().map_err(|err| {
        DesignError::Validation(format!("invalid `[parity]` table in `{path_hint}`: {err}"))
    })?;
    for target in &mut manifest.targets {
        target.normalize();
        if target.min_ssim < 0.0 {
            return Err(DesignError::Validation(format!(
                "target `{}`: min_ssim {} must be finite and within 0.0..=1.0",
                target.name, target.min_ssim
            )));
        }
    }
    validate_parity_manifest(&manifest)?;
    Ok(manifest)
}

/// Parses a parity manifest TOML string; Phase-2 capture execution supplies isolated Xvfb/Lavapipe/`WAYLAND_*` env.
pub fn parse_parity_manifest_str(raw: &str, path_hint: &str) -> DesignResult<LoadedParityManifest> {
    let parsed: Value = toml::from_str(raw)
        .map_err(|err| DesignError::Validation(format!("invalid TOML in `{path_hint}`: {err}")))?;
    let root = expect_table(&parsed, path_hint)?;

    if path_basename(path_hint) == AKDESIGN_MANIFEST_FILE || root.contains_key("parity") {
        let parity_val = root.get("parity").ok_or_else(|| {
            DesignError::Validation(format!(
                "`{path_hint}` is missing required `[parity]` table"
            ))
        })?;
        let manifest = parse_canonical_akdesign_parity(parity_val, path_hint)?;
        return Ok(LoadedParityManifest {
            path: path_hint.to_owned(),
            source_kind: ParityManifestSource::AkDesignToml,
            manifest,
        });
    }

    let (source_kind, section, entries_key) = if root.contains_key("screen") {
        reject_unknown_keys(root, ALLOWED_LEGACY_TOP_KEYS, path_hint)?;
        (ParityManifestSource::LegacyScreenToml, root, Some("screen"))
    } else if root.contains_key("targets") {
        reject_unknown_keys(root, ALLOWED_PARITY_TOP_KEYS, path_hint)?;
        (ParityManifestSource::ParityToml, root, Some("targets"))
    } else {
        reject_unknown_keys(root, &["defaults"], path_hint)?;
        return Err(DesignError::Validation(
            "parity manifest defines zero targets/screens".to_owned(),
        ));
    };

    let defaults = match section.get("defaults") {
        Some(v) => parse_defaults_table(expect_table(v, "[defaults]")?, source_kind, "[defaults]")?,
        None => ParityDefaults::for_source(source_kind),
    };

    let Some(entries_key) = entries_key else {
        return Err(DesignError::Validation(
            "parity manifest defines zero targets/screens".to_owned(),
        ));
    };
    let entries = section
        .get(entries_key)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            DesignError::Validation(format!("expected `{entries_key}` to be an array of tables"))
        })?;

    if entries.is_empty() {
        return Err(DesignError::Validation(
            "parity manifest defines zero targets".to_owned(),
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut targets = Vec::with_capacity(entries.len());
    for (idx, entry_val) in entries.iter().enumerate() {
        let entry_table = expect_table(entry_val, &format!("target[{idx}]"))?;
        let (target, enabled) = parse_target_entry(entry_table, idx, source_kind, &defaults)?;
        if !seen_names.insert(target.name.clone()) {
            return Err(DesignError::Validation(format!(
                "duplicate parity target name `{}`",
                target.name
            )));
        }
        if enabled {
            targets.push(target);
        }
    }

    if targets.is_empty() {
        return Err(DesignError::Validation(format!(
            "parity manifest has 0 enabled targets (all {} disabled)",
            entries.len()
        )));
    }

    let manifest = ParityManifest { targets };
    validate_parity_manifest(&manifest)?;
    Ok(LoadedParityManifest {
        path: path_hint.to_owned(),
        source_kind,
        manifest,
    })
}
