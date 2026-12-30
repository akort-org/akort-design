use std::borrow::Cow;
use std::collections::BTreeMap;

#[path = "baselines_legacy.rs"]
mod baselines_legacy;

use super::sha256_canonical_json;
use super::token_refs::{edit_node_token_refs, edit_ref_base, edit_style_token_refs};
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, LayoutGuide, NodeId, NodeRecord, Paint, PaintKind,
    PreservedFigData, SharedStyle, SharedStyleKind, VariableCollection, VariableDef, VariableMode,
    VariableValue, WireGuid,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::vcs::token_refs::ref_base;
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
    pub(super) nodes: &'a BTreeMap<NodeId, String>,
    pub(super) collections: &'a BTreeMap<String, String>,
    pub(super) variables: &'a BTreeMap<String, String>,
    pub(super) styles: &'a BTreeMap<String, String>,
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
    let styles = compute_style_digests(doc, &doc.styles, DigestMode::Current, &mut schema);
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
    let styles = compute_style_digests(
        doc,
        &doc.styles,
        DigestMode::LegacyPreTokenCanonV1,
        &mut schema,
    );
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
        styles: legacy_style_candidates(doc, &doc.styles, &mut schema),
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
    styles: &BTreeMap<String, SharedStyle>,
    schema: &mut LegacyRawSchema<'_>,
) -> BTreeMap<String, Vec<String>> {
    merge_digest_candidates(
        LEGACY_DIGEST_MODES.map(|mode| compute_style_digests(doc, styles, mode, schema)),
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
    own_styles: &BTreeMap<String, SharedStyle>,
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
    let mut styles_of_doc = own_styles.values();
    let raw_style_paints = styles_of_doc
        .any(|style| is_sampled(style) || lacks_text_paint(style))
        .then(|| {
            doc.preserved
                .as_deref()
                .map(crate::kiwi::convert::RawStylePaintDecoder::new)
        })
        .flatten();
    for (style_name, style) in own_styles {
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
            edit_style_token_refs(&mut canonical_style, &mut |token| {
                canonicalize_token_ref_str(token, &doc.collections);
            });
            canonicalize_guide_token_refs(&mut canonical_style.guides, &doc.collections);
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
    edit_ref_base(tok, |base| {
        let raw = base.strip_prefix('$').unwrap_or(base);
        split_doc_collection_var(doc_collections, raw)
            .map_or_else(|| raw.to_owned(), |(col, var)| format!("{col}.{var}"))
    });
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
    edit_node_token_refs(node, &mut |token| {
        canonicalize_token_ref_str(token, doc_collections);
    });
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
    let base = ref_base(name);
    let mut renamed = None;
    if collection.is_empty() {
        if let Some((c, v)) = split_doc_collection_var(doc_collections, base) {
            *collection = c;
            renamed = Some(v);
        } else if !base.contains('.') {
            *collection = current_col_name.to_owned();
        }
    } else if let Some(local_col) = doc_collections
        .get(collection.as_str())
        .or_else(|| doc_collections.values().find(|c| c.name == *collection))
    {
        let has_var = local_col.variables.contains_key(base)
            || local_col.variables.values().any(|v| v.name == base);
        if !has_var && let Some((c, v)) = split_doc_collection_var(doc_collections, base) {
            *collection = c;
            renamed = Some(v);
        }
    }
    if let Some(renamed) = renamed {
        edit_ref_base(name, |_| renamed);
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

/// Like [`initial_baselines`], remapping `source_to_wire` keys through `id_remap`.
pub(super) fn initial_baselines_remapped(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
    id_remap: &BTreeMap<NodeId, NodeId>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<ReconciledBaselines<'static>>> {
    let mut meter = HeapMeter::new(budget)?;
    meter.charge(document_digest_bytes(doc))?;
    let digests = compute_baseline_digests(doc);
    let mut source_to_wire: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    for (old_id, &wg) in &preserved.source_to_wire {
        let final_id = id_remap.get(old_id).unwrap_or(old_id);
        meter.charge_insert(&source_to_wire, final_id.as_str().len())?;
        source_to_wire.insert(final_id.clone(), wg);
    }
    Ok(meter.finish(ReconciledBaselines {
        color_profile: synced_color_profile(preserved, doc),
        source_to_wire: Cow::Owned(source_to_wire),
        digests,
    }))
}

pub(super) fn synced_color_profile(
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
