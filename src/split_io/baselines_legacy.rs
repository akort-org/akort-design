use crate::ir::{
    Effect, EffectKind, NodeRecord, OverrideValue, Paint, PaintKind, PreservedFigData,
    PropertyValue, SharedStyle, to_property_value,
};
use crate::kiwi::schema_table::{
    KiwiSchema, KiwiValue, decode_binary_schema, decode_message_exact, kiwi_to_property,
    try_default_fig_schema,
};
use crate::split_io::sha256_canonical_json;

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

pub(super) fn hash_node_legacy_raw(
    canonical: &NodeRecord,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<String> {
    if !node_has_legacy_raw(canonical) {
        return Some(sha256_canonical_json(canonical));
    }
    let mut root = to_property_value(canonical).ok()?;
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

pub(super) fn hash_style_legacy_raw(
    canonical: &SharedStyle,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<String> {
    if !style_has_legacy_raw(canonical) {
        return Some(sha256_canonical_json(canonical));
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
