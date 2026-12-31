//! Tokens that can stand for a literal value, and which of them mean the same in every mode.

use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, ColorRgba, ResolvedView, VariableDef, VariableValue};
use crate::variables::resolve::{EveryMode, ModeCheck, ModeLists};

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

/// Why a matching token must not be bound; earlier variants take precedence in reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Unstable {
    Unchecked,
    /// Fixed as authored, but changed in value or modes by the active theme or `--set`.
    Overridden,
    /// Has another value in some mode.
    ByMode,
}

impl Unstable {
    /// Why `--fix` does not bind such a token.
    pub(crate) fn objection(self) -> &'static str {
        match self {
            Self::Unchecked => "it could not be checked: too many mode combinations",
            Self::Overridden => {
                "an active theme or `--set` override changes its value or its modes"
            }
            Self::ByMode => "it changes by mode, so binding it would change the design",
        }
    }
}

/// Whether a token always has the value it has now; `Fixed` is preferred over any `Unstable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stability {
    Fixed,
    Unstable(Unstable),
}

/// Tells for each token of a view how stable its value is, sharing mode lists across checks.
pub(crate) struct StabilityCheck<'a> {
    pub(super) declared: DeclaredTokens<'a>,
    modes: ModeLists<'a>,
    authored: ModeCheck<'a>,
    overridden: Option<ModeCheck<'a>>,
}

impl<'a> StabilityCheck<'a> {
    pub(crate) fn new(doc: &'a AkDesignDocument, resolved: &ResolvedView) -> Self {
        let declared = declared_tokens(doc);
        let overrides = resolved.tokens.overrides.iter();
        let overrides: BTreeMap<_, _> = overrides
            .filter_map(|(name, value)| {
                let (collection, key, _) = declared.get(name)?;
                Some((((*collection).to_owned(), (*key).to_owned()), value.clone()))
            })
            .collect();
        Self {
            modes: ModeLists::new(),
            authored: ModeCheck::new(doc, BTreeMap::new()),
            overridden: (!overrides.is_empty()).then(|| ModeCheck::new(doc, overrides)),
            declared,
        }
    }

    /// A token that no collection declares has no modes.
    pub(super) fn of(&mut self, name: &str, value: &VariableValue) -> Stability {
        let Some((collection, key, _)) = self.declared.get(name) else {
            return Stability::Fixed;
        };
        let authored = match self.authored.token(collection, key, &mut self.modes) {
            EveryMode::Same(authored) => authored,
            EveryMode::Varies => return Stability::Unstable(Unstable::ByMode),
            EveryMode::Unchecked => return Stability::Unstable(Unstable::Unchecked),
        };
        let shown = self.overridden.as_mut();
        match shown.map(|check| check.token(collection, key, &mut self.modes)) {
            None if authored == *value => Stability::Fixed,
            None => Stability::Unstable(Unstable::Overridden),
            Some(EveryMode::Same(shown)) if shown == *value && authored == *value => {
                Stability::Fixed
            }
            Some(EveryMode::Unchecked) => Stability::Unstable(Unstable::Unchecked),
            Some(_) => Stability::Unstable(Unstable::Overridden),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColorToken {
    pub(crate) name: String,
    color: ColorRgba,
    pub(crate) stability: Stability,
}

pub(crate) fn collect_color_tokens_with(
    check: &mut StabilityCheck<'_>,
    resolved: &ResolvedView,
) -> Vec<ColorToken> {
    let mut tokens = Vec::new();
    for (name, value) in &resolved.tokens.values {
        if let VariableValue::Color(color) = value {
            tokens.push(ColorToken {
                name: name.clone(),
                color: *color,
                stability: check.of(name, value),
            });
        }
    }
    tokens
}

/// The closest token within `tolerance`; one that is not fixed only where no other matches.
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
        let stability = a.stability.cmp(&b.stability);
        stability.then(delta_a.total_cmp(delta_b))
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
    let message = match token.stability {
        Stability::Fixed => format!("matching token `{token_name}`"),
        Stability::Unstable(Unstable::ByMode) => {
            format!("which token `{token_name}` has only in some modes")
        }
        Stability::Unstable(Unstable::Overridden | Unstable::Unchecked) => {
            format!("which token `{token_name}` has in this view")
        }
    };
    let hint = match token.stability {
        Stability::Fixed => format!("Bind {target} to color token `{token_name}`"),
        Stability::Unstable(Unstable::ByMode) => format!(
            "Token `{token_name}` changes by mode, so `--fix` leaves this color as it is; bind {target} by hand if it should follow the mode"
        ),
        Stability::Unstable(reason @ (Unstable::Overridden | Unstable::Unchecked)) => {
            kept_hint(token_name, reason)
        }
    };
    let comma = if token.stability == Stability::Fixed {
        ""
    } else {
        ","
    };
    (
        format!("Node `{name}` {place} uses hardcoded color {hex}{comma} {message}"),
        hint,
    )
}

/// Hint for a literal that equals a token which `--fix` must not bind.
pub(super) fn kept_hint(token: &str, reason: Unstable) -> String {
    let why = reason.objection();
    format!("`--fix` leaves this value as it is: it is the one of token `{token}`, but {why}")
}
