use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

#[path = "baselines_legacy.rs"]
mod baselines_legacy;

use super::envelope::{
    has_retained_collection_record, has_retained_style_record, has_retained_variable_record,
    has_retained_wire_record,
};
use super::{declared_pages, sha256_canonical_json};
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, LayoutGuide, ModuleKind, NodeId, NodeRecord,
    OverrideValue, Paint, PaintKind, PreservedFigData, SharedStyle, SharedStyleKind, SourceId,
    SplitProject, VariableCollection, VariableDef, VariableMode, VariableValue, WireGuid,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
pub(crate) use baselines_legacy::LegacyDigestMatcher;
use baselines_legacy::{
    LegacyRawSchema, hash_node_legacy_raw, hash_node_one_list, hash_style_capital_features,
    hash_style_legacy_raw,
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

const DIGEST_HEX_BYTES: usize = 64;

/// Same node layout estimate as `kiwi::stream`: a first leaf plus a fifth of a node per entry.
fn btree_map_bytes<K, V>(entries: usize) -> usize {
    if entries == 0 {
        return 0;
    }
    let node = 11 * (std::mem::size_of::<K>() + std::mem::size_of::<V>()) + 128;
    node.saturating_add(entries.saturating_mul(node.div_ceil(5)))
}

/// A value whose estimated heap bytes stay reserved for as long as it lives.
pub(super) struct Charged<T> {
    pub(super) value: T,
    _reservation: MemoryReservation,
}

/// Charges owned intermediates to the request budget before each allocation.
pub(super) struct HeapMeter {
    reservation: MemoryReservation,
}

impl HeapMeter {
    pub(super) fn new(budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            reservation: budget.try_reserve(0)?,
        })
    }

    pub(super) fn charge(&mut self, bytes: usize) -> DesignResult<()> {
        self.reservation
            .resize(self.reservation.bytes().saturating_add(bytes))
    }

    pub(super) fn charge_map<K, V>(&mut self, entries: usize) -> DesignResult<()> {
        self.charge(btree_map_bytes::<K, V>(entries))
    }

    pub(super) fn charge_insert<K, V>(
        &mut self,
        map: &BTreeMap<K, V>,
        entry_heap_bytes: usize,
    ) -> DesignResult<()> {
        let grown = btree_map_bytes::<K, V>(map.len().saturating_add(1))
            .saturating_sub(btree_map_bytes::<K, V>(map.len()));
        self.charge(grown.saturating_add(entry_heap_bytes))
    }

    pub(super) fn finish<T>(self, value: T) -> Charged<T> {
        Charged {
            value,
            _reservation: self.reservation,
        }
    }
}

/// Borrowed baseline digests that a reconcile pass reads from.
pub(super) struct SourceBaselines<'a> {
    nodes: &'a BTreeMap<NodeId, String>,
    collections: &'a BTreeMap<String, String>,
    variables: &'a BTreeMap<String, String>,
    styles: &'a BTreeMap<String, String>,
}

impl<'a> SourceBaselines<'a> {
    pub(super) fn from_preserved(preserved: &'a PreservedFigData) -> Self {
        Self {
            nodes: &preserved.baseline_node_digests,
            collections: &preserved.baseline_collection_digests,
            variables: &preserved.baseline_variable_digests,
            styles: &preserved.baseline_style_digests,
        }
    }

    pub(super) fn from_digests(digests: &'a BaselineDigests) -> Self {
        Self {
            nodes: &digests.nodes,
            collections: &digests.collections,
            variables: &digests.variables,
            styles: &digests.styles,
        }
    }
}

/// The parts of a [`PreservedFigData`] that a sidecar write replaces.
pub(super) struct ReconciledBaselines<'a> {
    pub(super) color_profile: DocumentColorProfile,
    pub(super) source_to_wire: Cow<'a, BTreeMap<NodeId, WireGuid>>,
    pub(super) digests: BaselineDigests,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DigestMode {
    Current,
    /// Before a text had a list for each line: one style for all, always written.
    LegacyOneListV3,
    LegacyPreHardeningV2,
    LegacyPreTokenCanonV1,
}

const LEGACY_DIGEST_MODES: [DigestMode; 3] = [
    DigestMode::LegacyOneListV3,
    DigestMode::LegacyPreHardeningV2,
    DigestMode::LegacyPreTokenCanonV1,
];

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
    let nodes = LEGACY_DIGEST_MODES.map(|mode| compute_node_digests(doc, mode, &mut schema));
    let (collections_v1, variables_v1) = compute_collection_and_variable_digests(doc);
    LegacyBaselineDigests {
        nodes: merge_digest_candidates(nodes),
        collections: collections_v1
            .into_iter()
            .map(|(k, d)| (k, vec![d]))
            .collect(),
        variables: variables_v1
            .into_iter()
            .map(|(k, d)| (k, vec![d]))
            .collect(),
        styles: legacy_style_candidates(doc, &mut schema),
    }
}

fn merge_digest_candidates<K: Ord>(of_modes: [BTreeMap<K, String>; 3]) -> BTreeMap<K, Vec<String>> {
    let mut out: BTreeMap<K, Vec<String>> = BTreeMap::new();
    for (k, d) in of_modes.into_iter().flatten() {
        let entry = out.entry(k).or_default();
        if !entry.contains(&d) {
            entry.push(d);
        }
    }
    out
}

pub(crate) fn compute_single_node_baseline_digest(
    doc: &AkDesignDocument,
    node: &NodeRecord,
) -> String {
    sha256_canonical_json(&canonical_node(doc, node, true))
}

/// `node` without the parts that a baseline digest ignores.
fn canonical_node(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    canonicalize_refs: bool,
) -> NodeRecord {
    let mut canonical = node.clone();
    if canonicalize_refs {
        canonicalize_node_token_refs(&mut canonical, &doc.collections);
    }
    canonical.normalize();
    canonical.order_key = String::new();
    canonical.wire_guid = None;
    canonical.source_id = None;
    canonical.explicit_layout = Default::default();
    if canonical
        .parent
        .as_ref()
        .is_some_and(|pid| !doc.nodes.contains_key(pid))
    {
        canonical.parent = None;
    }
    canonical
}

fn node_digest(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    mode: DigestMode,
    schema: &mut LegacyRawSchema<'_>,
) -> Option<String> {
    let canonicalize_refs = !matches!(mode, DigestMode::LegacyPreTokenCanonV1);
    let canonical = canonical_node(doc, node, canonicalize_refs);
    match mode {
        DigestMode::Current => Some(sha256_canonical_json(&canonical)),
        DigestMode::LegacyOneListV3 => hash_node_one_list(&canonical),
        DigestMode::LegacyPreHardeningV2 | DigestMode::LegacyPreTokenCanonV1 => {
            hash_node_legacy_raw(&canonical, schema)
        }
    }
}

fn compute_node_digests(
    doc: &AkDesignDocument,
    mode: DigestMode,
    schema: &mut LegacyRawSchema<'_>,
) -> BTreeMap<NodeId, String> {
    doc.nodes
        .iter()
        .filter_map(|(id, node)| Some((id.clone(), node_digest(doc, node, mode, schema)?)))
        .collect()
}

fn legacy_style_candidates(
    doc: &AkDesignDocument,
    schema: &mut LegacyRawSchema<'_>,
) -> BTreeMap<String, Vec<String>> {
    merge_digest_candidates(
        LEGACY_DIGEST_MODES.map(|mode| compute_style_digests(doc, mode, schema)),
    )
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
    let mut styles = BTreeMap::new();
    // The text never showed the paint of the sample layer that the file keeps for these.
    let is_sampled = |style: &SharedStyle| {
        !matches!(mode, DigestMode::Current)
            && style.paints.is_empty()
            && matches!(style.kind, SharedStyleKind::Effect | SharedStyleKind::Grid)
    };
    let lacks_text_paint = |style: &SharedStyle| {
        !canonicalize_refs && style.kind == SharedStyleKind::Text && style.paints.is_empty()
    };
    let mut styles_of_doc = doc.styles.values();
    let raw_style_paints = styles_of_doc
        .any(|style| is_sampled(style) || lacks_text_paint(style))
        .then(|| {
            doc.preserved
                .as_deref()
                .map(crate::kiwi::convert::RawStylePaintDecoder::new)
        })
        .flatten();
    for (style_name, style) in &doc.styles {
        let mut canonical_style = style.clone();
        if is_sampled(style)
            && let Some(sample) = raw_style_paints
                .as_ref()
                .and_then(|raw| raw.decode_fill_paints(style_name))
        {
            canonical_style.paints = sample;
        }
        if canonicalize_refs {
            if canonical_style.kind == SharedStyleKind::Text {
                canonical_style.paints.clear();
            }
            for paint in &mut canonical_style.paints {
                canonicalize_paint_token_refs(paint, &doc.collections);
            }
            canonicalize_guide_token_refs(&mut canonical_style.guides, &doc.collections);
            if let Some(ts) = &mut canonical_style.text_style
                && let Some(tok) = &mut ts.color_token
            {
                canonicalize_token_ref_str(tok, &doc.collections);
            }
        } else if lacks_text_paint(style) {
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
        let digest = match mode {
            DigestMode::Current => Some(sha256_canonical_json(&canonical_style)),
            DigestMode::LegacyOneListV3 => hash_style_capital_features(&canonical_style),
            DigestMode::LegacyPreHardeningV2 | DigestMode::LegacyPreTokenCanonV1 => {
                hash_style_legacy_raw(&canonical_style, schema)
            }
        };
        if let Some(digest) = digest {
            styles.insert(style_name.clone(), digest);
        }
    }
    styles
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

fn canonicalize_guide_token_refs(
    guides: &mut [LayoutGuide],
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    let tokens = guides
        .iter_mut()
        .flat_map(|guide| guide.tokens.values_mut());
    for token in tokens {
        canonicalize_token_ref_str(token, doc_collections);
    }
}

fn canonicalize_node_token_refs(
    node: &mut NodeRecord,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    if let Some(guides) = &mut node.guides {
        canonicalize_guide_token_refs(&mut guides.layout, doc_collections);
    }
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
        if let OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) = &mut ov.value {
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
    // Authoring metadata with no `.fig` wire field: a semantic-only edit must keep digests stable.
    var_def.semantic = None;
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

fn document_digest_bytes(doc: &AkDesignDocument) -> usize {
    fn digest_map_bytes(key_lens: impl Iterator<Item = usize>) -> usize {
        let (entries, heap) = key_lens.fold((0usize, 0usize), |(entries, heap), len| {
            (
                entries.saturating_add(1),
                heap.saturating_add(len).saturating_add(DIGEST_HEX_BYTES),
            )
        });
        btree_map_bytes::<String, String>(entries).saturating_add(heap)
    }
    let variable_key_lens = doc.collections.iter().flat_map(|(col_key, col)| {
        col.variables
            .keys()
            .map(move |var_key| col_key.len() + 1 + var_key.len())
    });
    digest_map_bytes(doc.nodes.keys().map(|id| id.as_str().len()))
        .saturating_add(digest_map_bytes(doc.collections.keys().map(String::len)))
        .saturating_add(digest_map_bytes(variable_key_lens))
        .saturating_add(digest_map_bytes(doc.styles.keys().map(String::len)))
}

pub(super) fn compute_charged_baseline_digests(
    doc: &AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BaselineDigests>> {
    let mut meter = HeapMeter::new(budget)?;
    meter.charge(document_digest_bytes(doc))?;
    Ok(meter.finish(compute_baseline_digests(doc)))
}

pub fn populate_baseline_digests(preserved: &mut PreservedFigData, doc: &AkDesignDocument) {
    preserved.color_profile = synced_color_profile(preserved, doc);
    let digests = compute_baseline_digests(doc);
    preserved.baseline_node_digests = digests.nodes;
    preserved.baseline_collection_digests = digests.collections;
    preserved.baseline_variable_digests = digests.variables;
    preserved.baseline_style_digests = digests.styles;
}

/// Borrowing counterpart of [`populate_baseline_digests`].
pub(super) fn initial_baselines<'a>(
    preserved: &'a PreservedFigData,
    doc: &AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<ReconciledBaselines<'a>>> {
    let Charged {
        value: digests,
        _reservation,
    } = compute_charged_baseline_digests(doc, budget)?;
    Ok(Charged {
        value: ReconciledBaselines {
            color_profile: synced_color_profile(preserved, doc),
            source_to_wire: Cow::Borrowed(&preserved.source_to_wire),
            digests,
        },
        _reservation,
    })
}

fn synced_color_profile(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
) -> DocumentColorProfile {
    if doc.color_profile != DocumentColorProfile::Srgb
        || preserved.color_profile == DocumentColorProfile::Srgb
    {
        doc.color_profile
    } else {
        preserved.color_profile
    }
}

pub(super) fn has_any_baselines(preserved: &PreservedFigData) -> bool {
    !preserved.baseline_node_digests.is_empty()
        || !preserved.baseline_collection_digests.is_empty()
        || !preserved.baseline_variable_digests.is_empty()
        || !preserved.baseline_style_digests.is_empty()
}

#[derive(Default)]
pub(super) struct OldNodeIndices<'a> {
    pub(super) old_id_to_wg: BTreeMap<&'a NodeId, WireGuid>,
    pub(super) wg_to_old_ids: BTreeMap<WireGuid, Vec<&'a NodeId>>,
    pub(super) old_source_id_to_old_id: BTreeMap<&'a SourceId, &'a NodeId>,
    pub(super) old_page_name_to_id: BTreeMap<&'a str, &'a NodeId>,
}

impl<'a> OldNodeIndices<'a> {
    fn track_wire_guid(
        &mut self,
        id: &'a NodeId,
        wg: WireGuid,
        meter: &mut HeapMeter,
    ) -> DesignResult<()> {
        const ID_REF_BYTES: usize = std::mem::size_of::<&NodeId>();
        if !self.old_id_to_wg.contains_key(id) {
            meter.charge_insert(&self.old_id_to_wg, 0)?;
            self.old_id_to_wg.insert(id, wg);
        }
        if let Some(ids) = self.wg_to_old_ids.get_mut(&wg) {
            if !ids.contains(&id) {
                meter.charge(2 * ID_REF_BYTES)?;
                ids.push(id);
            }
        } else {
            meter.charge_insert(&self.wg_to_old_ids, 4 * ID_REF_BYTES)?;
            self.wg_to_old_ids.insert(wg, vec![id]);
        }
        Ok(())
    }
}

pub(super) fn build_old_node_indices<'a>(
    preserved: &'a PreservedFigData,
    project: Option<&'a SplitProject>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<OldNodeIndices<'a>>> {
    let mut meter = HeapMeter::new(budget)?;
    let mut indices = OldNodeIndices::default();

    for (id, &wg) in &preserved.source_to_wire {
        indices.track_wire_guid(id, wg, &mut meter)?;
    }
    if let Some(proj) = project {
        if let Some(pp) = proj.preservation.as_deref() {
            for (id, &wg) in &pp.source_to_wire {
                indices.track_wire_guid(id, wg, &mut meter)?;
            }
        }
        for module in proj.modules.values() {
            if module.kind == ModuleKind::Theme {
                continue;
            }
            for page in declared_pages(module) {
                let name = page.name.as_str();
                if !name.is_empty() && !indices.old_page_name_to_id.contains_key(name) {
                    meter.charge_insert(&indices.old_page_name_to_id, 0)?;
                    indices.old_page_name_to_id.insert(name, &page.id);
                }
            }
            for (id, node) in &module.document.nodes {
                if let Some(wg) = node.wire_guid {
                    indices.track_wire_guid(id, wg, &mut meter)?;
                }
                if let Some(sid) = &node.source_id
                    && !indices.old_source_id_to_old_id.contains_key(sid)
                {
                    meter.charge_insert(&indices.old_source_id_to_old_id, 0)?;
                    indices.old_source_id_to_old_id.insert(sid, id);
                }
            }
        }
    }

    Ok(meter.finish(indices))
}

/// First node in document order that explicitly carries each wire GUID.
pub(super) fn claimed_wire_guids<'a>(
    doc: &'a AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BTreeMap<WireGuid, &'a NodeId>>> {
    let mut meter = HeapMeter::new(budget)?;
    let mut claimed: BTreeMap<WireGuid, &'a NodeId> = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        if let Some(wg) = node.wire_guid
            && !claimed.contains_key(&wg)
        {
            meter.charge_insert(&claimed, 0)?;
            claimed.insert(wg, node_id);
        }
    }
    Ok(meter.finish(claimed))
}

fn lookup_baseline_for_wg<'a>(
    wg: WireGuid,
    preferred_id: &'a NodeId,
    wg_to_old_ids: &BTreeMap<WireGuid, Vec<&'a NodeId>>,
    source_nodes: &'a BTreeMap<NodeId, String>,
) -> Option<(&'a NodeId, &'a String)> {
    let old_ids = wg_to_old_ids.get(&wg)?;
    if old_ids.contains(&preferred_id)
        && let Some(digest) = source_nodes.get(preferred_id)
    {
        return Some((preferred_id, digest));
    }
    old_ids
        .iter()
        .find_map(|&old_id| source_nodes.get(old_id).map(|digest| (old_id, digest)))
}

pub(super) fn reconcile_preserved_baselines(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
    project: Option<&SplitProject>,
    source_baselines: &SourceBaselines<'_>,
    indices: &OldNodeIndices<'_>,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<ReconciledBaselines<'static>>> {
    let mut meter = HeapMeter::new(budget)?;
    let explicitly_claimed_wgs = claimed_wire_guids(doc, budget)?;

    let mut new_source_to_wire: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    let active_page_ids: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    for page in &doc.pages {
        let direct_wg = preserved.source_to_wire.get(&page.id).copied().or_else(|| {
            project
                .and_then(|p| p.preservation.as_deref())
                .and_then(|pp| pp.source_to_wire.get(&page.id).copied())
        });
        if let Some(wg) = direct_wg {
            meter.charge_insert(&new_source_to_wire, page.id.as_str().len())?;
            new_source_to_wire.insert(page.id.clone(), wg);
        } else if let Some(&old_page_id) = indices.old_page_name_to_id.get(page.name.as_str())
            && !active_page_ids.contains(old_page_id)
            && let Some(wg) = preserved
                .source_to_wire
                .get(old_page_id)
                .copied()
                .or_else(|| {
                    project
                        .and_then(|p| p.preservation.as_deref())
                        .and_then(|pp| pp.source_to_wire.get(old_page_id).copied())
                })
        {
            meter.charge_insert(&new_source_to_wire, page.id.as_str().len())?;
            new_source_to_wire.insert(page.id.clone(), wg);
        }
    }

    let is_wg_claimed_by_other = |wg: WireGuid, target_id: &NodeId| -> bool {
        explicitly_claimed_wgs
            .value
            .get(&wg)
            .is_some_and(|&owner| owner != target_id)
    };
    let is_old_id_claimed_by_other = |old_id: &NodeId, target_id: &NodeId| -> bool {
        indices
            .old_id_to_wg
            .get(old_id)
            .is_some_and(|&wg| is_wg_claimed_by_other(wg, target_id))
    };

    let strict_wire_records = preserved.has_any_wire_records();
    let mut new_baseline_nodes: BTreeMap<NodeId, String> = BTreeMap::new();

    for (new_id, node) in &doc.nodes {
        let (resolved_wg, matched_old_id, matched_digest) = if let Some(wg) = node.wire_guid {
            if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                let fallback_old_id = indices
                    .wg_to_old_ids
                    .get(&wg)
                    .and_then(|ids| ids.first().copied());
                let fallback_digest =
                    if fallback_old_id.is_none() && !indices.old_id_to_wg.contains_key(new_id) {
                        source_baselines.nodes.get(new_id)
                    } else {
                        None
                    };
                let matched_id = fallback_old_id.or_else(|| fallback_digest.map(|_| new_id));
                (Some(wg), matched_id, fallback_digest)
            }
        } else if let Some(&wg) = indices.old_id_to_wg.get(new_id)
            && !is_wg_claimed_by_other(wg, new_id)
        {
            if let Some(digest) = source_baselines.nodes.get(new_id) {
                (Some(wg), Some(new_id), Some(digest))
            } else if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                (Some(wg), Some(new_id), None)
            }
        } else if let Some(sid) = &node.source_id
            && let Some(&old_id) = indices.old_source_id_to_old_id.get(sid)
            && !doc.nodes.contains_key(old_id)
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id), digest)
        } else if !is_old_id_claimed_by_other(new_id, new_id)
            && let Some(digest) = source_baselines.nodes.get(new_id)
        {
            (None, Some(new_id), Some(digest))
        } else {
            (None, None, None)
        };

        if let Some(digest) = matched_digest
            && (!strict_wire_records
                || resolved_wg.is_some_and(|wg| has_retained_wire_record(preserved, wg)))
        {
            meter.charge_insert(&new_baseline_nodes, new_id.as_str().len() + digest.len())?;
            new_baseline_nodes.insert(new_id.clone(), digest.clone());
        }

        if let Some(wg) = resolved_wg {
            let was_renamed = matched_old_id.is_some_and(|old_id| old_id != new_id);
            if tracked_source_to_wire_guids.contains(&wg)
                || has_retained_wire_record(preserved, wg)
                || was_renamed
            {
                meter.charge_insert(&new_source_to_wire, new_id.as_str().len())?;
                new_source_to_wire.insert(new_id.clone(), wg);
            }
        }
    }

    let strict_collection_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("collection:"))
        || !preserved.mode_order.is_empty();
    let mut new_baseline_collections: BTreeMap<String, String> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        if let Some(digest) = source_baselines.collections.get(col_key)
            && (!strict_collection_records
                || has_retained_collection_record(preserved, col_key, &col.name))
        {
            meter.charge_insert(&new_baseline_collections, col_key.len() + digest.len())?;
            new_baseline_collections.insert(col_key.clone(), digest.clone());
        }
    }

    let strict_variable_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("variable:"));
    let mut new_baseline_variables: BTreeMap<String, String> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let composite = format!("{col_key}.{var_key}");
            if let Some(digest) = source_baselines.variables.get(&composite)
                && (!strict_variable_records
                    || has_retained_variable_record(
                        preserved,
                        col_key,
                        &col.name,
                        var_key,
                        &var_def.name,
                    ))
            {
                meter.charge_insert(&new_baseline_variables, composite.len() + digest.len())?;
                new_baseline_variables.insert(composite, digest.clone());
            }
        }
    }

    let strict_style_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("style:"));
    let mut new_baseline_styles: BTreeMap<String, String> = BTreeMap::new();
    for (style_key, style) in &doc.styles {
        if let Some(digest) = source_baselines.styles.get(style_key)
            && (!strict_style_records
                || has_retained_style_record(preserved, style_key, &style.name))
        {
            meter.charge_insert(&new_baseline_styles, style_key.len() + digest.len())?;
            new_baseline_styles.insert(style_key.clone(), digest.clone());
        }
    }

    Ok(meter.finish(ReconciledBaselines {
        color_profile: synced_color_profile(preserved, doc),
        source_to_wire: Cow::Owned(new_source_to_wire),
        digests: BaselineDigests {
            nodes: new_baseline_nodes,
            collections: new_baseline_collections,
            variables: new_baseline_variables,
            styles: new_baseline_styles,
        },
    }))
}
