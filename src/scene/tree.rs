use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CornerRadii, ExpandedInstance, InstanceOverride, NodeId, NodeKind,
    NodeRecord, OccurrenceId, OverrideValue, SourceId, TextData, WireGuid, is_valid_source_id,
};
use crate::limits::{MAX_AST_DEPTH, MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};

pub const ORDER_KEY_MIN: u8 = b'!';
pub const ORDER_KEY_MAX: u8 = b'~';
const ORDER_KEY_MID: u8 = b'P';

pub fn is_valid_order_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .as_bytes()
            .iter()
            .all(|&b| (ORDER_KEY_MIN..=ORDER_KEY_MAX).contains(&b))
}

pub fn order_key_first() -> String {
    String::from(ORDER_KEY_MID as char)
}

fn push_order_key_above(out: &mut Vec<u8>, lower_tail: &[u8]) {
    let hi = u16::from(ORDER_KEY_MAX) + 1;
    for &b in lower_tail {
        let lo = u16::from(b);
        if hi - lo > 1 {
            let mid = (lo + (hi - lo) / 2) as u8;
            out.push(mid);
            return;
        }
        out.push(b);
    }
    out.push(ORDER_KEY_MID);
}

fn push_order_key_below(out: &mut Vec<u8>, upper_tail: &[u8]) -> DesignResult<()> {
    if let Some(pos) = upper_tail.iter().position(|&b| b > ORDER_KEY_MIN) {
        out.extend(std::iter::repeat_n(ORDER_KEY_MIN, pos));
        let diff = upper_tail[pos] - ORDER_KEY_MIN;
        if diff > 1 {
            out.push(ORDER_KEY_MIN + diff / 2);
        } else {
            out.push(ORDER_KEY_MIN);
            out.push(ORDER_KEY_MID);
        }
        return Ok(());
    }
    if upper_tail.len() >= 2 {
        out.extend(std::iter::repeat_n(ORDER_KEY_MIN, upper_tail.len() / 2));
        return Ok(());
    }
    Err(DesignError::Validation(
        "no valid order key exists strictly below minimum boundary key".to_owned(),
    ))
}

/// Computes a deterministic fractional ASCII order key strictly between `lower` and `upper`.
///
/// Generated keys use printable ASCII bytes in `'!'..='~'` and never end in `'!'` unless
/// only `'!'`-repeated boundary keys exist strictly below `upper`.
pub fn order_key_between(lower: Option<&str>, upper: Option<&str>) -> DesignResult<String> {
    if let Some(l) = lower
        && !is_valid_order_key(l)
    {
        return Err(DesignError::Validation(format!(
            "invalid lower order key `{l}`: expected non-empty ASCII in '!'..'~'"
        )));
    }
    if let Some(u) = upper
        && !is_valid_order_key(u)
    {
        return Err(DesignError::Validation(format!(
            "invalid upper order key `{u}`: expected non-empty ASCII in '!'..'~'"
        )));
    }

    let mut out = Vec::new();
    match (lower, upper) {
        (None, None) => return Ok(order_key_first()),
        (Some(l), None) => {
            push_order_key_above(&mut out, l.as_bytes());
        }
        (None, Some(u)) => {
            push_order_key_below(&mut out, u.as_bytes())?;
        }
        (Some(l), Some(u)) => {
            if l >= u {
                return Err(DesignError::Validation(format!(
                    "lower order key `{l}` must be strictly less than upper order key `{u}`"
                )));
            }
            let lb = l.as_bytes();
            let ub = u.as_bytes();
            let mut idx = 0usize;
            loop {
                match (lb.get(idx).copied(), ub.get(idx).copied()) {
                    (Some(lo), Some(hi)) if lo == hi => {
                        out.push(lo);
                        idx += 1;
                    }
                    (Some(lo), Some(hi)) => {
                        if hi - lo > 1 {
                            out.push(lo + (hi - lo) / 2);
                        } else {
                            out.push(lo);
                            push_order_key_above(&mut out, &lb[idx + 1..]);
                        }
                        break;
                    }
                    (None, Some(_)) => {
                        push_order_key_below(&mut out, &ub[idx..])?;
                        break;
                    }
                    (None, None) | (Some(_), None) => {
                        return Err(DesignError::Validation(format!(
                            "no valid order key exists between `{l}` and `{u}`"
                        )));
                    }
                }
            }
        }
    }

    String::from_utf8(out)
        .map_err(|err| DesignError::Internal(format!("order key utf8 error: {err}")))
}

pub fn generate_order_keys(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let span = usize::from(ORDER_KEY_MAX - ORDER_KEY_MIN);
    if count < span {
        let mut keys: Vec<String> = Vec::with_capacity(count);
        for i in 1..=count {
            let offset = (i * span) / (count + 1);
            let byte = (ORDER_KEY_MIN + 1).max(ORDER_KEY_MIN + offset as u8);
            keys.push(String::from(byte as char));
        }
        if keys.windows(2).all(|w| w[0] < w[1]) {
            return keys;
        }
    }

    let mut keys: Vec<String> = Vec::with_capacity(count);
    for _ in 0..count {
        let next = match keys.last() {
            None => order_key_first(),
            Some(prev) => {
                let mut out = Vec::with_capacity(prev.len() + 1);
                push_order_key_above(&mut out, prev.as_bytes());
                String::from_utf8(out).unwrap_or_else(|_| order_key_first())
            }
        };
        keys.push(next);
    }
    keys
}

pub fn slugify_source_id(name: &str) -> String {
    let mut segments = Vec::new();
    for raw_seg in name.split('.') {
        let mut clean = String::new();
        let mut last_dash = false;
        for ch in raw_seg.chars() {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                clean.push(lower);
                last_dash = false;
            } else if !clean.is_empty() && !last_dash {
                clean.push('-');
                last_dash = true;
            }
        }
        while clean.ends_with('-') {
            clean.pop();
        }
        if clean.is_empty() {
            continue;
        }
        if !clean.as_bytes()[0].is_ascii_lowercase() {
            clean.insert_str(0, "n-");
        }
        segments.push(clean);
    }
    if segments.is_empty() {
        "node".to_owned()
    } else {
        segments.join(".")
    }
}

pub fn disambiguate_source_id(base: &str, used: &BTreeSet<String>) -> SourceId {
    let slug = if is_valid_source_id(base) {
        base.to_owned()
    } else {
        slugify_source_id(base)
    };
    if !used.contains(&slug) {
        return SourceId::new_unchecked(slug);
    }
    let mut suffix = 2u64;
    loop {
        let candidate = format!("{slug}-{suffix}");
        if !used.contains(&candidate) {
            return SourceId::new_unchecked(candidate);
        }
        suffix = suffix.saturating_add(1);
    }
}

pub fn mint_wire_guid(seed: &str, used: &BTreeSet<WireGuid>) -> WireGuid {
    let mut attempt = 0u64;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(b"akort-design:wire-guid:v1\0");
        hasher.update(seed.as_bytes());
        hasher.update(b"\0");
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let session_id = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let local_id = u32::from_be_bytes([digest[4], digest[5], digest[6], digest[7]]);
        let candidate = WireGuid::new(session_id, local_id);
        if (session_id != 0 || local_id != 0) && !used.contains(&candidate) {
            return candidate;
        }
        attempt = attempt.saturating_add(1);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

fn check_cycles_dfs(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    depth: usize,
    state: &mut BTreeMap<NodeId, VisitState>,
) -> DesignResult<()> {
    if depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    state.insert(node_id.clone(), VisitState::Visiting);
    if let Some(node) = doc.nodes.get(node_id) {
        for child_id in &node.children {
            match state.get(child_id).copied() {
                Some(VisitState::Visiting) => {
                    return Err(DesignError::Validation(format!(
                        "cycle detected in scene tree involving node `{child_id}`"
                    )));
                }
                Some(VisitState::Visited) => {}
                None => check_cycles_dfs(doc, child_id, depth + 1, state)?,
            }
        }
    }
    state.insert(node_id.clone(), VisitState::Visited);
    Ok(())
}

pub fn validate_tree(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut page_roots: BTreeMap<&NodeId, BTreeSet<&NodeId>> = BTreeMap::new();
    let mut global_page_roots: BTreeMap<&NodeId, &NodeId> = BTreeMap::new();
    for page in &doc.pages {
        if page_roots.contains_key(&page.id) {
            return Err(DesignError::Validation(format!(
                "duplicate page id `{}`",
                page.id
            )));
        }
        let mut seen_root = BTreeSet::new();
        for root_id in &page.root_children {
            if !seen_root.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate root child `{root_id}` in page `{}`",
                    page.id
                )));
            }
            if let Some(prev_page_id) = global_page_roots.insert(root_id, &page.id) {
                return Err(DesignError::Validation(format!(
                    "root child `{root_id}` is shared across pages `{prev_page_id}` and `{}`",
                    page.id
                )));
            }
            let Some(root_node) = doc.nodes.get(root_id) else {
                return Err(DesignError::Validation(format!(
                    "page `{}` references missing root child `{root_id}`",
                    page.id
                )));
            };
            if let Some(parent) = &root_node.parent
                && parent != &page.id
            {
                return Err(DesignError::Validation(format!(
                    "page `{}` root child `{root_id}` has mismatched parent `{parent}`",
                    page.id
                )));
            }
        }
        page_roots.insert(&page.id, seen_root);
    }

    for (key, node) in &doc.nodes {
        if &node.id != key {
            return Err(DesignError::Validation(format!(
                "node map key `{key}` does not match node.id `{}`",
                node.id
            )));
        }

        if node.kind == NodeKind::Instance
            && let Some(comp_id) = &node.component_id
        {
            let Some(target) = doc.nodes.get(comp_id) else {
                return Err(DesignError::Validation(format!(
                    "instance `{key}` references missing component `{comp_id}`"
                )));
            };
            if !matches!(target.kind, NodeKind::Component | NodeKind::ComponentSet) {
                return Err(DesignError::Validation(format!(
                    "instance `{key}` target `{comp_id}` has kind `{:?}`, expected Component or ComponentSet",
                    target.kind
                )));
            }
        }

        let mut seen_children = BTreeSet::new();
        for child_id in &node.children {
            if child_id == key {
                return Err(DesignError::Validation(format!(
                    "node `{key}` cannot list itself as a child"
                )));
            }
            if !seen_children.insert(child_id) {
                return Err(DesignError::Validation(format!(
                    "node `{key}` lists duplicate child `{child_id}`"
                )));
            }
            let Some(child) = doc.nodes.get(child_id) else {
                return Err(DesignError::Validation(format!(
                    "node `{key}` references missing child `{child_id}`"
                )));
            };
            if child.parent.as_ref() != Some(key) {
                return Err(DesignError::Validation(format!(
                    "child `{child_id}` of `{key}` has mismatched parent `{:?}`",
                    child.parent
                )));
            }
        }

        if let Some(parent_id) = &node.parent {
            if parent_id == key {
                return Err(DesignError::Validation(format!(
                    "node `{key}` cannot be its own parent"
                )));
            }
            if let Some(parent_node) = doc.nodes.get(parent_id) {
                if !parent_node.children.iter().any(|c| c == key) {
                    return Err(DesignError::Validation(format!(
                        "orphan node `{key}` points to parent `{parent_id}` that does not list it as a child"
                    )));
                }
            } else if let Some(roots) = page_roots.get(parent_id) {
                if !roots.contains(key) {
                    return Err(DesignError::Validation(format!(
                        "orphan node `{key}` points to page `{parent_id}` that does not list it in root_children"
                    )));
                }
            } else {
                return Err(DesignError::Validation(format!(
                    "orphan node `{key}` references missing parent `{parent_id}`"
                )));
            }
        }
    }

    let mut visit_state = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        let is_root = node
            .parent
            .as_ref()
            .is_none_or(|p| !doc.nodes.contains_key(p));
        if is_root && !visit_state.contains_key(node_id) {
            check_cycles_dfs(doc, node_id, 0, &mut visit_state)?;
        }
    }
    for node_id in doc.nodes.keys() {
        if !visit_state.contains_key(node_id) {
            check_cycles_dfs(doc, node_id, 0, &mut visit_state)?;
        }
    }

    // Also verify parent-pointer chains are acyclic even if a disconnected parent cycle had no children edges.
    for start_id in doc.nodes.keys() {
        let mut seen = BTreeSet::new();
        let mut cursor = Some(start_id);
        let mut depth = 0usize;
        while let Some(cur) = cursor {
            if depth > MAX_AST_DEPTH {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_AST_DEPTH",
                    actual: depth as u64,
                    max: MAX_AST_DEPTH as u64,
                });
            }
            if !seen.insert(cur) {
                return Err(DesignError::Validation(format!(
                    "parent-pointer cycle detected involving node `{cur}`"
                )));
            }
            cursor = doc.nodes.get(cur).and_then(|n| n.parent.as_ref());
            if cursor.is_some_and(|p| doc.nodes.contains_key(p)) {
                depth += 1;
            }
        }
    }

    Ok(())
}

pub fn ancestors(doc: &AkDesignDocument, node_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    if !doc.nodes.contains_key(node_id) {
        return Err(DesignError::NotFound(format!("node `{node_id}` not found")));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    seen.insert(node_id.clone());

    let mut depth = 0usize;
    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.clone());
    while let Some(parent_id) = current {
        depth += 1;
        if depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        if !seen.insert(parent_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while walking ancestors of `{node_id}` at `{parent_id}`"
            )));
        }
        out.push(parent_id.clone());
        current = doc.nodes.get(&parent_id).and_then(|n| n.parent.clone());
    }
    Ok(out)
}

pub fn subtree_ids(doc: &AkDesignDocument, root_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    if !doc.nodes.contains_key(root_id) {
        return Err(DesignError::NotFound(format!("node `{root_id}` not found")));
    }
    let mut result = Vec::new();
    let mut active = BTreeSet::new();
    collect_subtree(doc, root_id, 0, &mut active, &mut result)?;
    Ok(result)
}

fn collect_subtree(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    depth: usize,
    active: &mut BTreeSet<NodeId>,
    out: &mut Vec<NodeId>,
) -> DesignResult<()> {
    if depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    if !active.insert(node_id.clone()) {
        return Err(DesignError::Validation(format!(
            "cycle detected in subtree at node `{node_id}`"
        )));
    }
    let node = doc
        .nodes
        .get(node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
    out.push(node_id.clone());
    for child_id in &node.children {
        collect_subtree(doc, child_id, depth + 1, active, out)?;
    }
    active.remove(node_id);
    Ok(())
}

pub fn find_nodes<F>(
    doc: &AkDesignDocument,
    root: Option<&NodeId>,
    pred: F,
) -> DesignResult<Vec<NodeId>>
where
    F: Fn(&NodeRecord) -> bool,
{
    let candidates = if let Some(root_id) = root {
        subtree_ids(doc, root_id)?
    } else {
        let mut ordered = Vec::new();
        let mut visited = BTreeSet::new();
        for page in &doc.pages {
            for root_id in &page.root_children {
                if doc.nodes.contains_key(root_id) {
                    for id in subtree_ids(doc, root_id)? {
                        if visited.insert(id.clone()) {
                            ordered.push(id);
                        }
                    }
                }
            }
        }
        for (node_id, node) in &doc.nodes {
            let is_root = node
                .parent
                .as_ref()
                .is_none_or(|p| !doc.nodes.contains_key(p));
            if is_root && !visited.contains(node_id) {
                for id in subtree_ids(doc, node_id)? {
                    if visited.insert(id.clone()) {
                        ordered.push(id);
                    }
                }
            }
        }
        for node_id in doc.nodes.keys() {
            if visited.insert(node_id.clone()) {
                ordered.push(node_id.clone());
            }
        }
        ordered
    };

    let mut matched = Vec::new();
    for id in candidates {
        if let Some(node) = doc.nodes.get(&id)
            && pred(node)
        {
            matched.push(id);
        }
    }
    Ok(matched)
}

const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";
pub const SLOT_ANCHOR_OVERRIDE_PREFIX: &str = "__akort_slot_anchor__:";

pub fn slot_anchor_override(slot_name: &str, order_key: &str) -> InstanceOverride {
    InstanceOverride {
        target_path: format!("{SLOT_ANCHOR_OVERRIDE_PREFIX}{slot_name}"),
        value: OverrideValue::Property(serde_json::Value::String(order_key.to_owned())),
    }
}

fn slot_anchor_override_info<'a>(
    target_path: &'a str,
    value: &'a OverrideValue,
) -> Option<(&'a str, &'a str)> {
    let slot_name = target_path.strip_prefix(SLOT_ANCHOR_OVERRIDE_PREFIX)?;
    if slot_name.is_empty() {
        return None;
    }
    match value {
        OverrideValue::Property(serde_json::Value::String(order_key)) => {
            Some((slot_name, order_key.as_str()))
        }
        _ => None,
    }
}

fn empty_slot_override_name<'a>(target_path: &'a str, value: &OverrideValue) -> Option<&'a str> {
    let slot_name = target_path.strip_prefix(EMPTY_SLOT_OVERRIDE_PREFIX)?;
    if slot_name.is_empty() {
        return None;
    }
    match value {
        OverrideValue::Property(serde_json::Value::Array(arr)) if arr.is_empty() => Some(slot_name),
        _ => None,
    }
}

#[derive(Clone)]
struct ScopedOverride {
    target_path: String,
    value: OverrideValue,
}

struct ExpandScope<'a> {
    parent_occ: Option<&'a OccurrenceId>,
    rel_prefix: &'a str,
    source_rel_prefix: &'a str,
    overrides: &'a [ScopedOverride],
    instance_depth: usize,
    tree_depth: usize,
    origin_component: Option<&'a NodeId>,
    slot_fills: Option<&'a BTreeMap<String, Vec<NodeId>>>,
    outer_overrides: &'a [ScopedOverride],
    outer_origin_component: Option<&'a NodeId>,
    outer_rel_prefix: &'a str,
    outer_source_rel_prefix: &'a str,
}

struct InstanceExpandInput<'a> {
    inst_node: &'a NodeRecord,
    effective_inst: NodeRecord,
    fills_overridden: bool,
    occ_id: OccurrenceId,
    rel_path: &'a str,
    source_rel_path: &'a str,
    comp_ref: &'a NodeId,
}

struct ExpandCtx<'a> {
    doc: &'a AkDesignDocument,
    out: BTreeMap<OccurrenceId, ExpandedInstance>,
    total_visits: usize,
    component_stack: Vec<NodeId>,
    node_stack: BTreeSet<NodeId>,
}

impl<'a> ExpandCtx<'a> {
    fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            out: BTreeMap::new(),
            total_visits: 0,
            component_stack: Vec::new(),
            node_stack: BTreeSet::new(),
        }
    }

    fn reserve_occurrence(&mut self) -> DesignResult<()> {
        self.total_visits = self.total_visits.saturating_add(1);
        if self.total_visits > MAX_EXPANDED_INSTANCES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: self.total_visits as u64,
                max: MAX_EXPANDED_INSTANCES as u64,
            });
        }
        Ok(())
    }

    fn allocate_unique_occ(
        &self,
        parent_occ: Option<&OccurrenceId>,
        segment: &str,
    ) -> OccurrenceId {
        let base = match parent_occ {
            Some(parent) => parent.child(segment),
            None => OccurrenceId::new(segment),
        };
        if !self.out.contains_key(&base) {
            return base;
        }
        let mut suffix = 2u64;
        loop {
            let candidate_seg = format!("{segment}#{suffix}");
            let candidate = match parent_occ {
                Some(parent) => parent.child(&candidate_seg),
                None => OccurrenceId::new(candidate_seg),
            };
            if !self.out.contains_key(&candidate) {
                return candidate;
            }
            suffix = suffix.saturating_add(1);
        }
    }

    fn expand_node(
        &mut self,
        node_id: &NodeId,
        scope: &ExpandScope<'_>,
        consumed_slots: &mut BTreeSet<String>,
    ) -> DesignResult<OccurrenceId> {
        if scope.tree_depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: scope.tree_depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        self.reserve_occurrence()?;
        let node = self
            .doc
            .nodes
            .get(node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

        let segment = node.id.as_str();
        let source_segment = node.source_id.as_ref().map_or(segment, SourceId::as_str);
        let occ_id = self.allocate_unique_occ(scope.parent_occ, segment);
        let rel_path = if scope.rel_prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{}/{segment}", scope.rel_prefix)
        };
        let source_rel_path = if scope.source_rel_prefix.is_empty() {
            source_segment.to_owned()
        } else {
            format!("{}/{source_segment}", scope.source_rel_prefix)
        };

        let mut effective = node.clone();
        let fills_overridden = apply_matching_overrides(
            &mut effective,
            &rel_path,
            &source_rel_path,
            segment,
            scope.overrides,
        );

        if node.kind == NodeKind::Instance
            && let Some(comp_ref) = &node.component_id
        {
            return self.expand_instance_node(
                InstanceExpandInput {
                    inst_node: node,
                    effective_inst: effective,
                    fills_overridden,
                    occ_id,
                    rel_path: &rel_path,
                    source_rel_path: &source_rel_path,
                    comp_ref,
                },
                scope,
            );
        }

        if !self.node_stack.insert(node_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while expanding scene at node `{node_id}`"
            )));
        }

        self.out.insert(
            occ_id.clone(),
            ExpandedInstance {
                occurrence_id: occ_id.clone(),
                source_node_id: node.id.clone(),
                component_id: scope.origin_component.cloned(),
                parent: scope.parent_occ.cloned(),
                children: Vec::new(),
                effective_node: effective,
            },
        );

        let child_scope = ExpandScope {
            parent_occ: Some(&occ_id),
            rel_prefix: &rel_path,
            source_rel_prefix: &source_rel_path,
            overrides: scope.overrides,
            instance_depth: scope.instance_depth,
            tree_depth: scope.tree_depth + 1,
            origin_component: scope.origin_component,
            slot_fills: scope.slot_fills,
            outer_overrides: scope.outer_overrides,
            outer_origin_component: scope.outer_origin_component,
            outer_rel_prefix: scope.outer_rel_prefix,
            outer_source_rel_prefix: scope.outer_source_rel_prefix,
        };
        let child_res = self.expand_children(&occ_id, node, &child_scope, consumed_slots);
        self.node_stack.remove(node_id);
        let child_occs = child_res?;

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }

    fn expand_slot_fill_children(
        &mut self,
        parent_occ: &OccurrenceId,
        filled_ids: &[NodeId],
        child_scope: &ExpandScope<'_>,
        child_occs: &mut Vec<OccurrenceId>,
    ) -> DesignResult<()> {
        if filled_ids.is_empty() {
            return Ok(());
        }
        let fill_scope = ExpandScope {
            parent_occ: Some(parent_occ),
            rel_prefix: child_scope.outer_rel_prefix,
            source_rel_prefix: child_scope.outer_source_rel_prefix,
            overrides: child_scope.outer_overrides,
            instance_depth: child_scope.instance_depth,
            tree_depth: child_scope.tree_depth,
            origin_component: child_scope.outer_origin_component,
            slot_fills: None,
            outer_overrides: child_scope.outer_overrides,
            outer_origin_component: child_scope.outer_origin_component,
            outer_rel_prefix: child_scope.outer_rel_prefix,
            outer_source_rel_prefix: child_scope.outer_source_rel_prefix,
        };
        let mut empty_consumed = BTreeSet::new();
        // Restore call-site component stack while expanding call-site slot fill nodes.
        let popped_comp = self.component_stack.pop();
        let mut expand_res: DesignResult<()> = Ok(());
        for fill_child_id in filled_ids {
            match self.expand_node(fill_child_id, &fill_scope, &mut empty_consumed) {
                Ok(fill_occ) => child_occs.push(fill_occ),
                Err(err) => {
                    expand_res = Err(err);
                    break;
                }
            }
        }
        if let Some(comp) = popped_comp {
            self.component_stack.push(comp);
        }
        expand_res
    }

    fn expand_children(
        &mut self,
        parent_occ: &OccurrenceId,
        container_node: &NodeRecord,
        child_scope: &ExpandScope<'_>,
        consumed_slots: &mut BTreeSet<String>,
    ) -> DesignResult<Vec<OccurrenceId>> {
        let mut child_occs = Vec::with_capacity(container_node.children.len());
        let mut replaced_slots_here: BTreeSet<String> = BTreeSet::new();
        let doc = self.doc;

        let mut slot_anchors: Vec<(&str, &str, usize)> = container_node
            .instance_overrides
            .iter()
            .enumerate()
            .filter_map(|(orig_idx, ov)| {
                slot_anchor_override_info(&ov.target_path, &ov.value)
                    .map(|(slot_name, order_key)| (slot_name, order_key, orig_idx))
            })
            .collect();
        slot_anchors.sort_by(|a, b| {
            a.1.is_empty()
                .cmp(&b.1.is_empty())
                .then_with(|| a.1.cmp(b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut anchor_idx = 0usize;

        for child_id in &container_node.children {
            let child_order_key = doc.nodes.get(child_id).map_or("", |n| n.order_key.as_str());
            if !child_order_key.is_empty() {
                while anchor_idx < slot_anchors.len() {
                    let (anchor_slot, anchor_key, _) = slot_anchors[anchor_idx];
                    if !anchor_key.is_empty() && anchor_key <= child_order_key {
                        anchor_idx += 1;
                        if let Some(slot_fills) = child_scope.slot_fills
                            && let Some(filled_ids) = slot_fills.get(anchor_slot)
                            && replaced_slots_here.insert(anchor_slot.to_owned())
                            && consumed_slots.insert(anchor_slot.to_owned())
                            && !filled_ids.is_empty()
                        {
                            self.expand_slot_fill_children(
                                parent_occ,
                                filled_ids,
                                child_scope,
                                &mut child_occs,
                            )?;
                        }
                    } else {
                        break;
                    }
                }
            }

            let slot_name = doc.nodes.get(child_id).and_then(|n| n.slot_name.as_deref());

            if let Some(slot_name) = slot_name
                && let Some(slot_fills) = child_scope.slot_fills
                && let Some(filled_ids) = slot_fills.get(slot_name)
            {
                if replaced_slots_here.insert(slot_name.to_owned())
                    && consumed_slots.insert(slot_name.to_owned())
                    && !filled_ids.is_empty()
                {
                    self.expand_slot_fill_children(
                        parent_occ,
                        filled_ids,
                        child_scope,
                        &mut child_occs,
                    )?;
                }
            } else {
                let child_occ = self.expand_node(child_id, child_scope, consumed_slots)?;
                child_occs.push(child_occ);
            }
        }

        while anchor_idx < slot_anchors.len() {
            let (anchor_slot, _, _) = slot_anchors[anchor_idx];
            anchor_idx += 1;
            if let Some(slot_fills) = child_scope.slot_fills
                && let Some(filled_ids) = slot_fills.get(anchor_slot)
                && replaced_slots_here.insert(anchor_slot.to_owned())
                && consumed_slots.insert(anchor_slot.to_owned())
                && !filled_ids.is_empty()
            {
                self.expand_slot_fill_children(
                    parent_occ,
                    filled_ids,
                    child_scope,
                    &mut child_occs,
                )?;
            }
        }

        Ok(child_occs)
    }

    fn expand_instance_node(
        &mut self,
        input: InstanceExpandInput<'_>,
        scope: &ExpandScope<'_>,
    ) -> DesignResult<OccurrenceId> {
        let inst_id = input.inst_node.id.clone();
        let next_depth = scope.instance_depth + 1;
        if next_depth > MAX_INSTANCE_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: next_depth as u64,
                max: MAX_INSTANCE_DEPTH as u64,
            });
        }

        let target_node = self.doc.nodes.get(input.comp_ref).ok_or_else(|| {
            DesignError::NotFound(format!(
                "instance `{inst_id}` references missing component `{}`",
                input.comp_ref
            ))
        })?;

        let combined_overrides = build_nested_overrides(
            &input.inst_node.instance_overrides,
            scope.overrides,
            input.rel_path,
            input.source_rel_path,
        );

        let resolved_comp = match target_node.kind {
            NodeKind::Component => target_node,
            NodeKind::ComponentSet => {
                select_component_variant(self.doc, target_node, &combined_overrides)?
            }
            other => {
                return Err(DesignError::Validation(format!(
                    "instance `{inst_id}` target `{}` has kind `{other:?}`, expected Component or ComponentSet",
                    input.comp_ref
                )));
            }
        };

        if self.component_stack.iter().any(|c| c == &resolved_comp.id) {
            return Err(DesignError::Validation(format!(
                "cyclic component instancing detected involving `{}`",
                resolved_comp.id
            )));
        }

        if !self.node_stack.insert(inst_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while expanding scene at node `{inst_id}`"
            )));
        }

        let mut effective_inst = input.effective_inst;
        inherit_component_properties(&mut effective_inst, resolved_comp, input.fills_overridden);

        let mut inst_slot_fills: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
        for ov in &combined_overrides {
            if let Some(slot_name) = empty_slot_override_name(&ov.target_path, &ov.value) {
                inst_slot_fills.entry(slot_name.to_owned()).or_default();
            }
        }
        for child_id in &input.inst_node.children {
            if let Some(child_node) = self.doc.nodes.get(child_id)
                && let Some(slot_name) = &child_node.slot_name
            {
                inst_slot_fills
                    .entry(slot_name.clone())
                    .or_default()
                    .push(child_id.clone());
            }
        }

        let occ_id = input.occ_id;
        self.out.insert(
            occ_id.clone(),
            ExpandedInstance {
                occurrence_id: occ_id.clone(),
                source_node_id: inst_id.clone(),
                component_id: Some(resolved_comp.id.clone()),
                parent: scope.parent_occ.cloned(),
                children: Vec::new(),
                effective_node: effective_inst,
            },
        );

        self.component_stack.push(resolved_comp.id.clone());

        let mut consumed_slots: BTreeSet<String> = BTreeSet::new();
        let child_scope = ExpandScope {
            parent_occ: Some(&occ_id),
            rel_prefix: "",
            source_rel_prefix: "",
            overrides: &combined_overrides,
            instance_depth: next_depth,
            tree_depth: scope.tree_depth + 1,
            origin_component: Some(&resolved_comp.id),
            slot_fills: if inst_slot_fills.is_empty() {
                None
            } else {
                Some(&inst_slot_fills)
            },
            outer_overrides: scope.overrides,
            outer_origin_component: scope.origin_component,
            outer_rel_prefix: input.rel_path,
            outer_source_rel_prefix: input.source_rel_path,
        };
        let comp_children_res =
            self.expand_children(&occ_id, resolved_comp, &child_scope, &mut consumed_slots);

        self.component_stack.pop();

        let mut child_occs = match comp_children_res {
            Ok(occs) => occs,
            Err(err) => {
                self.node_stack.remove(&inst_id);
                return Err(err);
            }
        };

        if !input.inst_node.children.is_empty() {
            let mut empty_consumed = BTreeSet::new();
            let fill_scope = ExpandScope {
                parent_occ: Some(&occ_id),
                rel_prefix: input.rel_path,
                source_rel_prefix: input.source_rel_path,
                overrides: scope.overrides,
                instance_depth: next_depth,
                tree_depth: scope.tree_depth + 1,
                origin_component: scope.origin_component,
                slot_fills: None,
                outer_overrides: scope.overrides,
                outer_origin_component: scope.origin_component,
                outer_rel_prefix: input.rel_path,
                outer_source_rel_prefix: input.source_rel_path,
            };
            for child_id in &input.inst_node.children {
                if let Some(child_node) = self.doc.nodes.get(child_id)
                    && let Some(slot_name) = &child_node.slot_name
                    && consumed_slots.contains(slot_name)
                {
                    continue;
                }
                match self.expand_node(child_id, &fill_scope, &mut empty_consumed) {
                    Ok(child_occ) => child_occs.push(child_occ),
                    Err(err) => {
                        self.node_stack.remove(&inst_id);
                        return Err(err);
                    }
                }
            }
        }

        self.node_stack.remove(&inst_id);

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }
}

fn inherit_component_properties(
    effective_inst: &mut NodeRecord,
    resolved_comp: &NodeRecord,
    fills_overridden: bool,
) {
    if effective_inst.auto_layout.is_none() {
        effective_inst.auto_layout = resolved_comp.auto_layout.clone();
    }
    let skip_fill_inheritance = fills_overridden || !effective_inst.fills.is_empty();
    if !skip_fill_inheritance {
        effective_inst.fills = resolved_comp.fills.clone();
    }
    if effective_inst.strokes.is_empty() {
        effective_inst.strokes = resolved_comp.strokes.clone();
    }
    if effective_inst.stroke_weights.is_none() {
        effective_inst.stroke_weights = resolved_comp.stroke_weights;
    }
    if effective_inst.effects.is_empty() {
        effective_inst.effects = resolved_comp.effects.clone();
    }
    if !effective_inst.clips_content {
        effective_inst.clips_content = resolved_comp.clips_content;
    }
    if effective_inst.corner_radii == CornerRadii::default() {
        effective_inst.corner_radii = resolved_comp.corner_radii;
    }
    if effective_inst.corner_smoothing == 0.0 {
        effective_inst.corner_smoothing = resolved_comp.corner_smoothing;
    }
    if !effective_inst.width.is_finite() || effective_inst.width <= 0.0 {
        effective_inst.width = resolved_comp.width;
    }
    if !effective_inst.height.is_finite() || effective_inst.height <= 0.0 {
        effective_inst.height = resolved_comp.height;
    }
    if effective_inst.min_width.is_none() {
        effective_inst.min_width = resolved_comp.min_width;
    }
    if effective_inst.max_width.is_none() {
        effective_inst.max_width = resolved_comp.max_width;
    }
    if effective_inst.min_height.is_none() {
        effective_inst.min_height = resolved_comp.min_height;
    }
    if effective_inst.max_height.is_none() {
        effective_inst.max_height = resolved_comp.max_height;
    }
    let has_own_fill_style = effective_inst.style_refs.contains_key("fill")
        || effective_inst.style_refs.contains_key("fills");
    for (style_key, style_val) in &resolved_comp.style_refs {
        if (skip_fill_inheritance || has_own_fill_style)
            && matches!(style_key.as_str(), "fill" | "fills")
        {
            continue;
        }
        effective_inst
            .style_refs
            .entry(style_key.clone())
            .or_insert_with(|| style_val.clone());
    }
    for (field, token) in &resolved_comp.variable_bindings.fields {
        if (skip_fill_inheritance || has_own_fill_style)
            && (matches!(field.as_str(), "fill" | "fills")
                || field.starts_with("fills[")
                || field.starts_with("fills."))
        {
            continue;
        }
        effective_inst
            .variable_bindings
            .fields
            .entry(field.clone())
            .or_insert_with(|| token.clone());
    }
}

fn build_nested_overrides(
    local_overrides: &[InstanceOverride],
    outer_overrides: &[ScopedOverride],
    inst_rel_path: &str,
    inst_source_rel_path: &str,
) -> Vec<ScopedOverride> {
    // Inner/local overrides apply first; outer overrides apply second so outer wins.
    let mut combined = Vec::with_capacity(local_overrides.len() + outer_overrides.len());
    for ov in local_overrides {
        combined.push(ScopedOverride {
            target_path: ov.target_path.clone(),
            value: ov.value.clone(),
        });
    }
    let id_prefix = format!("{inst_rel_path}/");
    let src_prefix =
        (inst_source_rel_path != inst_rel_path).then(|| format!("{inst_source_rel_path}/"));
    for outer in outer_overrides {
        if let Some(rest) = outer.target_path.strip_prefix(&id_prefix) {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if let Some(prefix) = &src_prefix
            && let Some(rest) = outer.target_path.strip_prefix(prefix.as_str())
        {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if !outer.target_path.contains('/')
            && (outer.target_path == inst_rel_path || outer.target_path == inst_source_rel_path)
            && matches!(outer.value, OverrideValue::Property(_))
        {
            combined.push(ScopedOverride {
                target_path: String::new(),
                value: outer.value.clone(),
            });
        }
    }
    combined
}

fn apply_matching_overrides(
    node: &mut NodeRecord,
    rel_path: &str,
    source_rel_path: &str,
    segment: &str,
    overrides: &[ScopedOverride],
) -> bool {
    let id_str = node.id.as_str().to_owned();
    let source_str = node.source_id.as_ref().map(|s| s.as_str().to_owned());
    let mut fills_overridden = false;
    for ov in overrides {
        let matched = ov.target_path == rel_path
            || ov.target_path == source_rel_path
            || (!ov.target_path.contains('/')
                && (ov.target_path == segment
                    || ov.target_path == id_str
                    || source_str.as_deref() == Some(ov.target_path.as_str())));
        if !matched {
            continue;
        }
        match &ov.value {
            OverrideValue::Text(content) => {
                if let Some(text) = &mut node.text {
                    text.content = content.clone();
                } else {
                    node.text = Some(TextData {
                        content: content.clone(),
                        ..TextData::default()
                    });
                }
            }
            OverrideValue::Icon(name) => {
                node.icon_name = Some(name.clone());
            }
            OverrideValue::ImageAsset(asset) => {
                node.image_asset = Some(asset.clone());
            }
            OverrideValue::Visible(visible) => {
                node.visible = *visible;
            }
            OverrideValue::Fills(paints) => {
                node.fills = paints.clone();
                fills_overridden = true;
            }
            OverrideValue::Property(_) => {}
        }
    }
    fills_overridden
}

fn parse_variant_pairs(name: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in name.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

fn select_component_variant<'a>(
    doc: &'a AkDesignDocument,
    set_node: &'a NodeRecord,
    overrides: &[ScopedOverride],
) -> DesignResult<&'a NodeRecord> {
    let mut requested: BTreeMap<String, String> = BTreeMap::new();
    for ov in overrides {
        if empty_slot_override_name(&ov.target_path, &ov.value).is_some()
            || slot_anchor_override_info(&ov.target_path, &ov.value).is_some()
        {
            continue;
        }
        if let OverrideValue::Property(val) = &ov.value {
            match val {
                serde_json::Value::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            serde_json::Value::String(st) => st.clone(),
                            other => other.to_string(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                serde_json::Value::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), other.to_string());
                }
                _ => {}
            }
        }
    }

    let variants: Vec<&NodeRecord> = set_node
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .filter(|n| n.kind == NodeKind::Component)
        .collect();

    if variants.is_empty() {
        return Err(DesignError::Validation(format!(
            "component set `{}` contains no Component variants",
            set_node.id
        )));
    }

    if !requested.is_empty() {
        let mut best: Option<(usize, &NodeRecord)> = None;
        for variant in &variants {
            let pairs = parse_variant_pairs(&variant.name);
            let mut matched_count = 0usize;
            let mut mismatch = false;
            for (k, v) in &requested {
                match pairs.get(k) {
                    Some(actual) if actual == v => matched_count += 1,
                    Some(_) => {
                        mismatch = true;
                        break;
                    }
                    None => {}
                }
            }
            if !mismatch && matched_count > 0 {
                let replace = match best {
                    None => true,
                    Some((prev_score, _)) => matched_count > prev_score,
                };
                if replace {
                    best = Some((matched_count, *variant));
                }
            }
        }
        if let Some((_, chosen)) = best {
            return Ok(chosen);
        }
    }

    Ok(variants[0])
}

pub fn expand_scene(
    doc: &AkDesignDocument,
    page_id: &NodeId,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    let page = doc
        .pages
        .iter()
        .find(|p| &p.id == page_id)
        .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))?;

    let mut ctx = ExpandCtx::new(doc);
    let root_scope = ExpandScope {
        parent_occ: None,
        rel_prefix: "",
        source_rel_prefix: "",
        overrides: &[],
        instance_depth: 0,
        tree_depth: 0,
        origin_component: None,
        slot_fills: None,
        outer_overrides: &[],
        outer_origin_component: None,
        outer_rel_prefix: "",
        outer_source_rel_prefix: "",
    };
    let mut consumed_slots = BTreeSet::new();
    for root_id in &page.root_children {
        ctx.expand_node(root_id, &root_scope, &mut consumed_slots)?;
    }
    Ok(ctx.out)
}

pub fn expand_subtree(
    doc: &AkDesignDocument,
    root_id: &NodeId,
) -> DesignResult<BTreeMap<OccurrenceId, ExpandedInstance>> {
    let mut ctx = ExpandCtx::new(doc);
    let root_scope = ExpandScope {
        parent_occ: None,
        rel_prefix: "",
        source_rel_prefix: "",
        overrides: &[],
        instance_depth: 0,
        tree_depth: 0,
        origin_component: None,
        slot_fills: None,
        outer_overrides: &[],
        outer_origin_component: None,
        outer_rel_prefix: "",
        outer_source_rel_prefix: "",
    };
    let mut consumed_slots = BTreeSet::new();
    ctx.expand_node(root_id, &root_scope, &mut consumed_slots)?;
    Ok(ctx.out)
}
