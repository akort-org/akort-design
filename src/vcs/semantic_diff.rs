use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, DiffChange, DiffKind, DiffReport, NodeId, NodeRecord, PageMeta,
    VariableCollection,
};
use crate::vcs::{MergeEntityKey, node_summary_json, to_normalized_json};

pub(super) fn collect_ambiguous_source_ids<'a>(docs: &[&'a AkDesignDocument]) -> BTreeSet<&'a str> {
    let mut ambiguous = BTreeSet::new();
    for doc in docs {
        let mut seen = BTreeSet::new();
        for node in doc.nodes.values() {
            if let Some(sid) = &node.source_id
                && !seen.insert(sid.as_str())
            {
                ambiguous.insert(sid.as_str());
            }
        }
    }
    ambiguous
}

pub(super) fn disambiguated_node_key(
    id: &NodeId,
    node: &NodeRecord,
    ambiguous_source_ids: &BTreeSet<&str>,
) -> MergeEntityKey {
    match &node.source_id {
        Some(sid) if !ambiguous_source_ids.contains(sid.as_str()) => {
            MergeEntityKey::Source(sid.clone())
        }
        _ => MergeEntityKey::RawNode(id.clone()),
    }
}

struct DocIndex<'a> {
    doc: &'a AkDesignDocument,
    stable_key_by_id: BTreeMap<&'a NodeId, MergeEntityKey>,
    node_by_key: BTreeMap<MergeEntityKey, &'a NodeRecord>,
    page_ids: BTreeSet<&'a NodeId>,
    page_of_root: BTreeMap<&'a NodeId, NodeId>,
}

impl<'a> DocIndex<'a> {
    fn build(doc: &'a AkDesignDocument, ambiguous_source_ids: &BTreeSet<&str>) -> Self {
        let mut stable_key_by_id = BTreeMap::new();
        let mut node_by_key = BTreeMap::new();
        for (id, node) in &doc.nodes {
            let key = disambiguated_node_key(id, node, ambiguous_source_ids);
            stable_key_by_id.insert(id, key.clone());
            node_by_key.insert(key, node);
        }
        let mut page_ids = BTreeSet::new();
        let mut page_of_root = BTreeMap::new();
        for page in &doc.pages {
            page_ids.insert(&page.id);
            for root_id in &page.root_children {
                page_of_root
                    .entry(root_id)
                    .or_insert_with(|| page.id.clone());
            }
        }
        Self {
            doc,
            stable_key_by_id,
            node_by_key,
            page_ids,
            page_of_root,
        }
    }

    fn resolve_node_ref(&self, id: &NodeId) -> MergeEntityKey {
        self.stable_key_by_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| MergeEntityKey::RawNode(id.clone()))
    }

    fn resolved_parent(&self, node: &NodeRecord) -> Option<String> {
        if let Some(pid) = &node.parent {
            if self.doc.nodes.contains_key(pid) {
                Some(self.resolve_node_ref(pid).to_string())
            } else if self.page_ids.contains(pid) {
                Some(format!("page:{}", pid.as_str()))
            } else {
                Some(MergeEntityKey::RawNode(pid.clone()).to_string())
            }
        } else {
            self.page_of_root
                .get(&node.id)
                .map(|pid| format!("page:{}", pid.as_str()))
        }
    }

    fn sibling_index(&self, node: &NodeRecord) -> Option<usize> {
        if let Some(pid) = &node.parent
            && let Some(parent_node) = self.doc.nodes.get(pid)
        {
            return parent_node.children.iter().position(|c| c == &node.id);
        }
        for page in &self.doc.pages {
            if let Some(pos) = page.root_children.iter().position(|c| c == &node.id) {
                return Some(pos);
            }
        }
        None
    }
}

fn push_change(changes: &mut Vec<DiffChange>, mut change: DiffChange) {
    change.normalize();
    changes.push(change);
}

fn push_prop_change<T: PartialEq + Serialize>(
    changes: &mut Vec<DiffChange>,
    node_id: &str,
    property: &str,
    before: &T,
    after: &T,
) {
    if before != after {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::PropertyChanged,
                node_id: node_id.to_owned(),
                property: Some(property.to_owned()),
                before: Some(to_normalized_json(before)),
                after: Some(to_normalized_json(after)),
            },
        );
    }
}

fn page_summary_json(page: &PageMeta, idx: &DocIndex<'_>) -> serde_json::Value {
    let roots: Vec<String> = page
        .root_children
        .iter()
        .map(|id| idx.resolve_node_ref(id).to_string())
        .collect();
    to_normalized_json(&serde_json::json!({
        "id": page.id.as_str(),
        "name": page.name,
        "background": page.background,
        "root_children": roots,
    }))
}

fn common_subsequence_reordered<T: Ord>(base: &[T], head: &[T]) -> bool {
    let head_set: BTreeSet<&T> = head.iter().collect();
    let base_set: BTreeSet<&T> = base.iter().collect();
    let base_common: Vec<&T> = base.iter().filter(|id| head_set.contains(id)).collect();
    let head_common: Vec<&T> = head.iter().filter(|id| base_set.contains(id)).collect();
    base_common != head_common
}

fn diff_page_entry(
    page_id: &str,
    base_page: Option<&PageMeta>,
    head_page: Option<&PageMeta>,
    base_idx: &DocIndex<'_>,
    head_idx: &DocIndex<'_>,
    changes: &mut Vec<DiffChange>,
) {
    let target = format!("page:{page_id}");
    match (base_page, head_page) {
        (None, Some(hp)) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Added,
                node_id: target,
                property: None,
                before: None,
                after: Some(page_summary_json(hp, head_idx)),
            },
        ),
        (Some(bp), None) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Removed,
                node_id: target,
                property: None,
                before: Some(page_summary_json(bp, base_idx)),
                after: None,
            },
        ),
        (Some(bp), Some(hp)) => {
            if bp.name != hp.name {
                push_change(
                    changes,
                    DiffChange {
                        kind: DiffKind::Renamed,
                        node_id: target.clone(),
                        property: Some("name".to_owned()),
                        before: Some(to_normalized_json(&bp.name)),
                        after: Some(to_normalized_json(&hp.name)),
                    },
                );
            }
            push_prop_change(
                changes,
                &target,
                "background",
                &bp.background,
                &hp.background,
            );

            let b_roots: Vec<MergeEntityKey> = bp
                .root_children
                .iter()
                .map(|id| base_idx.resolve_node_ref(id))
                .collect();
            let h_roots: Vec<MergeEntityKey> = hp
                .root_children
                .iter()
                .map(|id| head_idx.resolve_node_ref(id))
                .collect();
            if common_subsequence_reordered(&b_roots, &h_roots) {
                let b_root_labels: Vec<String> = b_roots.iter().map(ToString::to_string).collect();
                let h_root_labels: Vec<String> = h_roots.iter().map(ToString::to_string).collect();
                push_change(
                    changes,
                    DiffChange {
                        kind: DiffKind::Reordered,
                        node_id: target,
                        property: Some("root_children".to_owned()),
                        before: Some(to_normalized_json(&b_root_labels)),
                        after: Some(to_normalized_json(&h_root_labels)),
                    },
                );
            }
        }
        (None, None) => {}
    }
}

fn diff_pages(base_idx: &DocIndex<'_>, head_idx: &DocIndex<'_>, changes: &mut Vec<DiffChange>) {
    let base_pages: BTreeMap<&str, &PageMeta> = base_idx
        .doc
        .pages
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let head_pages: BTreeMap<&str, &PageMeta> = head_idx
        .doc
        .pages
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();

    let base_page_order: Vec<String> = base_idx
        .doc
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    let head_page_order: Vec<String> = head_idx
        .doc
        .pages
        .iter()
        .map(|p| p.id.as_str().to_owned())
        .collect();
    if common_subsequence_reordered(&base_page_order, &head_page_order) {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::Reordered,
                node_id: "document".to_owned(),
                property: Some("pages".to_owned()),
                before: Some(to_normalized_json(&base_page_order)),
                after: Some(to_normalized_json(&head_page_order)),
            },
        );
    }

    let all_page_ids: BTreeSet<&str> = base_pages
        .keys()
        .chain(head_pages.keys())
        .copied()
        .collect();

    for page_id in all_page_ids {
        diff_page_entry(
            page_id,
            base_pages.get(page_id).copied(),
            head_pages.get(page_id).copied(),
            base_idx,
            head_idx,
            changes,
        );
    }
}

fn diff_node_pair(
    entity_key: &MergeEntityKey,
    b: &NodeRecord,
    h: &NodeRecord,
    base_idx: &DocIndex<'_>,
    head_idx: &DocIndex<'_>,
    changes: &mut Vec<DiffChange>,
) {
    let key_owned = entity_key.to_string();
    let key = key_owned.as_str();
    let b_parent = base_idx.resolved_parent(b);
    let h_parent = head_idx.resolved_parent(h);
    if b_parent != h_parent {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::Reparented,
                node_id: key.to_owned(),
                property: Some("parent".to_owned()),
                before: Some(to_normalized_json(&b_parent)),
                after: Some(to_normalized_json(&h_parent)),
            },
        );
    } else {
        let b_pos = base_idx.sibling_index(b);
        let h_pos = head_idx.sibling_index(h);
        if b_pos != h_pos || b.order_key != h.order_key {
            push_change(
                changes,
                DiffChange {
                    kind: DiffKind::Reordered,
                    node_id: key.to_owned(),
                    property: Some("order".to_owned()),
                    before: Some(serde_json::json!({
                        "index": b_pos,
                        "order_key": b.order_key,
                    })),
                    after: Some(serde_json::json!({
                        "index": h_pos,
                        "order_key": h.order_key,
                    })),
                },
            );
        }
    }

    if b.name != h.name {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::Renamed,
                node_id: key.to_owned(),
                property: Some("name".to_owned()),
                before: Some(to_normalized_json(&b.name)),
                after: Some(to_normalized_json(&h.name)),
            },
        );
    }

    push_prop_change(changes, key, "source_id", &b.source_id, &h.source_id);
    push_prop_change(changes, key, "kind", &b.kind, &h.kind);
    push_prop_change(changes, key, "is_artboard", &b.is_artboard, &h.is_artboard);
    push_prop_change(changes, key, "visible", &b.visible, &h.visible);
    push_prop_change(changes, key, "locked", &b.locked, &h.locked);
    push_prop_change(changes, key, "opacity", &b.opacity, &h.opacity);
    push_prop_change(changes, key, "blend_mode", &b.blend_mode, &h.blend_mode);
    push_prop_change(
        changes,
        key,
        "clips_content",
        &b.clips_content,
        &h.clips_content,
    );
    push_prop_change(changes, key, "is_mask", &b.is_mask, &h.is_mask);
    push_prop_change(changes, key, "mask_kind", &b.mask_kind, &h.mask_kind);
    push_prop_change(changes, key, "transform", &b.transform, &h.transform);
    push_prop_change(changes, key, "width", &b.width, &h.width);
    push_prop_change(changes, key, "height", &b.height, &h.height);
    push_prop_change(changes, key, "rotation", &b.rotation, &h.rotation);
    push_prop_change(changes, key, "flip_x", &b.flip_x, &h.flip_x);
    push_prop_change(changes, key, "flip_y", &b.flip_y, &h.flip_y);
    push_prop_change(changes, key, "constraints", &b.constraints, &h.constraints);
    push_prop_change(
        changes,
        key,
        "corner_radii",
        &b.corner_radii,
        &h.corner_radii,
    );
    push_prop_change(
        changes,
        key,
        "corner_smoothing",
        &b.corner_smoothing,
        &h.corner_smoothing,
    );
    push_prop_change(changes, key, "fills", &b.fills, &h.fills);
    push_prop_change(changes, key, "strokes", &b.strokes, &h.strokes);
    push_prop_change(
        changes,
        key,
        "stroke_weights",
        &b.stroke_weights,
        &h.stroke_weights,
    );
    push_prop_change(changes, key, "effects", &b.effects, &h.effects);
    push_prop_change(changes, key, "auto_layout", &b.auto_layout, &h.auto_layout);
    push_prop_change(
        changes,
        key,
        "layout_sizing_h",
        &b.layout_sizing_h,
        &h.layout_sizing_h,
    );
    push_prop_change(
        changes,
        key,
        "layout_sizing_v",
        &b.layout_sizing_v,
        &h.layout_sizing_v,
    );
    push_prop_change(changes, key, "layout_grow", &b.layout_grow, &h.layout_grow);
    push_prop_change(changes, key, "align_self", &b.align_self, &h.align_self);
    push_prop_change(
        changes,
        key,
        "layout_positioning_absolute",
        &b.layout_positioning_absolute,
        &h.layout_positioning_absolute,
    );
    push_prop_change(changes, key, "min_width", &b.min_width, &h.min_width);
    push_prop_change(changes, key, "max_width", &b.max_width, &h.max_width);
    push_prop_change(changes, key, "min_height", &b.min_height, &h.min_height);
    push_prop_change(changes, key, "max_height", &b.max_height, &h.max_height);
    push_prop_change(
        changes,
        key,
        "grid_placement",
        &b.grid_placement,
        &h.grid_placement,
    );
    push_prop_change(changes, key, "text", &b.text, &h.text);
    push_prop_change(changes, key, "vector", &b.vector, &h.vector);
    push_prop_change(changes, key, "boolean_op", &b.boolean_op, &h.boolean_op);
    push_prop_change(changes, key, "ellipse_arc", &b.ellipse_arc, &h.ellipse_arc);
    push_prop_change(
        changes,
        key,
        "polygon_sides",
        &b.polygon_sides,
        &h.polygon_sides,
    );
    push_prop_change(
        changes,
        key,
        "star_inner_radius",
        &b.star_inner_radius,
        &h.star_inner_radius,
    );
    push_prop_change(changes, key, "icon_name", &b.icon_name, &h.icon_name);
    push_prop_change(changes, key, "image_asset", &b.image_asset, &h.image_asset);

    let b_comp = b
        .component_id
        .as_ref()
        .map(|id| base_idx.resolve_node_ref(id).to_string());
    let h_comp = h
        .component_id
        .as_ref()
        .map(|id| head_idx.resolve_node_ref(id).to_string());
    push_prop_change(changes, key, "component_id", &b_comp, &h_comp);

    push_prop_change(
        changes,
        key,
        "component_props",
        &b.component_props,
        &h.component_props,
    );
    push_prop_change(
        changes,
        key,
        "instance_overrides",
        &b.instance_overrides,
        &h.instance_overrides,
    );
    push_prop_change(changes, key, "slot_name", &b.slot_name, &h.slot_name);
    push_prop_change(
        changes,
        key,
        "variable_bindings",
        &b.variable_bindings,
        &h.variable_bindings,
    );
    push_prop_change(
        changes,
        key,
        "pinned_modes",
        &b.pinned_modes,
        &h.pinned_modes,
    );
    push_prop_change(changes, key, "style_refs", &b.style_refs, &h.style_refs);
}

fn diff_collection_pair(
    name: &str,
    b_col: &VariableCollection,
    h_col: &VariableCollection,
    changes: &mut Vec<DiffChange>,
) {
    let col_target = format!("collection:{name}");
    if b_col.default_mode != h_col.default_mode {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::TokenChanged,
                node_id: col_target.clone(),
                property: Some("default_mode".to_owned()),
                before: Some(to_normalized_json(&b_col.default_mode)),
                after: Some(to_normalized_json(&h_col.default_mode)),
            },
        );
    }
    if b_col.modes != h_col.modes {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::TokenChanged,
                node_id: col_target,
                property: Some("modes".to_owned()),
                before: Some(to_normalized_json(&b_col.modes)),
                after: Some(to_normalized_json(&h_col.modes)),
            },
        );
    }

    let var_keys: BTreeSet<&String> = b_col
        .variables
        .keys()
        .chain(h_col.variables.keys())
        .collect();
    for var_key in var_keys {
        let token_target = format!("token:{name}.{var_key}");
        match (b_col.variables.get(var_key), h_col.variables.get(var_key)) {
            (None, Some(hv)) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: token_target,
                    property: Some("variable".to_owned()),
                    before: None,
                    after: Some(to_normalized_json(hv)),
                },
            ),
            (Some(bv), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: token_target,
                    property: Some("variable".to_owned()),
                    before: Some(to_normalized_json(bv)),
                    after: None,
                },
            ),
            (Some(bv), Some(hv)) => {
                if bv.var_type != hv.var_type {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: token_target.clone(),
                            property: Some("var_type".to_owned()),
                            before: Some(to_normalized_json(&bv.var_type)),
                            after: Some(to_normalized_json(&hv.var_type)),
                        },
                    );
                }
                if bv.description != hv.description {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: token_target.clone(),
                            property: Some("description".to_owned()),
                            before: Some(to_normalized_json(&bv.description)),
                            after: Some(to_normalized_json(&hv.description)),
                        },
                    );
                }
                let mode_keys: BTreeSet<&String> = bv
                    .values_by_mode
                    .keys()
                    .chain(hv.values_by_mode.keys())
                    .collect();
                for mode in mode_keys {
                    let b_val = bv.values_by_mode.get(mode);
                    let h_val = hv.values_by_mode.get(mode);
                    if b_val != h_val {
                        push_change(
                            changes,
                            DiffChange {
                                kind: DiffKind::TokenChanged,
                                node_id: token_target.clone(),
                                property: Some(format!("mode.{mode}")),
                                before: b_val.map(to_normalized_json),
                                after: h_val.map(to_normalized_json),
                            },
                        );
                    }
                }
            }
            (None, None) => {}
        }
    }
}

fn diff_tokens_and_styles(
    base: &AkDesignDocument,
    head: &AkDesignDocument,
    changes: &mut Vec<DiffChange>,
) {
    let col_names: BTreeSet<&String> = base
        .collections
        .keys()
        .chain(head.collections.keys())
        .collect();
    for name in col_names {
        let target = format!("collection:{name}");
        match (base.collections.get(name), head.collections.get(name)) {
            (None, Some(hc)) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("collection".to_owned()),
                    before: None,
                    after: Some(to_normalized_json(hc)),
                },
            ),
            (Some(bc), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("collection".to_owned()),
                    before: Some(to_normalized_json(bc)),
                    after: None,
                },
            ),
            (Some(bc), Some(hc)) => diff_collection_pair(name, bc, hc, changes),
            (None, None) => {}
        }
    }

    let style_names: BTreeSet<&String> = base.styles.keys().chain(head.styles.keys()).collect();
    for name in style_names {
        let target = format!("style:{name}");
        match (base.styles.get(name), head.styles.get(name)) {
            (None, Some(hs)) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("style".to_owned()),
                    before: None,
                    after: Some(to_normalized_json(hs)),
                },
            ),
            (Some(bs), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("style".to_owned()),
                    before: Some(to_normalized_json(bs)),
                    after: None,
                },
            ),
            (Some(bs), Some(hs)) => {
                if bs.name != hs.name {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("name".to_owned()),
                            before: Some(to_normalized_json(&bs.name)),
                            after: Some(to_normalized_json(&hs.name)),
                        },
                    );
                }
                if bs.kind != hs.kind {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("kind".to_owned()),
                            before: Some(to_normalized_json(&bs.kind)),
                            after: Some(to_normalized_json(&hs.kind)),
                        },
                    );
                }
                if bs.paints != hs.paints {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("paints".to_owned()),
                            before: Some(to_normalized_json(&bs.paints)),
                            after: Some(to_normalized_json(&hs.paints)),
                        },
                    );
                }
                if bs.text_style != hs.text_style {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("text_style".to_owned()),
                            before: Some(to_normalized_json(&bs.text_style)),
                            after: Some(to_normalized_json(&hs.text_style)),
                        },
                    );
                }
                if bs.effects != hs.effects {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target,
                            property: Some("effects".to_owned()),
                            before: Some(to_normalized_json(&bs.effects)),
                            after: Some(to_normalized_json(&hs.effects)),
                        },
                    );
                }
            }
            (None, None) => {}
        }
    }
}

fn diff_code_connect(
    base: &AkDesignDocument,
    head: &AkDesignDocument,
    changes: &mut Vec<DiffChange>,
) {
    let keys: BTreeSet<&String> = base
        .code_connect
        .keys()
        .chain(head.code_connect.keys())
        .collect();
    for key in keys {
        let target = format!("code_connect:{key}");
        match (base.code_connect.get(key), head.code_connect.get(key)) {
            (None, Some(he)) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: None,
                    after: Some(to_normalized_json(he)),
                },
            ),
            (Some(be), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: Some(to_normalized_json(be)),
                    after: None,
                },
            ),
            (Some(be), Some(he)) if be != he => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: Some(to_normalized_json(be)),
                    after: Some(to_normalized_json(he)),
                },
            ),
            _ => {}
        }
    }
}

fn kind_rank(kind: DiffKind) -> u8 {
    match kind {
        DiffKind::Added => 0,
        DiffKind::Removed => 1,
        DiffKind::Reparented => 2,
        DiffKind::Reordered => 3,
        DiffKind::Renamed => 4,
        DiffKind::PropertyChanged => 5,
        DiffKind::TokenChanged => 6,
        DiffKind::CodeConnectChanged => 7,
    }
}

fn kind_label(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Added => "added",
        DiffKind::Removed => "removed",
        DiffKind::Reparented => "reparented",
        DiffKind::Reordered => "reordered",
        DiffKind::Renamed => "renamed",
        DiffKind::PropertyChanged => "property changed",
        DiffKind::TokenChanged => "token changed",
        DiffKind::CodeConnectChanged => "code connect changed",
    }
}

fn build_summary(changes: &[DiffChange]) -> String {
    if changes.is_empty() {
        return "no changes".to_owned();
    }
    let mut counts = [0usize; 8];
    for change in changes {
        counts[usize::from(kind_rank(change.kind))] += 1;
    }
    let labels = [
        "added",
        "removed",
        "reparented",
        "reordered",
        "renamed",
        "property changed",
        "token changed",
        "code connect changed",
    ];
    let parts: Vec<String> = counts
        .iter()
        .zip(labels)
        .filter(|&(&count, _)| count > 0)
        .map(|(&count, label)| format!("{count} {label}"))
        .collect();
    parts.join(", ")
}

fn diff_node_entry(
    key: &MergeEntityKey,
    base_node: Option<&NodeRecord>,
    head_node: Option<&NodeRecord>,
    base_idx: &DocIndex<'_>,
    head_idx: &DocIndex<'_>,
    changes: &mut Vec<DiffChange>,
) {
    match (base_node, head_node) {
        (None, Some(hn)) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Added,
                node_id: key.to_string(),
                property: None,
                before: None,
                after: Some(node_summary_json(hn)),
            },
        ),
        (Some(bn), None) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Removed,
                node_id: key.to_string(),
                property: None,
                before: Some(node_summary_json(bn)),
                after: None,
            },
        ),
        (Some(bn), Some(hn)) => {
            diff_node_pair(key, bn, hn, base_idx, head_idx, changes);
        }
        (None, None) => {}
    }
}

fn collect_subtree_ids(
    doc: &AkDesignDocument,
    root: Option<&NodeId>,
) -> (Option<NodeId>, BTreeSet<NodeId>) {
    let mut visited = BTreeSet::new();
    let Some(root_id) = root else {
        return (None, visited);
    };

    let mut stack = Vec::new();
    let page_id = if let Some(page) = doc.pages.iter().find(|p| &p.id == root_id) {
        stack.extend(page.root_children.iter().cloned());
        Some(page.id.clone())
    } else {
        if doc.nodes.contains_key(root_id) {
            stack.push(root_id.clone());
        }
        None
    };

    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(&id) else {
            continue;
        };
        if !visited.insert(id) {
            continue;
        }
        stack.extend(node.children.iter().cloned());
    }

    (page_id, visited)
}

fn finalize_report(mut changes: Vec<DiffChange>) -> DiffReport {
    changes.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
            .then_with(|| a.property.as_deref().cmp(&b.property.as_deref()))
    });
    let summary = build_summary(&changes);
    DiffReport { changes, summary }
}

pub fn diff_documents(base: &AkDesignDocument, head: &AkDesignDocument) -> DiffReport {
    let mut base_norm = base.clone();
    base_norm.normalize();
    let mut head_norm = head.clone();
    head_norm.normalize();

    let mut changes = Vec::new();

    push_prop_change(
        &mut changes,
        "document",
        "name",
        &base_norm.name,
        &head_norm.name,
    );
    push_prop_change(
        &mut changes,
        "document",
        "version",
        &base_norm.version,
        &head_norm.version,
    );
    push_prop_change(
        &mut changes,
        "document",
        "color_profile",
        &base_norm.color_profile,
        &head_norm.color_profile,
    );

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_norm, &head_norm]);
    let base_idx = DocIndex::build(&base_norm, &ambiguous_source_ids);
    let head_idx = DocIndex::build(&head_norm, &ambiguous_source_ids);

    diff_pages(&base_idx, &head_idx, &mut changes);

    let all_node_keys: BTreeSet<&MergeEntityKey> = base_idx
        .node_by_key
        .keys()
        .chain(head_idx.node_by_key.keys())
        .collect();
    for key in all_node_keys {
        diff_node_entry(
            key,
            base_idx.node_by_key.get(key).copied(),
            head_idx.node_by_key.get(key).copied(),
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    diff_tokens_and_styles(&base_norm, &head_norm, &mut changes);
    diff_code_connect(&base_norm, &head_norm, &mut changes);

    finalize_report(changes)
}

pub fn diff_document_subtrees(
    base: &AkDesignDocument,
    head: &AkDesignDocument,
    base_root: Option<&NodeId>,
    head_root: Option<&NodeId>,
) -> DiffReport {
    if base_root.is_none() && head_root.is_none() {
        return diff_documents(base, head);
    }

    let mut base_norm = base.clone();
    base_norm.normalize();
    let mut head_norm = head.clone();
    head_norm.normalize();

    let (base_page_id, base_ids) = collect_subtree_ids(&base_norm, base_root);
    let (head_page_id, head_ids) = collect_subtree_ids(&head_norm, head_root);

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_norm, &head_norm]);
    let base_idx = DocIndex::build(&base_norm, &ambiguous_source_ids);
    let head_idx = DocIndex::build(&head_norm, &ambiguous_source_ids);

    let mut changes = Vec::new();

    let mut scoped_page_ids: BTreeSet<&str> = BTreeSet::new();
    if let Some(pid) = &base_page_id {
        scoped_page_ids.insert(pid.as_str());
    }
    if let Some(pid) = &head_page_id {
        scoped_page_ids.insert(pid.as_str());
    }
    for page_id in scoped_page_ids {
        let base_page = base_page_id
            .as_ref()
            .filter(|id| id.as_str() == page_id)
            .and_then(|_| base_norm.pages.iter().find(|p| p.id.as_str() == page_id));
        let head_page = head_page_id
            .as_ref()
            .filter(|id| id.as_str() == page_id)
            .and_then(|_| head_norm.pages.iter().find(|p| p.id.as_str() == page_id));
        diff_page_entry(
            page_id,
            base_page,
            head_page,
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    let base_scoped_keys: BTreeSet<&MergeEntityKey> = base_ids
        .iter()
        .filter_map(|id| base_idx.stable_key_by_id.get(id))
        .collect();
    let head_scoped_keys: BTreeSet<&MergeEntityKey> = head_ids
        .iter()
        .filter_map(|id| head_idx.stable_key_by_id.get(id))
        .collect();
    let scoped_keys: BTreeSet<&MergeEntityKey> =
        base_scoped_keys.union(&head_scoped_keys).copied().collect();

    for key in scoped_keys {
        let base_node = base_scoped_keys
            .contains(key)
            .then(|| base_idx.node_by_key.get(key).copied())
            .flatten();
        let head_node = head_scoped_keys
            .contains(key)
            .then(|| head_idx.node_by_key.get(key).copied())
            .flatten();
        diff_node_entry(
            key,
            base_node,
            head_node,
            &base_idx,
            &head_idx,
            &mut changes,
        );
    }

    finalize_report(changes)
}

pub fn format_diff_json(report: &DiffReport) -> DesignResult<String> {
    serde_json::to_string_pretty(report)
        .map_err(|e| DesignError::Codec(format!("failed to serialize diff report: {e}")))
}

fn format_compact_value(val: Option<&serde_json::Value>) -> String {
    match val {
        None => "-".to_owned(),
        Some(v) => serde_json::to_string(v).unwrap_or_else(|_| "null".to_owned()),
    }
}

pub fn format_diff_ansi(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\x1b[1mSummary:\x1b[0m {}", report.summary);
    for change in &report.changes {
        let (color, sigil) = match change.kind {
            DiffKind::Added => ("\x1b[32m", "+"),
            DiffKind::Removed => ("\x1b[31m", "-"),
            DiffKind::Reparented | DiffKind::Reordered => ("\x1b[36m", "@"),
            DiffKind::Renamed
            | DiffKind::PropertyChanged
            | DiffKind::TokenChanged
            | DiffKind::CodeConnectChanged => ("\x1b[33m", "~"),
        };
        let target = match &change.property {
            Some(prop) => format!("{}.{prop}", change.node_id),
            None => change.node_id.clone(),
        };
        match (&change.before, &change.after) {
            (None, Some(after)) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(Some(after))
                );
            }
            (Some(before), None) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(Some(before))
                );
            }
            (before, after) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {} -> {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(before.as_ref()),
                    format_compact_value(after.as_ref())
                );
            }
        }
    }
    out
}

fn escape_markdown_cell(raw: &str) -> String {
    raw.replace("\r\n", "<br>")
        .replace('\n', "<br>")
        .replace('|', "\\|")
}

pub fn format_diff_markdown(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "### Design Diff\n");
    let _ = writeln!(
        out,
        "**Summary:** {}\n",
        escape_markdown_cell(&report.summary)
    );
    if report.changes.is_empty() {
        return out;
    }
    out.push_str("| Kind | Node / Target | Property | Before | After |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for change in &report.changes {
        let kind = escape_markdown_cell(kind_label(change.kind));
        let node = escape_markdown_cell(&change.node_id);
        let prop = escape_markdown_cell(change.property.as_deref().unwrap_or("-"));
        let before = escape_markdown_cell(&format_compact_value(change.before.as_ref()));
        let after = escape_markdown_cell(&format_compact_value(change.after.as_ref()));
        let _ = writeln!(
            out,
            "| {kind} | `{node}` | `{prop}` | `{before}` | `{after}` |"
        );
    }
    out
}
