pub mod extract;
pub mod split_import;
pub mod sync_back;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, FilePrecondition, NodeRecord, OverrideValue, Paint, PaintKind,
    PreservedFigData, SourceId, is_valid_source_id,
};
use crate::limits::MAX_SOURCE_BYTES;

pub use extract::extract_component;
pub use split_import::{plan_single_file_import, split_import, split_import_with_digests};
pub use sync_back::{sync_back, validate_merged_modules};

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct FigEnvelopeSidecar {
    #[serde(flatten)]
    pub preserved: PreservedFigData,
    #[serde(default)]
    pub modeled_node_digests: BTreeMap<String, String>,
    #[serde(default)]
    pub modeled_resource_digests: BTreeMap<String, String>,
}

// Manual Deserialize avoids serde flatten's Content buffer failing on PreservedFigData::blobs u32 map keys.
impl<'de> Deserialize<'de> for FigEnvelopeSidecar {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let modeled_node_digests = match map.remove("modeled_node_digests") {
            Some(val) => serde_json::from_value(val).map_err(serde::de::Error::custom)?,
            None => BTreeMap::new(),
        };
        let modeled_resource_digests = match map.remove("modeled_resource_digests") {
            Some(val) => serde_json::from_value(val).map_err(serde::de::Error::custom)?,
            None => BTreeMap::new(),
        };
        let preserved = serde_json::from_value(serde_json::Value::Object(map))
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            preserved,
            modeled_node_digests,
            modeled_resource_digests,
        })
    }
}

pub fn compute_modeled_digests(
    doc: &AkDesignDocument,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut node_digests = BTreeMap::new();
    for node in doc.nodes.values() {
        let mut normalized = node.clone();
        normalized.normalize();
        let key = node
            .wire_guid
            .or_else(|| {
                doc.preserved
                    .as_ref()
                    .and_then(|p| p.source_to_wire.get(&node.id).copied())
            })
            .map_or_else(|| node.id.as_str().to_owned(), |wg| wg.to_string());
        node_digests.insert(key, sha256_canonical_json(&normalized));
    }

    let mut resource_digests = BTreeMap::new();
    for (name, collection) in &doc.collections {
        let mut normalized = collection.clone();
        normalized.normalize();
        resource_digests.insert(
            format!("collection:{name}"),
            sha256_canonical_json(&normalized),
        );
    }
    for (name, style) in &doc.styles {
        let mut normalized = style.clone();
        normalized.normalize();
        resource_digests.insert(format!("style:{name}"), sha256_canonical_json(&normalized));
    }

    (node_digests, resource_digests)
}

pub fn serialize_fig_envelope_sidecar(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
) -> DesignResult<Vec<u8>> {
    let (modeled_node_digests, modeled_resource_digests) = compute_modeled_digests(doc);
    let sidecar = FigEnvelopeSidecar {
        preserved: preserved.clone(),
        modeled_node_digests,
        modeled_resource_digests,
    };
    let canonical_value = serde_json::to_value(sidecar).map_err(|err| {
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
