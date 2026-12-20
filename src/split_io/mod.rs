pub mod extract;
pub mod split_import;
pub mod sync_back;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, FilePrecondition, NodeId, NodeRecord, OverrideValue,
    Paint, PaintKind, PreservedFigData, SourceId, VariableCollection, VariableDef, VariableMode,
    VariableValue, is_valid_source_id,
};
use crate::limits::MAX_SOURCE_BYTES;

pub use extract::extract_component;
pub use split_import::{plan_single_file_import, split_import, split_import_with_digests};
pub use sync_back::sync_back_with_assets as plan_sync_back_with_assets;
pub use sync_back::{sync_back, sync_back_with_assets, validate_merged_modules};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaselineDigests {
    pub nodes: BTreeMap<NodeId, String>,
    pub collections: BTreeMap<String, String>,
    pub variables: BTreeMap<String, String>,
    pub styles: BTreeMap<String, String>,
}

pub fn compute_baseline_digests(doc: &AkDesignDocument) -> BaselineDigests {
    let mut nodes = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        let mut canonical = node.clone();
        canonical.normalize();
        canonical.order_key = String::new();
        canonical.wire_guid = None;
        canonical.source_id = None;
        if canonical
            .parent
            .as_ref()
            .is_some_and(|pid| !doc.nodes.contains_key(pid))
        {
            canonical.parent = None;
        }
        nodes.insert(node_id.clone(), sha256_canonical_json(&canonical));
    }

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

    let mut styles = BTreeMap::new();
    for (style_name, style) in &doc.styles {
        let mut canonical_style = style.clone();
        canonical_style.normalize();
        styles.insert(style_name.clone(), sha256_canonical_json(&canonical_style));
    }

    BaselineDigests {
        nodes,
        collections,
        variables,
        styles,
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
            let Some(rest) = raw
                .strip_prefix(prefix)
                .and_then(|tail| tail.strip_prefix('.'))
            else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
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
    if doc.color_profile != DocumentColorProfile::Srgb
        || preserved.color_profile == DocumentColorProfile::Srgb
    {
        preserved.color_profile = doc.color_profile;
    }
    let digests = compute_baseline_digests(doc);
    preserved.baseline_node_digests = digests.nodes;
    preserved.baseline_collection_digests = digests.collections;
    preserved.baseline_variable_digests = digests.variables;
    preserved.baseline_style_digests = digests.styles;
}

pub fn serialize_fig_envelope_sidecar(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
) -> DesignResult<Vec<u8>> {
    let mut out = preserved.clone();
    populate_baseline_digests(&mut out, doc);
    let canonical_value = serde_json::to_value(&out).map_err(|err| {
        DesignError::Codec(format!(
            "failed to encode fig envelope sidecar value: {err}"
        ))
    })?;
    serde_json::to_vec_pretty(&canonical_value).map_err(|err| {
        DesignError::Codec(format!("failed to serialize fig envelope sidecar: {err}"))
    })
}

pub fn is_kebab_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn is_pascal_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric())
}

pub fn to_kebab_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut prev_was_sep = true;

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !prev_was_sep && !out.is_empty() {
                out.push('-');
                prev_was_sep = true;
            }
            continue;
        }
        if ch.is_ascii_uppercase() && idx > 0 {
            let prev = chars[idx - 1];
            let next_is_lower = chars
                .get(idx + 1)
                .is_some_and(|next| next.is_ascii_lowercase());
            let boundary = (prev.is_ascii_lowercase() || prev.is_ascii_digit())
                || (prev.is_ascii_uppercase() && next_is_lower);
            if boundary && !prev_was_sep && !out.is_empty() {
                out.push('-');
            }
        }
        out.push(ch.to_ascii_lowercase());
        prev_was_sep = false;
    }

    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return "item".to_owned();
    }
    if out.as_bytes()[0].is_ascii_digit() {
        return format!("n-{out}");
    }
    out
}

pub fn disambiguate_filename(base: &str, used: &mut BTreeSet<String>) -> String {
    let stem = if is_kebab_case(base) {
        base.to_owned()
    } else {
        to_kebab_case(base)
    };
    if used.insert(stem.clone()) {
        return stem;
    }
    let mut suffix = 2_u32;
    loop {
        let candidate = format!("{stem}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

pub fn disambiguate_source_id(base: &str, used: &mut BTreeSet<String>) -> SourceId {
    let stem = if is_valid_source_id(base) {
        base.to_owned()
    } else {
        let segments: Vec<String> = base
            .split('.')
            .filter(|seg| !seg.trim().is_empty())
            .map(to_kebab_case)
            .collect();
        if segments.is_empty() {
            to_kebab_case(base)
        } else {
            segments.join(".")
        }
    };
    if used.insert(stem.clone()) {
        return SourceId::new_unchecked(stem);
    }
    let mut suffix = 2_u32;
    loop {
        let candidate = format!("{stem}-{suffix}");
        if used.insert(candidate.clone()) {
            return SourceId::new_unchecked(candidate);
        }
        suffix = suffix.saturating_add(1);
    }
}

pub(crate) fn sha256_canonical_json<T: Serialize + Debug>(value: &T) -> String {
    let bytes = serde_json::to_value(value)
        .and_then(|val| serde_json::to_vec(&val))
        .unwrap_or_else(|_| format!("{value:?}").into_bytes());
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(crate) fn precondition_for(
    rel_path: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> FilePrecondition {
    existing_digests
        .get(rel_path)
        .map_or(FilePrecondition::Absent, FilePrecondition::from_digest)
}

pub(crate) fn require_existing_precondition(
    rel_path: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<FilePrecondition> {
    existing_digests
        .get(rel_path)
        .map(FilePrecondition::from_digest)
        .ok_or_else(|| {
            DesignError::Validation(format!(
                "missing existing file digest precondition for `{rel_path}`"
            ))
        })
}

pub(crate) fn check_source_size(actual_len: usize, limit_label: &'static str) -> DesignResult<()> {
    if actual_len > MAX_SOURCE_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: limit_label,
            actual: actual_len as u64,
            max: MAX_SOURCE_BYTES as u64,
        });
    }
    Ok(())
}

pub(crate) fn paint_uses_token(paint: &Paint) -> bool {
    match &paint.kind {
        PaintKind::Solid { token_ref, .. } => token_ref.is_some(),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            stops.iter().any(|stop| stop.token_ref.is_some())
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => false,
    }
}

pub(crate) fn node_uses_tokens_or_styles(node: &NodeRecord) -> bool {
    if !node.variable_bindings.fields.is_empty()
        || !node.pinned_modes.is_empty()
        || !node.style_refs.is_empty()
    {
        return true;
    }
    if node.fills.iter().any(paint_uses_token) {
        return true;
    }
    if node
        .strokes
        .iter()
        .any(|stroke| paint_uses_token(&stroke.paint))
    {
        return true;
    }
    if let Some(text) = &node.text
        && (text.default_style.color_token.is_some()
            || text.runs.iter().any(|run| run.style.color_token.is_some()))
    {
        return true;
    }
    node.instance_overrides.iter().any(|ov| match &ov.value {
        OverrideValue::Fills(paints) => paints.iter().any(paint_uses_token),
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Property(_) => false,
    })
}

pub(crate) fn module_alias_from_path(rel_path: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file_name.strip_suffix(".akdesign").unwrap_or(file_name);
    if is_kebab_case(stem) {
        stem.to_owned()
    } else {
        to_kebab_case(stem)
    }
}
