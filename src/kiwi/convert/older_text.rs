//! What the text of an older import could not say yet, taken from the stored node instead of read as removed.

use crate::ir::{NodeRecord, Paint, PaintKind};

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
    for (own, stored) in paints(&mut own).zip(paints(&mut stored.clone())) {
        complete_paint(own, stored, level);
    }
    (own != *node).then_some(own)
}

fn paints(node: &mut NodeRecord) -> impl Iterator<Item = &mut Paint> {
    let strokes = node.strokes.iter_mut().map(|stroke| &mut stroke.paint);
    node.fills.iter_mut().chain(strokes)
}

/// A paint of the same place in the list, if it still is the same one.
fn complete_paint(own: &mut Paint, stored: &Paint, level: u32) {
    if level < 3
        && let (Some(own), Some(stored)) =
            (own.kind.interpolation_mut(), stored.kind.interpolation())
        && own.is_default()
    {
        *own = stored;
    }
    match (&mut own.kind, &stored.kind) {
        // The bytes that stood here before the words.
        (PaintKind::Pattern { raw }, PaintKind::Pattern { raw: stored })
            if level < 4 && !raw.kiwi_bytes.is_empty() =>
        {
            raw.clone_from(stored);
        }
        (
            PaintKind::Image {
                asset_hash,
                rotation,
                ..
            },
            PaintKind::Image {
                asset_hash: stored_hash,
                rotation: stored_rotation,
                ..
            },
        ) if level < 2 && *rotation == 0.0 && asset_hash == stored_hash => {
            *rotation = *stored_rotation;
        }
        _ => {}
    }
}
