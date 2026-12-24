mod bake;
mod invalidation;
mod prepare;

pub(super) use bake::{BakeContext, bake_document};
pub use invalidation::compute_invalidation_closure;
pub(crate) use invalidation::stale_stored_text_nodes;
pub use prepare::build_prepared_render_data;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::assets::png_budget::read_bytes_budgeted;
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, CompiledFigArtifact, INTERNAL_COMPONENTS_PAGE_ID,
    LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, PageMeta, Paint,
    PaintKind, ResolvedView, SharedStyle, ThemeOverlay, VariableCollection, VariableValue,
    ViewportSpec,
};
use crate::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use crate::linker::{LinkedProject, build_cache_key_for_project, sha256_hex};

pub const COMPILER_VERSION: &str = concat!("akort-design-", env!("CARGO_PKG_VERSION"), "-r14");
pub const SCHEMA_VERSION: &str = "fig-kiwi-101";
pub const DESIGN_CACHE_DIR: &str = ".akort/design-cache";
const MAX_CACHE_DIAG_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidationReport {
    pub invalidated_nodes: BTreeSet<NodeId>,
    pub removed_nodes: BTreeSet<NodeId>,
    pub invalidated_collections: BTreeSet<String>,
    pub invalidated_variables: BTreeSet<String>,
    pub invalidated_styles: BTreeSet<String>,
    pub has_active_override: bool,
    pub is_clean_roundtrip: bool,
}

pub fn cache_rel_path(cache_key: &str) -> String {
    format!("{DESIGN_CACHE_DIR}/{cache_key}.fig")
}

pub(crate) fn cache_diag_rel_path(cache_key: &str) -> String {
    format!("{DESIGN_CACHE_DIR}/{cache_key}.diag.json")
}

pub(crate) fn write_cached_diagnostics(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    diagnostics: &[CapabilityDiagnostic],
) -> DesignResult<()> {
    let rel_path = cache_diag_rel_path(cache_key);
    if diagnostics.is_empty() {
        if fs.exists(&rel_path)? {
            fs.write_atomic(&rel_path, b"[]")?;
        }
        return Ok(());
    }
    let bytes = serde_json::to_vec(diagnostics).map_err(|err| {
        DesignError::Internal(format!("failed to serialize compile diagnostics: {err}"))
    })?;
    if bytes.len() > MAX_CACHE_DIAG_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_CACHE_DIAG_BYTES",
            actual: bytes.len() as u64,
            max: MAX_CACHE_DIAG_BYTES as u64,
        });
    }
    fs.write_atomic(&rel_path, &bytes)
}

pub(crate) fn read_cached_diagnostics(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<CapabilityDiagnostic>> {
    let rel_path = cache_diag_rel_path(cache_key);
    if !fs.exists(&rel_path)? {
        return Ok(Vec::new());
    }
    let (bytes, _res) = match read_bytes_budgeted(fs, &rel_path, MAX_CACHE_DIAG_BYTES, budget) {
        Ok(pair) => pair,
        Err(DesignError::NotFound(_)) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    match serde_json::from_slice::<Vec<CapabilityDiagnostic>>(&bytes) {
        Ok(diags) => Ok(diags),
        Err(err) => Ok(vec![CapabilityDiagnostic {
            code: "CompileCacheDiagnosticsCorrupt".to_owned(),
            node_id: None,
            message: format!("failed to parse cached compile diagnostics `{rel_path}`: {err}"),
        }]),
    }
}

pub fn compute_project_cache_key(
    linked: &LinkedProject,
    overlay: Option<&ThemeOverlay>,
    theme_sha256: Option<&str>,
    viewport: Option<&ViewportSpec>,
) -> DesignResult<String> {
    build_cache_key_for_project(
        linked,
        COMPILER_VERSION,
        SCHEMA_VERSION,
        overlay,
        theme_sha256,
        viewport,
    )
}

pub fn lookup_cached_fig(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
) -> DesignResult<Option<CompiledFigArtifact>> {
    let rel_path = cache_rel_path(cache_key);
    if !fs.exists(&rel_path)? {
        return Ok(None);
    }
    let (bytes_len, sha256) = match hash_cached_fig(fs, &rel_path) {
        Ok(hashed) => hashed,
        Err(DesignError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    Ok(Some(CompiledFigArtifact {
        path: rel_path,
        sha256,
        bytes_len,
        cache_hit: true,
    }))
}

/// Only a backend that cannot stream reads the file into memory, capped at `MAX_FIG_INPUT_BYTES`.
fn hash_cached_fig(fs: &dyn WorkspaceFs, rel_path: &str) -> DesignResult<(usize, String)> {
    if let Some(section) = fs.open_stream(rel_path)? {
        let digest = section.digest()?;
        return Ok((artifact_bytes_len(digest.len)?, digest.sha256));
    }
    let bytes = fs.read_bytes(rel_path, MAX_FIG_INPUT_BYTES)?;
    Ok((bytes.len(), sha256_hex(&bytes)))
}

pub(super) fn artifact_bytes_len(len: u64) -> DesignResult<usize> {
    usize::try_from(len).map_err(|_| DesignError::LimitExceeded {
        limit: "MAX_FIG_CONTAINER_BYTES",
        actual: len,
        max: usize::MAX as u64,
    })
}

pub fn store_cached_fig(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    fig_bytes: &[u8],
) -> DesignResult<CompiledFigArtifact> {
    if fig_bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: fig_bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }
    let rel_path = cache_rel_path(cache_key);
    fs.write_atomic(&rel_path, fig_bytes)?;
    Ok(CompiledFigArtifact {
        path: rel_path,
        sha256: sha256_hex(fig_bytes),
        bytes_len: fig_bytes.len(),
        cache_hit: false,
    })
}

pub(super) struct TokenInvalidationCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) invalidated_collections: &'a BTreeSet<String>,
    pub(super) whole_collection_invalidated: &'a BTreeSet<String>,
    pub(super) invalidated_variables: &'a BTreeSet<String>,
}

pub(super) fn is_auto_layout(node: &NodeRecord) -> bool {
    node.auto_layout
        .as_ref()
        .is_some_and(|al| al.mode != LayoutMode::None)
}

pub(super) fn find_collection<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = doc.collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.collections
        .iter()
        .find(|(_, c)| !c.name.is_empty() && c.name == name)
        .map(|(k, v)| (k.as_str(), v))
}

fn find_style<'a>(doc: &'a AkDesignDocument, name: &str) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = doc.styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.styles
        .iter()
        .find(|(_, s)| !s.name.is_empty() && s.name == name)
        .map(|(k, v)| (k.as_str(), v))
}

pub(super) fn is_non_default_mode(doc: &AkDesignDocument, col_name: &str, mode: &str) -> bool {
    match find_collection(doc, col_name) {
        Some((_, col)) => col.default_mode != mode,
        None => true,
    }
}

pub(super) fn strip_token_sigil(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim()
}

fn find_var_key_in_collection<'a>(col: &'a VariableCollection, name: &str) -> Option<&'a str> {
    if let Some((k, _)) = col.variables.get_key_value(name) {
        return Some(k.as_str());
    }
    col.variables
        .iter()
        .find(|(_, v)| !v.name.is_empty() && v.name == name)
        .map(|(k, _)| k.as_str())
}

pub(super) fn match_token_in_doc(doc: &AkDesignDocument, raw: &str) -> Vec<(String, String)> {
    let stripped = strip_token_sigil(raw);
    if stripped.is_empty() {
        return Vec::new();
    }

    let mut best_qualified: Option<(usize, String, String)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
            else {
                continue;
            };
            if let Some(var_key) = find_var_key_in_collection(col, rest)
                && best_qualified
                    .as_ref()
                    .is_none_or(|(best_len, _, _)| prefix.len() > *best_len)
            {
                best_qualified = Some((prefix.len(), col_key.clone(), var_key.to_owned()));
            }
        }
    }
    if let Some((_, col_key, var_key)) = best_qualified {
        return vec![(col_key, var_key)];
    }

    let mut bare_matches = Vec::new();
    for (col_key, col) in &doc.collections {
        if let Some(var_key) = find_var_key_in_collection(col, stripped) {
            bare_matches.push((col_key.clone(), var_key.to_owned()));
        }
    }
    bare_matches
}

fn resolve_alias_targets(
    doc: &AkDesignDocument,
    current_col_key: &str,
    collection: &str,
    name: &str,
) -> Vec<String> {
    let col_s = strip_token_sigil(collection);
    let name_s = strip_token_sigil(name);
    if name_s.is_empty() {
        return Vec::new();
    }

    if col_s.is_empty() {
        let matched = match_token_in_doc(doc, name_s);
        if !matched.is_empty() {
            return matched
                .into_iter()
                .map(|(c, v)| format!("{c}.{v}"))
                .collect();
        }
        let mut fallback = Vec::new();
        if !name_s.contains('.') && !name_s.contains('/') {
            fallback.push(format!("{current_col_key}.{name_s}"));
        }
        fallback.push(name_s.to_owned());
        if name_s.contains('/') {
            fallback.push(name_s.replace('/', "."));
        }
        return fallback;
    }

    if let Some((col_key, col)) = find_collection(doc, col_s)
        && let Some(var_key) = find_var_key_in_collection(col, name_s)
    {
        return vec![format!("{col_key}.{var_key}")];
    }
    let combined = format!("{col_s}.{name_s}");
    let matched = match_token_in_doc(doc, &combined);
    if !matched.is_empty() {
        return matched
            .into_iter()
            .map(|(c, v)| format!("{c}.{v}"))
            .collect();
    }
    vec![combined]
}

pub(super) fn propagate_variable_aliases(
    doc: &AkDesignDocument,
    invalidated_variables: &mut BTreeSet<String>,
) {
    let mut reverse_aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let dependent = format!("{col_key}.{var_key}");
            for val in var_def.values_by_mode.values() {
                if let VariableValue::Alias { collection, name } = val {
                    for target in resolve_alias_targets(doc, col_key, collection, name) {
                        reverse_aliases
                            .entry(target)
                            .or_default()
                            .push(dependent.clone());
                    }
                }
            }
        }
    }

    let mut queue: VecDeque<String> = invalidated_variables.iter().cloned().collect();
    while let Some(target) = queue.pop_front() {
        if let Some(dependents) = reverse_aliases.get(&target) {
            for dep in dependents {
                if invalidated_variables.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
    }
}

fn token_ref_is_invalidated(raw_ref: &str, ctx: &TokenInvalidationCtx<'_>) -> bool {
    let stripped = strip_token_sigil(raw_ref);
    if stripped.is_empty() {
        return false;
    }
    if ctx.invalidated_variables.contains(stripped) {
        return true;
    }
    if stripped.contains('/')
        && ctx
            .invalidated_variables
            .contains(&stripped.replace('/', "."))
    {
        return true;
    }

    let matches = match_token_in_doc(ctx.doc, raw_ref);
    if !matches.is_empty() {
        return matches.into_iter().any(|(col_key, var_key)| {
            ctx.whole_collection_invalidated.contains(&col_key)
                || ctx
                    .invalidated_variables
                    .contains(&format!("{col_key}.{var_key}"))
                || ctx.invalidated_variables.contains(&var_key)
        });
    }

    for col in ctx.whole_collection_invalidated {
        if let Some(rest) = stripped.strip_prefix(col.as_str())
            && (rest.starts_with('.') || rest.starts_with('/'))
        {
            return true;
        }
    }
    let dot_suffix = format!(".{stripped}");
    ctx.invalidated_variables
        .iter()
        .any(|var_key| var_key.ends_with(&dot_suffix))
}

fn paint_references_invalidated_token(paint: &Paint, ctx: &TokenInvalidationCtx<'_>) -> bool {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => token_ref_is_invalidated(tok, ctx),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => stops.iter().any(|stop| {
            stop.token_ref
                .as_deref()
                .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        }),
        _ => false,
    }
}

pub(super) fn style_references_invalidated_token(
    style: &SharedStyle,
    ctx: &TokenInvalidationCtx<'_>,
) -> bool {
    if style
        .paints
        .iter()
        .any(|paint| paint_references_invalidated_token(paint, ctx))
    {
        return true;
    }
    style
        .text_style
        .as_ref()
        .and_then(|ts| ts.color_token.as_deref())
        .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
}

fn style_ref_is_invalidated(
    style_ref: &str,
    doc: &AkDesignDocument,
    invalidated_styles: &BTreeSet<String>,
) -> bool {
    if invalidated_styles.contains(style_ref) {
        return true;
    }
    find_style(doc, style_ref).is_some_and(|(key, _)| invalidated_styles.contains(key))
}

pub(super) fn node_references_invalidated_resource(
    node: &NodeRecord,
    ctx: &TokenInvalidationCtx<'_>,
    invalidated_styles: &BTreeSet<String>,
) -> bool {
    if node
        .variable_bindings
        .fields
        .values()
        .any(|tok| token_ref_is_invalidated(tok, ctx))
    {
        return true;
    }
    if node
        .fills
        .iter()
        .any(|paint| paint_references_invalidated_token(paint, ctx))
    {
        return true;
    }
    if node
        .strokes
        .iter()
        .any(|stroke| paint_references_invalidated_token(&stroke.paint, ctx))
    {
        return true;
    }
    if let Some(text) = &node.text {
        if text
            .default_style
            .color_token
            .as_deref()
            .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        {
            return true;
        }
        if text.runs.iter().any(|run| {
            run.style
                .color_token
                .as_deref()
                .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        }) {
            return true;
        }
    }
    if node.instance_overrides.iter().any(|ov| {
        matches!(
            &ov.value,
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints)
                if paints
                    .iter()
                    .any(|paint| paint_references_invalidated_token(paint, ctx))
        )
    }) {
        return true;
    }
    if node.pinned_modes.keys().any(|col_name| {
        ctx.invalidated_collections.contains(col_name)
            || find_collection(ctx.doc, col_name)
                .is_some_and(|(col_key, _)| ctx.invalidated_collections.contains(col_key))
    }) {
        return true;
    }
    node.style_refs
        .values()
        .any(|style_ref| style_ref_is_invalidated(style_ref, ctx.doc, invalidated_styles))
}

pub(super) fn enqueue_node(
    nid: &NodeId,
    doc: &AkDesignDocument,
    invalidated: &mut BTreeSet<NodeId>,
    queue: &mut VecDeque<NodeId>,
) {
    if doc.nodes.contains_key(nid) && invalidated.insert(nid.clone()) {
        queue.push_back(nid.clone());
    }
}

pub(super) fn enqueue_subtree(
    root_id: &NodeId,
    doc: &AkDesignDocument,
    invalidated: &mut BTreeSet<NodeId>,
    queue: &mut VecDeque<NodeId>,
) {
    let mut stack = vec![root_id.clone()];
    let mut visited = BTreeSet::new();
    while let Some(nid) = stack.pop() {
        if !visited.insert(nid.clone()) {
            continue;
        }
        enqueue_node(&nid, doc, invalidated, queue);
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                stack.push(cid.clone());
            }
        }
    }
}

fn is_master(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Component | NodeKind::ComponentSet)
}

fn is_container(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Document | NodeKind::Canvas)
}

fn is_internal_page(page: &PageMeta) -> bool {
    page.id.as_str() == INTERNAL_COMPONENTS_PAGE_ID
}

fn page_roots<'a>(doc: &'a AkDesignDocument, page: &'a PageMeta) -> &'a [NodeId] {
    if !page.root_children.is_empty() {
        return &page.root_children;
    }
    doc.nodes
        .get(&page.id)
        .map_or(&[][..], |node| node.children.as_slice())
}

/// Components the exporter puts on the internal canvas; mirrors `place_components` in `kiwi::convert`.
fn unplaced_component_roots(doc: &AkDesignDocument) -> Vec<NodeId> {
    if doc.pages.iter().all(is_internal_page) || !doc.nodes.values().any(|n| is_master(n.kind)) {
        return Vec::new();
    }
    let mut visible: BTreeSet<&NodeId> = BTreeSet::new();
    let mut stack: Vec<&NodeId> = doc
        .pages
        .iter()
        .filter(|page| !is_internal_page(page))
        .flat_map(|page| page_roots(doc, page))
        .collect();
    while let Some(id) = stack.pop() {
        if let Some(node) = doc.nodes.get(id)
            && !is_container(node.kind)
            && visible.insert(id)
        {
            stack.extend(&node.children);
        }
    }
    let mut roots: Vec<(&str, &NodeId)> = doc
        .nodes
        .iter()
        .filter(|(id, node)| {
            is_master(node.kind)
                && !visible.contains(id)
                && node
                    .parent
                    .as_ref()
                    .is_none_or(|parent| parent.as_str() == INTERNAL_COMPONENTS_PAGE_ID)
        })
        .map(|(id, node)| (node.order_key.as_str(), id))
        .collect();
    roots.sort_unstable();
    roots.into_iter().map(|(_, id)| id.clone()).collect()
}

fn subtree_is_invalidated(
    doc: &AkDesignDocument,
    root: &NodeId,
    invalidated: &BTreeSet<NodeId>,
) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if invalidated.contains(id) {
            return true;
        }
        if seen.insert(id)
            && let Some(node) = doc.nodes.get(id)
        {
            stack.extend(&node.children);
        }
    }
    false
}

/// Lays out unplaced components on the transient internal page; also returns the roots it had to add.
pub(super) fn with_transient_components<'a>(
    doc: &'a AkDesignDocument,
    invalidation: &InvalidationReport,
) -> (Cow<'a, AkDesignDocument>, Vec<NodeId>) {
    let existing = doc.pages.iter().position(is_internal_page);
    let mut roots = unplaced_component_roots(doc);
    roots.retain(|root| {
        existing.is_none_or(|idx| !doc.pages[idx].root_children.contains(root))
            && (doc.preserved.is_none()
                || subtree_is_invalidated(doc, root, &invalidation.invalidated_nodes))
    });
    if roots.is_empty() {
        return (Cow::Borrowed(doc), roots);
    }
    let mut augmented = doc.clone();
    match existing {
        Some(idx) => augmented.pages[idx]
            .root_children
            .extend(roots.iter().cloned()),
        None => augmented.pages.push(PageMeta {
            id: NodeId::new(INTERNAL_COMPONENTS_PAGE_ID),
            name: "Internal Components".to_owned(),
            background: None,
            root_children: roots.clone(),
        }),
    }
    (Cow::Owned(augmented), roots)
}

pub(super) fn view_covers_roots(view: &ResolvedView, roots: &[NodeId]) -> bool {
    roots.iter().all(|root| {
        let occ = OccurrenceId::new(root.as_str());
        view.instances.contains_key(&occ) && view.layout.contains_key(&occ)
    })
}
