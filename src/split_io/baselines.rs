use std::collections::{BTreeMap, BTreeSet};

use super::envelope::{
    OldNodeIndices, has_retained_collection_record, has_retained_style_record,
    has_retained_variable_record, has_retained_wire_record,
};
use super::sha256_canonical_json;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, Effect, EffectKind, NodeId, NodeRecord, OverrideValue,
    Paint, PaintKind, PreservedFigData, PropertyValue, SharedStyle, SplitProject,
    VariableCollection, VariableDef, VariableMode, VariableValue, WireGuid, to_property_value,
};
use crate::kiwi::{
    KiwiSchema, decode_binary_schema, decode_message, default_fig_schema, kiwi_to_property,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaselineDigests {
    pub nodes: BTreeMap<NodeId, String>,
    pub collections: BTreeMap<String, String>,
    pub variables: BTreeMap<String, String>,
    pub styles: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LegacyBaselineDigests {
    pub nodes: BTreeMap<NodeId, Vec<String>>,
    pub collections: BTreeMap<String, Vec<String>>,
    pub variables: BTreeMap<String, Vec<String>>,
    pub styles: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DigestMode {
    Current,
    LegacyPreHardeningV2,
    LegacyPreTokenCanonV1,
}

struct LegacyRawSchema<'a> {
    preserved: Option<&'a PreservedFigData>,
    decoded: Option<Option<KiwiSchema>>,
}

impl<'a> LegacyRawSchema<'a> {
    fn new(preserved: Option<&'a PreservedFigData>) -> Self {
        Self {
            preserved,
            decoded: None,
        }
    }

    fn get(&mut self) -> &KiwiSchema {
        let decoded = self.decoded.get_or_insert_with(|| {
            self.preserved
                .filter(|p| !p.schema_blob.is_empty())
                .and_then(|p| decode_binary_schema(&p.schema_blob).ok())
        });
        match decoded.as_ref() {
            Some(schema) => schema,
            None => default_fig_schema(),
        }
    }
}

pub fn compute_baseline_digests(doc: &AkDesignDocument) -> BaselineDigests {
    let mut schema = LegacyRawSchema::new(doc.preserved.as_deref());
    let nodes = compute_node_digests(doc, DigestMode::Current, &mut schema);
    let (collections, variables) = compute_collection_and_variable_digests(doc);
    let styles = compute_style_digests(doc, DigestMode::Current, &mut schema);
    BaselineDigests {
        nodes,
        collections,
        variables,
        styles,
    }
}

pub fn compute_legacy_baseline_digests(doc: &AkDesignDocument) -> BaselineDigests {
    let mut schema = LegacyRawSchema::new(doc.preserved.as_deref());
    let nodes = compute_node_digests(doc, DigestMode::LegacyPreTokenCanonV1, &mut schema);
    let (collections, variables) = compute_collection_and_variable_digests(doc);
    let styles = compute_style_digests(doc, DigestMode::LegacyPreTokenCanonV1, &mut schema);
    BaselineDigests {
        nodes,
        collections,
        variables,
        styles,
    }
}

pub fn compute_legacy_baseline_digest_candidates(doc: &AkDesignDocument) -> LegacyBaselineDigests {
    let mut schema = LegacyRawSchema::new(doc.preserved.as_deref());
    let nodes_v2 = compute_node_digests(doc, DigestMode::LegacyPreHardeningV2, &mut schema);
    let nodes_v1 = compute_node_digests(doc, DigestMode::LegacyPreTokenCanonV1, &mut schema);
    let (collections_v1, variables_v1) = compute_collection_and_variable_digests(doc);
    let styles_v2 = compute_style_digests(doc, DigestMode::LegacyPreHardeningV2, &mut schema);
    let styles_v1 = compute_style_digests(doc, DigestMode::LegacyPreTokenCanonV1, &mut schema);
    LegacyBaselineDigests {
        nodes: merge_digest_candidates(nodes_v2, nodes_v1),
        collections: collections_v1
            .into_iter()
            .map(|(k, d)| (k, vec![d]))
            .collect(),
        variables: variables_v1
            .into_iter()
            .map(|(k, d)| (k, vec![d]))
            .collect(),
        styles: merge_digest_candidates(styles_v2, styles_v1),
    }
}

fn merge_digest_candidates<K: Ord>(
    primary: BTreeMap<K, String>,
    secondary: BTreeMap<K, String>,
) -> BTreeMap<K, Vec<String>> {
    let mut out: BTreeMap<K, Vec<String>> =
        primary.into_iter().map(|(k, d)| (k, vec![d])).collect();
    for (k, d) in secondary {
        let entry = out.entry(k).or_default();
        if !entry.contains(&d) {
            entry.push(d);
        }
    }
    out
}

fn compute_node_digests(
    doc: &AkDesignDocument,
    mode: DigestMode,
    schema: &mut LegacyRawSchema<'_>,
) -> BTreeMap<NodeId, String> {
    let canonicalize_refs = !matches!(mode, DigestMode::LegacyPreTokenCanonV1);
    let project_legacy_raw = !matches!(mode, DigestMode::Current);
    let mut nodes = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        let mut canonical = node.clone();
        if canonicalize_refs {
            canonicalize_node_token_refs(&mut canonical, &doc.collections);
        }
        canonical.normalize();
        canonical.order_key = String::new();
        canonical.wire_guid = None;
        canonical.source_id = None;
        if !canonicalize_refs && let Some(vec_data) = &mut canonical.vector {
            vec_data.path_winding_rules.clear();
            vec_data.stroke_path_commands.clear();
            vec_data.baked_stroke_paths.clear();
            vec_data.baked_stroke_windings.clear();
        }
        if canonical
            .parent
            .as_ref()
            .is_some_and(|pid| !doc.nodes.contains_key(pid))
        {
            canonical.parent = None;
        }
        let digest = if project_legacy_raw {
            hash_node_legacy_raw(&canonical, schema)
        } else {
            sha256_canonical_json(&canonical)
        };
        nodes.insert(node_id.clone(), digest);
    }
    nodes
}

fn compute_collection_and_variable_digests(
    doc: &AkDesignDocument,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut collections = BTreeMap::new();
    let mut variables = BTreeMap::new();
    for (col_name, col) in &doc.collections {
        let mut canonical_col = col.clone();
        for mode in &mut canonical_col.modes {
            mode.id = mode.name.clone();
        }
        if canonical_col.default_mode.is_empty() {
            canonical_col.default_mode = canonical_col
                .modes
                .first()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "default".to_owned());
        }
        if canonical_col.modes.is_empty() {
            canonical_col.modes.push(VariableMode {
                id: canonical_col.default_mode.clone(),
                name: canonical_col.default_mode.clone(),
            });
        }
        let col_label = canonical_col.name.clone();
        for var_def in canonical_col.variables.values_mut() {
            canonicalize_variable_def(var_def, &doc.collections, &col_label);
        }
        canonical_col.normalize();
        collections.insert(col_name.clone(), sha256_canonical_json(&canonical_col));
        for (var_key, var_def) in &canonical_col.variables {
            variables.insert(
                format!("{col_name}.{var_key}"),
                sha256_canonical_json(var_def),
            );
        }
    }
    (collections, variables)
}

fn compute_style_digests(
    doc: &AkDesignDocument,
    mode: DigestMode,
    schema: &mut LegacyRawSchema<'_>,
) -> BTreeMap<String, String> {
    let canonicalize_refs = !matches!(mode, DigestMode::LegacyPreTokenCanonV1);
    let project_legacy_raw = !matches!(mode, DigestMode::Current);
    let mut styles = BTreeMap::new();
    let raw_style_paints = (!canonicalize_refs
        && doc
            .styles
            .values()
            .any(|s| s.kind == crate::ir::SharedStyleKind::Text && s.paints.is_empty()))
    .then(|| {
        doc.preserved
            .as_deref()
            .map(crate::kiwi::convert::RawStylePaintDecoder::new)
    })
    .flatten();
    for (style_name, style) in &doc.styles {
        let mut canonical_style = style.clone();
        if canonicalize_refs {
            if canonical_style.kind == crate::ir::SharedStyleKind::Text {
                canonical_style.paints.clear();
            }
            for paint in &mut canonical_style.paints {
                canonicalize_paint_token_refs(paint, &doc.collections);
            }
            if let Some(ts) = &mut canonical_style.text_style
                && let Some(tok) = &mut ts.color_token
            {
                canonicalize_token_ref_str(tok, &doc.collections);
            }
        } else if canonical_style.kind == crate::ir::SharedStyleKind::Text
            && canonical_style.paints.is_empty()
        {
            if let Some(raw_paints) = raw_style_paints
                .as_ref()
                .and_then(|d| d.decode_fill_paints(style_name))
            {
                canonical_style.paints = raw_paints;
            } else if let Some(ts) = &canonical_style.text_style
                && let Some(color) = ts.color
            {
                canonical_style.paints.push(Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: crate::ir::BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: ts.color_token.clone(),
                    },
                });
            }
        }
        canonical_style.normalize();
        let digest = if project_legacy_raw {
            hash_style_legacy_raw(&canonical_style, schema)
        } else {
            sha256_canonical_json(&canonical_style)
        };
        styles.insert(style_name.clone(), digest);
    }
    styles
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
            matches!(&ov.value, OverrideValue::Fills(paints) if paints.iter().any(paint_has_legacy_raw))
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
) -> PropertyValue {
    if let Some(meta) = metadata {
        let mut p = meta.clone();
        p.normalize();
        p
    } else if !kiwi_bytes.is_empty() {
        decode_message(schema.get(), type_name, kiwi_bytes)
            .map(|kv| {
                let mut p = kiwi_to_property(&kv);
                p.normalize();
                p
            })
            .unwrap_or(PropertyValue::Null)
    } else {
        PropertyValue::Null
    }
}

fn rewrite_paint_raw(
    paint_prop: &mut PropertyValue,
    paint: &Paint,
    schema: &mut LegacyRawSchema<'_>,
) {
    let (variant_key, raw) = match &paint.kind {
        PaintKind::Pattern { raw } => ("Pattern", raw),
        PaintKind::Custom { raw, .. } => ("Custom", raw),
        _ => return,
    };
    let projected =
        project_unknown_raw_to_property(&raw.kiwi_bytes, raw.metadata.as_ref(), "Paint", schema);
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
}

fn rewrite_effect_raw(
    effect_prop: &mut PropertyValue,
    effect: &Effect,
    schema: &mut LegacyRawSchema<'_>,
) {
    let EffectKind::Exotic { raw, .. } = &effect.kind else {
        return;
    };
    let projected =
        project_unknown_raw_to_property(&raw.kiwi_bytes, raw.metadata.as_ref(), "Effect", schema);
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
}

fn hash_node_legacy_raw(canonical: &NodeRecord, schema: &mut LegacyRawSchema<'_>) -> String {
    if !node_has_legacy_raw(canonical) {
        return sha256_canonical_json(canonical);
    }
    let Ok(mut root) = to_property_value(canonical) else {
        return sha256_canonical_json(canonical);
    };
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(fills) = root_obj
            .get_mut("fills")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, paint) in fills.iter_mut().zip(&canonical.fills) {
                rewrite_paint_raw(prop, paint, schema);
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
                    rewrite_paint_raw(paint_prop, &stroke.paint, schema);
                }
            }
        }
        if let Some(effects) = root_obj
            .get_mut("effects")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, effect) in effects.iter_mut().zip(&canonical.effects) {
                rewrite_effect_raw(prop, effect, schema);
            }
        }
        if let Some(overrides) = root_obj
            .get_mut("instance_overrides")
            .and_then(PropertyValue::as_array_mut)
        {
            for (ov_prop, ov) in overrides.iter_mut().zip(&canonical.instance_overrides) {
                if let OverrideValue::Fills(paints) = &ov.value
                    && let Some(fills_arr) = ov_prop
                        .as_object_mut()
                        .and_then(|obj| obj.get_mut("value"))
                        .and_then(PropertyValue::as_object_mut)
                        .and_then(|val_obj| val_obj.get_mut("Fills"))
                        .and_then(PropertyValue::as_array_mut)
                {
                    for (prop, paint) in fills_arr.iter_mut().zip(paints) {
                        rewrite_paint_raw(prop, paint, schema);
                    }
                }
            }
        }
    }
    sha256_canonical_json(&root)
}

fn hash_style_legacy_raw(canonical: &SharedStyle, schema: &mut LegacyRawSchema<'_>) -> String {
    if !style_has_legacy_raw(canonical) {
        return sha256_canonical_json(canonical);
    }
    let Ok(mut root) = to_property_value(canonical) else {
        return sha256_canonical_json(canonical);
    };
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(paints) = root_obj
            .get_mut("paints")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, paint) in paints.iter_mut().zip(&canonical.paints) {
                rewrite_paint_raw(prop, paint, schema);
            }
        }
        if let Some(effects) = root_obj
            .get_mut("effects")
            .and_then(PropertyValue::as_array_mut)
        {
            for (prop, effect) in effects.iter_mut().zip(&canonical.effects) {
                rewrite_effect_raw(prop, effect, schema);
            }
        }
    }
    sha256_canonical_json(&root)
}

fn canonicalize_token_ref_str(
    tok: &mut String,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    let raw = tok.strip_prefix('$').unwrap_or(tok.as_str());
    if let Some((col, var)) = split_doc_collection_var(doc_collections, raw) {
        *tok = format!("{col}.{var}");
    } else if raw.len() != tok.len() {
        *tok = raw.to_owned();
    }
}

fn canonicalize_paint_token_refs(
    paint: &mut crate::ir::Paint,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => canonicalize_token_ref_str(tok, doc_collections),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    canonicalize_token_ref_str(tok, doc_collections);
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Video { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Custom { .. } => {}
    }
}

fn canonicalize_node_token_refs(
    node: &mut NodeRecord,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    for paint in &mut node.fills {
        canonicalize_paint_token_refs(paint, doc_collections);
    }
    for stroke in &mut node.strokes {
        canonicalize_paint_token_refs(&mut stroke.paint, doc_collections);
    }
    if let Some(text) = &mut node.text {
        if let Some(tok) = &mut text.default_style.color_token {
            canonicalize_token_ref_str(tok, doc_collections);
        }
        for run in &mut text.runs {
            if let Some(tok) = &mut run.style.color_token {
                canonicalize_token_ref_str(tok, doc_collections);
            }
        }
    }
    for tok in node.variable_bindings.fields.values_mut() {
        canonicalize_token_ref_str(tok, doc_collections);
    }
    for ov in &mut node.instance_overrides {
        if let crate::ir::OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                canonicalize_paint_token_refs(paint, doc_collections);
            }
        }
    }
}

fn canonicalize_variable_def(
    var_def: &mut VariableDef,
    doc_collections: &BTreeMap<String, VariableCollection>,
    col_name: &str,
) {
    for val in var_def.values_by_mode.values_mut() {
        if let VariableValue::Alias { collection, name } = val {
            canonicalize_variable_alias(doc_collections, col_name, collection, name);
        }
    }
    var_def.normalize();
}

fn canonicalize_variable_alias(
    doc_collections: &BTreeMap<String, VariableCollection>,
    current_col_name: &str,
    collection: &mut String,
    name: &mut String,
) {
    if let Some(stripped) = collection.strip_prefix('$') {
        *collection = stripped.to_owned();
    }
    if let Some(stripped) = name.strip_prefix('$') {
        *name = stripped.to_owned();
    }
    if collection.is_empty() {
        if let Some((c, v)) = split_doc_collection_var(doc_collections, name) {
            *collection = c;
            *name = v;
        } else if !name.contains('.') {
            *collection = current_col_name.to_owned();
        }
    } else if let Some(local_col) = doc_collections
        .get(collection.as_str())
        .or_else(|| doc_collections.values().find(|c| c.name == *collection))
    {
        let has_var = local_col.variables.contains_key(name.as_str())
            || local_col.variables.values().any(|v| v.name == *name);
        if !has_var && let Some((c, v)) = split_doc_collection_var(doc_collections, name) {
            *collection = c;
            *name = v;
        }
    }
}

fn split_doc_collection_var(
    doc_collections: &BTreeMap<String, VariableCollection>,
    raw: &str,
) -> Option<(String, String)> {
    let mut best_exact: Option<(usize, String, String)> = None;
    let mut best_prefix: Option<(usize, String, String)> = None;

    for (col_key, col) in doc_collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            let Some(rest) = crate::linker::strip_collection_prefix(raw, prefix) else {
                continue;
            };
            let prefix_len = prefix.len();
            let exact_var = if col.variables.contains_key(rest) {
                Some(rest.to_owned())
            } else {
                col.variables
                    .iter()
                    .find(|(_, v)| v.name == rest)
                    .map(|(vk, _)| vk.clone())
            };
            if let Some(var_key) = exact_var {
                if best_exact
                    .as_ref()
                    .is_none_or(|(best_len, _, _)| prefix_len > *best_len)
                {
                    best_exact = Some((prefix_len, col_key.clone(), var_key));
                }
            } else if best_prefix
                .as_ref()
                .is_none_or(|(best_len, _, _)| prefix_len > *best_len)
            {
                best_prefix = Some((prefix_len, col_key.clone(), rest.to_owned()));
            }
        }
    }

    best_exact.or(best_prefix).map(|(_, c, v)| (c, v))
}

pub fn populate_baseline_digests(preserved: &mut PreservedFigData, doc: &AkDesignDocument) {
    sync_preserved_color_profile(preserved, doc);
    let digests = compute_baseline_digests(doc);
    preserved.baseline_node_digests = digests.nodes;
    preserved.baseline_collection_digests = digests.collections;
    preserved.baseline_variable_digests = digests.variables;
    preserved.baseline_style_digests = digests.styles;
}

pub(super) fn sync_preserved_color_profile(
    preserved: &mut PreservedFigData,
    doc: &AkDesignDocument,
) {
    if doc.color_profile != DocumentColorProfile::Srgb
        || preserved.color_profile == DocumentColorProfile::Srgb
    {
        preserved.color_profile = doc.color_profile;
    }
}

pub(super) fn has_any_baselines(preserved: &PreservedFigData) -> bool {
    !preserved.baseline_node_digests.is_empty()
        || !preserved.baseline_collection_digests.is_empty()
        || !preserved.baseline_variable_digests.is_empty()
        || !preserved.baseline_style_digests.is_empty()
}

pub(super) fn lookup_baseline_for_wg(
    wg: WireGuid,
    preferred_id: &NodeId,
    wg_to_old_ids: &BTreeMap<WireGuid, Vec<NodeId>>,
    source_nodes: &BTreeMap<NodeId, String>,
) -> Option<(NodeId, String)> {
    if let Some(old_ids) = wg_to_old_ids.get(&wg) {
        if old_ids.contains(preferred_id)
            && let Some(digest) = source_nodes.get(preferred_id)
        {
            return Some((preferred_id.clone(), digest.clone()));
        }
        for old_id in old_ids {
            if let Some(digest) = source_nodes.get(old_id) {
                return Some((old_id.clone(), digest.clone()));
            }
        }
    }
    None
}

pub(super) fn reconcile_preserved_baselines(
    out: &mut PreservedFigData,
    doc: &AkDesignDocument,
    project: Option<&SplitProject>,
    source_baselines: &BaselineDigests,
    indices: &OldNodeIndices,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
) {
    let mut explicitly_claimed_wgs: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        if let Some(wg) = node.wire_guid {
            explicitly_claimed_wgs
                .entry(wg)
                .or_insert_with(|| node_id.clone());
        }
    }

    let mut new_source_to_wire: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    let active_page_ids: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    for page in &doc.pages {
        let direct_wg = out.source_to_wire.get(&page.id).copied().or_else(|| {
            project
                .and_then(|p| p.preservation.as_deref())
                .and_then(|pp| pp.source_to_wire.get(&page.id).copied())
        });
        if let Some(wg) = direct_wg {
            new_source_to_wire.insert(page.id.clone(), wg);
        } else if let Some(old_page_id) = indices.old_page_name_to_id.get(&page.name)
            && !active_page_ids.contains(old_page_id)
            && let Some(wg) = out.source_to_wire.get(old_page_id).copied().or_else(|| {
                project
                    .and_then(|p| p.preservation.as_deref())
                    .and_then(|pp| pp.source_to_wire.get(old_page_id).copied())
            })
        {
            new_source_to_wire.insert(page.id.clone(), wg);
        }
    }

    let is_wg_claimed_by_other = |wg: WireGuid, target_id: &NodeId| -> bool {
        explicitly_claimed_wgs
            .get(&wg)
            .is_some_and(|owner| owner != target_id)
    };
    let is_old_id_claimed_by_other = |old_id: &NodeId, target_id: &NodeId| -> bool {
        indices
            .old_id_to_wg
            .get(old_id)
            .is_some_and(|&wg| is_wg_claimed_by_other(wg, target_id))
    };

    let strict_wire_records = !out.raw_node_changes.is_empty();
    let mut new_baseline_nodes: BTreeMap<NodeId, String> = BTreeMap::new();

    for (new_id, node) in &doc.nodes {
        let (resolved_wg, matched_old_id, matched_digest) = if let Some(wg) = node.wire_guid {
            if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, &source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                let fallback_old_id = indices
                    .wg_to_old_ids
                    .get(&wg)
                    .and_then(|ids| ids.first().cloned());
                let fallback_digest =
                    if fallback_old_id.is_none() && !indices.old_id_to_wg.contains_key(new_id) {
                        source_baselines.nodes.get(new_id).cloned()
                    } else {
                        None
                    };
                let matched_id =
                    fallback_old_id.or_else(|| fallback_digest.as_ref().map(|_| new_id.clone()));
                (Some(wg), matched_id, fallback_digest)
            }
        } else if let Some(&wg) = indices.old_id_to_wg.get(new_id)
            && !is_wg_claimed_by_other(wg, new_id)
        {
            if let Some(digest) = source_baselines.nodes.get(new_id) {
                (Some(wg), Some(new_id.clone()), Some(digest.clone()))
            } else if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, &source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                (Some(wg), Some(new_id.clone()), None)
            }
        } else if let Some(sid) = &node.source_id
            && let Some(old_id) = indices.old_source_id_to_old_id.get(sid)
            && !doc.nodes.contains_key(old_id)
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).cloned().or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        &source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id.clone()), digest)
        } else if !is_old_id_claimed_by_other(new_id, new_id)
            && let Some(digest) = source_baselines.nodes.get(new_id)
        {
            (None, Some(new_id.clone()), Some(digest.clone()))
        } else {
            (None, None, None)
        };

        if let Some(digest) = matched_digest
            && (!strict_wire_records
                || resolved_wg.is_some_and(|wg| has_retained_wire_record(out, wg)))
        {
            new_baseline_nodes.insert(new_id.clone(), digest);
        }

        if let Some(wg) = resolved_wg {
            let was_renamed = matched_old_id
                .as_ref()
                .is_some_and(|old_id| old_id != new_id);
            if tracked_source_to_wire_guids.contains(&wg)
                || has_retained_wire_record(out, wg)
                || was_renamed
            {
                new_source_to_wire.insert(new_id.clone(), wg);
            }
        }
    }

    let strict_collection_records = !out.raw_node_changes.is_empty()
        || out
            .resource_guids
            .keys()
            .any(|k| k.starts_with("collection:"))
        || !out.mode_order.is_empty();
    let mut new_baseline_collections = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        if let Some(digest) = source_baselines.collections.get(col_key)
            && (!strict_collection_records
                || has_retained_collection_record(out, col_key, &col.name))
        {
            new_baseline_collections.insert(col_key.clone(), digest.clone());
        }
    }

    let strict_variable_records = !out.raw_node_changes.is_empty()
        || out
            .resource_guids
            .keys()
            .any(|k| k.starts_with("variable:"));
    let mut new_baseline_variables = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let composite = format!("{col_key}.{var_key}");
            if let Some(digest) = source_baselines.variables.get(&composite)
                && (!strict_variable_records
                    || has_retained_variable_record(
                        out,
                        col_key,
                        &col.name,
                        var_key,
                        &var_def.name,
                    ))
            {
                new_baseline_variables.insert(composite, digest.clone());
            }
        }
    }

    let strict_style_records = !out.raw_node_changes.is_empty()
        || out.resource_guids.keys().any(|k| k.starts_with("style:"));
    let mut new_baseline_styles = BTreeMap::new();
    for (style_key, style) in &doc.styles {
        if let Some(digest) = source_baselines.styles.get(style_key)
            && (!strict_style_records || has_retained_style_record(out, style_key, &style.name))
        {
            new_baseline_styles.insert(style_key.clone(), digest.clone());
        }
    }

    out.source_to_wire = new_source_to_wire;
    out.baseline_node_digests = new_baseline_nodes;
    out.baseline_collection_digests = new_baseline_collections;
    out.baseline_variable_digests = new_baseline_variables;
    out.baseline_style_digests = new_baseline_styles;
    sync_preserved_color_profile(out, doc);
}
