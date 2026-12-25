//! What the text of an older import could not say yet, taken from the stored node instead of read as removed.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    END_RADIUS, EffectKind, EffectValue, EffectWord, InstanceOverride, LayerOverride, LineList,
    NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, SharedStyle, TextData, VariableDef,
    WireGuid, canonical_list,
};
use crate::kiwi::schema_table::KiwiValue;

use super::{documentation, guides};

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
    if level < 7
        && let (Some(own), Some(stored)) = (&mut own.text, &stored.text)
    {
        complete_text(own, stored);
    }
    if level < 8 {
        if own.proportions.is_default() {
            own.proportions = stored.proportions;
        }
        if own.guides.is_none() {
            own.guides.clone_from(&stored.guides);
        }
        if let (Some(own), Some(stored)) = (&mut own.text, &stored.text) {
            own.hanging_punctuation |= stored.hanging_punctuation;
        }
        if own.documentation.is_none() {
            own.documentation.clone_from(&stored.documentation);
        }
        complete_overrides(
            &mut own.instance_overrides,
            &stored.instance_overrides,
            level,
        );
    }
    if level < 9 && own.kind == NodeKind::Frame && stored.kind == NodeKind::Slice {
        own.kind = NodeKind::Slice;
    }
    (own != *node).then_some(own)
}

/// `own` with the scopes and code names that its text had no words for.
pub(super) fn completed_variable<'v>(
    own: &'v VariableDef,
    raw: Option<&KiwiValue>,
    level: u32,
) -> Cow<'v, VariableDef> {
    let usage = raw.filter(|_| level < 8 && own.usage.is_none());
    match usage.and_then(documentation::usage_from_kiwi) {
        Some(usage) => Cow::Owned(VariableDef {
            usage: Some(usage),
            ..own.clone()
        }),
        None => Cow::Borrowed(own),
    }
}

/// `own` with the description and the guides that its text had no words for.
pub(super) fn completed_style<'s>(
    own: &'s SharedStyle,
    raw: Option<&KiwiValue>,
    names: &BTreeMap<WireGuid, String>,
    level: u32,
) -> Cow<'s, SharedStyle> {
    let Some(raw) = raw.filter(|_| level < 8) else {
        return Cow::Borrowed(own);
    };
    let mut all = own.clone();
    if own.documentation.is_none() {
        all.documentation = documentation::from_style(raw);
    }
    if own.guides.is_empty() {
        all.guides = guides::layout_guides(raw, names).unwrap_or_default();
    }
    Cow::Owned(all)
}

/// Adds the list of each line and the links.
fn complete_text(own: &mut TextData, stored: &TextData) {
    if own.content != stored.content {
        return;
    }
    // The style of the first line stood for the whole text.
    let first = LineList::new(stored.list_of_line(0).style);
    if own.list == canonical_list(vec![first]) {
        own.list.clone_from(&stored.list);
    }
    let same_runs = own.runs.len() == stored.runs.len();
    let runs = own.runs.iter_mut().zip(&stored.runs);
    let runs = runs
        .filter(|(own, stored)| same_runs && (own.start, own.end) == (stored.start, stored.end));
    let runs = runs.map(|(own, stored)| (&mut own.style, &stored.style));
    let whole = std::iter::once((&mut own.default_style, &stored.default_style));
    for (own, stored) in whole.chain(runs) {
        if own.link.is_none() {
            own.link.clone_from(&stored.link);
        }
    }
}

/// What a layer override of a text of this level says of `layer`; `None` if it could not say any of it.
fn older_layer(layer: &LayerOverride, level: u32) -> Option<LayerOverride> {
    let mut older = LayerOverride {
        proportions: None,
        clears_guides: false,
        exports: None,
        ..layer.clone()
    };
    if level < 7 {
        (older.name, older.locked) = (None, None);
        (older.text_box, older.link) = (None, None);
    }
    (!older.is_empty()).then_some(older)
}

/// Adds what the text had no words for to the overrides of layers that it still has.
fn complete_overrides(own: &mut Vec<InstanceOverride>, stored: &[InstanceOverride], level: u32) {
    let older = stored.iter().filter_map(|item| match &item.value {
        OverrideValue::Layer(layer) => Some(InstanceOverride {
            target_path: item.target_path.clone(),
            value: OverrideValue::Layer(Box::new(older_layer(layer, level)?)),
        }),
        _ => Some(item.clone()),
    });
    if older.eq(own.iter().cloned()) {
        *own = stored.to_vec();
        return;
    }
    for item in stored {
        let OverrideValue::Layer(layer) = &item.value else {
            continue;
        };
        let known = own.iter_mut().find_map(|own| match &mut own.value {
            OverrideValue::Layer(own_layer) if own.target_path == item.target_path => {
                Some(own_layer)
            }
            _ => None,
        });
        match known {
            Some(own) => {
                own.proportions = own.proportions.or(layer.proportions);
                own.clears_guides |= layer.clears_guides;
                own.exports = own.exports.take().or_else(|| layer.exports.clone());
                if level < 7 {
                    own.name = own.name.take().or_else(|| layer.name.clone());
                    own.locked = own.locked.or(layer.locked);
                    own.text_box = own.text_box.take().or_else(|| layer.text_box.clone());
                    own.link = own.link.take().or_else(|| layer.link.clone());
                }
            }
            None if older_layer(layer, level).is_none() => own.push(item.clone()),
            // The text could say this override, so it was taken away.
            None => {}
        }
    }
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
