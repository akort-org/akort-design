//! Reads texts of older versions as a text of today says it, each at its own level.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, NodeId, TEXT_LEVEL};
use crate::limits::DesignLimits;

use super::older_text::SHADOW_TOKEN_LEVEL;
use super::opacity_units::{PERCENT_KEY_LEVEL, name_stored_percent};
use super::stated_look::{STATED_LOOK_LEVEL, settle_older_looks};

const _: () = assert!(PERCENT_KEY_LEVEL < STATED_LOOK_LEVEL && STATED_LOOK_LEVEL <= TEXT_LEVEL);
// A settled text must stay below the level of the shadow tokens, which only an export adds.
const _: () = assert!(STATED_LOOK_LEVEL < SHADOW_TOKEN_LEVEL && SHADOW_TOKEN_LEVEL <= TEXT_LEVEL);

/// Settles the nodes of older texts, each given with the level of its text, and marks `doc` as settled.
pub(crate) fn settle_older_texts(
    doc: &mut AkDesignDocument,
    levels: &BTreeMap<NodeId, u32>,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let below = |limit: u32| -> BTreeSet<NodeId> {
        let older = levels.iter().filter(|(_, level)| **level < limit);
        older.map(|(id, _)| id.clone()).collect()
    };
    name_stored_percent(doc, &below(PERCENT_KEY_LEVEL), limits)?;
    settle_older_looks(doc, &below(STATED_LOOK_LEVEL), limits)?;
    if let Some(preserved) = &mut doc.preserved {
        preserved.set_module_text_levels(BTreeMap::new());
    }
    Ok(())
}

/// Whether nothing has read `doc` with [`settle_older_texts`] although its text is an older one.
pub(crate) fn has_older_text(doc: &AkDesignDocument) -> bool {
    doc.preserved.as_ref().is_some_and(|preserved| {
        preserved.text_level < TEXT_LEVEL
            && preserved.module_text_levels().is_none()
            && !preserved.wire_store.is_empty()
    })
}

/// Settles all of `doc`, whose nodes have one text.
pub(crate) fn settle_document(
    doc: &mut AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let Some(level) = doc.preserved.as_ref().map(|preserved| preserved.text_level) else {
        return Ok(());
    };
    let levels = doc.nodes.keys().map(|id| (id.clone(), level)).collect();
    settle_older_texts(doc, &levels, limits)
}

/// The level of a settled text of `level`; below that of the percent key it lacks words that only an export adds.
pub(crate) fn settled_level(level: u32) -> u32 {
    if level >= PERCENT_KEY_LEVEL {
        level.max(STATED_LOOK_LEVEL)
    } else {
        level
    }
}
