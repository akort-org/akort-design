//! What the text of an older import could not say yet, taken from the stored node instead of read as removed.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::ir::{
    DiagnosticList, END_RADIUS, Effect, EffectKind, EffectValue, EffectWord, InstanceOverride,
    LayerOverride, LineList, NodeKind, NodeRecord, OverrideValue, Paint, PaintKind, SharedStyle,
    TextData, TextStyle, VariableDef, WireGuid, canonical_list,
};
use crate::kiwi::schema_table::KiwiValue;

use super::{documentation, guides};

mod shadows;
mod unlevelled;

/// Texts below this level state the colour of a shadow without its variable.
pub(crate) const SHADOW_TOKEN_LEVEL: u32 = 15;

pub(super) use unlevelled::RelatedProps;

/// `node` with what its text had no words for when it was written; `None` if that is nothing.
///
/// `level` is that of the text, see `PreservedFigData::text_level`. Each new word of the language adds a level.
pub(super) fn completed(
    node: &NodeRecord,
    stored: &NodeRecord,
    level: u32,
    props: &RelatedProps,
    diagnostics: &mut DiagnosticList,
) -> Option<NodeRecord> {
    let mut own = node.clone();
    if level < 1 {
        unlevelled::complete(&mut own, stored, props);
    }
    for (own, stored) in paints(&mut own).zip(paints(&mut stored.clone())) {
        complete_paint(own, stored, level);
    }
    if level < 6 && own.stroke_look.is_none() {
        own.stroke_look.clone_from(&stored.stroke_look);
    }
    if level < 11
        && own
            .stroke_look
            .as_ref()
            .is_none_or(|look| look.stroke_seed.is_none())
        && let Some(seed) = stored
            .stroke_look
            .as_ref()
            .and_then(|look| look.stroke_seed)
    {
        own.stroke_look.get_or_insert_default().stroke_seed = Some(seed);
    }
    if level < SHADOW_TOKEN_LEVEL {
        let place = (Some(node.id.as_str()), "the layer");
        complete_effects(&mut own.effects, &stored.effects, level);
        shadows::complete(&mut own.effects, &stored.effects, place, diagnostics);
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
    complete_override_paints(
        &mut own.instance_overrides,
        &stored.instance_overrides,
        level,
    );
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

/// What the record of a style says, as the import of today reads it.
pub(super) struct StoredStyle {
    pub(super) text: TextStyle,
    pub(super) paints: Vec<Paint>,
    pub(super) effects: Vec<Effect>,
}

/// `own` with what its text had no words for; `read` gives what the record says.
pub(super) fn completed_style<'s>(
    own: &'s SharedStyle,
    raw: Option<&KiwiValue>,
    read: impl FnOnce(&KiwiValue) -> StoredStyle,
    names: &BTreeMap<WireGuid, String>,
    level: u32,
    diagnostics: &mut DiagnosticList,
) -> Cow<'s, SharedStyle> {
    let Some(raw) = raw.filter(|_| level < SHADOW_TOKEN_LEVEL) else {
        return Cow::Borrowed(own);
    };
    let mut all = own.clone();
    if level < 8 && own.documentation.is_none() {
        all.documentation = documentation::from_style(raw);
    }
    if level < 8 && own.guides.is_empty() {
        all.guides = guides::layout_guides(raw, names).unwrap_or_default();
    }
    let stored = read(raw);
    for (own, stored) in all.paints.iter_mut().zip(&stored.paints) {
        complete_paint(own, stored, level);
    }
    complete_effects(&mut all.effects, &stored.effects, level);
    let place = format!("the style `{}`", own.name);
    shadows::complete(
        &mut all.effects,
        &stored.effects,
        (None, &place),
        diagnostics,
    );
    if let Some(own) = all.text_style.as_mut().filter(|_| level < 1) {
        unlevelled::complete_style(own, &stored.text);
    }
    Cow::Owned(all)
}

fn complete_effects(own: &mut [Effect], stored: &[Effect], level: u32) {
    for (own, stored) in own.iter_mut().zip(stored) {
        if level < 12 && says_less(&own.kind, &stored.kind, level) {
            own.kind.clone_from(&stored.kind);
        }
    }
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
    for (own, stored) in matching_styles(own, stored) {
        if own.link.is_none() {
            own.link.clone_from(&stored.link);
        }
    }
}

/// The style of the whole text and those of the parts that both have.
fn matching_styles<'t>(
    own: &'t mut TextData,
    stored: &'t TextData,
) -> impl Iterator<Item = (&'t mut TextStyle, &'t TextStyle)> {
    let same_runs = own.content == stored.content && own.runs.len() == stored.runs.len();
    let runs = own.runs.iter_mut().zip(&stored.runs);
    let runs = runs.filter(move |(own, stored)| {
        same_runs && (own.start, own.end) == (stored.start, stored.end)
    });
    let runs = runs.map(|(own, stored)| (&mut own.style, &stored.style));
    std::iter::once((&mut own.default_style, &stored.default_style)).chain(runs)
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

/// Adds what a text of this level had no words for to an override that it still has.
fn complete_layer(own: &mut LayerOverride, stored: &LayerOverride, level: u32) {
    own.proportions = own.proportions.or(stored.proportions);
    own.clears_guides |= stored.clears_guides;
    own.exports = own.exports.take().or_else(|| stored.exports.clone());
    if level < 7 {
        own.name = own.name.take().or_else(|| stored.name.clone());
        own.locked = own.locked.or(stored.locked);
        own.text_box = own.text_box.take().or_else(|| stored.text_box.clone());
        own.link = own.link.take().or_else(|| stored.link.clone());
    }
}

/// The overrides in the order of the record, if the text has all that it could say and nothing else.
fn in_stored_order(
    own: &[InstanceOverride],
    stored: &[InstanceOverride],
    level: u32,
) -> Option<Vec<InstanceOverride>> {
    let mut rest = own.iter();
    let mut all = Vec::with_capacity(stored.len());
    for item in stored {
        let OverrideValue::Layer(layer) = &item.value else {
            let own = rest.next().filter(|own| is_same_kind(own, item))?;
            all.push(own.clone());
            continue;
        };
        if older_layer(layer, level).is_none() {
            all.push(item.clone());
            continue;
        }
        let mut own = rest.next().filter(|own| is_same_kind(own, item))?.clone();
        if let OverrideValue::Layer(own) = &mut own.value {
            complete_layer(own, layer, level);
        }
        all.push(own);
    }
    rest.next().is_none().then_some(all)
}

fn is_same_kind(own: &InstanceOverride, stored: &InstanceOverride) -> bool {
    own.target_path == stored.target_path
        && std::mem::discriminant(&own.value) == std::mem::discriminant(&stored.value)
}

/// Adds what the text had no words for to the overrides of layers that it still has.
fn complete_overrides(own: &mut Vec<InstanceOverride>, stored: &[InstanceOverride], level: u32) {
    if let Some(all) = in_stored_order(own, stored, level) {
        *own = all;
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
            Some(own) => complete_layer(own, layer, level),
            None if older_layer(layer, level).is_none() => own.push(item.clone()),
            // The text could say this override, so it was taken away.
            None => {}
        }
    }
}

fn complete_override_paints(own: &mut [InstanceOverride], stored: &[InstanceOverride], level: u32) {
    for own in own {
        let mut same = stored.iter().filter(|stored| is_same_kind(own, stored));
        let Some(stored) = same.next_back() else {
            continue;
        };
        if let (
            OverrideValue::Fills(own) | OverrideValue::StrokePaints(own),
            OverrideValue::Fills(stored) | OverrideValue::StrokePaints(stored),
        ) = (&mut own.value, &stored.value)
        {
            for (own, stored) in own.iter_mut().zip(stored) {
                complete_paint(own, stored, level);
            }
        }
    }
}

/// Whether `own` is what an import made of the effect `stored` before it had words for it: its bytes, or a plain blur.
fn says_less(own: &EffectKind, stored: &EffectKind, level: u32) -> bool {
    let EffectKind::Exotic { kind, raw } = stored else {
        return false;
    };
    let Some((_, values)) = EffectWord::of(kind, raw) else {
        return false;
    };
    if level >= 5 {
        return matches!(own, EffectKind::Exotic { kind: own, raw } if own == kind && matches!(kind.as_str(), "NOISE" | "GRAIN") && !raw.kiwi_bytes.is_empty());
    }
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
    if level < 1 {
        unlevelled::complete_image(own, stored);
    }
    if level < 3
        && let (Some(own), Some(stored)) =
            (own.kind.interpolation_mut(), stored.kind.interpolation())
        && own.is_default()
    {
        *own = stored;
    }
    if level < 10 {
        let stops = own.kind.stops_mut().iter_mut().zip(stored.kind.stops());
        for (own, stored) in stops {
            let is_same = own.position == stored.position && own.color == stored.color;
            if is_same && own.token_ref.is_none() {
                own.token_ref.clone_from(&stored.token_ref);
            }
        }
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
