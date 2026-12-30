use std::collections::{BTreeMap, HashSet};

use crate::ir::{
    AkDesignDocument, TokenAlpha, VariableCollection, VariableValue, normalize_f64, split_ref,
};
use crate::vcs::token_refs::shown_alias;

use super::model::{
    IdRegistry, MAX_ALIAS_DEPTH, MAX_COORD, MAX_FONT_SIZE, MAX_TOKENS_PER_GROUP, TokenTable,
    TokensJson,
};
use super::styles::{color_to_valid_hex, sanitize_id_base};

pub(super) fn extract_tokens(
    doc: &AkDesignDocument,
    active_mode: Option<&str>,
    warnings: &mut Vec<String>,
) -> TokenTable {
    let mut table = TokenTable {
        tokens: TokensJson::default(),
        color_ref_to_key: BTreeMap::new(),
        color_by_key: BTreeMap::new(),
    };
    let mut color_ids = IdRegistry::new();
    let mut spacing_ids = IdRegistry::new();
    let mut font_size_ids = IdRegistry::new();
    let mut colors_capped = false;
    let mut spacing_capped = false;
    let mut font_sizes_capped = false;

    for (col_key, collection) in &doc.collections {
        let Some(mode_key) = pick_mode_key(collection, active_mode) else {
            continue;
        };
        for (var_key, var_def) in &collection.variables {
            let Some(raw_value) = var_def
                .values_by_mode
                .get(&mode_key)
                .or_else(|| var_def.values_by_mode.values().next())
            else {
                continue;
            };
            let mut visited = HashSet::new();
            visited.insert((col_key.clone(), var_key.clone()));
            let Some(resolved) =
                resolve_variable_value(doc, raw_value, active_mode, &mut visited, warnings)
            else {
                continue;
            };

            let raw_name = if var_def.name.is_empty() {
                var_key.as_str()
            } else {
                var_def.name.as_str()
            };

            match resolved {
                VariableValue::Color(color) => {
                    if table.tokens.colors.len() >= MAX_TOKENS_PER_GROUP {
                        if !colors_capped {
                            warnings.push(format!(
                                "tokens.colors exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra color tokens dropped"
                            ));
                            colors_capped = true;
                        }
                        continue;
                    }
                    let Some(hex) = color_to_valid_hex(color) else {
                        continue;
                    };
                    let emitted_key = color_ids.allocate(raw_name);
                    table.tokens.colors.insert(emitted_key.clone(), hex);
                    table.color_by_key.insert(emitted_key.clone(), color);
                    record_color_aliases(
                        &mut table.color_ref_to_key,
                        col_key,
                        &collection.name,
                        var_key,
                        raw_name,
                        &emitted_key,
                    );
                }
                VariableValue::Float(v) => {
                    let val = f64::from(v);
                    if !val.is_finite() {
                        continue;
                    }
                    if is_font_size_token(raw_name, &collection.name) {
                        if val <= 0.0 || val > MAX_FONT_SIZE {
                            continue;
                        }
                        if table.tokens.font_sizes.len() >= MAX_TOKENS_PER_GROUP {
                            if !font_sizes_capped {
                                warnings.push(format!(
                                    "tokens.font_sizes exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra font_size tokens dropped"
                                ));
                                font_sizes_capped = true;
                            }
                            continue;
                        }
                        let emitted_key = font_size_ids.allocate(raw_name);
                        table
                            .tokens
                            .font_sizes
                            .insert(emitted_key, normalize_f64(val));
                    } else if (0.0..=MAX_COORD).contains(&val) {
                        if table.tokens.spacing.len() >= MAX_TOKENS_PER_GROUP {
                            if !spacing_capped {
                                warnings.push(format!(
                                    "tokens.spacing exceeds v1 limit {MAX_TOKENS_PER_GROUP}; extra spacing tokens dropped"
                                ));
                                spacing_capped = true;
                            }
                            continue;
                        }
                        let emitted_key = spacing_ids.allocate(raw_name);
                        table.tokens.spacing.insert(emitted_key, normalize_f64(val));
                    }
                }
                VariableValue::String(_)
                | VariableValue::Boolean(_)
                | VariableValue::Alias { .. } => {}
            }
        }
    }

    table
}

fn record_color_aliases(
    map: &mut BTreeMap<String, String>,
    col_key: &str,
    col_name: &str,
    var_key: &str,
    var_name: &str,
    emitted_key: &str,
) {
    let candidates = [
        var_name.to_owned(),
        var_key.to_owned(),
        sanitize_id_base(var_name),
        sanitize_id_base(var_key),
        format!("{col_key}.{var_name}"),
        format!("{col_key}.{var_key}"),
        format!("{col_name}.{var_name}"),
        format!("{col_key}/{var_name}"),
        format!("{col_name}/{var_name}"),
    ];
    for candidate in candidates {
        map.entry(candidate)
            .or_insert_with(|| emitted_key.to_owned());
    }
}

fn is_font_size_token(var_name: &str, collection_name: &str) -> bool {
    let v = var_name.to_ascii_lowercase();
    let c = collection_name.to_ascii_lowercase();
    v.contains("font-size")
        || v.contains("font_size")
        || v.contains("font.size")
        || v.contains("fontsize")
        || v.contains("text-size")
        || v.contains("text_size")
        || v.contains("text.size")
        || v.contains("type-size")
        || v.contains("type_size")
        || (v.contains("font") && v.contains("size"))
        || (c.contains("font") && v.contains("size"))
}

fn pick_mode_key(collection: &VariableCollection, active_mode: Option<&str>) -> Option<String> {
    if let Some(requested) = active_mode
        && let Some(key) = find_mode_key(collection, requested)
    {
        return Some(key);
    }
    if !collection.default_mode.is_empty()
        && let Some(key) = find_mode_key(collection, &collection.default_mode)
    {
        return Some(key);
    }
    for mode in &collection.modes {
        if let Some(key) = find_mode_key(collection, &mode.id) {
            return Some(key);
        }
        if let Some(key) = find_mode_key(collection, &mode.name) {
            return Some(key);
        }
    }
    collection
        .variables
        .values()
        .find_map(|var| var.values_by_mode.keys().next().cloned())
}

fn find_mode_key(collection: &VariableCollection, target: &str) -> Option<String> {
    for var in collection.variables.values() {
        if var.values_by_mode.contains_key(target) {
            return Some(target.to_owned());
        }
    }
    for mode in &collection.modes {
        if mode.id == target || mode.name == target {
            for var in collection.variables.values() {
                if var.values_by_mode.contains_key(&mode.id) {
                    return Some(mode.id.clone());
                }
                if var.values_by_mode.contains_key(&mode.name) {
                    return Some(mode.name.clone());
                }
            }
        }
    }
    None
}

fn resolve_variable_value<'a>(
    doc: &'a AkDesignDocument,
    mut current: &'a VariableValue,
    active_mode: Option<&str>,
    visited: &mut HashSet<(String, String)>,
    warnings: &mut Vec<String>,
) -> Option<VariableValue> {
    let mut depth = 0usize;
    let mut fade: Option<TokenAlpha> = None;
    loop {
        let VariableValue::Alias { collection, name } = current else {
            return match (fade, current) {
                (None, value) => Some(value.clone()),
                (Some(alpha), VariableValue::Color(color)) => {
                    Some(VariableValue::Color(alpha.apply(*color)))
                }
                (Some(_), _) => {
                    warnings.push("a faded variable alias leads to no color".to_owned());
                    None
                }
            };
        };
        let (base, alpha) = match split_ref(name) {
            Ok(parts) => parts,
            Err(error) => {
                warnings.push(error.to_string());
                return None;
            }
        };
        if let Some(alpha) = alpha {
            fade = Some(fade.map_or(alpha, |own| own.multiply(alpha)));
        }
        if depth >= MAX_ALIAS_DEPTH {
            warnings.push(format!(
                "variable alias `{}` exceeded max resolution depth {MAX_ALIAS_DEPTH}",
                shown_alias(collection, name)
            ));
            return None;
        }
        let (col_key, col) = doc
            .collections
            .get_key_value(collection)
            .or_else(|| doc.collections.iter().find(|(_, c)| c.name == *collection))?;
        let (var_key, var_def) = col
            .variables
            .get_key_value(base)
            .or_else(|| col.variables.iter().find(|(_, v)| v.name == base))?;
        if !visited.insert((col_key.clone(), var_key.clone())) {
            warnings.push(format!(
                "detected cyclic variable alias referencing `{}`",
                shown_alias(collection, name)
            ));
            return None;
        }
        let mode_key = pick_mode_key(col, active_mode)?;
        current = var_def
            .values_by_mode
            .get(&mode_key)
            .or_else(|| var_def.values_by_mode.values().next())?;
        depth += 1;
    }
}
