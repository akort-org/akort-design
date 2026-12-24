//! Pattern fills between the words of the language, which name the source node by its id, and a `.fig`, which has its GUID.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    NodeId, NodeRecord, PATTERN_SOURCE, Paint, PaintKind, PatternPaint, PatternWords,
    PropertyValue, UnknownPaintRaw, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

use super::component_props::parse_wire_guid_str;
use super::paints::decode_unknown_raw;

/// The fields that every pattern of Figma has, all of which the words say.
const FIELDS: [&str; 7] = [
    "horizontalAlignment",
    "patternSpacing",
    "patternTileType",
    "scale",
    "sourceNodeId",
    "spacing",
    "verticalAlignment",
];
/// The fields that any paint has.
const COMMON_FIELDS: [&str; 4] = ["blendMode", "opacity", "type", "visible"];

fn patterns(node: &mut NodeRecord) -> impl Iterator<Item = &mut UnknownPaintRaw> {
    let strokes = node.strokes.iter_mut().map(|stroke| &mut stroke.paint);
    raws(node.fills.iter_mut().chain(strokes))
}

fn raws<'a>(
    paints: impl Iterator<Item = &'a mut Paint>,
) -> impl Iterator<Item = &'a mut UnknownPaintRaw> {
    paints.filter_map(|paint| match &mut paint.kind {
        PaintKind::Pattern { raw } => Some(raw),
        _ => None,
    })
}

/// Puts the patterns among `paints` into words where the language can say all of them; others stay as they are stored.
pub(super) fn put_into_words<'a>(
    paints: impl Iterator<Item = &'a mut Paint>,
    schema: &KiwiSchema,
    ids: &BTreeMap<WireGuid, NodeId>,
) {
    for raw in raws(paints) {
        let fields = decode_unknown_raw(schema, "Paint", &raw.kiwi_bytes, raw.metadata.as_ref());
        let Ok(Some(fields)) = fields else {
            continue;
        };
        let is_known = |field: &String| {
            FIELDS.contains(&field.as_str()) || COMMON_FIELDS.contains(&field.as_str())
        };
        let is_whole = FIELDS.iter().all(|field| fields.contains_key(*field));
        let old_spacing = fields.get("spacing").and_then(KiwiValue::as_f32);
        if !is_whole || !fields.keys().all(is_known) || old_spacing != Some(0.0) {
            continue;
        }
        let words = PatternPaint::from_raw(schema, raw).ok().flatten();
        let words = words.and_then(|paint| {
            let guid = paint.source?;
            let id = ids.get(&guid);
            let source = id.map_or_else(|| guid.to_string(), |id| id.as_str().to_owned());
            PatternWords::of_paint(&paint, source)
        });
        if let Some(words) = words {
            *raw = words.into_raw();
        }
    }
}

/// `node` with the GUID of the source in each pattern; `None` if it has none in words.
pub(super) fn with_guids(
    node: &NodeRecord,
    ids: &BTreeMap<NodeId, WireGuid>,
) -> DesignResult<Option<NodeRecord>> {
    let mut own = node.clone();
    let mut is_changed = false;
    for raw in patterns(&mut own) {
        let Some(words) = PatternWords::from_raw(raw) else {
            continue;
        };
        let id = NodeId::new(words.source.as_str());
        let guid = ids.get(&id).copied();
        let guid = guid.or_else(|| parse_wire_guid_str(&words.source)).ok_or_else(|| {
            DesignError::NotFound(format!(
                "node `{}` ({}): the source `{}` of its pattern fill is no node of this document",
                node.name, node.id, words.source
            ))
        })?;
        let part = |name: &str, value: u32| (name.to_owned(), PropertyValue::Uint(value.into()));
        let guid = [
            part("sessionID", guid.session_id),
            part("localID", guid.local_id),
        ];
        if let Some(PropertyValue::Object(fields)) = &mut raw.metadata {
            fields.insert(
                PATTERN_SOURCE.to_owned(),
                PropertyValue::Object(guid.into()),
            );
            is_changed = true;
        }
    }
    Ok(is_changed.then_some(own))
}
