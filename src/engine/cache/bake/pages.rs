//! Bakes the page backgrounds that variables give.

use std::borrow::Cow;

use crate::error::DesignResult;
use crate::ir::AkDesignDocument;
use crate::variables::resolve::page_background;

use super::BakeContext;

/// Writes the colour in the active modes beside every page token, which stays in place.
pub(super) fn bake_pages(
    doc: &mut Cow<'_, AkDesignDocument>,
    ctx: &BakeContext<'_>,
) -> DesignResult<()> {
    for at in 0..doc.pages.len() {
        let page = &doc.pages[at];
        if page.background_token.is_none() {
            continue;
        }
        let color = page_background(ctx.source, &ctx.resolved.tokens, page)?;
        if color != page.background {
            doc.to_mut().pages[at].background = color;
        }
    }
    Ok(())
}
