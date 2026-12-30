use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use crate::ir::{
    AkDesignDocument, Align, Justify, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord,
    OccurrenceId, OverrideValue, normalize_f64,
};

use super::Projector;
use super::instances::effective_visible_with_overrides;
use super::model::{
    ChildCursor, ChildInput, ChildSource, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MAX_TRAVERSAL_STEPS,
    ScopedOverride, StackJson, TrailingSlots, compute_rel_paths, node_segment,
    override_matches_node,
};
use super::styles::{clamp_extent, sanitize_text, uniform_padding_strict};

pub(super) fn gpui_text_size(text: &str, raw_font_size: f32) -> (f64, f64) {
    let (sanitized, _) = sanitize_text(text);
    let raw_fs = f64::from(raw_font_size);
    let font_size = if raw_fs.is_finite() && raw_fs > 0.0 {
        normalize_f64(raw_fs.min(MAX_FONT_SIZE))
    } else {
        DEFAULT_FONT_SIZE
    };
    (
        sanitized.chars().count() as f64 * font_size * 6.0 / 10.0,
        font_size * 12.0 / 10.0,
    )
}

pub(super) fn gpui_resolved_child_size(node: &NodeRecord, bx: LayoutBox) -> (f64, f64) {
    if matches!(node.kind, NodeKind::Text | NodeKind::TextPath)
        && let Some(text_data) = &node.text
    {
        return gpui_text_size(&text_data.content, text_data.default_style.font_size);
    }
    (
        clamp_extent(f64::from(bx.width)),
        clamp_extent(f64::from(bx.height)),
    )
}

pub(super) fn gpui_doc_child_size(
    raw: &NodeRecord,
    rel_prefix: &str,
    rel_id_prefix: &str,
    rel_name_prefix: &str,
    overrides: &[ScopedOverride],
    bx: LayoutBox,
) -> (f64, f64) {
    if matches!(raw.kind, NodeKind::Text | NodeKind::TextPath) {
        let mut overridden_text: Option<&str> = None;
        if !overrides.is_empty() {
            let segment = node_segment(raw);
            let (rel_path, rel_id_path, rel_name_path) =
                compute_rel_paths(raw, rel_prefix, rel_id_prefix, rel_name_prefix);
            for ov in overrides {
                if let OverrideValue::Text(content) = &ov.value
                    && override_matches_node(
                        &ov.target_path,
                        raw,
                        segment,
                        &rel_path,
                        &rel_id_path,
                        &rel_name_path,
                    )
                {
                    overridden_text = Some(content.as_str());
                }
            }
        }
        if let Some(content) = overridden_text {
            let font_size = raw
                .text
                .as_ref()
                .map_or(DEFAULT_FONT_SIZE as f32, |t| t.default_style.font_size);
            return gpui_text_size(content, font_size);
        }
        if let Some(text_data) = &raw.text {
            return gpui_text_size(&text_data.content, text_data.default_style.font_size);
        }
    }
    (
        clamp_extent(f64::from(bx.width)),
        clamp_extent(f64::from(bx.height)),
    )
}

struct ArtboardScanFrame<'a> {
    children: &'a [NodeId],
    next_index: usize,
    pushed_segment: bool,
}

fn canonical_occ_from_parents(doc: &AkDesignDocument, node_id: &NodeId) -> OccurrenceId {
    let mut segments: Vec<&str> = Vec::new();
    let mut visited: HashSet<&NodeId> = HashSet::new();
    let mut current = Some(node_id);
    while let Some(cid) = current {
        if segments.len() >= MAX_TRAVERSAL_STEPS || !visited.insert(cid) {
            break;
        }
        let Some(node) = doc.nodes.get(cid) else {
            break;
        };
        segments.push(node.id.as_str());
        current = node.parent.as_ref();
    }
    segments.reverse();
    OccurrenceId::new(segments.join("/"))
}

pub(super) fn collect_artboard_ids(doc: &AkDesignDocument) -> Vec<(NodeId, OccurrenceId)> {
    let mut artboards = Vec::new();
    let mut seen = HashSet::new();
    let mut visited: HashSet<&NodeId> = HashSet::new();
    let mut path_segments: Vec<&str> = Vec::new();
    let mut remaining_steps = MAX_TRAVERSAL_STEPS;

    for page in &doc.pages {
        if remaining_steps == 0 {
            break;
        }
        path_segments.clear();
        let mut stack = vec![ArtboardScanFrame {
            children: page.root_children.as_slice(),
            next_index: 0,
            pushed_segment: false,
        }];
        loop {
            let next = {
                let Some(top) = stack.last_mut() else {
                    break;
                };
                if remaining_steps == 0 || top.next_index >= top.children.len() {
                    None
                } else {
                    let slice = top.children;
                    let child_id = &slice[top.next_index];
                    top.next_index += 1;
                    remaining_steps -= 1;
                    Some(child_id)
                }
            };
            let Some(node_id) = next else {
                if let Some(popped) = stack.pop()
                    && popped.pushed_segment
                {
                    path_segments.pop();
                }
                continue;
            };
            if !visited.insert(node_id) {
                continue;
            }
            let Some(node) = doc.nodes.get(node_id) else {
                continue;
            };
            if !node.visible {
                continue;
            }
            if node.is_artboard {
                if seen.insert(node.id.clone()) {
                    let occ = if path_segments.is_empty() {
                        OccurrenceId::new(node.id.as_str())
                    } else {
                        let mut joined = path_segments.join("/");
                        joined.push('/');
                        joined.push_str(node.id.as_str());
                        OccurrenceId::new(joined)
                    };
                    artboards.push((node.id.clone(), occ));
                }
                continue;
            }
            if !node.children.is_empty() {
                path_segments.push(node.id.as_str());
                stack.push(ArtboardScanFrame {
                    children: node.children.as_slice(),
                    next_index: 0,
                    pushed_segment: true,
                });
            }
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for node in doc.nodes.values() {
        if node.visible && node.is_artboard && seen.insert(node.id.clone()) {
            let occ = canonical_occ_from_parents(doc, &node.id);
            artboards.push((node.id.clone(), occ));
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for page in &doc.pages {
        for root_id in &page.root_children {
            let Some(node) = doc.nodes.get(root_id) else {
                continue;
            };
            if !node.visible {
                continue;
            }
            let root_occ = OccurrenceId::new(node.id.as_str());
            if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
                for nested_id in &node.children {
                    if let Some(nested) = doc.nodes.get(nested_id)
                        && nested.visible
                        && seen.insert(nested.id.clone())
                    {
                        artboards.push((nested.id.clone(), root_occ.child(nested.id.as_str())));
                    }
                }
            } else if seen.insert(node.id.clone()) {
                artboards.push((node.id.clone(), root_occ));
            }
        }
    }
    if !artboards.is_empty() {
        return artboards;
    }

    for node in doc.nodes.values() {
        if node.visible
            && node.parent.is_none()
            && !matches!(node.kind, NodeKind::Document | NodeKind::Canvas)
            && seen.insert(node.id.clone())
        {
            artboards.push((node.id.clone(), OccurrenceId::new(node.id.as_str())));
        }
    }
    artboards
}

impl<'a> Projector<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_container_stack(
        &mut self,
        node: &NodeRecord,
        parent_occ: &OccurrenceId,
        parent_source_occ: &OccurrenceId,
        parent_node_id: &NodeId,
        parent_box: Option<LayoutBox>,
        child_source: &ChildSource,
        trailing_slots: Option<&TrailingSlots>,
        children_in_instance: bool,
    ) -> (Option<StackJson>, Option<f64>, Option<f64>) {
        let Some(al) = &node.auto_layout else {
            return (None, None, None);
        };
        let stack = match al.mode {
            LayoutMode::Horizontal if !al.wrap => StackJson::Row,
            LayoutMode::Vertical if !al.wrap => StackJson::Column,
            LayoutMode::None | LayoutMode::Grid | LayoutMode::Horizontal | LayoutMode::Vertical => {
                return (None, None, None);
            }
        };
        if al.reverse_z_index || al.justify != Justify::Start || al.align_items != Align::Start {
            return (None, None, None);
        }
        if !al.gap.is_finite() || al.gap < 0.0 {
            return (None, None, None);
        }
        let Some(pad_val) = uniform_padding_strict(&al.padding) else {
            return (None, None, None);
        };
        let gap_val = clamp_extent(f64::from(al.gap));

        let fresh_consumed = Rc::new(RefCell::new(BTreeSet::new()));
        let dry_source = child_source.clone_dry_run(&fresh_consumed);
        let dry_trailing = trailing_slots.map(|t| TrailingSlots {
            scope: Rc::clone(&t.scope),
            consumed: Rc::clone(&fresh_consumed),
            slot_names: t.slot_names.clone(),
            next_slot_index: 0,
        });
        let mut dry_cursor = ChildCursor::new(dry_source, dry_trailing);

        let mut cursor_pos = pad_val;
        let mut can_simulate_cursor = parent_box.is_some();

        while let Some(child_input) = dry_cursor.take_next(
            self.doc,
            &mut self.remaining_work_steps,
            &mut self.work_budget_exhausted,
        ) {
            match child_input {
                ChildInput::Resolved(occ) => {
                    let Some(exp) = self.resolved_instances.and_then(|m| m.get(&occ)) else {
                        continue;
                    };
                    if !exp.effective_node.visible {
                        continue;
                    }
                    if exp.effective_node.layout_positioning_absolute
                        || exp
                            .effective_node
                            .align_self
                            .is_some_and(|a| a != Align::Start)
                    {
                        return (None, None, None);
                    }
                    if can_simulate_cursor {
                        let child_src_occ =
                            parent_source_occ.child(node_segment(&exp.effective_node));
                        let cb = self.lookup_node_layout(
                            &exp.effective_node,
                            &exp.source_node_id,
                            &exp.occurrence_id,
                            &child_src_occ,
                            Some(parent_occ),
                            Some(parent_node_id),
                            children_in_instance,
                        );
                        if let (Some(pb), Some(cb)) = (parent_box, cb) {
                            let (expected_dx, expected_dy) = match stack {
                                StackJson::Row => (cursor_pos, pad_val),
                                StackJson::Column => (pad_val, cursor_pos),
                            };
                            let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                            let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                            if (actual_dx - expected_dx).abs() > 1e-2
                                || (actual_dy - expected_dy).abs() > 1e-2
                            {
                                return (None, None, None);
                            }
                            let (gpui_w, gpui_h) =
                                gpui_resolved_child_size(&exp.effective_node, cb);
                            cursor_pos += match stack {
                                StackJson::Row => gpui_w + gap_val,
                                StackJson::Column => gpui_h + gap_val,
                            };
                        } else {
                            can_simulate_cursor = false;
                        }
                    }
                }
                ChildInput::Doc {
                    node_id,
                    rel_prefix,
                    rel_id_prefix,
                    rel_name_prefix,
                    overrides,
                    instance_depth,
                    ..
                } => {
                    let Some(raw) = self.doc.nodes.get(&node_id) else {
                        continue;
                    };
                    let canonical_occ = parent_occ.child(raw.id.as_str());
                    let child_src_occ = parent_source_occ.child(node_segment(raw));
                    if let Some(exp) = self.lookup_resolved_instance(
                        raw,
                        &canonical_occ,
                        Some(parent_occ),
                        instance_depth,
                    ) {
                        if !exp.effective_node.visible {
                            continue;
                        }
                        if exp.effective_node.layout_positioning_absolute
                            || exp
                                .effective_node
                                .align_self
                                .is_some_and(|a| a != Align::Start)
                        {
                            return (None, None, None);
                        }
                        if can_simulate_cursor {
                            let cb = self.lookup_node_layout(
                                &exp.effective_node,
                                &exp.source_node_id,
                                &exp.occurrence_id,
                                &child_src_occ,
                                Some(parent_occ),
                                Some(parent_node_id),
                                children_in_instance || instance_depth > 0,
                            );
                            if let (Some(pb), Some(cb)) = (parent_box, cb) {
                                let (expected_dx, expected_dy) = match stack {
                                    StackJson::Row => (cursor_pos, pad_val),
                                    StackJson::Column => (pad_val, cursor_pos),
                                };
                                let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                                let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                                if (actual_dx - expected_dx).abs() > 1e-2
                                    || (actual_dy - expected_dy).abs() > 1e-2
                                {
                                    return (None, None, None);
                                }
                                let (gpui_w, gpui_h) =
                                    gpui_resolved_child_size(&exp.effective_node, cb);
                                cursor_pos += match stack {
                                    StackJson::Row => gpui_w + gap_val,
                                    StackJson::Column => gpui_h + gap_val,
                                };
                            } else {
                                can_simulate_cursor = false;
                            }
                        }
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
                    if raw.layout_positioning_absolute
                        || raw.align_self.is_some_and(|a| a != Align::Start)
                    {
                        return (None, None, None);
                    }
                    if can_simulate_cursor {
                        let cb = self.lookup_node_layout(
                            raw,
                            &raw.id,
                            &canonical_occ,
                            &child_src_occ,
                            Some(parent_occ),
                            Some(parent_node_id),
                            children_in_instance || instance_depth > 0,
                        );
                        if let (Some(pb), Some(cb)) = (parent_box, cb) {
                            let (expected_dx, expected_dy) = match stack {
                                StackJson::Row => (cursor_pos, pad_val),
                                StackJson::Column => (pad_val, cursor_pos),
                            };
                            let actual_dx = f64::from(cb.x) - f64::from(pb.x);
                            let actual_dy = f64::from(cb.y) - f64::from(pb.y);
                            if (actual_dx - expected_dx).abs() > 1e-2
                                || (actual_dy - expected_dy).abs() > 1e-2
                            {
                                return (None, None, None);
                            }
                            let (gpui_w, gpui_h) = gpui_doc_child_size(
                                raw,
                                &rel_prefix,
                                &rel_id_prefix,
                                &rel_name_prefix,
                                &overrides,
                                cb,
                            );
                            cursor_pos += match stack {
                                StackJson::Row => gpui_w + gap_val,
                                StackJson::Column => gpui_h + gap_val,
                            };
                        } else {
                            can_simulate_cursor = false;
                        }
                    }
                }
            }
        }

        if self.work_budget_exhausted {
            return (None, None, None);
        }

        let gap = if gap_val > 0.0 { Some(gap_val) } else { None };
        let padding = if pad_val > 0.0 { Some(pad_val) } else { None };
        (Some(stack), gap, padding)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn layout_alias_owned_by_other(
        &self,
        alias: &OccurrenceId,
        canonical_occ: &OccurrenceId,
        node: &NodeRecord,
        source_node_id: &NodeId,
        parent_occ: Option<&OccurrenceId>,
        parent_node_id: Option<&NodeId>,
        in_instance: bool,
    ) -> bool {
        if let Some(exp) = self.resolved_instances.and_then(|m| m.get(alias)) {
            let same_node = exp.source_node_id == node.id || exp.source_node_id == *source_node_id;
            let same_parent = exp.parent.as_ref() == parent_occ;
            if alias != canonical_occ && (!same_node || !same_parent) {
                return true;
            }
        }
        let alias_str = alias.as_str();
        if !alias_str.contains('/') {
            if in_instance
                || (parent_occ.is_some()
                    && self
                        .resolved_instances
                        .is_some_and(|m| m.contains_key(alias)))
            {
                return true;
            }
            return self
                .doc
                .nodes
                .get(&NodeId::new(alias_str))
                .is_some_and(|other| other.id != node.id && other.id != *source_node_id);
        }
        let leaf = alias_str.rsplit('/').next().unwrap_or(alias_str);
        leaf != node.id.as_str()
            && leaf != source_node_id.as_str()
            && self.doc.nodes.get(&NodeId::new(leaf)).is_some_and(|other| {
                other.id != node.id
                    && other.id != *source_node_id
                    && (other.parent == node.parent
                        || parent_node_id.is_some_and(|pid| other.parent.as_ref() == Some(pid)))
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lookup_node_layout(
        &self,
        node: &NodeRecord,
        source_node_id: &NodeId,
        canonical_occ: &OccurrenceId,
        source_occ: &OccurrenceId,
        parent_occ: Option<&OccurrenceId>,
        parent_node_id: Option<&NodeId>,
        in_instance: bool,
    ) -> Option<LayoutBox> {
        if let Some(&bx) = self.layout.get(canonical_occ) {
            return Some(bx);
        }
        if source_occ != canonical_occ
            && let Some(&bx) = self.layout.get(source_occ)
            && !self.layout_alias_owned_by_other(
                source_occ,
                canonical_occ,
                node,
                source_node_id,
                parent_occ,
                parent_node_id,
                in_instance,
            )
        {
            return Some(bx);
        }
        if let Some(parent) = parent_occ {
            if crate::ir::split_scoped_id(node.id.as_str()).is_none()
                && let Some(source_id) = &node.source_id
            {
                let candidate = parent.child(source_id.as_str());
                if let Some(&bx) = self.layout.get(&candidate)
                    && !self.layout_alias_owned_by_other(
                        &candidate,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
            if source_node_id != &node.id {
                let by_source = parent.child(source_node_id.as_str());
                if let Some(&bx) = self.layout.get(&by_source)
                    && !self.layout_alias_owned_by_other(
                        &by_source,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
        }
        if !in_instance {
            let id_key = OccurrenceId::new(node.id.as_str());
            if let Some(&bx) = self.layout.get(&id_key)
                && !self.layout_alias_owned_by_other(
                    &id_key,
                    canonical_occ,
                    node,
                    source_node_id,
                    parent_occ,
                    parent_node_id,
                    in_instance,
                )
            {
                return Some(bx);
            }
            if crate::ir::split_scoped_id(node.id.as_str()).is_none()
                && let Some(source_id) = &node.source_id
            {
                let key = OccurrenceId::from_source(source_id);
                if let Some(&bx) = self.layout.get(&key)
                    && !self.layout_alias_owned_by_other(
                        &key,
                        canonical_occ,
                        node,
                        source_node_id,
                        parent_occ,
                        parent_node_id,
                        in_instance,
                    )
                {
                    return Some(bx);
                }
            }
        }
        None
    }
}
