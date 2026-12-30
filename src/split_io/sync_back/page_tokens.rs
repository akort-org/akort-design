//! Page backgrounds that follow a token: a `.fig` holds only the colour, so a sync back tells an edit from the export.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, NodeId, PageMeta, SplitProject,
    ThemeOverlay, VariableValue, authored_ref,
};
use crate::split_io::envelope::reconstruct_pre_edit_document;
use crate::variables::resolve::resolve_token_ref;

/// Half of one step of an 8-bit channel, so every edit that such a colour can show counts as one.
const TOLERANCE: f32 = 0.5 / 255.0;

/// A page background became a plain colour because it was edited in the file.
const TOKEN_REPLACED: &str = "PageBackgroundTokenReplaced";

/// The project as the build read it; linked only if one of its pages names a token.
pub(super) struct PageTokens<'p> {
    edited: &'p AkDesignDocument,
    before: Option<AkDesignDocument>,
}

impl<'p> PageTokens<'p> {
    pub(super) fn new(edited: &'p AkDesignDocument, project: &SplitProject) -> Self {
        let mut pages = project.modules.values().flat_map(|own| &own.document.pages);
        let binds_page = pages.any(|page| page.background_token.is_some());
        Self {
            edited,
            before: binds_page.then(|| reconstruct_pre_edit_document(project)),
        }
    }

    /// `page` of the file as its module holds it: with the token of `authored` unless the colour was edited.
    pub(super) fn restore(
        &self,
        page: &PageMeta,
        authored: Option<&PageMeta>,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> PageMeta {
        let mut page = page.clone();
        let Some((authored, token)) =
            authored.and_then(|own| Some((own, own.background_token.as_deref()?)))
        else {
            return page;
        };
        match self.why_replaced(page.background, &authored.id, token) {
            None => {
                page.background = authored.background;
                page.background_token = Some(token.to_owned());
            }
            Some(reason) => diagnostics.push(CapabilityDiagnostic {
                code: TOKEN_REPLACED.to_owned(),
                node_id: Some(page.id.as_str().to_owned()),
                message: format!(
                    "the background of the page no longer follows `{}`: {reason}",
                    authored_ref(token)
                ),
            }),
        }
        page
    }

    /// Why the background of the file cannot be what the build wrote for `token`; `None` if it is.
    fn why_replaced(
        &self,
        background: Option<ColorRgba>,
        page_id: &NodeId,
        token: &str,
    ) -> Option<String> {
        // Only a linked reference names its variable without the imports of the module.
        let before = self.before.as_ref();
        let linked = before.and_then(|doc| {
            let page = doc.pages.iter().find(|page| page.id == *page_id)?;
            Some((doc, page.background_token.as_deref()?))
        });
        let Some((before, reference)) = linked else {
            let token = authored_ref(token);
            return Some(format!(
                "the project does not link, so `{token}` has no colour"
            ));
        };
        // A build with other modes or values writes them into the variables of the file.
        let now = match color_of(self.edited, reference, None) {
            Ok(color) => color,
            Err(error) => return Some(format!("the file has no colour for it: {error}")),
        };
        let Some(background) = background else {
            return Some("the background was removed in the file".to_owned());
        };
        if is_same(background, now) {
            return None;
        }
        // The variable may have been edited while the page kept the colour of the build.
        let modes = self.modes_of_file(before);
        if color_of(before, reference, Some(&modes)).is_ok_and(|old| is_same(background, old)) {
            return None;
        }
        Some(format!(
            "it was changed to {} in the file",
            background.to_hex_string()
        ))
    }

    /// The modes of the build, which are the default ones of the file.
    fn modes_of_file(&self, before: &AkDesignDocument) -> ThemeOverlay {
        let collections = self.edited.collections.iter();
        let known = collections.filter(|(name, own)| {
            let old = before.collections.get(*name);
            old.is_some_and(|old| old.modes.iter().any(|mode| mode.id == own.default_mode))
        });
        ThemeOverlay {
            active_modes: known
                .map(|(name, own)| (name.clone(), own.default_mode.clone()))
                .collect::<BTreeMap<_, _>>(),
            ..ThemeOverlay::default()
        }
    }
}

fn color_of(
    doc: &AkDesignDocument,
    reference: &str,
    overlay: Option<&ThemeOverlay>,
) -> Result<ColorRgba, String> {
    match resolve_token_ref(doc, reference, overlay, None) {
        Ok(VariableValue::Color(color)) => Ok(color),
        Ok(_) => Err("the variable is no colour".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

fn is_same(a: ColorRgba, b: ColorRgba) -> bool {
    let channels = [(a.r, b.r), (a.g, b.g), (a.b, b.b), (a.a, b.a)];
    channels
        .iter()
        .all(|(a, b)| (a.clamp(0.0, 1.0) - b.clamp(0.0, 1.0)).abs() < TOLERANCE)
}
