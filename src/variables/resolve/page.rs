//! Colours looked up in the tokens of a view, which hold its active modes and overrides.

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ColorRgba, PageMeta, ResolvedTokens, VariableValue, absent_token, split_ref,
};

use super::overlay::{fade_value, shown_ref, token_target, value_type_name};

/// The colour of a stored reference where no node pins a mode.
pub(crate) fn token_color(
    doc: &AkDesignDocument,
    tokens: &ResolvedTokens,
    reference: &str,
) -> DesignResult<ColorRgba> {
    let target = token_target(doc, reference)?;
    let key = format!("{}.{}", target.collection, target.name);
    let value = tokens.values.get(&key).ok_or_else(|| {
        DesignError::Validation(format!("the view holds no value of token `{key}`"))
    })?;
    match fade_value(value.clone(), target.alpha, || shown_ref(reference))? {
        VariableValue::Color(color) => Ok(color),
        other => Err(DesignError::Validation(format!(
            "token `{key}` must resolve to Color, got {}",
            value_type_name(&other)
        ))),
    }
}

/// The background of `page` in the view that `tokens` belong to; a page pins no modes of its own.
pub(crate) fn page_background(
    doc: &AkDesignDocument,
    tokens: &ResolvedTokens,
    page: &PageMeta,
) -> DesignResult<Option<ColorRgba>> {
    let Some(reference) = page.background_token.as_deref() else {
        return Ok(page.background);
    };
    let (base, _) = split_ref(reference)?;
    if absent_token(doc, base).is_some() {
        return Ok(page.background);
    }
    token_color(doc, tokens, reference)
        .map(Some)
        .map_err(|error| match error {
            DesignError::Validation(why) => {
                DesignError::Validation(format!("background of page `{}`: {why}", page.id))
            }
            other => other,
        })
}
