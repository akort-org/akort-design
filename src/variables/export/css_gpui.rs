use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ResolvedTokens, ThemeOverlay, TokenAlpha, VariableValue, split_ref,
};
use crate::variables::resolve::{
    MAX_ALIAS_HOPS, build_override_map, collection_mode_ids, lookup_effective_raw_value,
    resolve_alias_target, resolve_collection_modes_with_overlay,
};
use crate::vcs::token_refs::ref_base;

use super::{
    base_token_slug, contains_any, format_float, is_dimension_token, is_font_family_token,
    reject_faded_alias, split_token_meta, tailwind_var_name_for_value, to_kebab,
};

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
            let mut fade: Option<TokenAlpha> = None;
            for _ in 0..MAX_ALIAS_HOPS {
                let (base, alpha) = split_ref(&name)?;
                if let Some(alpha) = alpha {
                    fade = Some(fade.map_or(alpha, |own| own.multiply(alpha)));
                }
                let Ok((target_col, target_name)) =
                    resolve_alias_target(self.doc, &collection, base)
                else {
                    break;
                };
                let target_key = format!("{target_col}.{target_name}");
                if let Some(target_prop) = self.key_to_prop.get(&target_key) {
                    let target_matches = resolved_values.get(&target_key).is_some_and(|tv| {
                        let mut a = match (fade, tv) {
                            (Some(alpha), VariableValue::Color(color)) => {
                                VariableValue::Color(alpha.apply(*color))
                            }
                            _ => tv.clone(),
                        };
                        let mut b = resolved_val.clone();
                        a.normalize();
                        b.normalize();
                        a == b
                            && (!matches!(b, VariableValue::Float(_))
                                || is_dimension_token(&meta.name)
                                    == is_dimension_token(&target_name))
                    });
                    if target_matches {
                        return Ok(match fade {
                            Some(alpha) => format!(
                                "color-mix(in srgb, var({target_prop}) {alpha}, transparent)"
                            ),
                            None => format!("var({target_prop})"),
                        });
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
                    resolve_alias_target(doc, &collection, ref_base(&name))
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

pub(super) fn export_css(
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

pub(super) fn export_tailwind(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
) -> DesignResult<String> {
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
            reject_faded_alias(collection, name)?;
            Ok(format!("var(--{})", base_token_slug(collection, name)))
        }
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
        } => {
            reject_faded_alias(target_col, target_name)?;
            format!("var(--{})", base_token_slug(target_col, target_name))
        }
    };
    Ok((prop, css_val))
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
