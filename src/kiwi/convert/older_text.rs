//! What the text of an older import could not say yet, taken from the stored node instead of read as removed.

use crate::ir::NodeRecord;

/// `node` with what its text had no words for when it was written; `None` if that is nothing.
///
/// `level` is that of the text, see `PreservedFigData::text_level`. Each new word of the language adds a level.
pub(super) fn completed(node: &NodeRecord, stored: &NodeRecord, level: u32) -> Option<NodeRecord> {
    let mut own = node.clone();
    if level < 1 {
        if own.export_presets.is_empty() {
            own.export_presets.clone_from(&stored.export_presets);
        }
        if let (Some(own), Some(stored)) = (&mut own.vector, &stored.vector)
            && own.outline.is_empty()
            && stored.vertex_styles.is_empty()
            && stored.lacks_its_line()
        {
            own.outline.clone_from(&stored.outline);
        }
    }
    (own != *node).then_some(own)
}
