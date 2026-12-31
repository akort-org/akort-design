mod bake;
pub(super) mod deps;
pub(super) mod fig_write;
mod invalidation;
pub(super) mod list_entry;
pub(super) mod list_key;
pub(super) mod list_store;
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
    AkDesignDocument, CapabilityDiagnostic, CompiledFigArtifact, Effect,
    INTERNAL_COMPONENTS_PAGE_ID, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    OverrideValue, PageMeta, Paint, PaintKind, ResolvedView, SharedStyle, ThemeOverlay,
    VariableCollection, VariableValue, ViewportSpec, split_ref, summarize_diagnostics,
};
use crate::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use crate::linker::{LinkedProject, build_cache_key_for_project, sha256_hex};
use crate::variables::resolve::shadow_token;

pub const COMPILER_VERSION: &str = concat!("akort-design-", env!("CARGO_PKG_VERSION"), "-r61");
pub const SCHEMA_VERSION: &str = "fig-kiwi-103";
pub const DESIGN_CACHE_DIR: &str = ".akort/design-cache";
pub(crate) const MAX_CACHE_DIAG_BYTES: usize = 1024 * 1024;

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
    fs.write_atomic(
        &rel_path,
        &encode_diagnostics(diagnostics, MAX_CACHE_DIAG_BYTES)?,
    )
}

/// The diagnostics as the cache stores them: all of them if they fit into `max` bytes, else grouped, with one that says so.
fn encode_diagnostics(diagnostics: &[CapabilityDiagnostic], max: usize) -> DesignResult<Vec<u8>> {
    let encode = |list: &[CapabilityDiagnostic]| {
        serde_json::to_vec(list).map_err(|err| {
            DesignError::Internal(format!("failed to serialize compile diagnostics: {err}"))
        })
    };
    let bytes = encode(diagnostics)?;
    if bytes.len() <= max {
        return Ok(bytes);
    }
    let mut groups = summarize_diagnostics(diagnostics);
    let found = groups.len();
    loop {
        let left_out = found - groups.len();
        let rest = if left_out > 0 {
            format!("; {left_out} of {found} groups did not fit and were left out")
        } else {
            String::new()
        };
        let count = diagnostics.len();
        groups.push(CapabilityDiagnostic {
            code: "CompileDiagnosticsGrouped".to_owned(),
            node_id: None,
            message: format!(
                "{count} diagnostics are too many to keep one by one; the cache holds each message once, with a count and its first nodes{rest}"
            ),
        });
        let bytes = encode(&groups)?;
        groups.pop();
        if bytes.len() <= max || groups.pop().is_none() {
            return Ok(bytes);
        }
    }
}

pub(crate) fn parse_cached_diagnostics(rel_path: &str, bytes: &[u8]) -> Vec<CapabilityDiagnostic> {
    match serde_json::from_slice::<Vec<CapabilityDiagnostic>>(bytes) {
        Ok(diags) => diags,
        Err(err) => vec![CapabilityDiagnostic {
            code: "CompileCacheDiagnosticsCorrupt".to_owned(),
            node_id: None,
            message: format!("failed to parse cached compile diagnostics `{rel_path}`: {err}"),
        }],
    }
}

pub(crate) fn read_cached_diagnostics_with_dep(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<CapabilityDiagnostic>, deps::Dependency)> {
    let rel_path = cache_diag_rel_path(cache_key);
    let absent = |path: String| {
        (
            Vec::new(),
            deps::Dependency {
                path,
                state: deps::DependencyState::Exists(false),
            },
        )
    };
    if !fs.exists(&rel_path)? {
        return Ok(absent(rel_path));
    }
    let (bytes, _res) = match read_bytes_budgeted(fs, &rel_path, MAX_CACHE_DIAG_BYTES, budget) {
        Ok(pair) => pair,
        Err(DesignError::NotFound(_)) => return Ok(absent(rel_path)),
        Err(err) => return Err(err),
    };
    let dep = deps::Dependency {
        path: rel_path.clone(),
        state: deps::DependencyState::Content {
            len: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        },
    };
    let diags = parse_cached_diagnostics(&rel_path, &bytes);
    Ok((diags, dep))
}

pub(crate) fn read_cached_diagnostics(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<Vec<CapabilityDiagnostic>> {
    read_cached_diagnostics_with_dep(fs, cache_key, budget).map(|(diags, _)| diags)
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

pub(super) fn find_style<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a SharedStyle)> {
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

/// The name in a token or style reference; a malformed one stays whole, so it names nothing here and fails to resolve.
pub(super) fn reference_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let trimmed = split_ref(trimmed).map_or(trimmed, |(base, _)| base);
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
    let stripped = reference_name(raw);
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
    let col_s = reference_name(collection);
    let name_s = reference_name(name);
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
    let stripped = reference_name(raw_ref);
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

fn effects_reference_invalidated_token(effects: &[Effect], ctx: &TokenInvalidationCtx<'_>) -> bool {
    let mut tokens = effects.iter().filter_map(shadow_token);
    tokens.any(|token| token_ref_is_invalidated(token, ctx))
}

pub(super) fn style_references_invalidated_token(
    style: &SharedStyle,
    ctx: &TokenInvalidationCtx<'_>,
) -> bool {
    if style
        .paints
        .iter()
        .any(|paint| paint_references_invalidated_token(paint, ctx))
        || effects_reference_invalidated_token(&style.effects, ctx)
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
    if effects_reference_invalidated_token(&node.effects, ctx) {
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
    if node.instance_overrides.iter().any(|ov| match &ov.value {
        OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => paints
            .iter()
            .any(|paint| paint_references_invalidated_token(paint, ctx)),
        OverrideValue::Layer(layer) => {
            let effects = layer.visual.as_ref().and_then(|own| own.effects());
            effects.is_some_and(|own| effects_reference_invalidated_token(own, ctx))
        }
        _ => false,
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

pub(super) fn is_container(kind: NodeKind) -> bool {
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
    (Cow::Owned(with_internal_roots(doc, &roots)), roots)
}

fn with_internal_roots(doc: &AkDesignDocument, roots: &[NodeId]) -> AkDesignDocument {
    let mut augmented = doc.clone();
    match augmented
        .pages
        .iter_mut()
        .find(|page| is_internal_page(page))
    {
        Some(page) => page.root_children.extend(roots.iter().cloned()),
        None => augmented.pages.push(PageMeta {
            id: NodeId::new(INTERNAL_COMPONENTS_PAGE_ID),
            name: "Internal Components".to_owned(),
            background: None,
            background_token: None,
            root_children: roots.to_vec(),
        }),
    }
    augmented
}

/// Puts `requested` roots that lie on no page on the transient internal page, next to all that the exporter puts there.
pub(super) fn with_requested_roots(
    doc: &AkDesignDocument,
    requested: BTreeSet<NodeId>,
) -> Cow<'_, AkDesignDocument> {
    if requested.is_empty() {
        return Cow::Borrowed(doc);
    }
    let mut roots = unplaced_component_roots(doc);
    let internal = doc.pages.iter().find(|page| is_internal_page(page));
    roots.retain(|root| internal.is_none_or(|page| !page.root_children.contains(root)));
    let others = requested.into_iter().filter(|id| !roots.contains(id));
    let others: Vec<NodeId> = others.collect();
    roots.extend(others);
    Cow::Owned(with_internal_roots(doc, &roots))
}

pub(super) fn view_covers_roots(view: &ResolvedView, roots: &[NodeId]) -> bool {
    roots.iter().all(|root| {
        let occ = OccurrenceId::new(root.as_str());
        view.instances.contains_key(&occ) && view.layout.contains_key(&occ)
    })
}

#[cfg(test)]
mod token_alpha_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn found(count: usize, message: impl Fn(usize) -> String) -> Vec<CapabilityDiagnostic> {
        let diagnostic = |at| CapabilityDiagnostic {
            code: format!("Code{}", at % 5),
            node_id: Some(format!("1:{at}")),
            message: message(at),
        };
        (0..count).map(diagnostic).collect()
    }

    fn cached(found: &[CapabilityDiagnostic], max: usize) -> Vec<CapabilityDiagnostic> {
        let bytes = encode_diagnostics(found, max).unwrap();
        assert!(bytes.len() <= max, "{} bytes", bytes.len());
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn diagnostics_that_fit_are_cached_one_by_one() {
        let found = found(10, |at| format!("message {at}"));
        assert_eq!(cached(&found, 10_000), found);
    }

    #[test]
    fn too_many_diagnostics_are_grouped_and_say_so() {
        let kept = cached(&found(5_000, |_| "is approximated".to_owned()), 10_000);
        assert_eq!(kept.len(), 6);
        assert!(kept[0].message.contains("1000 occurrences"));
        assert_eq!(kept[5].code, "CompileDiagnosticsGrouped");
        assert!(kept[5].message.starts_with("5000 diagnostics"));
        assert!(!kept[5].message.contains("left out"));
    }

    #[test]
    fn groups_that_do_not_fit_are_counted() {
        let kept = cached(&found(20, |at| format!("{at}").repeat(2_000)), 10_000);
        let note = &kept.last().unwrap().message;
        assert!(
            kept.len() > 1 && note.contains("20 groups did not fit"),
            "{note}"
        );
    }
}
