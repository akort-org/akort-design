use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ColorRgba, ResolvedTokens, ThemeOverlay, VariableDef, VariableType,
    VariableValue, normalize_f32,
};
use crate::variables::resolve::{
    MAX_ALIAS_HOPS, build_override_map, collection_mode_ids, lookup_effective_raw_value,
    normalize_token_key, resolve_alias_target, resolve_collection_modes_with_overlay,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenExportFormat {
    Json,
    Css,
    Tailwind,
    Dtcg,
    Gpui,
}

impl TokenExportFormat {
    pub fn parse(raw: &str) -> DesignResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "css" | "css-vars" | "css-variables" => Ok(Self::Css),
            "tailwind" | "tw" | "tailwind-v4" => Ok(Self::Tailwind),
            "dtcg" | "w3c" | "w3c-dtcg" => Ok(Self::Dtcg),
            "gpui" | "rust" => Ok(Self::Gpui),
            _ => Err(DesignError::InvalidParams(format!(
                "unsupported token export format `{raw}` (expected: json, css, tailwind, dtcg, gpui)"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Css => "css",
            Self::Tailwind => "tailwind",
            Self::Dtcg => "dtcg",
            Self::Gpui => "gpui",
        }
    }
}

impl fmt::Display for TokenExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn export_tokens(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    format: TokenExportFormat,
) -> DesignResult<String> {
    export_tokens_scoped(doc, resolved, None, None, format)
}

pub fn export_tokens_with_overlay(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    overlay: Option<&ThemeOverlay>,
    format: TokenExportFormat,
) -> DesignResult<String> {
    export_tokens_scoped(doc, resolved, overlay, None, format)
}

pub(crate) fn export_tokens_scoped(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    overlay: Option<&ThemeOverlay>,
    allowed_collections: Option<&BTreeSet<String>>,
    format: TokenExportFormat,
) -> DesignResult<String> {
    match format {
        TokenExportFormat::Json => export_json(doc, resolved, allowed_collections),
        TokenExportFormat::Css => export_css(doc, resolved, overlay, allowed_collections),
        TokenExportFormat::Tailwind => export_tailwind(doc, resolved),
        TokenExportFormat::Dtcg => export_dtcg(doc, resolved, allowed_collections),
        TokenExportFormat::Gpui => export_gpui(doc, resolved),
    }
}

struct TokenMeta<'a> {
    collection: String,
    name: String,
    def: Option<&'a VariableDef>,
}

fn split_token_meta<'a>(doc: &'a AkDesignDocument, full_key: &str) -> TokenMeta<'a> {
    let trimmed = full_key.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();

    let mut best: Option<(&str, &str, &VariableDef, usize)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            if let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
                && let Some(def) = col.variables.get(rest)
            {
                match best {
                    Some((_, _, _, prev_len)) if prev_len >= prefix.len() => {}
                    _ => best = Some((col_key.as_str(), rest, def, prefix.len())),
                }
            }
        }
    }
    if let Some((col, name, def, _)) = best {
        return TokenMeta {
            collection: col.to_owned(),
            name: name.to_owned(),
            def: Some(def),
        };
    }
    if let Some((col, name)) = stripped
        .split_once('.')
        .or_else(|| stripped.split_once('/'))
    {
        let def = doc.collections.get(col).and_then(|c| c.variables.get(name));
        return TokenMeta {
            collection: col.to_owned(),
            name: name.to_owned(),
            def,
        };
    }
    TokenMeta {
        collection: String::new(),
        name: stripped.to_owned(),
        def: None,
    }
}

fn base_token_slug(collection: &str, name: &str) -> String {
    if collection.is_empty() {
        to_kebab(name)
    } else {
        format!("{}-{}", to_kebab(collection), to_kebab(name))
    }
}

fn export_json(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    allowed_collections: Option<&BTreeSet<String>>,
) -> DesignResult<String> {
    let mut active_modes = Map::new();
    for (col, mode) in &resolved.active_modes {
        if allowed_collections.is_some_and(|cols| !cols.contains(col)) {
            continue;
        }
        active_modes.insert(col.clone(), Value::String(mode.clone()));
    }

    let mut collections = Map::new();
    for (col_key, col) in &doc.collections {
        if allowed_collections.is_some_and(|cols| !cols.contains(col_key)) {
            continue;
        }
        let mut entry = Map::new();
        entry.insert("name".to_owned(), Value::String(col.name.clone()));
        entry.insert(
            "default_mode".to_owned(),
            Value::String(col.default_mode.clone()),
        );
        let active_mode = resolved
            .active_modes
            .get(col_key)
            .cloned()
            .unwrap_or_else(|| col.default_mode.clone());
        entry.insert("active_mode".to_owned(), Value::String(active_mode));
        let modes = collection_mode_ids(col)
            .into_iter()
            .map(Value::String)
            .collect();
        entry.insert("modes".to_owned(), Value::Array(modes));
        collections.insert(col_key.clone(), Value::Object(entry));
    }

    let mut values = Map::new();
    for (key, val) in &resolved.values {
        values.insert(key.clone(), json_token_value(val)?);
    }

    let mut root = Map::new();
    root.insert("active_modes".to_owned(), Value::Object(active_modes));
    root.insert("collections".to_owned(), Value::Object(collections));
    root.insert("values".to_owned(), Value::Object(values));

    let mut json = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|err| DesignError::Internal(format!("failed to serialize tokens JSON: {err}")))?;
    json.push('\n');
    Ok(json)
}

struct CssExportCtx<'a> {
    doc: &'a AkDesignDocument,
    overrides: &'a BTreeMap<(String, String), VariableValue>,
    key_to_prop: &'a BTreeMap<String, String>,
}

impl CssExportCtx<'_> {
    fn expr_for_token(
        &self,
        active_modes: &BTreeMap<String, String>,
        resolved_values: &BTreeMap<String, VariableValue>,
        key: &str,
        resolved_val: &VariableValue,
    ) -> DesignResult<String> {
        let meta = split_token_meta(self.doc, key);
        if !meta.collection.is_empty()
            && let Some(VariableValue::Alias {
                mut collection,
                mut name,
            }) = lookup_effective_raw_value(
                self.doc,
                &meta.collection,
                &meta.name,
                active_modes,
                self.overrides,
            )
        {
            let mut visited: BTreeSet<(String, String)> = BTreeSet::new();
            visited.insert((meta.collection.clone(), meta.name.clone()));
            for _ in 0..MAX_ALIAS_HOPS {
                let Ok((target_col, target_name)) =
                    resolve_alias_target(self.doc, &collection, &name)
                else {
                    break;
                };
                let target_key = format!("{target_col}.{target_name}");
                if let Some(target_prop) = self.key_to_prop.get(&target_key) {
                    let target_matches = resolved_values.get(&target_key).is_some_and(|tv| {
                        let mut a = tv.clone();
                        let mut b = resolved_val.clone();
                        a.normalize();
                        b.normalize();
                        a == b
                            && (!matches!(b, VariableValue::Float(_))
                                || is_dimension_token(&meta.name)
                                    == is_dimension_token(&target_name))
                    });
                    if target_matches {
                        return Ok(format!("var({target_prop})"));
                    }
                    break;
                }
                if !visited.insert((target_col.clone(), target_name.clone())) {
                    break;
                }
                match lookup_effective_raw_value(
                    self.doc,
                    &target_col,
                    &target_name,
                    active_modes,
                    self.overrides,
                ) {
                    Some(VariableValue::Alias {
                        collection: next_col,
                        name: next_name,
                    }) => {
                        collection = next_col;
                        name = next_name;
                    }
                    _ => break,
                }
            }
        }
        format_css_value(&meta.name, resolved_val)
    }
}

fn infer_minimal_overlay(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
) -> DesignResult<Option<ThemeOverlay>> {
    let unoverlaid = resolve_collection_modes_with_overlay(doc, &resolved.active_modes, None)?;
    let empty_overrides = BTreeMap::new();

    let mut normalized_resolved: BTreeMap<String, VariableValue> = BTreeMap::new();
    let mut has_any_diff = false;
    for (key, val) in &resolved.values {
        let mut norm = val.clone();
        norm.normalize();
        if let Some(base_val) = unoverlaid.values.get(key)
            && base_val != &norm
        {
            has_any_diff = true;
        }
        normalized_resolved.insert(key.clone(), norm);
    }
    if !has_any_diff {
        return Ok(None);
    }

    let mut inferred: BTreeMap<String, VariableValue> = BTreeMap::new();
    for (key, norm_val) in &normalized_resolved {
        let Some(base_val) = unoverlaid.values.get(key) else {
            continue;
        };
        if base_val == norm_val {
            continue;
        }
        let meta = split_token_meta(doc, key);
        let raw = lookup_effective_raw_value(
            doc,
            &meta.collection,
            &meta.name,
            &resolved.active_modes,
            &empty_overrides,
        );
        if !matches!(raw, Some(VariableValue::Alias { .. })) {
            inferred.insert(key.clone(), norm_val.clone());
        }
    }

    let mut current = if inferred.is_empty() {
        unoverlaid
    } else {
        let partial = ThemeOverlay {
            active_modes: resolved.active_modes.clone(),
            token_overrides: inferred.clone(),
            theme_file: None,
        };
        resolve_collection_modes_with_overlay(doc, &resolved.active_modes, Some(&partial))?
    };

    for _ in 0..=MAX_ALIAS_HOPS {
        let mut differing: BTreeSet<String> = BTreeSet::new();
        for (key, norm_val) in &normalized_resolved {
            if inferred.contains_key(key) {
                continue;
            }
            if let Some(cur_val) = current.values.get(key)
                && cur_val != norm_val
            {
                differing.insert(key.clone());
            }
        }
        if differing.is_empty() {
            break;
        }

        let mut roots: Vec<String> = Vec::new();
        for key in &differing {
            let meta = split_token_meta(doc, key);
            let target_differs = match lookup_effective_raw_value(
                doc,
                &meta.collection,
                &meta.name,
                &resolved.active_modes,
                &empty_overrides,
            ) {
                Some(VariableValue::Alias { collection, name }) => {
                    resolve_alias_target(doc, &collection, &name)
                        .ok()
                        .is_some_and(|(tc, tn)| differing.contains(&format!("{tc}.{tn}")))
                }
                _ => false,
            };
            if !target_differs {
                roots.push(key.clone());
            }
        }
        if roots.is_empty() {
            roots.extend(differing);
        }

        for key in roots {
            if let Some(norm_val) = normalized_resolved.get(&key) {
                inferred.insert(key, norm_val.clone());
            }
        }

        let partial = ThemeOverlay {
            active_modes: resolved.active_modes.clone(),
            token_overrides: inferred.clone(),
            theme_file: None,
        };
        current =
            resolve_collection_modes_with_overlay(doc, &resolved.active_modes, Some(&partial))?;
    }

    if inferred.is_empty() {
        Ok(None)
    } else {
        Ok(Some(ThemeOverlay {
            active_modes: resolved.active_modes.clone(),
            token_overrides: inferred,
            theme_file: None,
        }))
    }
}

fn export_css(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    overlay: Option<&ThemeOverlay>,
    allowed_collections: Option<&BTreeSet<String>>,
) -> DesignResult<String> {
    let mut key_to_prop: BTreeMap<String, String> = BTreeMap::new();
    let mut prop_to_key: BTreeMap<String, String> = BTreeMap::new();

    for key in resolved.values.keys() {
        let meta = split_token_meta(doc, key);
        let prop = format!("--{}", base_token_slug(&meta.collection, &meta.name));
        if let Some(existing_key) = prop_to_key.get(&prop) {
            return Err(DesignError::Validation(format!(
                "CSS custom property collision on `{prop}` between `{existing_key}` and `{key}`"
            )));
        }
        prop_to_key.insert(prop.clone(), key.clone());
        key_to_prop.insert(key.clone(), prop);
    }

    let has_multi_mode = doc.collections.iter().any(|(col_key, c)| {
        allowed_collections.is_none_or(|cols| cols.contains(col_key))
            && collection_mode_ids(c).len() > 1
    });
    let has_aliases = doc.collections.values().any(|col| {
        col.variables.values().any(|var| {
            var.values_by_mode
                .values()
                .any(|v| matches!(v, VariableValue::Alias { .. }))
        })
    });

    // Reconstruct minimal root-cause overrides when caller passed a resolved snapshot without an explicit overlay.
    let effective_overlay: Option<ThemeOverlay> = match overlay {
        Some(ov) => Some(ov.clone()),
        None if has_multi_mode || has_aliases => infer_minimal_overlay(doc, resolved)?,
        None => None,
    };
    let effective_overrides = match effective_overlay.as_ref() {
        Some(ov) => build_override_map(doc, ov)?,
        None => BTreeMap::new(),
    };
    let css_ctx = CssExportCtx {
        doc,
        overrides: &effective_overrides,
        key_to_prop: &key_to_prop,
    };

    let mut root_props: BTreeMap<String, String> = BTreeMap::new();
    for (key, val) in &resolved.values {
        let prop = &key_to_prop[key];
        let css_val = css_ctx.expr_for_token(&resolved.active_modes, &resolved.values, key, val)?;
        root_props.insert(prop.clone(), css_val);
    }

    let mut out = String::new();
    out.push_str(":root {\n");
    for (prop, val) in &root_props {
        let _ = writeln!(out, "  {prop}: {val};");
    }
    out.push_str("}\n");

    if has_multi_mode {
        for (col_key, col) in &doc.collections {
            if allowed_collections.is_some_and(|cols| !cols.contains(col_key)) {
                continue;
            }
            let modes = collection_mode_ids(col);
            if modes.len() <= 1 {
                continue;
            }
            let active_mode = resolved
                .active_modes
                .get(col_key)
                .map(String::as_str)
                .unwrap_or(col.default_mode.as_str());
            for mode in modes {
                if mode == active_mode {
                    continue;
                }
                let mut alt_modes = resolved.active_modes.clone();
                alt_modes.insert(col_key.clone(), mode.clone());
                let alt_resolved = resolve_collection_modes_with_overlay(
                    doc,
                    &alt_modes,
                    effective_overlay.as_ref(),
                )?;
                let mut overrides: BTreeMap<String, String> = BTreeMap::new();
                for (key, alt_val) in &alt_resolved.values {
                    let Some(prop) = key_to_prop.get(key) else {
                        continue;
                    };
                    let alt_expr =
                        css_ctx.expr_for_token(&alt_modes, &alt_resolved.values, key, alt_val)?;
                    if root_props.get(prop).map(String::as_str) == Some(alt_expr.as_str()) {
                        continue;
                    }
                    overrides.insert(prop.clone(), alt_expr);
                }
                if !overrides.is_empty() {
                    let col_attr = to_kebab(col_key);
                    let mode_attr = escape_css_attr(&mode);
                    let _ = writeln!(out, "\n[data-mode-{col_attr}=\"{mode_attr}\"] {{");
                    for (prop, val) in overrides {
                        let _ = writeln!(out, "  {prop}: {val};");
                    }
                    out.push_str("}\n");
                }
            }
        }
    }

    Ok(out)
}

fn export_tailwind(doc: &AkDesignDocument, resolved: &ResolvedTokens) -> DesignResult<String> {
    let mut entries: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (key, val) in &resolved.values {
        let meta = split_token_meta(doc, key);
        let (prop, css_val) = format_tailwind_entry(&meta.collection, &meta.name, val)?;
        if let Some((existing_key, _)) = entries.get(&prop) {
            return Err(DesignError::Validation(format!(
                "Tailwind theme token collision on `{prop}` between `{existing_key}` and `{key}`"
            )));
        }
        entries.insert(prop, (key.clone(), css_val));
    }

    let mut out = String::new();
    out.push_str("@theme {\n");
    for (prop, (_, val)) in entries {
        let _ = writeln!(out, "  {prop}: {val};");
    }
    out.push_str("}\n");
    Ok(out)
}

fn export_dtcg(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    allowed_collections: Option<&BTreeSet<String>>,
) -> DesignResult<String> {
    let mut root = Map::new();

    let mut active_modes = Map::new();
    for (col, mode) in &resolved.active_modes {
        if allowed_collections.is_some_and(|cols| !cols.contains(col)) {
            continue;
        }
        active_modes.insert(col.clone(), Value::String(mode.clone()));
    }
    if !active_modes.is_empty() {
        let mut ext_vendor = Map::new();
        ext_vendor.insert("activeModes".to_owned(), Value::Object(active_modes));
        let mut extensions = Map::new();
        extensions.insert("com.akort.design".to_owned(), Value::Object(ext_vendor));
        root.insert("$extensions".to_owned(), Value::Object(extensions));
    }

    for (key, val) in &resolved.values {
        let meta = split_token_meta(doc, key);
        let mut segments = Vec::new();
        segments.extend(split_path_segments(&meta.collection));
        segments.extend(split_path_segments(&meta.name));
        if segments.is_empty() {
            return Err(DesignError::Validation(format!(
                "cannot export empty token path `{key}` to DTCG"
            )));
        }

        let token_obj = dtcg_token_object(&meta, val)?;
        insert_dtcg_node(&mut root, &segments, Value::Object(token_obj), key)?;
    }

    let mut json = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|err| DesignError::Internal(format!("failed to serialize DTCG JSON: {err}")))?;
    json.push('\n');
    Ok(json)
}

fn export_gpui(doc: &AkDesignDocument, resolved: &ResolvedTokens) -> DesignResult<String> {
    let mut consts: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (key, val) in &resolved.values {
        let meta = split_token_meta(doc, key);
        let ident = to_screaming_snake_ident(&meta.collection, &meta.name);
        if let Some((existing_key, _)) = consts.get(&ident) {
            return Err(DesignError::Validation(format!(
                "GPUI constant collision on `{ident}` between `{existing_key}` and `{key}`"
            )));
        }
        let line = format_gpui_const(&ident, meta.def.map(|d| d.var_type), val)?;
        consts.insert(ident, (key.clone(), line));
    }

    let mut out = String::new();
    out.push_str("// Generated by akort-design. Do not edit by hand.\n");
    for (_, (_, line)) in consts {
        let _ = writeln!(out, "{line}");
    }
    Ok(out)
}

fn json_token_value(val: &VariableValue) -> DesignResult<Value> {
    match val {
        VariableValue::Color(c) => Ok(Value::String(c.to_hex_string())),
        VariableValue::Float(v) => json_number(f64::from(normalize_f32(*v))),
        VariableValue::String(s) => Ok(Value::String(s.clone())),
        VariableValue::Boolean(b) => Ok(Value::Bool(*b)),
        VariableValue::Alias { collection, name } => {
            Ok(Value::String(format!("{{{collection}.{name}}}")))
        }
    }
}

fn is_duration_token(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    contains_any(&lower, &["duration", "delay"])
}

fn is_font_family_token(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    contains_any(&lower, &["font", "family", "typeface"])
}

fn dtcg_extension_metadata(raw_type: &str, value: Value) -> Value {
    let mut vendor = Map::new();
    vendor.insert("rawType".to_owned(), Value::String(raw_type.to_owned()));
    vendor.insert("value".to_owned(), value);
    let mut extensions = Map::new();
    extensions.insert("com.akort.design".to_owned(), Value::Object(vendor));
    Value::Object(extensions)
}

fn dtcg_token_object(
    meta: &TokenMeta<'_>,
    val: &VariableValue,
) -> DesignResult<Map<String, Value>> {
    let mut obj = Map::new();
    match val {
        VariableValue::Color(c) => {
            obj.insert("$type".to_owned(), Value::String("color".to_owned()));
            obj.insert("$value".to_owned(), dtcg_color_value(*c)?);
        }
        VariableValue::Float(v) => {
            let num = json_number(f64::from(normalize_f32(*v)))?;
            if is_duration_token(&meta.name) {
                obj.insert("$type".to_owned(), Value::String("duration".to_owned()));
                let mut dur = Map::new();
                dur.insert("value".to_owned(), num);
                dur.insert("unit".to_owned(), Value::String("ms".to_owned()));
                obj.insert("$value".to_owned(), Value::Object(dur));
            } else if is_dimension_token(&meta.name) {
                obj.insert("$type".to_owned(), Value::String("dimension".to_owned()));
                let mut dim = Map::new();
                dim.insert("value".to_owned(), num);
                dim.insert("unit".to_owned(), Value::String("px".to_owned()));
                obj.insert("$value".to_owned(), Value::Object(dim));
            } else {
                obj.insert("$type".to_owned(), Value::String("number".to_owned()));
                obj.insert("$value".to_owned(), num);
            }
        }
        VariableValue::String(s) => {
            if is_font_family_token(&meta.name) {
                obj.insert("$type".to_owned(), Value::String("fontFamily".to_owned()));
                obj.insert("$value".to_owned(), Value::String(s.clone()));
            } else {
                obj.insert(
                    "$extensions".to_owned(),
                    dtcg_extension_metadata("string", Value::String(s.clone())),
                );
            }
        }
        VariableValue::Boolean(b) => {
            obj.insert(
                "$extensions".to_owned(),
                dtcg_extension_metadata("boolean", Value::Bool(*b)),
            );
        }
        VariableValue::Alias { collection, name } => {
            let alias_val = Value::String(format!("{{{collection}.{name}}}"));
            match meta.def.map(|d| d.var_type) {
                Some(VariableType::Color) => {
                    obj.insert("$type".to_owned(), Value::String("color".to_owned()));
                    obj.insert("$value".to_owned(), alias_val);
                }
                Some(VariableType::Float) if is_duration_token(&meta.name) => {
                    obj.insert("$type".to_owned(), Value::String("duration".to_owned()));
                    obj.insert("$value".to_owned(), alias_val);
                }
                Some(VariableType::Float) if is_dimension_token(&meta.name) => {
                    obj.insert("$type".to_owned(), Value::String("dimension".to_owned()));
                    obj.insert("$value".to_owned(), alias_val);
                }
                Some(VariableType::Float) => {
                    obj.insert("$type".to_owned(), Value::String("number".to_owned()));
                    obj.insert("$value".to_owned(), alias_val);
                }
                Some(VariableType::String) if is_font_family_token(&meta.name) => {
                    obj.insert("$type".to_owned(), Value::String("fontFamily".to_owned()));
                    obj.insert("$value".to_owned(), alias_val);
                }
                Some(VariableType::String) => {
                    obj.insert(
                        "$extensions".to_owned(),
                        dtcg_extension_metadata("string", alias_val),
                    );
                }
                Some(VariableType::Boolean) => {
                    obj.insert(
                        "$extensions".to_owned(),
                        dtcg_extension_metadata("boolean", alias_val),
                    );
                }
                None => {
                    obj.insert("$value".to_owned(), alias_val);
                }
            }
        }
    }
    if let Some(desc) = meta.def.and_then(|d| d.description.as_deref())
        && !desc.is_empty()
    {
        obj.insert("$description".to_owned(), Value::String(desc.to_owned()));
    }
    Ok(obj)
}

fn dtcg_color_value(c: ColorRgba) -> DesignResult<Value> {
    let r = round_channel(c.r);
    let g = round_channel(c.g);
    let b = round_channel(c.b);
    let a = round_channel(c.a);
    let hex6 = format!(
        "#{:02x}{:02x}{:02x}",
        channel_to_u8(c.r),
        channel_to_u8(c.g),
        channel_to_u8(c.b)
    );
    let mut color = Map::new();
    color.insert("colorSpace".to_owned(), Value::String("srgb".to_owned()));
    color.insert(
        "components".to_owned(),
        Value::Array(vec![json_number(r)?, json_number(g)?, json_number(b)?]),
    );
    if a < 1.0 {
        color.insert("alpha".to_owned(), json_number(a)?);
    }
    color.insert("hex".to_owned(), Value::String(hex6));
    Ok(Value::Object(color))
}

fn insert_dtcg_node(
    root: &mut Map<String, Value>,
    segments: &[String],
    leaf: Value,
    full_key: &str,
) -> DesignResult<()> {
    let mut current = root;
    for seg in &segments[..segments.len() - 1] {
        let entry = current
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(map) = entry.as_object_mut() else {
            return Err(DesignError::Validation(format!(
                "DTCG group conflict at segment `{seg}` while exporting `{full_key}`"
            )));
        };
        if map.contains_key("$value") {
            return Err(DesignError::Validation(format!(
                "DTCG token/group conflict at segment `{seg}` while exporting `{full_key}`"
            )));
        }
        current = map;
    }
    let last = &segments[segments.len() - 1];
    if current.contains_key(last) {
        return Err(DesignError::Validation(format!(
            "DTCG duplicate token or group collision at `{last}` while exporting `{full_key}`"
        )));
    }
    current.insert(last.clone(), leaf);
    Ok(())
}

fn format_css_value(name: &str, val: &VariableValue) -> DesignResult<String> {
    match val {
        VariableValue::Color(c) => Ok(c.to_hex_string()),
        VariableValue::Float(v) => {
            let formatted = format_float(*v)?;
            if is_dimension_token(name) {
                Ok(format!("{formatted}px"))
            } else {
                Ok(formatted)
            }
        }
        VariableValue::String(s) => Ok(quote_css_string(s)),
        VariableValue::Boolean(b) => Ok(b.to_string()),
        VariableValue::Alias { collection, name } => {
            Ok(format!("var(--{})", base_token_slug(collection, name)))
        }
    }
}

fn tailwind_var_name_for_type(collection: &str, name: &str, var_type: VariableType) -> String {
    let base_slug = base_token_slug(collection, name);
    let lower = name.to_ascii_lowercase();
    match var_type {
        VariableType::Color => {
            let slug = strip_leading_prefix(&base_slug, &["color-", "colors-"]);
            format!("--color-{slug}")
        }
        VariableType::Float => {
            if contains_any(&lower, &["radius", "rounded", "corner"]) {
                let slug = strip_leading_prefix(&base_slug, &["radius-", "radii-"]);
                format!("--radius-{slug}")
            } else if contains_any(&lower, &["space", "spacing", "gap", "pad", "margin"]) {
                let slug = strip_leading_prefix(&base_slug, &["spacing-", "space-"]);
                format!("--spacing-{slug}")
            } else if contains_any(
                &lower,
                &[
                    "font-size",
                    "font_size",
                    "font.size",
                    "text-size",
                    "text_size",
                    "text.size",
                ],
            ) {
                let slug = strip_leading_prefix(&base_slug, &["font-size-", "text-size-"]);
                format!("--text-{slug}")
            } else if contains_any(&lower, &["weight"]) {
                format!("--font-weight-{base_slug}")
            } else if contains_any(&lower, &["tracking", "letter-spacing", "letter_spacing"]) {
                format!("--tracking-{base_slug}")
            } else if contains_any(&lower, &["leading", "line-height", "line_height"]) {
                format!("--leading-{base_slug}")
            } else if contains_any(&lower, &["blur"]) {
                format!("--blur-{base_slug}")
            } else if is_dimension_token(name) {
                format!("--spacing-{base_slug}")
            } else {
                format!("--{base_slug}")
            }
        }
        VariableType::String => {
            if is_font_family_token(name) {
                format!("--font-{base_slug}")
            } else {
                format!("--{base_slug}")
            }
        }
        VariableType::Boolean => format!("--{base_slug}"),
    }
}

fn tailwind_var_name_for_value(collection: &str, name: &str, val: &VariableValue) -> String {
    match val {
        VariableValue::Color(_) => {
            tailwind_var_name_for_type(collection, name, VariableType::Color)
        }
        VariableValue::Float(_) => {
            tailwind_var_name_for_type(collection, name, VariableType::Float)
        }
        VariableValue::String(_) => {
            tailwind_var_name_for_type(collection, name, VariableType::String)
        }
        VariableValue::Boolean(_) => {
            tailwind_var_name_for_type(collection, name, VariableType::Boolean)
        }
        VariableValue::Alias { .. } => format!("--{}", base_token_slug(collection, name)),
    }
}

/// Compute the exact Tailwind v4 `@theme` CSS custom property name (with leading `--`)
/// matching `export_tokens(doc, resolved, TokenExportFormat::Tailwind)`.
pub fn tailwind_css_var_name(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    token_ref: &str,
) -> String {
    let normalized = normalize_token_key(token_ref);
    let with_dollar = format!("${normalized}");
    let found = resolved
        .values
        .get_key_value(token_ref)
        .or_else(|| resolved.values.get_key_value(&normalized))
        .or_else(|| resolved.values.get_key_value(&with_dollar));

    let lookup_key = found
        .map(|(k, _)| k.as_str())
        .unwrap_or(normalized.as_str());
    let meta = split_token_meta(doc, lookup_key);

    if let Some((_, val)) = found {
        tailwind_var_name_for_value(&meta.collection, &meta.name, val)
    } else if let Some(def) = meta.def {
        tailwind_var_name_for_type(&meta.collection, &meta.name, def.var_type)
    } else {
        format!("--{}", base_token_slug(&meta.collection, &meta.name))
    }
}

fn format_tailwind_entry(
    collection: &str,
    name: &str,
    val: &VariableValue,
) -> DesignResult<(String, String)> {
    let prop = tailwind_var_name_for_value(collection, name, val);
    let lower = name.to_ascii_lowercase();
    let css_val = match val {
        VariableValue::Color(c) => c.to_hex_string(),
        VariableValue::Float(v) => {
            let num = format_float(*v)?;
            if contains_any(
                &lower,
                &[
                    "radius",
                    "rounded",
                    "corner",
                    "space",
                    "spacing",
                    "gap",
                    "pad",
                    "margin",
                    "font-size",
                    "font_size",
                    "font.size",
                    "text-size",
                    "text_size",
                    "text.size",
                    "tracking",
                    "letter-spacing",
                    "letter_spacing",
                    "blur",
                ],
            ) || (is_dimension_token(name)
                && !contains_any(&lower, &["weight", "leading", "line-height", "line_height"]))
            {
                format!("{num}px")
            } else {
                num
            }
        }
        VariableValue::String(s) => {
            if is_font_family_token(name) {
                s.clone()
            } else {
                quote_css_string(s)
            }
        }
        VariableValue::Boolean(b) => b.to_string(),
        VariableValue::Alias {
            collection: target_col,
            name: target_name,
        } => format!("var(--{})", base_token_slug(target_col, target_name)),
    };
    Ok((prop, css_val))
}

fn format_gpui_const(
    ident: &str,
    declared_type: Option<VariableType>,
    val: &VariableValue,
) -> DesignResult<String> {
    match val {
        VariableValue::Color(c) => {
            let r = channel_to_u8(c.r);
            let g = channel_to_u8(c.g);
            let b = channel_to_u8(c.b);
            let a = channel_to_u8(c.a);
            Ok(format!(
                "pub const {ident}: u32 = 0x{r:02X}{g:02X}{b:02X}{a:02X};"
            ))
        }
        VariableValue::Float(v) => {
            let formatted = format_float(*v)?;
            let lit =
                if formatted.contains('.') || formatted.contains('e') || formatted.contains('E') {
                    formatted
                } else {
                    format!("{formatted}.0")
                };
            Ok(format!("pub const {ident}: f32 = {lit};"))
        }
        VariableValue::String(s) => Ok(format!("pub const {ident}: &str = {s:?};")),
        VariableValue::Boolean(b) => Ok(format!("pub const {ident}: bool = {b};")),
        VariableValue::Alias { collection, name } => {
            let target = to_screaming_snake_ident(collection, name);
            let ty = match declared_type {
                Some(VariableType::Color) => "u32",
                Some(VariableType::Float) => "f32",
                Some(VariableType::String) => "&str",
                Some(VariableType::Boolean) => "bool",
                None => "u32",
            };
            Ok(format!("pub const {ident}: {ty} = {target};"))
        }
    }
}

fn is_dimension_token(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if contains_any(
        &lower,
        &[
            "opacity",
            "alpha",
            "weight",
            "scale",
            "ratio",
            "z-index",
            "z_index",
            "flex",
            "grow",
            "shrink",
            "line-height",
            "line_height",
            "leading",
            "count",
        ],
    ) {
        return false;
    }
    contains_any(
        &lower,
        &[
            "space",
            "spacing",
            "size",
            "radius",
            "rounded",
            "corner",
            "gap",
            "pad",
            "margin",
            "width",
            "height",
            "border",
            "stroke",
            "offset",
            "blur",
            "spread",
            "tracking",
            "letter-spacing",
            "letter_spacing",
        ],
    )
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn strip_leading_prefix<'a>(slug: &'a str, prefixes: &[&str]) -> &'a str {
    for prefix in prefixes {
        if let Some(rest) = slug.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    slug
}

fn split_path_segments(raw: &str) -> Vec<String> {
    raw.split(['.', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn to_kebab(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "token".to_owned()
    } else {
        out
    }
}

fn to_screaming_snake_ident(collection: &str, name: &str) -> String {
    let combined = format!("{collection}_{name}");
    let mut out = String::with_capacity(combined.len());
    let mut prev_underscore = true;
    for ch in combined.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() || out == "SELF" {
        format!("TOKEN_{out}")
    } else {
        out
    }
}

fn quote_css_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn escape_css_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

fn format_float(v: f32) -> DesignResult<String> {
    let v = normalize_f32(v);
    if !v.is_finite() {
        return Err(DesignError::Validation(
            "cannot export non-finite float token value".to_owned(),
        ));
    }
    if v.fract() == 0.0 && v.abs() < 1e7 {
        Ok((v as i64).to_string())
    } else {
        Ok(format!("{v}"))
    }
}

fn json_number(v: f64) -> DesignResult<Value> {
    let clean = if v == 0.0 { 0.0 } else { v };
    let num = Number::from_f64(clean).ok_or_else(|| {
        DesignError::Validation(format!("cannot encode non-finite number `{v}` as JSON"))
    })?;
    Ok(Value::Number(num))
}

fn channel_to_u8(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn round_channel(c: f32) -> f64 {
    let clamped = f64::from(normalize_f32(c.clamp(0.0, 1.0)));
    let rounded = (clamped * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}
