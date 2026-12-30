//! The background of a page that names a variable. No file seen from Figma binds one to a page, so it gets the colour.

use std::borrow::Cow;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, DiagnosticList,
    PAGE_BACKGROUND_TOKEN_NOT_EXPORTED, PageMeta, VariableValue, authored_ref, split_ref,
};
use crate::variables::resolve_token_ref;

fn color_of(doc: &AkDesignDocument, reference: &str) -> DesignResult<ColorRgba> {
    let (base, alpha) = split_ref(reference)?;
    match resolve_token_ref(doc, base, None, None)? {
        VariableValue::Color(color) => Ok(alpha.map_or(color, |alpha| alpha.apply(color))),
        _ => Err(DesignError::Validation(format!("`{base}` is no color"))),
    }
}

/// `pages` with the colour of the variable that each background names in `doc`.
pub(super) fn with_colors<'p>(
    doc: &AkDesignDocument,
    pages: &'p [PageMeta],
    diagnostics: &mut DiagnosticList,
) -> DesignResult<Cow<'p, [PageMeta]>> {
    if pages.iter().all(|page| page.background_token.is_none()) {
        return Ok(Cow::Borrowed(pages));
    }
    let mut pages = pages.to_vec();
    for page in &mut pages {
        let Some(reference) = &page.background_token else {
            continue;
        };
        let name = authored_ref(reference);
        let mut report = |code: &str, message: String| {
            diagnostics.push(CapabilityDiagnostic {
                code: code.to_owned(),
                node_id: Some(page.id.as_str().to_owned()),
                message,
            });
        };
        match (color_of(doc, reference), page.background) {
            (Ok(color), _) => {
                report(
                    PAGE_BACKGROUND_TOKEN_NOT_EXPORTED,
                    format!(
                        "the page has the color of `{name}` in the file, but does not follow the variable there"
                    ),
                );
                page.background = Some(color);
            }
            (Err(error), Some(_)) => report(
                "PageBackgroundTokenUnresolved",
                format!("the page keeps the color stored beside `{name}`: {error}"),
            ),
            (Err(error), None) => {
                return Err(DesignError::Validation(format!(
                    "page `{}`: the background `{name}` has no color: {error}",
                    page.id
                )));
            }
        }
    }
    Ok(Cow::Owned(pages))
}
