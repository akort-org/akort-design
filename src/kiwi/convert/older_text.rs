//! What the text of an older import could not say yet, taken from the stored node instead of read as removed.

use crate::ir::{END_RADIUS, EffectKind, EffectValue, EffectWord, NodeRecord, Paint, PaintKind};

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
    if level < 6 && own.stroke_look.is_none() {
        own.stroke_look.clone_from(&stored.stroke_look);
    }
    for (own, stored) in own.effects.iter_mut().zip(&stored.effects) {
        if level < 5 && says_less(&own.kind, &stored.kind) {
            own.kind.clone_from(&stored.kind);
        }
    }
    (own != *node).then_some(own)
}

/// Whether `own` is what an import made of the effect `stored` before it had words for it: its bytes, or a plain blur.
fn says_less(own: &EffectKind, stored: &EffectKind) -> bool {
    let EffectKind::Exotic { kind, raw } = stored else {
        return false;
    };
    let Some((_, values)) = EffectWord::of(kind, raw) else {
        return false;
    };
    let ends_at = |radius: f32| values.contains(&(END_RADIUS, EffectValue::Float(radius)));
    match own {
        EffectKind::Exotic { kind: own, raw } => own == kind && !raw.kiwi_bytes.is_empty(),
        EffectKind::LayerBlur { radius } => kind == "FOREGROUND_BLUR" && ends_at(*radius),
        EffectKind::BackgroundBlur { radius } => kind == "BACKGROUND_BLUR" && ends_at(*radius),
        _ => false,
    }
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
