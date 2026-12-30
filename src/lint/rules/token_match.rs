//! Tokens that can stand for a literal value, and which of them mean the same in every mode.

use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, ColorRgba, ResolvedView, VariableDef, VariableValue};
use crate::variables::resolve::value_in_every_mode;

/// Collection key, variable key and definition of each token, by `collection.name`.
pub(crate) type DeclaredTokens<'a> = BTreeMap<String, (&'a str, &'a str, &'a VariableDef)>;

pub(crate) fn declared_tokens(doc: &AkDesignDocument) -> DeclaredTokens<'_> {
    let collections = doc.collections.iter();
    collections
        .flat_map(|(col_key, col)| {
            let vars = col.variables.iter();
            vars.map(move |(key, var)| {
                (
                    format!("{col_key}.{key}"),
                    (col_key.as_str(), key.as_str(), var),
                )
            })
        })
        .collect()
}

/// Whether the authored token `name` is not `value` in every mode; one that no collection declares has no modes.
pub(super) fn changes_by_mode(
    doc: &AkDesignDocument,
    declared: &DeclaredTokens<'_>,
    name: &str,
    value: &VariableValue,
) -> bool {
    declared.get(name).is_some_and(|(collection, key, _)| {
        value_in_every_mode(doc, collection, key).as_ref() != Some(value)
    })
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColorToken {
    pub(crate) name: String,
    color: ColorRgba,
    /// Binding it would change the drawn colour in some mode.
    pub(crate) changes_by_mode: bool,
}

pub(crate) fn collect_color_tokens(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
) -> Vec<ColorToken> {
    let declared = declared_tokens(doc);
    let mut tokens = Vec::new();
    for (name, value) in &resolved.tokens.values {
        if let VariableValue::Color(color) = value {
            tokens.push(ColorToken {
                name: name.clone(),
                color: *color,
                changes_by_mode: changes_by_mode(doc, &declared, name, value),
            });
        }
    }
    tokens
}

/// The closest token within `tolerance`; one that changes by mode only where no other matches.
pub(crate) fn find_matching_color_token(
    color: ColorRgba,
    tokens: &[ColorToken],
    tolerance: f32,
) -> Option<&ColorToken> {
    let delta = |token: &ColorToken| {
        let own = token.color;
        let of_rgb = (color.r - own.r).abs().max((color.g - own.g).abs());
        of_rgb
            .max((color.b - own.b).abs())
            .max((color.a - own.a).abs())
    };
    let near = tokens.iter().map(|token| (token, delta(token)));
    let near = near.filter(|(_, delta)| *delta <= tolerance);
    let best = near.min_by(|(a, delta_a), (b, delta_b)| {
        let by_mode = a.changes_by_mode.cmp(&b.changes_by_mode);
        by_mode.then(delta_a.total_cmp(delta_b))
    });
    best.map(|(token, _)| token)
}

/// Message and hint for `color`, written at `place` of the node `name`; `target` is what a binding goes on.
pub(super) fn hardcoded_color_text(
    name: &str,
    place: &str,
    target: &str,
    color: ColorRgba,
    token: &ColorToken,
) -> (String, String) {
    let hex = color.to_hex_string();
    let token_name = &token.name;
    if token.changes_by_mode {
        return (
            format!(
                "Node `{name}` {place} uses hardcoded color {hex}, which token `{token_name}` has only in some modes"
            ),
            format!(
                "Token `{token_name}` changes by mode, so `--fix` leaves this color as it is; bind {target} by hand if it should follow the mode"
            ),
        );
    }
    (
        format!("Node `{name}` {place} uses hardcoded color {hex} matching token `{token_name}`"),
        format!("Bind {target} to color token `{token_name}`"),
    )
}
