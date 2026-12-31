//! Tokens that can stand for a literal value, and which of them mean the same in every mode.

use std::collections::BTreeMap;

use crate::ir::binding::BindingField;
use crate::ir::{
    AkDesignDocument, ColorRgba, NodeId, NodeKind, NodeRecord, ResolvedView, SharedStyle,
    SharedStyleKind, TextData, TextPaintSource, TextStyle, VariableDef, VariableValue,
    has_visible_stroke, text_paint_source,
};
use crate::scene::tree::is_stroke_style_key;
use crate::variables::resolve::{EveryMode, ModeCheck, ModeLists, token_color, token_target};

use super::has_binding;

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

/// Shared text style matched to a text node, plus why `--fix` must skip it when binding would alter paint.
pub(crate) struct TextStyleMatch<'a> {
    pub(crate) key: &'a str,
    pub(crate) shared: &'a SharedStyle,
    pub(crate) skip_reason: Option<String>,
}

fn text_style_matches_typography(style: &TextStyle, candidate: &TextStyle) -> bool {
    style
        .font
        .family
        .eq_ignore_ascii_case(&candidate.font.family)
        && style.font.weight == candidate.font.weight
        && style.font.italic == candidate.font.italic
        && style.font_axes == candidate.font_axes
        && (style.font_size - candidate.font_size).abs() < 1e-2
        && style.line_height == candidate.line_height
        && style.letter_spacing == candidate.letter_spacing
        && style.text_case == candidate.text_case
        && style.decoration == candidate.decoration
        && style.decoration_look == candidate.decoration_look
        && style.leading_trim == candidate.leading_trim
        && (candidate.opentype_features.is_empty()
            || style.opentype_features == candidate.opentype_features)
}

fn is_opaque_black(color: ColorRgba) -> bool {
    const EPS: f32 = 1e-3;
    color.r.abs() <= EPS
        && color.g.abs() <= EPS
        && color.b.abs() <= EPS
        && (color.a - 1.0).abs() <= EPS
}

/// Whether `node` already binds a text style in any slot (`text`, `text_style`, `textStyle`, `style`, etc.).
pub(crate) fn has_text_style_ref(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    if ["text", "text_style", "textStyle"]
        .iter()
        .any(|slot| node.style_refs.contains_key(*slot))
    {
        return true;
    }
    node.style_refs.values().any(|style_ref| {
        let name = style_ref.strip_prefix('@').unwrap_or(style_ref);
        doc.styles
            .get(name)
            .or_else(|| doc.styles.values().find(|style| style.name == name))
            .is_some_and(|style| style.kind == SharedStyleKind::Text || style.text_style.is_some())
    })
}

fn has_any_stroke(node: &NodeRecord) -> bool {
    has_visible_stroke(node)
        || node.unpainted_stroke_style.is_some()
        || node.style_refs.keys().any(|k| is_stroke_style_key(k))
        || node
            .strokes
            .iter()
            .enumerate()
            .any(|(i, _)| has_binding(node, BindingField::Stroke(i)))
        || has_binding(node, BindingField::StrokeWeight)
}

fn is_in_component(doc: &AkDesignDocument, source_id: &NodeId) -> bool {
    let mut cur = Some(source_id);
    for _ in 0..doc.nodes.len() {
        let Some(id) = cur else {
            return false;
        };
        let Some(node) = doc.nodes.get(id) else {
            return false;
        };
        if matches!(node.kind, NodeKind::Component | NodeKind::ComponentSet) {
            return true;
        }
        cur = node.parent.as_ref();
    }
    false
}

fn text_style_color_skip_reason(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    in_component: bool,
    node: &NodeRecord,
    text: &TextData,
    (style_key, candidate): (&str, &TextStyle),
    stability: &mut StabilityCheck<'_>,
) -> Option<String> {
    if candidate.color.is_none() && candidate.color_token.is_none() {
        return None;
    }
    let keeps_own_text_color = text.default_style.color.is_some()
        || text.default_style.color_token.is_some()
        || has_binding(node, BindingField::TextColor);
    if keeps_own_text_color {
        return None;
    }
    if text_paint_source(doc, node) != TextPaintSource::DefaultBlack {
        return Some(format!(
            "text style `{style_key}` sets a color, which would interfere with this text's paint"
        ));
    }
    if has_any_stroke(node) {
        return Some(format!(
            "text style `{style_key}` sets a color, which would fill stroked outline text"
        ));
    }
    if in_component {
        return Some(format!(
            "text style `{style_key}` sets a color, which could alter paint on instances of this component"
        ));
    }
    if let Some(token_ref) = candidate.color_token.as_deref() {
        let Ok(target) = token_target(doc, token_ref) else {
            return Some(format!(
                "text style `{style_key}` references unresolved color token `{token_ref}`"
            ));
        };
        let canonical = format!("{}.{}", target.collection, target.name);
        let Some(raw_val) = resolved.tokens.values.get(&canonical) else {
            return Some(format!(
                "text style `{style_key}` references token `{canonical}` with no value in this view"
            ));
        };
        if let Stability::Unstable(reason) = stability.of(&canonical, raw_val) {
            let why = reason.objection();
            return Some(format!(
                "text style `{style_key}` sets color token `{canonical}`, and {why}"
            ));
        }
        let Ok(color) = token_color(doc, &resolved.tokens, token_ref) else {
            return Some(format!(
                "text style `{style_key}` references color token `{token_ref}` that did not resolve to a color"
            ));
        };
        if !is_opaque_black(color) {
            let hex = color.to_hex_string();
            return Some(format!(
                "text style `{style_key}` sets color {hex}, which would change this text's color"
            ));
        }
        return None;
    }
    if let Some(color) = candidate.color
        && !is_opaque_black(color)
    {
        let hex = color.to_hex_string();
        return Some(format!(
            "text style `{style_key}` sets color {hex}, which would change this text's color"
        ));
    }
    None
}

/// Best matching shared text style for `node`, preferring one whose color does not alter `node`'s paint.
pub(crate) fn find_matching_text_style_for_node<'a>(
    doc: &'a AkDesignDocument,
    resolved: &ResolvedView,
    source_id: &NodeId,
    node: &NodeRecord,
    text: &TextData,
    text_styles: &[(&'a str, &'a SharedStyle, &'a TextStyle)],
    stability: &mut StabilityCheck<'a>,
) -> Option<TextStyleMatch<'a>> {
    find_matching_text_style_across(
        doc,
        resolved,
        source_id,
        node,
        text,
        &[],
        text_styles,
        stability,
    )
}

/// Like [`find_matching_text_style_for_node`], also checking every expanded occurrence of `node`
/// so instance overrides (e.g., an added stroke, `fill=none`, or style slot) are never clobbered.
pub(crate) fn find_matching_text_style_for_fix<'a>(
    doc: &'a AkDesignDocument,
    resolved: &ResolvedView,
    node: &NodeRecord,
    text: &TextData,
    occurrences: &[&NodeRecord],
    text_styles: &[(&'a str, &'a SharedStyle, &'a TextStyle)],
    stability: &mut StabilityCheck<'a>,
) -> Option<TextStyleMatch<'a>> {
    find_matching_text_style_across(
        doc,
        resolved,
        &node.id,
        node,
        text,
        occurrences,
        text_styles,
        stability,
    )
}

#[allow(clippy::too_many_arguments)]
fn find_matching_text_style_across<'a>(
    doc: &'a AkDesignDocument,
    resolved: &ResolvedView,
    source_id: &NodeId,
    node: &NodeRecord,
    text: &TextData,
    occurrences: &[&NodeRecord],
    text_styles: &[(&'a str, &'a SharedStyle, &'a TextStyle)],
    stability: &mut StabilityCheck<'a>,
) -> Option<TextStyleMatch<'a>> {
    let in_component = is_in_component(doc, source_id);
    let mut fallback: Option<TextStyleMatch<'a>> = None;
    for &(key, shared, candidate) in text_styles {
        if !text_style_matches_typography(&text.default_style, candidate) {
            continue;
        }
        let mut skip_reason = text_style_color_skip_reason(
            doc,
            resolved,
            in_component,
            node,
            text,
            (key, candidate),
            stability,
        );
        if skip_reason.is_none() {
            for &occ in occurrences {
                if has_text_style_ref(doc, occ) {
                    skip_reason = Some(format!(
                        "an instance of this text already binds a text style, so binding `{key}` could conflict with it"
                    ));
                    break;
                }
                if let Some(occ_text) = &occ.text {
                    if !text_style_matches_typography(&occ_text.default_style, candidate) {
                        skip_reason = Some(format!(
                            "an instance overrides this text's typography, so binding `{key}` would change it"
                        ));
                        break;
                    }
                    if let Some(reason) = text_style_color_skip_reason(
                        doc,
                        resolved,
                        in_component,
                        occ,
                        occ_text,
                        (key, candidate),
                        stability,
                    ) {
                        skip_reason = Some(reason);
                        break;
                    }
                }
            }
        }
        if skip_reason.is_none() {
            return Some(TextStyleMatch {
                key,
                shared,
                skip_reason: None,
            });
        }
        if fallback.is_none() {
            fallback = Some(TextStyleMatch {
                key,
                shared,
                skip_reason,
            });
        }
    }
    fallback
}
