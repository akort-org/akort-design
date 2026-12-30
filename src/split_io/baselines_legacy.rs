use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, Effect, EffectKind, NodeId, NodeRecord, OPACITY_PERCENT_KEY, OverrideValue,
    Paint, PaintKind, PreservedFigData, PropertyValue, SharedStyle, to_property_value,
};
use crate::kiwi::schema_table::{
    KiwiSchema, KiwiValue, decode_binary_schema, decode_message_exact, kiwi_to_property,
    try_default_fig_schema,
};
use crate::split_io::sha256_canonical_json;

use super::{DigestMode, LEGACY_DIGEST_MODES, legacy_style_candidates, node_digest};

/// Matches baselines written by older versions, which costs some more digests per node that is asked for.
pub(crate) struct LegacyDigestMatcher<'a> {
    doc: &'a AkDesignDocument,
    schema: LegacyRawSchema<'a>,
    styles: Option<BTreeMap<String, Vec<String>>>,
}

impl<'a> LegacyDigestMatcher<'a> {
    pub(crate) fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            schema: LegacyRawSchema::new(doc.preserved.as_deref()),
            styles: None,
        }
    }

    pub(crate) fn node_matches(&mut self, id: &NodeId, baseline: &str) -> bool {
        let Some(node) = self.doc.nodes.get(id) else {
            return false;
        };
        let (doc, schema) = (self.doc, &mut self.schema);
        let mut matches = |node: &NodeRecord, mode| {
            node_digest(doc, node, mode, schema).is_some_and(|digest| digest == baseline)
        };
        if LEGACY_DIGEST_MODES
            .into_iter()
            .any(|mode| matches(node, mode))
        {
            return true;
        }
        let mut older = node.clone();
        // Before text level 14 a digest knew no stated default.
        let preserved = doc.preserved.as_ref();
        if !node.stated_defaults.is_empty() && preserved.is_some_and(|p| p.text_level < 14) {
            older.stated_defaults = Default::default();
            let modes = LEGACY_DIGEST_MODES.into_iter();
            if modes
                .chain([DigestMode::Current])
                .any(|mode| matches(&older, mode))
            {
                return true;
            }
        }
        // Before text level 13 the percentage of a Figma file had the key of the fraction.
        let fields = &mut older.variable_bindings.fields;
        let Some(token) = fields.remove(OPACITY_PERCENT_KEY) else {
            return false;
        };
        fields.insert("opacity".to_owned(), token);
        let modes = LEGACY_DIGEST_MODES.into_iter();
        modes
            .chain([DigestMode::Current])
            .any(|mode| matches(&older, mode))
    }

    pub(crate) fn style_matches(&mut self, key: &str, baseline: &str) -> bool {
        let (doc, schema) = (self.doc, &mut self.schema);
        self.styles
            .get_or_insert_with(|| legacy_style_candidates(doc, schema))
            .get(key)
            .is_some_and(|candidates| candidates.iter().any(|d| d == baseline))
    }
}

pub(super) struct LegacyRawSchema<'a> {
    preserved: Option<&'a PreservedFigData>,
    decoded: Option<Option<KiwiSchema>>,
}

impl<'a> LegacyRawSchema<'a> {
    pub(super) fn new(preserved: Option<&'a PreservedFigData>) -> Self {
        Self {
            preserved,
            decoded: None,
        }
    }

    pub(super) fn get(&mut self) -> Option<&KiwiSchema> {
        let decoded = self.decoded.get_or_insert_with(|| {
            self.preserved
                .filter(|p| !p.schema_blob.is_empty())
                .and_then(|p| decode_binary_schema(&p.schema_blob).ok())
        });
        match decoded.as_ref() {
            Some(schema) => Some(schema),
            None => try_default_fig_schema().ok(),
        }
    }
}

fn paint_has_legacy_raw(paint: &Paint) -> bool {
    matches!(
        paint.kind,
        PaintKind::Pattern { .. } | PaintKind::Custom { .. }
    )
}

fn effect_has_legacy_raw(effect: &Effect) -> bool {
    matches!(effect.kind, EffectKind::Exotic { .. })
}

fn node_has_legacy_raw(node: &NodeRecord) -> bool {
    node.fills.iter().any(paint_has_legacy_raw)
        || node.strokes.iter().any(|s| paint_has_legacy_raw(&s.paint))
        || node.effects.iter().any(effect_has_legacy_raw)
        || node.instance_overrides.iter().any(|ov| {
            matches!(
                &ov.value,
                OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
                    if paints.iter().any(paint_has_legacy_raw)
            )
        })
}

fn style_has_legacy_raw(style: &SharedStyle) -> bool {
    style.paints.iter().any(paint_has_legacy_raw) || style.effects.iter().any(effect_has_legacy_raw)
}

fn project_unknown_raw_to_property(
    kiwi_bytes: &[u8],
    metadata: Option<&PropertyValue>,
    type_name: &str,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<PropertyValue> {
    if !kiwi_bytes.is_empty() {
        let kiwi_schema = schema.get()?;
        let Ok(kv @ KiwiValue::Object(_)) =
            decode_message_exact(kiwi_schema, type_name, kiwi_bytes)
        else {
            return None;
        };
        let mut p = kiwi_to_property(&kv);
        p.normalize();
        return Some(p);
    }
    match metadata {
        None | Some(PropertyValue::Null) => Some(PropertyValue::Null),
        Some(meta) => {
            let mut p = meta.clone();
            p.normalize();
            Some(p)
        }
    }
}

fn rewrite_paint_raw(
    paint_prop: &mut PropertyValue,
    paint: &Paint,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<()> {
    let (variant_key, raw) = match &paint.kind {
        PaintKind::Pattern { raw } => ("Pattern", raw),
        PaintKind::Custom { raw, .. } => ("Custom", raw),
        _ => return Some(()),
    };
    let projected =
        project_unknown_raw_to_property(&raw.kiwi_bytes, raw.metadata.as_ref(), "Paint", schema)?;
    if let Some(paint_obj) = paint_prop.as_object_mut()
        && let Some(kind_obj) = paint_obj
            .get_mut("kind")
            .and_then(PropertyValue::as_object_mut)
        && let Some(var_obj) = kind_obj
            .get_mut(variant_key)
            .and_then(PropertyValue::as_object_mut)
    {
        var_obj.insert("raw".to_owned(), projected);
    }
    Some(())
}

fn rewrite_effect_raw(
    effect_prop: &mut PropertyValue,
    effect: &Effect,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<()> {
    let EffectKind::Exotic { raw, .. } = &effect.kind else {
        return Some(());
    };
    let projected =
        project_unknown_raw_to_property(&raw.kiwi_bytes, raw.metadata.as_ref(), "Effect", schema)?;
    if let Some(effect_obj) = effect_prop.as_object_mut()
        && let Some(kind_obj) = effect_obj
            .get_mut("kind")
            .and_then(PropertyValue::as_object_mut)
        && let Some(var_obj) = kind_obj
            .get_mut("Exotic")
            .and_then(PropertyValue::as_object_mut)
    {
        var_obj.insert("raw".to_owned(), projected);
    }
    Some(())
}

/// The tags of features stood as in the `.fig` file, in capitals.
fn with_capital_features(style: &mut PropertyValue) {
    let features = style
        .as_object_mut()
        .and_then(|style| style.get_mut("opentype_features"));
    if let Some(features) = features.and_then(PropertyValue::as_object_mut) {
        let own = std::mem::take(features).into_iter();
        features.extend(own.map(|(tag, value)| (tag.to_ascii_uppercase(), value)));
    }
}

/// `canonical` as it was written while a text had one list style for all its lines.
fn with_one_list(canonical: &NodeRecord) -> Option<PropertyValue> {
    let mut root = to_property_value(canonical).ok()?;
    let own = root
        .as_object_mut()
        .and_then(|root| root.get_mut("text"))
        .and_then(PropertyValue::as_object_mut);
    if let (Some(own), Some(text)) = (own, &canonical.text) {
        let style = text.list.first().map(|line| line.style);
        own.remove("list");
        let style = to_property_value(&style.unwrap_or_default()).ok()?;
        own.insert("list_style".to_owned(), style);
        if let Some(style) = own.get_mut("default_style") {
            with_capital_features(style);
        }
        let runs = own.get_mut("runs").and_then(PropertyValue::as_array_mut);
        for run in runs.into_iter().flatten() {
            let run = run.as_object_mut();
            if let Some(style) = run.and_then(|run| run.get_mut("style")) {
                with_capital_features(style);
            }
        }
    }
    Some(root)
}

pub(super) fn hash_node_one_list(canonical: &NodeRecord) -> Option<String> {
    if canonical.text.is_none() {
        return Some(sha256_canonical_json(canonical));
    }
    Some(sha256_canonical_json(&with_one_list(canonical)?))
}

pub(super) fn hash_node_legacy_raw(
    canonical: &NodeRecord,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<String> {
    if !node_has_legacy_raw(canonical) {
        return hash_node_one_list(canonical);
    }
    let mut root = with_one_list(canonical)?;
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(fills) = root_obj
            .get_mut("fills")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, paint) in fills.iter_mut().zip(&canonical.fills) {
                rewrite_paint_raw(prop, paint, schema)?;
            }
        }
        if let Some(strokes) = root_obj
            .get_mut("strokes")
            .and_then(PropertyValue::as_array_mut)
        {
            for (stroke_prop, stroke) in strokes.iter_mut().zip(&canonical.strokes) {
                if let Some(paint_prop) = stroke_prop
                    .as_object_mut()
                    .and_then(|obj| obj.get_mut("paint"))
                {
                    rewrite_paint_raw(paint_prop, &stroke.paint, schema)?;
                }
            }
        }
        if let Some(effects) = root_obj
            .get_mut("effects")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, effect) in effects.iter_mut().zip(&canonical.effects) {
                rewrite_effect_raw(prop, effect, schema)?;
            }
        }
        if let Some(overrides) = root_obj
            .get_mut("instance_overrides")
            .and_then(PropertyValue::as_array_mut)
        {
            for (ov_prop, ov) in overrides.iter_mut().zip(&canonical.instance_overrides) {
                let (variant_key, paints) = match &ov.value {
                    OverrideValue::Fills(paints) => ("Fills", paints),
                    OverrideValue::StrokePaints(paints) => ("StrokePaints", paints),
                    _ => continue,
                };
                if let Some(paints_arr) = ov_prop
                    .as_object_mut()
                    .and_then(|obj| obj.get_mut("value"))
                    .and_then(PropertyValue::as_object_mut)
                    .and_then(|val_obj| val_obj.get_mut(variant_key))
                    .and_then(PropertyValue::as_array_mut)
                {
                    for (prop, paint) in paints_arr.iter_mut().zip(paints) {
                        rewrite_paint_raw(prop, paint, schema)?;
                    }
                }
            }
        }
    }
    Some(sha256_canonical_json(&root))
}

pub(super) fn hash_style_capital_features(canonical: &SharedStyle) -> Option<String> {
    let mut root = to_property_value(canonical).ok()?;
    let own = root.as_object_mut();
    if let Some(style) = own.and_then(|own| own.get_mut("text_style")) {
        with_capital_features(style);
    }
    Some(sha256_canonical_json(&root))
}

pub(super) fn hash_style_legacy_raw(
    canonical: &SharedStyle,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<String> {
    if !style_has_legacy_raw(canonical) {
        return hash_style_capital_features(canonical);
    }
    let mut root = to_property_value(canonical).ok()?;
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(paints) = root_obj
            .get_mut("paints")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, paint) in paints.iter_mut().zip(&canonical.paints) {
                rewrite_paint_raw(prop, paint, schema)?;
            }
        }
        if let Some(effects) = root_obj
            .get_mut("effects")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, effect) in effects.iter_mut().zip(&canonical.effects) {
                rewrite_effect_raw(prop, effect, schema)?;
            }
        }
    }
    Some(sha256_canonical_json(&root))
}
