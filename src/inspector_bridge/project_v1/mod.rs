mod instances;
mod layers;
mod layout;
mod model;
mod styles;
mod tokens;
mod validate;

pub use model::{InspectorFigRef, ProjectionOptions, ProjectionResult, SCHEMA_VERSION};
pub use validate::validate_inspector_v1_json;

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ExpandedInstance, LayoutBox, NodeId, NodeKind, OccurrenceId, ResolvedView,
};
use crate::limits::{MAX_ARTBOARDS, MAX_INSPECTOR_DEPTH, MAX_INSPECTOR_JSON_BYTES, MAX_NODES};

use self::instances::effective_visible_with_overrides;
use self::layout::collect_artboard_ids;
use self::model::{
    ArtboardJson, ChildCursor, ChildInput, ChildSource, CycleKey, DropCursorFrame, IdRegistry,
    LayerJson, MAX_TRAVERSAL_STEPS, RootJson, StackJson, TokenTable, compute_rel_paths,
};
use self::styles::{is_container_kind, sanitize_name};
use self::tokens::extract_tokens;
use self::validate::validate_fig_ref;

pub fn project_to_inspector_v1(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    project_to_inspector_v1_impl(doc, layout, None, opts)
}

pub fn project_resolved_to_inspector_v1(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    project_to_inspector_v1_impl(doc, &resolved.layout, Some(&resolved.instances), opts)
}

fn project_to_inspector_v1_impl(
    doc: &AkDesignDocument,
    layout: &BTreeMap<OccurrenceId, LayoutBox>,
    resolved_instances: Option<&BTreeMap<OccurrenceId, ExpandedInstance>>,
    opts: &ProjectionOptions,
) -> DesignResult<ProjectionResult> {
    if let Some(fig) = &opts.fig {
        validate_fig_ref(fig)?;
    }

    let mut warnings = Vec::new();
    let token_table = extract_tokens(doc, opts.active_mode.as_deref(), &mut warnings);

    let mut artboard_ids = collect_artboard_ids(doc);
    if artboard_ids.is_empty() {
        return Err(DesignError::Validation(
            "document contains no projectable artboards".to_owned(),
        ));
    }
    if artboard_ids.len() > MAX_ARTBOARDS {
        warnings.push(format!(
            "artboard count {} exceeds v1 limit {MAX_ARTBOARDS}; kept first {MAX_ARTBOARDS}",
            artboard_ids.len()
        ));
        artboard_ids.truncate(MAX_ARTBOARDS);
    }

    let (root_name, root_name_modified) = sanitize_name(&doc.name);
    if root_name_modified {
        warnings.push("document name was sanitized or truncated to fit v1 rules".to_owned());
    }

    let mut projector = Projector {
        doc,
        layout,
        resolved_instances,
        opts,
        tokens: &token_table,
        ids: IdRegistry::new(),
        warnings: &mut warnings,
        active_cycles: HashSet::new(),
        remaining_layers: MAX_NODES,
        remaining_truncation_budget: MAX_NODES,
        remaining_work_steps: MAX_TRAVERSAL_STEPS,
        work_budget_exhausted: false,
        truncation_count_capped: false,
        layer_count: 0,
        truncated_layers: 0,
        depth_truncated_count: 0,
        layer_cap_truncated_count: 0,
        next_drop_scope_id: 1,
    };

    let mut artboards = Vec::with_capacity(artboard_ids.len());
    for (node_id, canonical_occ) in artboard_ids {
        if projector.work_budget_exhausted && !artboards.is_empty() {
            break;
        }
        if let Some(artboard) = projector.project_artboard(&node_id, canonical_occ) {
            artboards.push(artboard);
        }
    }

    if projector.depth_truncated_count > 0 {
        if projector.truncation_count_capped {
            projector.warnings.push(format!(
                "truncated at least {} descendant layers beyond v1 max depth {MAX_INSPECTOR_DEPTH} (count capped at {MAX_NODES})",
                projector.depth_truncated_count
            ));
        } else {
            projector.warnings.push(format!(
                "truncated {} descendant layers beyond v1 max depth {MAX_INSPECTOR_DEPTH}",
                projector.depth_truncated_count
            ));
        }
    }
    if projector.layer_cap_truncated_count > 0 {
        if projector.truncation_count_capped {
            projector.warnings.push(format!(
                "truncated at least {} layers exceeding v1 max node limit {MAX_NODES} (count capped at {MAX_NODES})",
                projector.layer_cap_truncated_count
            ));
        } else {
            projector.warnings.push(format!(
                "truncated {} layers exceeding v1 max node limit {MAX_NODES}",
                projector.layer_cap_truncated_count
            ));
        }
    }
    if projector.work_budget_exhausted {
        projector.warnings.push(format!(
            "traversal exceeded max work budget {MAX_TRAVERSAL_STEPS}; remaining unvisited nodes were skipped"
        ));
    }

    let mut truncated_layers = projector.truncated_layers;
    let mut layer_count = projector.layer_count;

    if artboards.is_empty() {
        return Err(DesignError::Validation(
            "document contains no projectable artboards".to_owned(),
        ));
    }

    let tokens_opt = if token_table.tokens.is_empty() {
        None
    } else {
        Some(token_table.tokens)
    };

    let root = RootJson {
        schema_version: SCHEMA_VERSION,
        name: root_name,
        tokens: tokens_opt,
        artboards,
        fig: opts.fig.clone(),
    };

    let mut json = serialize_root(&root, opts.pretty)?;
    if json.len() > MAX_INSPECTOR_JSON_BYTES && opts.pretty {
        let compact = serialize_root(&root, false)?;
        if compact.len() <= json.len() {
            warnings
                .push("pretty JSON exceeded 1 MiB limit; emitted compact JSON instead".to_owned());
            json = compact;
        }
    }

    if json.len() > MAX_INSPECTOR_JSON_BYTES {
        let (fitted_json, kept, dropped) = fit_root_within_byte_limit(&root)?;
        json = fitted_json;
        truncated_layers += dropped;
        layer_count = kept;
        warnings.push(format!(
            "JSON exceeded {MAX_INSPECTOR_JSON_BYTES} bytes; pruned {dropped} layers to fit within v1 byte limit"
        ));
    }

    let artboard_count = root.artboards.len();

    validate_inspector_v1_json(json.as_bytes())?;

    Ok(ProjectionResult {
        json,
        warnings,
        truncated_layers,
        artboard_count,
        layer_count,
    })
}

fn serialize_root(root: &RootJson, pretty: bool) -> DesignResult<String> {
    if pretty {
        serde_json::to_string_pretty(root)
    } else {
        serde_json::to_string(root)
    }
    .map_err(|err| DesignError::Internal(format!("failed to serialize inspector v1 JSON: {err}")))
}

fn fit_root_within_byte_limit(root: &RootJson) -> DesignResult<(String, usize, usize)> {
    let total_layers = count_artboards_layers(&root.artboards);
    let mut low = 0usize;
    let mut high = total_layers;
    let mut best: Option<(String, usize)> = None;

    while low <= high {
        let mid = low + (high - low) / 2;
        let (trimmed, kept) = trim_artboards_to_cap(&root.artboards, mid);
        let candidate = RootJson {
            schema_version: root.schema_version,
            name: root.name.clone(),
            tokens: root.tokens.clone(),
            artboards: trimmed,
            fig: root.fig.clone(),
        };
        let bytes = serialize_root(&candidate, false)?;
        if bytes.len() <= MAX_INSPECTOR_JSON_BYTES {
            best = Some((bytes, kept));
            if mid == total_layers {
                break;
            }
            low = mid + 1;
        } else {
            if mid == 0 {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_INSPECTOR_JSON_BYTES",
                    actual: bytes.len() as u64,
                    max: MAX_INSPECTOR_JSON_BYTES as u64,
                });
            }
            high = mid - 1;
        }
    }

    match best {
        Some((json, kept)) => Ok((json, kept, total_layers.saturating_sub(kept))),
        None => Err(DesignError::LimitExceeded {
            limit: "MAX_INSPECTOR_JSON_BYTES",
            actual: serialize_root(root, false)?.len() as u64,
            max: MAX_INSPECTOR_JSON_BYTES as u64,
        }),
    }
}

fn count_artboards_layers(artboards: &[ArtboardJson]) -> usize {
    artboards
        .iter()
        .map(|board| count_layer_slice(&board.children))
        .sum()
}

fn count_layer_slice(layers: &[LayerJson]) -> usize {
    let mut count = 0usize;
    let mut stack: Vec<&[LayerJson]> = vec![layers];
    while let Some(slice) = stack.pop() {
        for layer in slice {
            count += 1;
            if let LayerJson::Frame { children, .. } = layer
                && !children.is_empty()
            {
                stack.push(children.as_slice());
            }
        }
    }
    count
}

fn trim_artboards_to_cap(artboards: &[ArtboardJson], cap: usize) -> (Vec<ArtboardJson>, usize) {
    let mut remaining = cap;
    let mut kept = 0usize;
    let trimmed = artboards
        .iter()
        .map(|board| {
            let mut copy = board.clone();
            copy.children = trim_layers_to_cap(&board.children, &mut remaining, &mut kept);
            copy
        })
        .collect();
    (trimmed, kept)
}

struct TrimFrameMeta {
    id: String,
    x: Option<f64>,
    y: Option<f64>,
    width: f64,
    height: f64,
    fill: Option<String>,
    radius: Option<f64>,
    layout: Option<StackJson>,
    gap: Option<f64>,
    padding: Option<f64>,
}

struct TrimFrame<'a> {
    src: &'a [LayerJson],
    next_index: usize,
    out: Vec<LayerJson>,
    frame_meta: Option<TrimFrameMeta>,
}

fn trim_layers_to_cap(
    layers: &[LayerJson],
    remaining: &mut usize,
    kept: &mut usize,
) -> Vec<LayerJson> {
    let mut stack = vec![TrimFrame {
        src: layers,
        next_index: 0,
        out: Vec::new(),
        frame_meta: None,
    }];
    loop {
        let next_layer = {
            let Some(top) = stack.last_mut() else {
                return Vec::new();
            };
            if *remaining > 0 && top.next_index < top.src.len() {
                let slice = top.src;
                let layer = &slice[top.next_index];
                top.next_index += 1;
                *remaining -= 1;
                *kept += 1;
                Some(layer)
            } else {
                None
            }
        };
        if let Some(layer) = next_layer {
            match layer {
                LayerJson::Frame {
                    id,
                    x,
                    y,
                    width,
                    height,
                    fill,
                    radius,
                    layout,
                    gap,
                    padding,
                    children,
                } => {
                    stack.push(TrimFrame {
                        src: children.as_slice(),
                        next_index: 0,
                        out: Vec::new(),
                        frame_meta: Some(TrimFrameMeta {
                            id: id.clone(),
                            x: *x,
                            y: *y,
                            width: *width,
                            height: *height,
                            fill: fill.clone(),
                            radius: *radius,
                            layout: *layout,
                            gap: *gap,
                            padding: *padding,
                        }),
                    });
                }
                LayerJson::Rect { .. } | LayerJson::Text { .. } | LayerJson::Image { .. } => {
                    if let Some(top) = stack.last_mut() {
                        top.out.push(layer.clone());
                    }
                }
            }
        } else {
            let Some(finished) = stack.pop() else {
                return Vec::new();
            };
            if let Some(meta) = finished.frame_meta {
                let frame = LayerJson::Frame {
                    id: meta.id,
                    x: meta.x,
                    y: meta.y,
                    width: meta.width,
                    height: meta.height,
                    fill: meta.fill,
                    radius: meta.radius,
                    layout: meta.layout,
                    gap: meta.gap,
                    padding: meta.padding,
                    children: finished.out,
                };
                if let Some(parent) = stack.last_mut() {
                    parent.out.push(frame);
                }
            } else {
                return finished.out;
            }
        }
    }
}

struct Projector<'a> {
    doc: &'a AkDesignDocument,
    layout: &'a BTreeMap<OccurrenceId, LayoutBox>,
    resolved_instances: Option<&'a BTreeMap<OccurrenceId, ExpandedInstance>>,
    opts: &'a ProjectionOptions,
    tokens: &'a TokenTable,
    ids: IdRegistry,
    warnings: &'a mut Vec<String>,
    active_cycles: HashSet<CycleKey>,
    remaining_layers: usize,
    remaining_truncation_budget: usize,
    remaining_work_steps: usize,
    work_budget_exhausted: bool,
    truncation_count_capped: bool,
    layer_count: usize,
    truncated_layers: usize,
    depth_truncated_count: usize,
    layer_cap_truncated_count: usize,
    next_drop_scope_id: usize,
}

impl<'a> Projector<'a> {
    pub(super) fn count_dropped_child(
        &mut self,
        root_input: ChildInput,
        parent_occ: &OccurrenceId,
    ) -> usize {
        if self.truncation_count_capped || self.work_budget_exhausted {
            return 0;
        }
        let mut counted = 0usize;
        let mut visited_occs: HashSet<OccurrenceId> = HashSet::new();
        let mut visited_doc: HashSet<(usize, NodeId)> = HashSet::new();
        let initial_scope = match &root_input {
            ChildInput::Resolved(_) => 0,
            ChildInput::Doc { instance_depth, .. } => {
                if *instance_depth == 0 {
                    0
                } else {
                    let scope = self.next_drop_scope_id;
                    self.next_drop_scope_id = self.next_drop_scope_id.saturating_add(1);
                    scope
                }
            }
        };
        let mut first = Some((root_input, parent_occ.clone(), initial_scope));
        let mut stack: Vec<DropCursorFrame> = Vec::new();

        loop {
            if self.work_budget_exhausted {
                self.truncation_count_capped = true;
                break;
            }
            let (item, cur_parent_occ, cur_scope) = if let Some(first_item) = first.take() {
                first_item
            } else {
                let next = {
                    let Some(top) = stack.last_mut() else {
                        break;
                    };
                    top.cursor
                        .take_next(
                            self.doc,
                            &mut self.remaining_work_steps,
                            &mut self.work_budget_exhausted,
                        )
                        .map(|input| (input, top.parent_occ.clone(), top.scope_id))
                };
                match next {
                    Some(pair) => pair,
                    None => {
                        if self.work_budget_exhausted {
                            self.truncation_count_capped = true;
                            break;
                        }
                        stack.pop();
                        continue;
                    }
                }
            };

            match item {
                ChildInput::Resolved(occ) => {
                    if self.active_cycles.contains(&CycleKey::Occ(occ.clone())) {
                        continue;
                    }
                    if !visited_occs.insert(occ.clone()) {
                        continue;
                    }
                    let Some(expanded) = self.resolved_instances.and_then(|m| m.get(&occ)) else {
                        continue;
                    };
                    if !expanded.effective_node.visible {
                        continue;
                    }
                    if self.remaining_truncation_budget == 0 {
                        self.truncation_count_capped = true;
                        break;
                    }
                    counted += 1;
                    self.remaining_truncation_budget -= 1;
                    if is_container_kind(expanded.effective_node.kind)
                        && !expanded.children.is_empty()
                    {
                        stack.push(DropCursorFrame {
                            cursor: ChildCursor::new(
                                ChildSource::Resolved(expanded.children.clone()),
                                None,
                            ),
                            parent_occ: occ,
                            scope_id: cur_scope,
                        });
                    }
                }
                ChildInput::Doc {
                    node_id,
                    rel_prefix,
                    rel_id_prefix,
                    rel_name_prefix,
                    overrides,
                    instance_depth,
                    component_stack,
                    slot_ctx,
                } => {
                    let Some(raw) = self.doc.nodes.get(&node_id) else {
                        continue;
                    };
                    let canonical_occ = cur_parent_occ.child(raw.id.as_str());
                    if let Some(expanded) = self.lookup_resolved_instance(
                        raw,
                        &canonical_occ,
                        Some(&cur_parent_occ),
                        instance_depth,
                    ) {
                        let occ = expanded.occurrence_id.clone();
                        if self.active_cycles.contains(&CycleKey::Occ(occ.clone()))
                            || !visited_occs.insert(occ.clone())
                            || !expanded.effective_node.visible
                        {
                            continue;
                        }
                        if self.remaining_truncation_budget == 0 {
                            self.truncation_count_capped = true;
                            break;
                        }
                        counted += 1;
                        self.remaining_truncation_budget -= 1;
                        if is_container_kind(expanded.effective_node.kind)
                            && !expanded.children.is_empty()
                        {
                            stack.push(DropCursorFrame {
                                cursor: ChildCursor::new(
                                    ChildSource::Resolved(expanded.children.clone()),
                                    None,
                                ),
                                parent_occ: occ,
                                scope_id: cur_scope,
                            });
                        }
                        continue;
                    }
                    if self.active_cycles.contains(&CycleKey::Node(raw.id.clone())) {
                        continue;
                    }
                    if !visited_doc.insert((cur_scope, raw.id.clone())) {
                        continue;
                    }
                    if !effective_visible_with_overrides(
                        raw,
                        &rel_prefix,
                        &rel_id_prefix,
                        &rel_name_prefix,
                        &overrides,
                    ) {
                        continue;
                    }
                    if self.remaining_truncation_budget == 0 {
                        self.truncation_count_capped = true;
                        break;
                    }
                    counted += 1;
                    self.remaining_truncation_budget -= 1;
                    if !is_container_kind(raw.kind) {
                        continue;
                    }

                    let (rel_path, rel_id_path, rel_name_path) =
                        compute_rel_paths(raw, &rel_prefix, &rel_id_prefix, &rel_name_prefix);

                    if raw.kind == NodeKind::Instance && raw.component_id.is_some() {
                        let mut eff_stub = raw.clone();
                        let (child_source, trailing_slots, started_inst) = self
                            .build_doc_child_source(
                                &mut eff_stub,
                                false,
                                &rel_path,
                                &rel_id_path,
                                &rel_name_path,
                                &overrides,
                                instance_depth,
                                &component_stack,
                                slot_ctx.as_ref(),
                                false,
                            );
                        let next_scope = if started_inst {
                            let s = self.next_drop_scope_id;
                            self.next_drop_scope_id = self.next_drop_scope_id.saturating_add(1);
                            s
                        } else {
                            cur_scope
                        };
                        if !child_source.is_empty() || trailing_slots.is_some() {
                            stack.push(DropCursorFrame {
                                cursor: ChildCursor::new(child_source, trailing_slots),
                                parent_occ: canonical_occ,
                                scope_id: next_scope,
                            });
                        }
                    } else if !raw.children.is_empty() {
                        stack.push(DropCursorFrame {
                            cursor: ChildCursor::new(
                                ChildSource::Doc {
                                    child_ids: raw.children.clone(),
                                    rel_prefix: rel_path,
                                    rel_id_prefix: rel_id_path,
                                    rel_name_prefix: rel_name_path,
                                    overrides: Rc::clone(&overrides),
                                    instance_depth,
                                    component_stack: Rc::clone(&component_stack),
                                    slot_ctx,
                                },
                                None,
                            ),
                            parent_occ: canonical_occ,
                            scope_id: cur_scope,
                        });
                    }
                }
            }
        }

        counted
    }
}
