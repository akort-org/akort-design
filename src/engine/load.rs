use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::assets::{ValidationMode, WorkspaceAssetStore};
use crate::error::{DesignError, DesignResult};
use crate::fs::{FileDigest, WorkspaceFs as _};
use crate::ir::{
    AkDesignDocument, AssetStore, ColorRgba, NodeId, OccurrenceId, Paint, PaintKind, ParseMode,
    ResolvedView, SplitProject, ThemeOverlay, VariableValue,
};
use crate::kiwi::import_fig_with_budget;
use crate::lang::AkDesignParser;
use crate::layout::materialize_node_bindings;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::linker::{
    LinkedProject, MANIFEST_FILE, ProjectGraph, link_project, load_project_graph_with_budget,
    sha256_hex,
};

use super::{
    CompileFigOptions, CompiledFigBytes, DIGEST_IGNORE_DIRS, DesignEngine, LoadedDocAndPng,
    RenderRequest,
};

impl DesignEngine {
    pub(super) fn read_snapshot_with_digest(
        &self,
        rel_path: &str,
        max_bytes: usize,
    ) -> DesignResult<(Vec<u8>, FileDigest)> {
        let digest = self.fs.stat_digest(rel_path)?;
        if digest.len > max_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual: digest.len,
                max: max_bytes as u64,
            });
        }
        let bytes = self.fs.read_bytes(rel_path, max_bytes)?;
        if sha256_hex(&bytes) != digest.sha256 {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
        Ok((bytes, digest))
    }

    pub(super) fn read_bytes_budgeted(
        &self,
        rel_path: &str,
        max_bytes: usize,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        crate::assets::png_budget::read_bytes_budgeted(&self.fs, rel_path, max_bytes, budget)
    }

    pub(super) fn load_and_link(
        &self,
        file: &str,
        parse_mode: ParseMode,
    ) -> DesignResult<LinkedProject> {
        self.load_and_link_with_budget(file, parse_mode, None)
    }

    pub(super) fn load_and_link_with_budget(
        &self,
        file: &str,
        parse_mode: ParseMode,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<LinkedProject> {
        let parser = AkDesignParser::new();
        let graph = load_project_graph_with_budget(&self.fs, &parser, file, parse_mode, budget)?;
        link_project(graph)
    }

    pub(super) fn resolve_diff_subtree_root(
        &self,
        doc: &AkDesignDocument,
        raw_id: &str,
    ) -> DesignResult<Option<NodeId>> {
        let direct = NodeId::new(raw_id);
        if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
            return Ok(Some(direct));
        }
        if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
            node.source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
        }) {
            return Ok(Some(id.clone()));
        }
        let resolved = self.resolve_linked_view(doc, None, None)?;
        if resolved.instances.contains_key(&OccurrenceId::new(raw_id))
            || resolved.instances.values().any(|inst| {
                inst.effective_node
                    .source_id
                    .as_ref()
                    .is_some_and(|sid| sid.as_str() == raw_id)
            })
        {
            return Err(DesignError::UnsupportedFeature(format!(
                "semantic diff targets authored nodes or component instances, not expanded instance occurrence `{raw_id}`"
            )));
        }
        Ok(None)
    }

    pub(super) fn load_split_project_verified(
        &self,
        load_assets: bool,
        existing_digests: &BTreeMap<String, FileDigest>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<SplitProject> {
        if !self.fs.exists(MANIFEST_FILE)? {
            return Err(DesignError::NotFound(format!(
                "{MANIFEST_FILE} not found in workspace"
            )));
        }
        let parser = AkDesignParser::new();
        let graph = load_project_graph_with_budget(
            &self.fs,
            &parser,
            MANIFEST_FILE,
            ParseMode::LosslessImport,
            Some(budget),
        )?;
        verify_graph_digests(&graph, existing_digests)?;
        let modules = graph
            .modules
            .into_iter()
            .map(|(path, loaded)| (path, loaded.parsed))
            .collect();
        let assets = if load_assets {
            WorkspaceAssetStore::load_from_fs_with_budget(&self.fs, &self.config.limits, budget)?
                .into_inner()
        } else {
            AssetStore::new()
        };
        Ok(SplitProject {
            manifest: graph.manifest.manifest,
            modules,
            preservation: graph.preservation,
            assets,
        })
    }

    pub(super) fn collect_workspace_digests(&self) -> DesignResult<BTreeMap<String, FileDigest>> {
        let mut digests = BTreeMap::new();
        let mut visited_dirs = BTreeSet::new();
        let mut stack = vec![String::new()];

        while let Some(dir) = stack.pop() {
            if !visited_dirs.insert(dir.clone()) {
                continue;
            }
            let entries = match self.fs.list_dir(&dir) {
                Ok(entries) => entries,
                Err(DesignError::NotFound(_)) if !dir.is_empty() => continue,
                Err(err) => return Err(err),
            };
            for entry in entries {
                if entry.is_dir {
                    if !is_ignored_dir(&entry.rel_path) {
                        stack.push(entry.rel_path);
                    }
                    continue;
                }
                if let Some((parent, _)) = entry.rel_path.rsplit_once('/')
                    && is_ignored_dir(parent)
                {
                    continue;
                }
                match self.fs.stat_digest(&entry.rel_path) {
                    Ok(digest) => {
                        digests.insert(entry.rel_path, digest);
                    }
                    Err(DesignError::NotFound(_)) => continue,
                    Err(err) => return Err(err),
                }
            }
        }

        Ok(digests)
    }

    pub(super) fn load_doc_and_optional_png(
        &self,
        file: &str,
        node_id: Option<&str>,
        render_png: bool,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<LoadedDocAndPng> {
        let req = RenderRequest::default();
        if is_fig_path(file) {
            let (fig_bytes, fig_guard) =
                self.read_bytes_budgeted(file, self.config.limits.max_fig_input_bytes, budget)?;
            let (doc, assets) = import_fig_with_budget(&fig_bytes, budget)?;
            drop((fig_bytes, fig_guard));

            let png = if render_png {
                Some(self.render_doc_to_png_payload(&doc, assets, None, node_id, &req, budget)?)
            } else {
                drop(assets);
                None
            };
            Ok(LoadedDocAndPng { doc, png })
        } else {
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(budget))?;
            let png = if render_png {
                let CompiledFigBytes {
                    artifact: _artifact,
                    fig_bytes,
                    guard,
                } = self.compile_linked_to_fig_bytes_with_budget(
                    &linked,
                    CompileFigOptions {
                        eff_overlay: None,
                        theme_sha256: None,
                        viewport: None,
                        precomputed_resolved: None,
                        persist_cache: false,
                    },
                    budget,
                )?;
                let (compiled_doc, compiled_assets) = import_fig_with_budget(&fig_bytes, budget)?;
                drop((fig_bytes, guard));
                Some(self.render_doc_to_png_payload(
                    &compiled_doc,
                    compiled_assets,
                    None,
                    node_id,
                    &req,
                    budget,
                )?)
            } else {
                None
            };
            Ok(LoadedDocAndPng {
                doc: linked.document,
                png,
            })
        }
    }
}

pub(super) fn verify_graph_digests(
    graph: &ProjectGraph,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<()> {
    for (rel_path, loaded) in &graph.modules {
        let matches = existing_digests
            .get(rel_path)
            .is_some_and(|digest| digest.sha256 == loaded.sha256);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
    }
    if let (Some(manifest_path), Some(manifest_sha)) = (
        graph.manifest.manifest_path.as_deref(),
        graph.manifest.manifest_sha256.as_deref(),
    ) {
        let matches = existing_digests
            .get(manifest_path)
            .is_some_and(|digest| digest.sha256 == manifest_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{manifest_path}` changed concurrently during snapshot read"
            )));
        }
    }
    for (sidecar_path, sidecar_sha) in &graph.sidecar_digests {
        let matches = existing_digests
            .get(sidecar_path)
            .is_some_and(|digest| digest.sha256 == *sidecar_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{sidecar_path}` changed concurrently during snapshot read"
            )));
        }
    }
    for (asset_path, asset_sha) in &graph.asset_digests {
        let matches = existing_digests
            .get(asset_path)
            .is_some_and(|digest| digest.sha256 == *asset_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{asset_path}` changed concurrently during snapshot read"
            )));
        }
    }
    Ok(())
}

fn find_matching_token_override<'a>(
    overrides: &'a BTreeMap<String, VariableValue>,
    col_key: &str,
    col_name: &str,
    var_name: &str,
) -> Option<&'a VariableValue> {
    let mut col_name_match: Option<&'a VariableValue> = None;
    let mut bare_match: Option<&'a VariableValue> = None;
    for (raw_key, value) in overrides {
        let trimmed = raw_key.trim().trim_start_matches('$');
        if let Some(rest) = trimmed.strip_prefix(col_key)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            return Some(value);
        }
        if col_name_match.is_none()
            && let Some(rest) = trimmed.strip_prefix(col_name)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            col_name_match = Some(value);
        }
        if bare_match.is_none() && trimmed == var_name {
            bare_match = Some(value);
        }
    }
    col_name_match.or(bare_match)
}

fn lookup_resolved_color(
    token_ref: &str,
    tokens: &BTreeMap<String, VariableValue>,
) -> Option<ColorRgba> {
    let trimmed = token_ref.trim().trim_start_matches('$');
    if let Some(VariableValue::Color(c)) = tokens.get(trimmed) {
        return Some(*c);
    }
    if let Some((col, rest)) = trimmed.split_once('/')
        && let Some(VariableValue::Color(c)) = tokens.get(&format!("{col}.{rest}"))
    {
        return Some(*c);
    }
    let suffix = format!(".{trimmed}");
    let mut matched = None;
    for (k, v) in tokens {
        if k.ends_with(&suffix)
            && let VariableValue::Color(c) = v
        {
            if matched.is_some() {
                return None;
            }
            matched = Some(*c);
        }
    }
    matched
}

fn materialize_paint_color_from_tokens(
    paint: &mut Paint,
    tokens: &BTreeMap<String, VariableValue>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } => {
            if let Some(resolved) = lookup_resolved_color(tok, tokens) {
                *color = resolved;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_deref()
                    && let Some(resolved) = lookup_resolved_color(tok, tokens)
                {
                    stop.color = resolved;
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

pub(super) fn apply_effective_theme_to_doc(
    doc: &mut AkDesignDocument,
    overlay: &ThemeOverlay,
    resolved: &ResolvedView,
) {
    for (col_key, col) in &mut doc.collections {
        let (prev_default_id, prev_default_name) = col
            .modes
            .iter()
            .find(|m| m.id == col.default_mode || m.name == col.default_mode)
            .map(|m| (m.id.clone(), Some(m.name.clone())))
            .unwrap_or_else(|| {
                if !col.default_mode.is_empty() {
                    (col.default_mode.clone(), None)
                } else if let Some(first) = col.modes.first() {
                    (first.id.clone(), Some(first.name.clone()))
                } else {
                    ("default".to_owned(), None)
                }
            });
        let requested_mode = overlay
            .active_modes
            .get(col_key)
            .or_else(|| overlay.active_modes.get(&col.name));
        if let Some(req) = requested_mode
            && let Some(matched) = col.modes.iter().find(|m| m.id == *req || m.name == *req)
        {
            let target_mode = matched.id.clone();
            if target_mode != prev_default_id {
                let all_modes: Vec<(String, String)> = col
                    .modes
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone()))
                    .collect();
                for var_def in col.variables.values_mut() {
                    let Some(fallback) = var_def
                        .values_by_mode
                        .get(&prev_default_id)
                        .or_else(|| {
                            prev_default_name
                                .as_deref()
                                .and_then(|name| var_def.values_by_mode.get(name))
                        })
                        .or_else(|| var_def.values_by_mode.get(&col.default_mode))
                        .cloned()
                    else {
                        continue;
                    };
                    // Materialize the previous default verbatim into every sparse mode before promoting a new default.
                    for (mode_id, mode_name) in &all_modes {
                        let has_explicit = (!mode_id.is_empty()
                            && var_def.values_by_mode.contains_key(mode_id))
                            || (!mode_name.is_empty()
                                && var_def.values_by_mode.contains_key(mode_name));
                        if !has_explicit {
                            let key = if !mode_id.is_empty() {
                                mode_id.clone()
                            } else {
                                mode_name.clone()
                            };
                            var_def.values_by_mode.insert(key, fallback.clone());
                        }
                    }
                }
            }
            col.default_mode = target_mode;
        }

        let active_mode_id = if !col.default_mode.is_empty() {
            col.default_mode.clone()
        } else if let Some(first) = col.modes.first() {
            first.id.clone()
        } else {
            "default".to_owned()
        };

        let col_name = col.name.clone();
        let mode_ids: Vec<String> = col.modes.iter().map(|m| m.id.clone()).collect();
        for (var_name, var_def) in &mut col.variables {
            if let Some(override_val) =
                find_matching_token_override(&overlay.token_overrides, col_key, &col_name, var_name)
            {
                if mode_ids.is_empty() {
                    var_def
                        .values_by_mode
                        .insert(active_mode_id.clone(), override_val.clone());
                } else {
                    for mid in &mode_ids {
                        var_def
                            .values_by_mode
                            .insert(mid.clone(), override_val.clone());
                    }
                }
            }
        }
    }

    for style in doc.styles.values_mut() {
        for paint in &mut style.paints {
            materialize_paint_color_from_tokens(paint, &resolved.tokens.values);
        }
    }

    let mut node_to_occ: BTreeMap<NodeId, OccurrenceId> = BTreeMap::new();
    let mut stack: Vec<(NodeId, OccurrenceId)> = Vec::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            let occ = OccurrenceId::new(root_id.as_str());
            if node_to_occ.insert(root_id.clone(), occ.clone()).is_none() {
                stack.push((root_id.clone(), occ));
            }
        }
    }
    while let Some((nid, occ)) = stack.pop() {
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                let child_occ = occ.child(cid.as_str());
                if node_to_occ.insert(cid.clone(), child_occ.clone()).is_none() {
                    stack.push((cid.clone(), child_occ));
                }
            }
        }
    }

    for (nid, node) in &mut doc.nodes {
        let occ_id = node_to_occ
            .get(nid)
            .cloned()
            .unwrap_or_else(|| OccurrenceId::new(nid.as_str()));
        let materialized = materialize_node_bindings(node, &occ_id, Some(nid), resolved);
        if let Cow::Owned(updated) = materialized {
            *node = updated;
        }
    }
}

pub(super) fn parse_mode_for_validation(mode: ValidationMode) -> ParseMode {
    match mode {
        ValidationMode::StrictAuthoring => ParseMode::Strict,
        ValidationMode::LosslessImport => ParseMode::LosslessImport,
    }
}

fn is_ignored_dir(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && DIGEST_IGNORE_DIRS.contains(&seg))
}

pub(super) fn is_fig_path(rel_path: &str) -> bool {
    let bytes = rel_path.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".fig")
}
