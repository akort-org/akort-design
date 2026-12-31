use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, SharedStyle, ThemeOverlay, TokenAlpha,
    VariableCollection, VariableDef, VariableType, VariableValue, encode_ref, normalize_f32,
    split_ref,
};

use super::DiagSink;

pub(crate) use crate::ir::shown_ref;

pub fn parse_token_override_value(
    raw: &str,
    expected: Option<VariableType>,
) -> DesignResult<VariableValue> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('$') {
        let target = rest.trim();
        if target.is_empty() {
            return Err(DesignError::Validation(
                "empty alias reference `$` in token override".to_owned(),
            ));
        }
        if target.split(['.', '/']).any(|seg| seg.trim().is_empty()) {
            return Err(DesignError::Validation(format!(
                "invalid alias reference `{trimmed}` in token override"
            )));
        }
        if !matches!(split_ref(target), Ok((_, None))) {
            return Err(DesignError::Validation(format!(
                "invalid alias reference `{trimmed}` in token override: a name cannot end in `{{N%}}`; write an alpha as in `$brand/20%`"
            )));
        }
        return Ok(VariableValue::Alias {
            collection: String::new(),
            name: target.to_owned(),
        });
    }

    match expected {
        Some(VariableType::Color) => parse_color_value(trimmed),
        Some(VariableType::Float) => parse_float_value(trimmed),
        Some(VariableType::Boolean) => parse_bool_value(trimmed),
        Some(VariableType::String) => Ok(VariableValue::String(unquote_string(raw))),
        None => {
            if trimmed.starts_with('#') {
                return parse_color_value(trimmed);
            }
            if trimmed.eq_ignore_ascii_case("true") {
                return Ok(VariableValue::Boolean(true));
            }
            if trimmed.eq_ignore_ascii_case("false") {
                return Ok(VariableValue::Boolean(false));
            }
            if let Ok(val) = parse_float_value(trimmed) {
                return Ok(val);
            }
            Ok(VariableValue::String(unquote_string(raw)))
        }
    }
}

pub(crate) fn normalize_token_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col, rest)) = stripped.split_once('/')
        && !col.contains('.')
    {
        return format!("{col}.{rest}");
    }
    stripped.to_owned()
}

pub fn merge_theme_overlays(overlays: &[ThemeOverlay]) -> ThemeOverlay {
    let mut merged = ThemeOverlay::default();
    for ov in overlays {
        for (col, mode) in &ov.active_modes {
            merged.active_modes.insert(col.clone(), mode.clone());
        }
        for (key, val) in &ov.token_overrides {
            let normalized_key = normalize_token_key(key);
            merged.token_overrides.insert(normalized_key, val.clone());
        }
        if ov.theme_file.is_some() {
            merged.theme_file.clone_from(&ov.theme_file);
        }
    }
    merged.normalize();
    merged
}

pub fn merge_theme_overlays_for_doc(
    doc: &AkDesignDocument,
    overlays: &[ThemeOverlay],
) -> DesignResult<ThemeOverlay> {
    let mut merged = ThemeOverlay::default();
    for ov in overlays {
        apply_mode_map(
            doc,
            &ov.active_modes,
            &mut merged.active_modes,
            "theme overlay",
        )?;
        let canonical_overrides = build_override_map(doc, ov)?;
        for ((col_key, var_name), val) in canonical_overrides {
            merged
                .token_overrides
                .insert(format!("{col_key}.{var_name}"), val);
        }
        if ov.theme_file.is_some() {
            merged.theme_file.clone_from(&ov.theme_file);
        }
    }
    merged.normalize();
    Ok(merged)
}

pub(crate) fn collection_mode_ids(col: &VariableCollection) -> Vec<String> {
    let mut set = BTreeSet::new();
    if !col.modes.is_empty() {
        for mode in &col.modes {
            let id = if !mode.id.is_empty() {
                mode.id.clone()
            } else {
                mode.name.clone()
            };
            if !id.is_empty() {
                set.insert(id);
            }
        }
    } else {
        for var in col.variables.values() {
            for key in var.values_by_mode.keys() {
                if !key.is_empty() {
                    set.insert(key.clone());
                }
            }
        }
        if set.is_empty() && !col.default_mode.is_empty() {
            set.insert(col.default_mode.clone());
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
thread_local! {
    /// Variables that [`mode_ids`] has looked at on this thread, to guard the work of a lint.
    pub(crate) static MODE_LIST_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Every mode that can be active in `col`, also those that only a value names.
pub(crate) fn mode_ids(col: &VariableCollection) -> Vec<String> {
    #[cfg(test)]
    MODE_LIST_VISITS.with(|visits| visits.set(visits.get() + col.variables.len()));
    let mut ids: BTreeSet<String> = collection_mode_ids(col).into_iter().collect();
    if !col.default_mode.is_empty() {
        ids.insert(col.default_mode.clone());
    }
    for var in col.variables.values() {
        for key in var.values_by_mode.keys() {
            if !key.is_empty() {
                ids.insert(key.clone());
            }
        }
    }
    ids.into_iter().collect()
}

pub(crate) fn find_collection<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = doc.collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.collections
        .iter()
        .find(|(_, c)| c.name == name)
        .map(|(k, c)| (k.as_str(), c))
}

pub(super) fn find_style<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = doc.styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.styles
        .iter()
        .find(|(_, s)| s.name == name)
        .map(|(k, s)| (k.as_str(), s))
}

pub(super) fn apply_mode_map(
    doc: &AkDesignDocument,
    requested: &BTreeMap<String, String>,
    target: &mut BTreeMap<String, String>,
    source: &str,
) -> DesignResult<()> {
    for (col_ref, mode_ref) in requested {
        let (col_key, col) = find_collection(doc, col_ref).ok_or_else(|| {
            DesignError::Validation(format!("unknown collection `{col_ref}` in {source}"))
        })?;
        let canonical_mode = resolve_mode_id(col_key, col, mode_ref, source)?;
        target.insert(col_key.to_owned(), canonical_mode);
    }
    Ok(())
}

pub(super) fn resolve_mode_id(
    col_key: &str,
    col: &VariableCollection,
    requested: &str,
    source: &str,
) -> DesignResult<String> {
    if let Some(m) = col.modes.iter().find(|m| m.id == requested) {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col.modes.iter().find(|m| m.name == requested) {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if let Some(m) = col
        .modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(requested) || m.name.eq_ignore_ascii_case(requested))
    {
        return Ok(if !m.id.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        });
    }
    if col.default_mode == requested
        || col
            .variables
            .values()
            .any(|v| v.values_by_mode.contains_key(requested))
        || (col.modes.is_empty() && col.variables.is_empty())
    {
        return Ok(requested.to_owned());
    }
    let available = collection_mode_ids(col).join(", ");
    Err(DesignError::Validation(format!(
        "unknown mode `{requested}` for collection `{col_key}` in {source} (available: {available})"
    )))
}

pub(super) fn lookup_mode_value(
    col_key: &str,
    col: &VariableCollection,
    var_name: &str,
    var_def: &VariableDef,
    mode_key: &str,
    diag: Option<&mut DiagSink<'_>>,
) -> DesignResult<VariableValue> {
    if let Some(v) = find_value_in_mode(col, var_def, mode_key) {
        return Ok(v.clone());
    }
    if !col.default_mode.is_empty()
        && col.default_mode != mode_key
        && let Some(v) = find_value_in_mode(col, var_def, &col.default_mode)
    {
        if !mode_key.is_empty()
            && let Some(sink) = diag
        {
            sink.out.push(CapabilityDiagnostic {
                code: "VariableModeFallback".to_owned(),
                node_id: sink.node_id.map(str::to_owned),
                message: format!(
                    "variable `{col_key}.{var_name}` has no value for mode `{mode_key}`; fell back to default mode `{}`",
                    col.default_mode
                ),
            });
        }
        return Ok(v.clone());
    }
    if col.default_mode.is_empty()
        && let Some(first) = col.modes.first()
    {
        let first_key = if !first.id.is_empty() {
            first.id.as_str()
        } else {
            first.name.as_str()
        };
        if let Some(v) = find_value_in_mode(col, var_def, first_key) {
            if !mode_key.is_empty()
                && first_key != mode_key
                && let Some(sink) = diag
            {
                sink.out.push(CapabilityDiagnostic {
                    code: "VariableModeFallback".to_owned(),
                    node_id: sink.node_id.map(str::to_owned),
                    message: format!(
                        "variable `{col_key}.{var_name}` has no value for mode `{mode_key}`; fell back to mode `{first_key}`"
                    ),
                });
            }
            return Ok(v.clone());
        }
    }
    Err(DesignError::Validation(format!(
        "variable `{col_key}.{var_name}` has no value for mode `{mode_key}` or default mode `{}`",
        col.default_mode
    )))
}

fn find_value_in_mode<'a>(
    col: &VariableCollection,
    var_def: &'a VariableDef,
    mode_key: &str,
) -> Option<&'a VariableValue> {
    if let Some(v) = var_def.values_by_mode.get(mode_key) {
        return Some(v);
    }
    if let Some(mode) = col.modes.iter().find(|m| {
        m.id == mode_key
            || m.name == mode_key
            || m.id.eq_ignore_ascii_case(mode_key)
            || m.name.eq_ignore_ascii_case(mode_key)
    }) {
        if let Some(v) = var_def.values_by_mode.get(&mode.id) {
            return Some(v);
        }
        if let Some(v) = var_def.values_by_mode.get(&mode.name) {
            return Some(v);
        }
    }
    None
}

pub(crate) fn build_override_map(
    doc: &AkDesignDocument,
    overlay: &ThemeOverlay,
) -> DesignResult<BTreeMap<(String, String), VariableValue>> {
    let mut ranked: BTreeMap<(String, String), (u8, VariableValue)> = BTreeMap::new();
    for (raw_key, raw_val) in &overlay.token_overrides {
        let ((col_key, var_name), rank) = match_override_key(doc, raw_key)?;
        let var_def = &doc.collections[&col_key].variables[&var_name];
        let mut val = with_authored_alpha(doc, raw_val.clone())?;
        val.normalize();
        if !matches!(val, VariableValue::Alias { .. })
            && !value_matches_type(&val, var_def.var_type)
        {
            return Err(DesignError::Validation(format!(
                "type mismatch for token override `{raw_key}` targeting `{col_key}.{var_name}`: expected {:?}, got {}",
                var_def.var_type,
                value_type_name(&val)
            )));
        }
        let map_key = (col_key.clone(), var_name.clone());
        match ranked.get(&map_key) {
            Some((existing_rank, existing_val))
                if *existing_rank == rank && existing_val != &val =>
            {
                return Err(DesignError::Validation(format!(
                    "conflicting token overrides for `{col_key}.{var_name}`"
                )));
            }
            Some((existing_rank, _)) if *existing_rank > rank => {}
            _ => {
                ranked.insert(map_key, (rank, val));
            }
        }
    }
    Ok(ranked.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

/// Reads the `/20%` at the end of an override alias, which is still as its author wrote it; a variable really named so wins.
fn with_authored_alpha(
    doc: &AkDesignDocument,
    value: VariableValue,
) -> DesignResult<VariableValue> {
    let VariableValue::Alias { collection, name } = &value else {
        return Ok(value);
    };
    if alias_target(doc, collection, name).is_ok() {
        return Ok(value);
    }
    let Some((base, text)) = name.rsplit_once('/') else {
        return Ok(value);
    };
    if !matches!(split_ref(base), Ok((_, None))) || alias_target(doc, collection, base).is_err() {
        return Ok(value);
    }
    let alpha = TokenAlpha::parse_modifier(text).map_err(|error| {
        DesignError::Validation(format!(
            "invalid token reference `${name}` in token override: {error}; {}",
            error.hint()
        ))
    })?;
    Ok(VariableValue::Alias {
        collection: collection.clone(),
        name: encode_ref(base, alpha),
    })
}

fn match_qualified_collection_key(
    doc: &AkDesignDocument,
    stripped: &str,
) -> Option<(String, String)> {
    let mut best: Option<(&str, &str, usize)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            if let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
                && col.variables.contains_key(rest)
            {
                match best {
                    Some((_, _, prev_len)) if prev_len >= prefix.len() => {}
                    _ => best = Some((col_key.as_str(), rest, prefix.len())),
                }
            }
        }
    }
    best.map(|(c, n, _)| (c.to_owned(), n.to_owned()))
}

fn match_override_key(
    doc: &AkDesignDocument,
    raw_key: &str,
) -> DesignResult<((String, String), u8)> {
    let trimmed = raw_key.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col_key, var_name)) = match_qualified_collection_key(doc, stripped) {
        return Ok(((col_key, var_name), 2));
    }
    let (col_key, var_name) = find_bare_variable(doc, stripped, stripped)?;
    Ok(((col_key, var_name), 1))
}

pub(crate) fn lookup_effective_raw_value(
    doc: &AkDesignDocument,
    col_key: &str,
    var_name: &str,
    active_modes: &BTreeMap<String, String>,
    overrides: &BTreeMap<(String, String), VariableValue>,
) -> Option<VariableValue> {
    if let Some(ov_val) = overrides.get(&(col_key.to_owned(), var_name.to_owned())) {
        return Some(ov_val.clone());
    }
    let col = doc.collections.get(col_key)?;
    let var_def = col.variables.get(var_name)?;
    let mode_key = active_modes
        .get(col_key)
        .map(String::as_str)
        .unwrap_or(col.default_mode.as_str());
    lookup_mode_value(col_key, col, var_name, var_def, mode_key, None).ok()
}

/// The variable that a stored reference names, and the alpha it puts on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenTarget {
    pub(crate) collection: String,
    pub(crate) name: String,
    pub(crate) alpha: Option<TokenAlpha>,
}

/// The variable that an alias names, whatever alpha it puts on it; [`alias_target`] tells both.
pub(crate) fn resolve_alias_target(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
) -> DesignResult<(String, String)> {
    alias_target(doc, collection, name).map(|target| (target.collection, target.name))
}

pub(crate) fn alias_target(
    doc: &AkDesignDocument,
    collection: &str,
    name: &str,
) -> DesignResult<TokenTarget> {
    if collection.trim().is_empty() {
        return token_target(doc, name);
    }
    let (base, alpha) = split_ref(name.trim())?;
    let (collection, name) = find_alias_variable(doc, collection.trim(), base)
        .map_err(|shown| DesignError::Validation(format!("unresolved alias `{shown}`")))?;
    Ok(TokenTarget {
        collection,
        name,
        alpha,
    })
}

/// The error is the name that was looked for.
fn find_alias_variable(
    doc: &AkDesignDocument,
    col_trimmed: &str,
    name_trimmed: &str,
) -> Result<(String, String), String> {
    if let Some((col_key, col)) = find_collection(doc, col_trimmed)
        && col.variables.contains_key(name_trimmed)
    {
        return Ok((col_key.to_owned(), name_trimmed.to_owned()));
    }
    if let Some(found) =
        match_qualified_collection_key(doc, &format!("{col_trimmed}.{name_trimmed}"))
    {
        return Ok(found);
    }
    if let Some(found) =
        match_qualified_collection_key(doc, &format!("{col_trimmed}/{name_trimmed}"))
    {
        return Ok(found);
    }
    Err(format!("{col_trimmed}.{name_trimmed}"))
}

/// The variable that a reference names, whatever alpha it puts on it; [`token_target`] tells both.
pub(crate) fn parse_token_ref_target(
    doc: &AkDesignDocument,
    raw_ref: &str,
) -> DesignResult<(String, String)> {
    token_target(doc, raw_ref).map(|target| (target.collection, target.name))
}

pub(crate) fn token_target(doc: &AkDesignDocument, raw_ref: &str) -> DesignResult<TokenTarget> {
    let (base, alpha) = split_ref(raw_ref.trim())?;
    let (collection, name) = find_token_variable(doc, base, raw_ref)?;
    Ok(TokenTarget {
        collection,
        name,
        alpha,
    })
}

fn find_token_variable(
    doc: &AkDesignDocument,
    base: &str,
    raw_ref: &str,
) -> DesignResult<(String, String)> {
    let trimmed = base.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    if let Some((col_key, var_name)) = match_qualified_collection_key(doc, stripped) {
        return Ok((col_key, var_name));
    }
    let shown = if base == raw_ref.trim() {
        stripped.to_owned()
    } else {
        shown_ref(raw_ref.trim())
    };
    find_bare_variable(doc, stripped, &shown)
}

fn find_bare_variable(
    doc: &AkDesignDocument,
    name: &str,
    shown: &str,
) -> DesignResult<(String, String)> {
    let matches: Vec<&str> = doc
        .collections
        .iter()
        .filter_map(|(col_key, col)| {
            if col.variables.contains_key(name) {
                Some(col_key.as_str())
            } else {
                None
            }
        })
        .collect();
    match matches.as_slice() {
        [single] => Ok(((*single).to_owned(), name.to_owned())),
        [] => Err(DesignError::Validation(format!(
            "unknown variable `{shown}`: no matching collection contains it"
        ))),
        many => Err(DesignError::Validation(format!(
            "ambiguous variable `{shown}` matches multiple collections: {} (use Collection.name or Collection/name)",
            many.join(", ")
        ))),
    }
}

pub(super) fn value_matches_type(val: &VariableValue, expected: VariableType) -> bool {
    matches!(
        (val, expected),
        (VariableValue::Color(_), VariableType::Color)
            | (VariableValue::Float(_), VariableType::Float)
            | (VariableValue::String(_), VariableType::String)
            | (VariableValue::Boolean(_), VariableType::Boolean)
    )
}

/// The value with `alpha` on it, which only a colour takes; `shown` names the reference in the error.
pub(super) fn fade_value(
    value: VariableValue,
    alpha: Option<TokenAlpha>,
    shown: impl FnOnce() -> String,
) -> DesignResult<VariableValue> {
    match (value, alpha) {
        (value, None) => Ok(value),
        (VariableValue::Color(color), Some(alpha)) => Ok(VariableValue::Color(alpha.apply(color))),
        (other, Some(_)) => Err(DesignError::Validation(format!(
            "token `{}` must resolve to Color, got {}; an alpha works only on a colour",
            shown(),
            value_type_name(&other)
        ))),
    }
}

pub(super) fn value_type_name(val: &VariableValue) -> &'static str {
    match val {
        VariableValue::Color(_) => "Color",
        VariableValue::Float(_) => "Float",
        VariableValue::String(_) => "String",
        VariableValue::Boolean(_) => "Boolean",
        VariableValue::Alias { .. } => "Alias",
    }
}

fn parse_color_value(raw: &str) -> DesignResult<VariableValue> {
    let color = ColorRgba::from_hex(raw).ok_or_else(|| {
        DesignError::Validation(format!(
            "invalid color override `{raw}` (expected #rgb, #rgba, #rrggbb, or #rrggbbaa)"
        ))
    })?;
    Ok(VariableValue::Color(color))
}

fn parse_float_value(raw: &str) -> DesignResult<VariableValue> {
    let numeric = raw.strip_suffix("px").unwrap_or(raw).trim();
    let val = numeric
        .parse::<f32>()
        .map_err(|_| DesignError::Validation(format!("invalid float override `{raw}`")))?;
    if !val.is_finite() {
        return Err(DesignError::Validation(format!(
            "non-finite float override `{raw}`"
        )));
    }
    Ok(VariableValue::Float(normalize_f32(val)))
}

fn parse_bool_value(raw: &str) -> DesignResult<VariableValue> {
    if raw.eq_ignore_ascii_case("true") {
        Ok(VariableValue::Boolean(true))
    } else if raw.eq_ignore_ascii_case("false") {
        Ok(VariableValue::Boolean(false))
    } else {
        Err(DesignError::Validation(format!(
            "invalid boolean override `{raw}` (expected true or false)"
        )))
    }
}

fn unquote_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    raw.to_owned()
}
