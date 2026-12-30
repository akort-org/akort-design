mod css_gpui;
mod json_dtcg;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ResolvedTokens, ThemeOverlay, VariableDef, VariableType, VariableValue,
    normalize_f32, split_ref,
};
use crate::variables::resolve::normalize_token_key;
use crate::vcs::token_refs::{ref_base, shown_alias};

use self::css_gpui::{export_css, export_tailwind};
use self::json_dtcg::{export_dtcg, export_json};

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

pub(super) struct TokenMeta<'a> {
    pub(super) collection: String,
    pub(super) name: String,
    pub(super) def: Option<&'a VariableDef>,
}

pub(super) fn split_token_meta<'a>(doc: &'a AkDesignDocument, full_key: &str) -> TokenMeta<'a> {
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

pub(super) fn base_token_slug(collection: &str, name: &str) -> String {
    if collection.is_empty() {
        to_kebab(name)
    } else {
        format!("{}-{}", to_kebab(collection), to_kebab(name))
    }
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
            reject_faded_alias(collection, name)?;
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

/// A resolved token table holds colours; an alias left in it can name another token but not fade it.
fn reject_faded_alias(collection: &str, name: &str) -> DesignResult<()> {
    if matches!(split_ref(name), Ok((_, None))) {
        return Ok(());
    }
    Err(DesignError::Validation(format!(
        "cannot export the unresolved alias `{}`; resolve the tokens first",
        shown_alias(collection, name)
    )))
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

pub(super) fn tailwind_var_name_for_value(
    collection: &str,
    name: &str,
    val: &VariableValue,
) -> String {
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

/// Compute the Tailwind v4 `@theme` CSS custom property name matching `TokenExportFormat::Tailwind`; the alpha of a faded reference is no part of it.
pub fn tailwind_css_var_name(
    doc: &AkDesignDocument,
    resolved: &ResolvedTokens,
    token_ref: &str,
) -> String {
    let token_ref = ref_base(token_ref);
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

pub(super) fn is_duration_token(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    contains_any(&lower, &["duration", "delay"])
}

pub(super) fn is_font_family_token(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    contains_any(&lower, &["font", "family", "typeface"])
}

pub(super) fn is_dimension_token(name: &str) -> bool {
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

pub(super) fn contains_any(haystack: &str, needles: &[&str]) -> bool {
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

pub(super) fn to_kebab(raw: &str) -> String {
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

pub(super) fn format_float(v: f32) -> DesignResult<String> {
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

pub(super) fn channel_to_u8(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(super) fn round_channel(c: f32) -> f64 {
    let clamped = f64::from(normalize_f32(c.clamp(0.0, 1.0)));
    let rounded = (clamped * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

#[cfg(test)]
mod alpha_tests;
