use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ExpandedInstance, InstanceOverride, NodeId, NodeKind, NodeRecord,
    OccurrenceId, OverrideValue, SourceId, TextData, WireGuid, is_valid_source_id,
};
use crate::limits::{MAX_EXPANDED_INSTANCES, MAX_INSTANCE_DEPTH};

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
    for &b in upper_tail {
        if b == ORDER_KEY_MIN {
            out.push(ORDER_KEY_MIN);
            continue;
        }
        let diff = b - ORDER_KEY_MIN;
        if diff > 1 {
            out.push(ORDER_KEY_MIN + diff / 2);
        } else {
            out.push(ORDER_KEY_MIN);
            out.push(ORDER_KEY_MID);
        }
        return Ok(());
    }
    Err(DesignError::Validation(
        "no valid order key exists strictly below minimum boundary key".to_owned(),
    ))
}

/// Computes a deterministic fractional ASCII order key strictly between `lower` and `upper`.
///
/// Generated keys use printable ASCII bytes in `'!'..='~'` and never end in `'!'`, guaranteeing
/// arbitrary-depth monotonic insertion at the front, back, or between any two generated keys.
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
    state: &mut BTreeMap<NodeId, VisitState>,
) -> DesignResult<()> {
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
                None => check_cycles_dfs(doc, child_id, state)?,
            }
        }
    }
    state.insert(node_id.clone(), VisitState::Visited);
    Ok(())
}

pub fn validate_tree(doc: &AkDesignDocument) -> DesignResult<()> {
    let mut page_roots: BTreeMap<&NodeId, BTreeSet<&NodeId>> = BTreeMap::new();
    for page in &doc.pages {
        let mut seen_root = BTreeSet::new();
        for root_id in &page.root_children {
            if !seen_root.insert(root_id) {
                return Err(DesignError::Validation(format!(
                    "duplicate root child `{root_id}` in page `{}`",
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
    for node_id in doc.nodes.keys() {
        if !visit_state.contains_key(node_id) {
            check_cycles_dfs(doc, node_id, &mut visit_state)?;
        }
    }

    // Also verify parent-pointer chains are acyclic even if a disconnected parent cycle had no children edges.
    for start_id in doc.nodes.keys() {
        let mut seen = BTreeSet::new();
        let mut cursor = Some(start_id);
        while let Some(cur) = cursor {
            if !seen.insert(cur) {
                return Err(DesignError::Validation(format!(
                    "parent-pointer cycle detected involving node `{cur}`"
                )));
            }
            cursor = doc.nodes.get(cur).and_then(|n| n.parent.as_ref());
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

    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.clone());
    while let Some(parent_id) = current {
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
    collect_subtree(doc, root_id, &mut active, &mut result)?;
    Ok(result)
}

fn collect_subtree(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    active: &mut BTreeSet<NodeId>,
    out: &mut Vec<NodeId>,
) -> DesignResult<()> {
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
        collect_subtree(doc, child_id, active, out)?;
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

#[derive(Clone)]
struct ScopedOverride {
    target_path: String,
    value: OverrideValue,
}

struct ExpandScope<'a> {
    parent_occ: Option<&'a OccurrenceId>,
    rel_prefix: &'a str,
    overrides: &'a [ScopedOverride],
    instance_depth: usize,
    origin_component: Option<&'a NodeId>,
}

struct ExpandCtx<'a> {
    doc: &'a AkDesignDocument,
    out: BTreeMap<OccurrenceId, ExpandedInstance>,
    component_stack: Vec<NodeId>,
    node_stack: BTreeSet<NodeId>,
}

impl<'a> ExpandCtx<'a> {
    fn new(doc: &'a AkDesignDocument) -> Self {
        Self {
            doc,
            out: BTreeMap::new(),
            component_stack: Vec::new(),
            node_stack: BTreeSet::new(),
        }
    }

    fn reserve_occurrence(&self) -> DesignResult<()> {
        if self.out.len() >= MAX_EXPANDED_INSTANCES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_EXPANDED_INSTANCES",
                actual: (self.out.len() + 1) as u64,
                max: MAX_EXPANDED_INSTANCES as u64,
            });
        }
        Ok(())
    }

    fn expand_node(
        &mut self,
        node_id: &NodeId,
        scope: &ExpandScope<'_>,
    ) -> DesignResult<OccurrenceId> {
        self.reserve_occurrence()?;
        let node = self
            .doc
            .nodes
            .get(node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;

        let segment = node
            .source_id
            .as_ref()
            .map(SourceId::as_str)
            .unwrap_or_else(|| node.id.as_str());
        let occ_id = match scope.parent_occ {
            Some(parent) => parent.child(segment),
            None => OccurrenceId::new(segment),
        };
        let rel_path = if scope.rel_prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{}/{segment}", scope.rel_prefix)
        };

        let mut effective = node.clone();
        apply_matching_overrides(&mut effective, &rel_path, segment, scope.overrides);

        if node.kind == NodeKind::Instance
            && let Some(comp_ref) = &node.component_id
        {
            return self.expand_instance_node(node, effective, occ_id, &rel_path, comp_ref, scope);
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
            overrides: scope.overrides,
            instance_depth: scope.instance_depth,
            origin_component: scope.origin_component,
        };
        let mut child_occs = Vec::with_capacity(node.children.len());
        for child_id in &node.children {
            let child_occ = self.expand_node(child_id, &child_scope)?;
            child_occs.push(child_occ);
        }

        self.node_stack.remove(node_id);

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }

    fn expand_instance_node(
        &mut self,
        inst_node: &NodeRecord,
        effective_inst: NodeRecord,
        occ_id: OccurrenceId,
        inst_rel_path: &str,
        comp_ref: &NodeId,
        scope: &ExpandScope<'_>,
    ) -> DesignResult<OccurrenceId> {
        let next_depth = scope.instance_depth + 1;
        if next_depth > MAX_INSTANCE_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: next_depth as u64,
                max: MAX_INSTANCE_DEPTH as u64,
            });
        }

        let target_node = self.doc.nodes.get(comp_ref).ok_or_else(|| {
            DesignError::NotFound(format!(
                "instance `{}` references missing component `{comp_ref}`",
                inst_node.id
            ))
        })?;

        let combined_overrides = build_nested_overrides(
            &inst_node.instance_overrides,
            scope.overrides,
            inst_rel_path,
        );

        let resolved_comp = match target_node.kind {
            NodeKind::Component => target_node,
            NodeKind::ComponentSet => {
                select_component_variant(self.doc, target_node, &combined_overrides)?
            }
            other => {
                return Err(DesignError::Validation(format!(
                    "instance `{}` target `{comp_ref}` has kind `{other:?}`, expected Component or ComponentSet",
                    inst_node.id
                )));
            }
        };

        if self.component_stack.iter().any(|c| c == &resolved_comp.id) {
            return Err(DesignError::Validation(format!(
                "cyclic component instancing detected involving `{}`",
                resolved_comp.id
            )));
        }

        self.component_stack.push(resolved_comp.id.clone());

        self.out.insert(
            occ_id.clone(),
            ExpandedInstance {
                occurrence_id: occ_id.clone(),
                source_node_id: inst_node.id.clone(),
                component_id: Some(resolved_comp.id.clone()),
                parent: scope.parent_occ.cloned(),
                children: Vec::new(),
                effective_node: effective_inst,
            },
        );

        let child_scope = ExpandScope {
            parent_occ: Some(&occ_id),
            rel_prefix: "",
            overrides: &combined_overrides,
            instance_depth: next_depth,
            origin_component: Some(&resolved_comp.id),
        };
        let mut child_occs = Vec::with_capacity(resolved_comp.children.len());
        for child_id in &resolved_comp.children {
            let child_occ = self.expand_node(child_id, &child_scope)?;
            child_occs.push(child_occ);
        }

        self.component_stack.pop();

        if let Some(entry) = self.out.get_mut(&occ_id) {
            entry.children = child_occs;
        }
        Ok(occ_id)
    }
}

fn build_nested_overrides(
    local_overrides: &[InstanceOverride],
    outer_overrides: &[ScopedOverride],
    inst_rel_path: &str,
) -> Vec<ScopedOverride> {
    // Inner/local overrides apply first; outer overrides apply second so outer wins.
    let mut combined = Vec::with_capacity(local_overrides.len() + outer_overrides.len());
    for ov in local_overrides {
        combined.push(ScopedOverride {
            target_path: ov.target_path.clone(),
            value: ov.value.clone(),
        });
    }
    let prefix = format!("{inst_rel_path}/");
    for outer in outer_overrides {
        if let Some(rest) = outer.target_path.strip_prefix(&prefix) {
            combined.push(ScopedOverride {
                target_path: rest.to_owned(),
                value: outer.value.clone(),
            });
        } else if !outer.target_path.contains('/')
            && outer.target_path == inst_rel_path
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
    segment: &str,
    overrides: &[ScopedOverride],
) {
    let id_str = node.id.as_str().to_owned();
    let source_str = node.source_id.as_ref().map(|s| s.as_str().to_owned());
    for ov in overrides {
        let matched = ov.target_path == rel_path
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
            }
            OverrideValue::Property(_) => {}
        }
    }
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
        overrides: &[],
        instance_depth: 0,
        origin_component: None,
    };
    for root_id in &page.root_children {
        ctx.expand_node(root_id, &root_scope)?;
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
        overrides: &[],
        instance_depth: 0,
        origin_component: None,
    };
    ctx.expand_node(root_id, &root_scope)?;
    Ok(ctx.out)
}
