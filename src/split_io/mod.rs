//! Split-project import, component extraction, preservation sidecars, and `.fig` sync-back.
//!
//! Converts imported `.fig` documents into single-file or multi-file `.akd` edit plans
//! ([`plan_single_file_import_with_limits`], [`split_import_with_limits`]), merges edits from
//! an external `.fig` back into split modules ([`sync_back_with_limits`]), extracts reusable
//! components ([`extract_component_with_limits`]), and builds preservation sidecars
//! ([`serialize_fig_envelope_sidecar`]). Naming helpers ([`is_kebab_case`], [`is_pascal_case`],
//! [`to_kebab_case`], [`disambiguate_filename`], [`disambiguate_source_id`]) enforce project
//! conventions; source and asset caps fail with [`crate::error::DesignError::LimitExceeded`]
//! or [`crate::error::DesignError::Validation`].

pub mod baselines;
pub mod envelope;
pub mod extract;
mod gitignore;
mod readable;
pub mod split_import;
pub mod sync_back;

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    FilePrecondition, ModuleKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind,
    ParsedModule, SourceId, is_valid_source_id,
};
use crate::linker::graph::is_synthetic_default_page;
use crate::source_path::strip_source_ext;

pub(crate) use crate::ir::hash::sha256_canonical_json;
pub use baselines::{
    BaselineDigests, compute_baseline_digests, compute_legacy_baseline_digests,
    populate_baseline_digests,
};
pub use envelope::{serialize_fig_envelope_sidecar, serialize_sync_back_fig_envelope_sidecar};
pub use extract::{extract_component, extract_component_with_limits};
pub(crate) use gitignore::PROJECT_GITIGNORE;
pub use gitignore::plan_project_gitignore;
pub use readable::unreadable_texts;
pub use split_import::{
    plan_single_file_import, plan_single_file_import_with_limits, split_import,
    split_import_with_digests, split_import_with_limits,
};
pub use sync_back::sync_back_with_assets as plan_sync_back_with_assets;
pub use sync_back::{
    sync_back, sync_back_with_assets, sync_back_with_limits, validate_merged_modules,
};

/// The pages that `module` really has: the parser gives every file with top-level nodes a placeholder page, which only a page file or a single file may use.
fn declared_pages(module: &ParsedModule) -> impl Iterator<Item = &PageMeta> {
    let pages = &module.document.pages;
    let is_placeholder = |page: &PageMeta| is_synthetic_default_page(module, page);
    let keeps_placeholder = match module.kind {
        ModuleKind::Page => true,
        ModuleKind::SingleFile => pages.iter().all(is_placeholder),
        ModuleKind::Component | ModuleKind::Screen | ModuleKind::Token | ModuleKind::Theme => false,
    };
    pages
        .iter()
        .filter(move |page| keeps_placeholder || !is_synthetic_default_page(module, page))
}

/// Returns `true` if `s` is non-empty ASCII kebab-case starting with a lowercase letter.
pub fn is_kebab_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Returns `true` if `s` is non-empty ASCII PascalCase starting with an uppercase letter.
pub fn is_pascal_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric())
}

/// Converts `input` into ASCII kebab-case, returning `"item"` when empty or prefixing `"n-"` if it starts with a digit.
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

/// Normalizes `base` to kebab-case, appends `-2`, `-3`, ... until unique in `used`, and inserts the result.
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

/// Normalizes `base` to a dot-kebab-case [`SourceId`], appends `-2`, `-3`, ... until unique in `used`, and inserts it.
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

pub(crate) fn check_source_size_with_limit(
    actual_len: usize,
    max_source_bytes: usize,
    limit_label: &'static str,
) -> DesignResult<()> {
    if actual_len > max_source_bytes {
        return Err(DesignError::LimitExceeded {
            limit: limit_label,
            actual: actual_len as u64,
            max: max_source_bytes as u64,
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
        OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
            paints.iter().any(paint_uses_token)
        }
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Property(_)
        | OverrideValue::ComponentSwap(_)
        | OverrideValue::Opacity(_)
        | OverrideValue::Size { .. }
        | OverrideValue::Layer(_) => false,
    })
}

/// Where an import puts all collections and styles.
pub(crate) const TOKENS_MODULE: &str = "tokens/tokens.akd";

pub(crate) fn is_tokens_module(rel_path: &str) -> bool {
    strip_source_ext(rel_path) == Some("tokens/tokens")
}

pub(crate) fn module_alias_from_path(rel_path: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = strip_source_ext(file_name).unwrap_or(file_name);
    if is_kebab_case(stem) {
        stem.to_owned()
    } else {
        to_kebab_case(stem)
    }
}
