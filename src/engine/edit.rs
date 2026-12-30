//! Edits of authored source, verified by re-linking and committed to the workspace.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::edit::{EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, patch_source};
use crate::error::{DesignError, DesignResult};
use crate::fs::{DirEntryMeta, FileDigest, FileSection, WorkspaceFs};
use crate::ir::scoped_id::{
    FoundNode, OccSegment, local_id, parse_occurrence_path, split_address, split_scoped_id,
};
use crate::ir::{
    AkDesignDocument, EditPlan, FilePrecondition, NodeId, OverrideValue, PaintKind, ParseMode,
    PlannedFileWrite, VariableType,
};
use crate::lang::AkDesignParser;
use crate::limits::{DesignLimits, HARD_MAX_PROJECT_TOTAL_BYTES, RequestMemoryBudget};
use crate::linker::{
    LinkedProject, PeekedManifestSnapshot, link_project_with_limits,
    load_project_graph_with_limits, sha256_hex,
};
use crate::variables::resolve::{resolve_alias_target, resolve_document_bindings_with_limits};

use super::cache::deps::{Dependency, TracedFs, first_change};
use super::load::is_fig_path;
use super::{CommitReport, DesignEngine};

mod alias_modes;

use alias_modes::{MAX_ALIAS_STEPS, check_changed_aliases};

/// Outcome of [`DesignEngine::apply_edits`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EditOutcome {
    /// All changed files were written in one atomic transaction.
    Committed(CommitReport),
    /// An edit was refused; nothing was written to disk.
    Refused { op: usize, reason: EditRefusal },
}

struct PreparedEdits {
    plan: EditPlan,
    unchanged_deps: Vec<Dependency>,
    peeked: PeekedManifestSnapshot,
    budget: RequestMemoryBudget,
}

impl DesignEngine {
    /// Finds the module of every node and token in `ops`, patches the sources, proves that the
    /// whole project still links, and commits all changed files in one atomic transaction.
    ///
    /// If anything is refused, or if an observed file changes, appears, or disappears before the
    /// exclusive commit lock is acquired, nothing is written.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`] for `.fig` files, [`DesignError::Merge`] if an
    /// observed dependency changed before commit or its trace was incomplete, plus parse, link,
    /// limit, and commit errors.
    pub fn apply_edits(&self, file: &str, ops: &[EditOp]) -> DesignResult<EditOutcome> {
        if is_fig_path(file) {
            return Err(DesignError::Validation(format!(
                "cannot apply source edits to binary .fig file `{file}`"
            )));
        }

        let prepared = match self.prepare_edits(file, ops)? {
            PrepareResult::Refused { op, reason } => {
                return Ok(EditOutcome::Refused { op, reason });
            }
            PrepareResult::NoChanges => {
                return Ok(EditOutcome::Committed(CommitReport::default()));
            }
            PrepareResult::Ready(prepared) => prepared,
        };

        #[cfg(test)]
        run_before_commit_hook();

        let check = || -> DesignResult<()> {
            let check_fs = self.fs_for_limits(&prepared.peeked.effective_limits)?;
            if let Some(changed_path) = first_change(&check_fs, &prepared.unchanged_deps)? {
                return Err(DesignError::Merge(format!(
                    "dependency `{changed_path}` changed before commit"
                )));
            }
            let planned_lens: BTreeMap<&str, u64> = prepared
                .plan
                .writes
                .iter()
                .map(|w| (w.rel_path.as_str(), w.planned_len()))
                .collect();
            self.collect_workspace_census(&prepared.peeked.effective_limits, Some(&planned_lens))?;
            Ok(())
        };

        let report = self.tx.commit_edit_plan_checked(
            &prepared.plan,
            &prepared.peeked.effective_limits,
            Some(&prepared.peeked.manifest_precondition),
            &prepared.budget,
            &check,
        )?;
        Ok(EditOutcome::Committed(report))
    }

    fn prepare_edits(&self, file: &str, ops: &[EditOp]) -> DesignResult<PrepareResult> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let eff_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&eff_budget),
                &peeked,
            )?;

            if ops.is_empty() {
                return Ok(PrepareResult::NoChanges);
            }

            let (grouped, canonical_ops) = match group_ops_by_module(&linked, ops) {
                Ok(grouped) => grouped,
                Err((op, reason)) => return Ok(PrepareResult::Refused { op, reason }),
            };

            let mut patched_texts: BTreeMap<String, String> = BTreeMap::new();
            let mut writes: Vec<PlannedFileWrite> = Vec::new();
            let mut earliest_refusal: Option<(usize, EditRefusal)> = None;

            for (rel_path, module_ops) in grouped {
                let loaded = linked.graph.modules.get(&rel_path).ok_or_else(|| {
                    DesignError::Internal(format!("resolved module `{rel_path}` missing in graph"))
                })?;
                let (raw_bytes, digest) = self.read_snapshot_with_digest(
                    &rel_path,
                    peeked.effective_limits.max_source_bytes,
                )?;
                if digest.sha256 != loaded.sha256 {
                    return Err(DesignError::Merge(format!(
                        "module `{rel_path}` changed concurrently while preparing edits"
                    )));
                }
                let original = String::from_utf8(raw_bytes).map_err(|err| {
                    DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
                })?;

                let op_indices: Vec<usize> = module_ops.iter().map(|(idx, _)| *idx).collect();
                let owned_ops: Vec<EditOp> = module_ops.into_iter().map(|(_, op)| op).collect();
                match patch_source(
                    &original,
                    Some(&rel_path),
                    &owned_ops,
                    &peeked.effective_limits,
                )? {
                    SourcePatch::Refused {
                        op: local_idx,
                        reason,
                    } => {
                        let orig_idx = op_indices[local_idx];
                        if earliest_refusal
                            .as_ref()
                            .is_none_or(|(prev, _)| orig_idx < *prev)
                        {
                            earliest_refusal = Some((orig_idx, reason));
                        }
                    }
                    SourcePatch::Patched { text, changes } => {
                        if !changes.is_empty() && text != original {
                            writes.push(PlannedFileWrite {
                                rel_path: rel_path.clone(),
                                contents: text.as_bytes().to_vec(),
                                precondition: FilePrecondition::from_digest(&digest),
                                stream_source: None,
                            });
                            patched_texts.insert(rel_path, text);
                        }
                    }
                }
            }

            if let Some((op, reason)) = earliest_refusal {
                return Ok(PrepareResult::Refused { op, reason });
            }
            if writes.is_empty() {
                return Ok(PrepareResult::NoChanges);
            }

            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let observed = match relink_and_trace(
                &fs,
                file,
                &canonical_ops,
                &linked.document,
                &patched_texts,
                &peeked,
                &eff_budget,
            )? {
                Ok(observed) => observed,
                Err(reason) => return Ok(PrepareResult::Refused { op: 0, reason }),
            };

            let unchanged_deps: Vec<Dependency> = observed
                .into_iter()
                .filter(|dep| !patched_texts.contains_key(&dep.path))
                .collect();

            Ok(PrepareResult::Ready(Box::new(PreparedEdits {
                plan: EditPlan {
                    description: format!("apply {} edit(s) to `{file}`", ops.len()),
                    writes,
                    deletes: Vec::new(),
                },
                unchanged_deps,
                peeked,
                budget: eff_budget,
            })))
        })
    }
}

enum PrepareResult {
    Ready(Box<PreparedEdits>),
    NoChanges,
    Refused { op: usize, reason: EditRefusal },
}

type GroupedOps = BTreeMap<String, Vec<(usize, EditOp)>>;

fn group_ops_by_module(
    linked: &LinkedProject,
    ops: &[EditOp],
) -> Result<(GroupedOps, Vec<EditOp>), (usize, EditRefusal)> {
    let mut grouped: GroupedOps = BTreeMap::new();
    let mut canonical_ops = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let (rel_path, local_op, canonical_op) =
            resolve_and_localize_op(linked, op).map_err(|reason| (idx, reason))?;
        grouped.entry(rel_path).or_default().push((idx, local_op));
        canonical_ops.push(canonical_op);
    }
    Ok((grouped, canonical_ops))
}

fn resolve_and_localize_op(
    linked: &LinkedProject,
    op: &EditOp,
) -> Result<(String, EditOp, EditOp), EditRefusal> {
    match op {
        EditOp::MoveNode { node, x, y } => {
            let (canonical, file) = resolve_node_module(linked, node)?;
            let local = NodeId::new(local_id(&canonical).as_ref());
            Ok((
                file,
                EditOp::MoveNode {
                    node: local,
                    x: *x,
                    y: *y,
                },
                EditOp::MoveNode {
                    node: canonical,
                    x: *x,
                    y: *y,
                },
            ))
        }
        EditOp::ResizeNode {
            node,
            width,
            height,
        } => {
            let (canonical, file) = resolve_node_module(linked, node)?;
            let local = NodeId::new(local_id(&canonical).as_ref());
            Ok((
                file,
                EditOp::ResizeNode {
                    node: local,
                    width: *width,
                    height: *height,
                },
                EditOp::ResizeNode {
                    node: canonical,
                    width: *width,
                    height: *height,
                },
            ))
        }
        EditOp::SetFill { node, index, value } => {
            let (canonical, file) = resolve_node_module(linked, node)?;
            let local = NodeId::new(local_id(&canonical).as_ref());
            Ok((
                file,
                EditOp::SetFill {
                    node: local,
                    index: *index,
                    value: value.clone(),
                },
                EditOp::SetFill {
                    node: canonical,
                    index: *index,
                    value: value.clone(),
                },
            ))
        }
        EditOp::SetOpacity { node, opacity } => {
            let (canonical, file) = resolve_node_module(linked, node)?;
            let local = NodeId::new(local_id(&canonical).as_ref());
            Ok((
                file,
                EditOp::SetOpacity {
                    node: local,
                    opacity: *opacity,
                },
                EditOp::SetOpacity {
                    node: canonical,
                    opacity: *opacity,
                },
            ))
        }
        EditOp::SetText { node, content } => {
            let (canonical, file) = resolve_node_module(linked, node)?;
            let local = NodeId::new(local_id(&canonical).as_ref());
            Ok((
                file,
                EditOp::SetText {
                    node: local,
                    content: content.clone(),
                },
                EditOp::SetText {
                    node: canonical,
                    content: content.clone(),
                },
            ))
        }
        EditOp::SetOverride {
            instance,
            target_path,
            value,
        } => {
            let (canonical, file) = resolve_node_module(linked, instance)?;
            let local_inst = NodeId::new(local_id(&canonical).as_ref());
            let local_target = localize_override_target_path(&linked.document, target_path);
            let local_value = localize_override_value(linked, &file, value)?;
            Ok((
                file,
                EditOp::SetOverride {
                    instance: local_inst,
                    target_path: local_target,
                    value: local_value,
                },
                EditOp::SetOverride {
                    instance: canonical,
                    target_path: target_path.clone(),
                    value: value.clone(),
                },
            ))
        }
        EditOp::SetToken {
            collection, name, ..
        } => {
            let file = resolve_token_module(linked, collection, name)?;
            Ok((file, op.clone(), op.clone()))
        }
    }
}

fn localize_override_target_path(doc: &AkDesignDocument, target_path: &str) -> String {
    if target_path.is_empty()
        || target_path.starts_with("__akort_")
        || target_path.starts_with("@prop:")
        || target_path.starts_with("slot:")
    {
        return target_path.to_owned();
    }
    if let Some((_, local)) = split_address(target_path)
        && !local.contains('/')
    {
        return local.to_owned();
    }
    if let Some(segments) = parse_occurrence_path(doc, target_path) {
        return segments
            .into_iter()
            .map(|seg| match seg {
                OccSegment::Address { local, .. } => local.to_owned(),
                OccSegment::Plain(raw) => match split_scoped_id(raw) {
                    Some((local, _)) => local.into_owned(),
                    None => raw.to_owned(),
                },
            })
            .collect::<Vec<_>>()
            .join("/");
    }
    target_path
        .split('/')
        .map(|seg| match split_scoped_id(seg) {
            Some((local, _)) => local.into_owned(),
            None => seg.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn localize_override_value(
    linked: &LinkedProject,
    module_file: &str,
    value: &OverrideEdit,
) -> Result<OverrideEdit, EditRefusal> {
    let OverrideEdit::Component(comp_id) = value else {
        return Ok(value.clone());
    };
    match linked.document.find_node(comp_id.as_str()) {
        FoundNode::One(canonical) => {
            let local = local_id(&canonical);
            let target_file = linked.document.node_file(&canonical);
            if target_file.as_deref() == Some(module_file) {
                return Ok(OverrideEdit::Component(NodeId::new(local.as_ref())));
            }
            if let Some(target_file) = target_file
                && let Some(loaded) = linked.graph.modules.get(module_file)
                && let Some(imp) = loaded
                    .parsed
                    .uses
                    .iter()
                    .find(|imp| imp.module_path == target_file.as_ref())
            {
                return Ok(OverrideEdit::Component(NodeId::new(format!(
                    "{}.{}",
                    imp.alias, local
                ))));
            }
            Ok(OverrideEdit::Component(NodeId::new(local.as_ref())))
        }
        FoundNode::Many(addresses) => Err(EditRefusal::AmbiguousNode {
            node: comp_id.as_str().to_owned(),
            addresses,
        }),
        FoundNode::None => Ok(value.clone()),
    }
}

fn resolve_node_module(
    linked: &LinkedProject,
    node: &NodeId,
) -> Result<(NodeId, String), EditRefusal> {
    let canonical = match linked.document.find_node(node.as_str()) {
        FoundNode::One(id) => id,
        FoundNode::Many(addresses) => {
            return Err(EditRefusal::AmbiguousNode {
                node: node.as_str().to_owned(),
                addresses,
            });
        }
        FoundNode::None => return Err(EditRefusal::NodeNotFound),
    };
    let span = linked
        .source_index
        .node_to_file
        .get(&canonical)
        .ok_or(EditRefusal::NodeNotFound)?;
    if span.file.is_empty() || !linked.graph.modules.contains_key(&span.file) {
        return Err(EditRefusal::NodeNotFound);
    }
    Ok((canonical, span.file.clone()))
}

fn resolve_token_module(
    linked: &LinkedProject,
    collection: &str,
    name: &str,
) -> Result<String, EditRefusal> {
    let mut declaring: Vec<String> = linked
        .graph
        .modules
        .iter()
        .filter(|(_, loaded)| {
            loaded
                .parsed
                .document
                .collections
                .get(collection)
                .is_some_and(|col| col.variables.contains_key(name))
        })
        .map(|(rel_path, _)| rel_path.clone())
        .collect();
    match declaring.len() {
        0 => Err(EditRefusal::TokenNotFound),
        1 => Ok(declaring.remove(0)),
        _ => Err(EditRefusal::SeveralDeclarations { files: declaring }),
    }
}

fn relink_and_trace(
    fs: &dyn WorkspaceFs,
    file: &str,
    ops: &[EditOp],
    before: &AkDesignDocument,
    patched_texts: &BTreeMap<String, String>,
    peeked: &PeekedManifestSnapshot,
    eff_budget: &RequestMemoryBudget,
) -> DesignResult<Result<Vec<Dependency>, EditRefusal>> {
    let patched_fs = PatchedFs::new(fs, patched_texts, &peeked.effective_limits);
    let traced_fs = TracedFs::with_dir_cap(&patched_fs, peeked.effective_limits.max_project_files);
    let parser = AkDesignParser::new();
    let re_graph = match load_project_graph_with_limits(
        &traced_fs,
        &parser,
        file,
        ParseMode::LosslessImport,
        Some(eff_budget),
        &peeked.effective_limits,
        Some(peeked.manifest_sha256.as_deref()),
    ) {
        Ok(graph) => graph,
        Err(err) if is_project_break_error(&err) => {
            return Ok(Err(EditRefusal::BreaksProject(err.to_string())));
        }
        Err(err) => return Err(err),
    };
    let observed = traced_fs.finish_reported(&re_graph).map_err(|incomplete| {
        DesignError::Merge(format!(
            "cannot verify edit dependencies: {}",
            incomplete.reason
        ))
    })?;
    let linked = match link_project_with_limits(re_graph, &peeked.effective_limits) {
        Ok(linked) => linked,
        Err(err) if is_project_break_error(&err) => {
            return Ok(Err(EditRefusal::BreaksProject(err.to_string())));
        }
        Err(err) => return Err(err),
    };
    if let Some(reason) =
        token_break_reason(before, &linked.document, ops, &peeked.effective_limits)?
    {
        return Ok(Err(EditRefusal::BreaksProject(reason)));
    }
    Ok(Ok(observed))
}

/// Says why the project resolves worse than `before` the edits; a failure that was there already is no reason.
fn token_break_reason(
    before: &AkDesignDocument,
    after: &AkDesignDocument,
    ops: &[EditOp],
    limits: &DesignLimits,
) -> DesignResult<Option<String>> {
    let writes_token = ops.iter().any(|op| matches!(op, EditOp::SetToken { .. }));
    let binds_token = ops.iter().any(|op| op_binds_token(op).is_some());
    if !writes_token && !binds_token {
        return Ok(None);
    }
    if writes_token && let Err(reason) = check_changed_aliases(before, after, MAX_ALIAS_STEPS) {
        return Ok(Some(reason));
    }
    for op in ops {
        if let Some((node, value)) = op_binds_token(op)
            && let Some(reason) = unusable_fill_token(after, node, value)
        {
            return Ok(Some(reason));
        }
    }
    match resolve_document_bindings_with_limits(after, None, limits) {
        Ok(_) => Ok(None),
        Err(err) if is_project_break_error(&err) => {
            let resolved_before = resolve_document_bindings_with_limits(before, None, limits);
            Ok(resolved_before.is_ok().then(|| err.to_string()))
        }
        Err(err) => Err(err),
    }
}

/// The node and the fill that `op` binds to a token.
fn op_binds_token(op: &EditOp) -> Option<(&NodeId, BoundFill<'_>)> {
    match op {
        EditOp::SetFill {
            node,
            index,
            value: FillValue::Token(_),
        } => Some((node, BoundFill::Own(*index))),
        EditOp::SetOverride {
            instance,
            target_path,
            value: OverrideEdit::Fill(FillValue::Token(_)),
        } => Some((instance, BoundFill::Override(target_path))),
        _ => None,
    }
}

enum BoundFill<'a> {
    Own(usize),
    Override(&'a str),
}

/// Reads the token from the linked node, where the linker has already replaced module aliases.
fn unusable_fill_token(
    doc: &AkDesignDocument,
    node: &NodeId,
    fill: BoundFill<'_>,
) -> Option<String> {
    let rec = doc.nodes.get(node)?;
    let paint = match fill {
        BoundFill::Own(index) => rec.fills.get(index)?,
        BoundFill::Override(path) => {
            let local_want = localize_override_target_path(doc, path);
            let mut overrides = rec.instance_overrides.iter().rev();
            overrides.find_map(|ov| match &ov.value {
                OverrideValue::Fills(paints)
                    if ov.target_path == path
                        || localize_override_target_path(doc, &ov.target_path) == local_want =>
                {
                    paints.first()
                }
                _ => None,
            })?
        }
    };
    let PaintKind::Solid {
        token_ref: Some(token),
        ..
    } = &paint.kind
    else {
        return None;
    };
    let (collection, name) = match resolve_alias_target(doc, "", token) {
        Ok(found) => found,
        Err(err) => return Some(err.to_string()),
    };
    let var_type = doc
        .collections
        .get(&collection)?
        .variables
        .get(&name)?
        .var_type;
    (var_type != VariableType::Color)
        .then(|| format!("token `{collection}.{name}` must resolve to Color, got {var_type:?}"))
}

fn is_project_break_error(err: &DesignError) -> bool {
    matches!(
        err,
        DesignError::Link(_)
            | DesignError::Parse(_)
            | DesignError::Validation(_)
            | DesignError::Layout(_)
    )
}

struct PatchedFs<'a> {
    inner: &'a dyn WorkspaceFs,
    overrides: &'a BTreeMap<String, String>,
    limits: &'a DesignLimits,
}

impl<'a> PatchedFs<'a> {
    fn new(
        inner: &'a dyn WorkspaceFs,
        overrides: &'a BTreeMap<String, String>,
        limits: &'a DesignLimits,
    ) -> Self {
        Self {
            inner,
            overrides,
            limits,
        }
    }

    fn check_len(len: usize, max_bytes: usize, limit: &'static str) -> DesignResult<()> {
        if len > max_bytes {
            return Err(DesignError::LimitExceeded {
                limit,
                actual: len as u64,
                max: max_bytes as u64,
            });
        }
        Ok(())
    }

    fn override_digest(text: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        Self::check_len(text.len(), max_bytes, "MAX_PROJECT_TOTAL_BYTES")?;
        Ok(FileDigest {
            sha256: sha256_hex(text.as_bytes()),
            len: text.len() as u64,
            mtime_nanos: 0,
        })
    }
}

impl WorkspaceFs for PatchedFs<'_> {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        if let Some(text) = self.overrides.get(rel_path) {
            Self::check_len(text.len(), max_bytes, "read_bytes")?;
            return Ok(text.as_bytes().to_vec());
        }
        self.inner.read_bytes(rel_path, max_bytes)
    }

    fn read_bytes_fixed_cap(&self, rel_path: &str, cap: usize) -> DesignResult<Vec<u8>> {
        if let Some(text) = self.overrides.get(rel_path) {
            Self::check_len(text.len(), cap, "read_bytes_fixed_cap")?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(text.len())
                .map_err(|_| DesignError::LimitExceeded {
                    limit: "read_bytes_fixed_cap",
                    actual: text.len() as u64,
                    max: cap as u64,
                })?;
            bytes.extend_from_slice(text.as_bytes());
            return Ok(bytes);
        }
        self.inner.read_bytes_fixed_cap(rel_path, cap)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        if let Some(text) = self.overrides.get(rel_path) {
            Self::check_len(text.len(), max_bytes, "read_bytes")?;
            return Ok(text.clone());
        }
        self.inner.read_to_string(rel_path, max_bytes)
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        if self.overrides.contains_key(rel_path) {
            return Ok(true);
        }
        self.inner.exists(rel_path)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir(rel_path)
    }

    fn list_dir_with_limit(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir_with_limit(rel_path, max_entries)
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        if self.overrides.contains_key(rel_path) {
            return Ok(None);
        }
        self.inner.open_stream(rel_path)
    }

    fn write_atomic(&self, rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
        Err(DesignError::ReadOnlyViolation(format!(
            "cannot write `{rel_path}` through PatchedFs"
        )))
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        if let Some(text) = self.overrides.get(rel_path) {
            return Self::override_digest(text, self.limits.max_project_total_bytes);
        }
        self.inner.stat_digest(rel_path)
    }

    fn stat_digest_with_limit(&self, rel_path: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        if let Some(text) = self.overrides.get(rel_path) {
            return Self::override_digest(text, max_bytes.min(HARD_MAX_PROJECT_TOTAL_BYTES));
        }
        self.inner.stat_digest_with_limit(rel_path, max_bytes)
    }
}

#[cfg(test)]
type BeforeCommitHook = Box<dyn FnOnce()>;

#[cfg(test)]
thread_local! {
    static BEFORE_COMMIT_HOOK: std::cell::RefCell<Option<BeforeCommitHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
struct RestoreBeforeCommitHook(Option<BeforeCommitHook>);

#[cfg(test)]
impl Drop for RestoreBeforeCommitHook {
    fn drop(&mut self) {
        BEFORE_COMMIT_HOOK.with(|slot| {
            *slot.borrow_mut() = self.0.take();
        });
    }
}

#[cfg(test)]
fn run_before_commit_hook() {
    let hook = BEFORE_COMMIT_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(test)]
pub(crate) fn with_before_commit_hook<T>(
    hook: impl FnOnce() + 'static,
    f: impl FnOnce() -> T,
) -> T {
    let prev = BEFORE_COMMIT_HOOK.with(|slot| slot.borrow_mut().replace(Box::new(hook)));
    let _guard = RestoreBeforeCommitHook(prev);
    f()
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
