use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::DocIndex;
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, DiffChange, DiffKind, DiffValue, NodeRecord, PageMeta,
    PageSummary, VariableCollection, authored_ref,
};
use crate::vcs::MergeEntityKey;
use crate::vcs::scoped::{display_node_summary, display_scoped_id};
use crate::vcs::token_refs::show_refs;

#[derive(Serialize)]
struct SiblingOrderDiff<'a> {
    index: Option<usize>,
    order_key: &'a str,
}

fn push_change(changes: &mut Vec<DiffChange>, mut change: DiffChange) {
    change.normalize();
    let property = change.property.as_deref().unwrap_or_default();
    for value in [&mut change.before, &mut change.after]
        .into_iter()
        .flatten()
    {
        show_refs(property, value);
    }
    changes.push(change);
}

pub(super) fn push_prop_change<T: PartialEq + Serialize>(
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
                before: Some(DiffValue::from_serializable(before)),
                after: Some(DiffValue::from_serializable(after)),
            },
        );
    }
}

fn page_summary(page: &PageMeta, idx: &DocIndex<'_>) -> DiffValue {
    let roots: Vec<String> = page
        .root_children
        .iter()
        .map(|id| idx.resolve_node_ref(id).to_string())
        .collect();
    let mut summary = PageSummary {
        id: display_scoped_id(page.id.as_str()).into_owned(),
        name: page.name.clone(),
        background: page
            .background
            .map(crate::ir::SummaryColorRgba::from_color_legacy_json),
        background_token: page.background_token.as_deref().map(authored_ref),
        root_children: roots,
    };
    summary.normalize();
    DiffValue::from(summary)
}

fn common_subsequence_reordered<T: Ord>(base: &[T], head: &[T]) -> bool {
    let head_set: BTreeSet<&T> = head.iter().collect();
    let base_set: BTreeSet<&T> = base.iter().collect();
    let base_common: Vec<&T> = base.iter().filter(|id| head_set.contains(id)).collect();
    let head_common: Vec<&T> = head.iter().filter(|id| base_set.contains(id)).collect();
    base_common != head_common
}

pub(super) fn diff_page_entry(
    page_id: &str,
    base_page: Option<&PageMeta>,
    head_page: Option<&PageMeta>,
    base_idx: &DocIndex<'_>,
    head_idx: &DocIndex<'_>,
    changes: &mut Vec<DiffChange>,
) {
    let target = format!("page:{}", display_scoped_id(page_id));
    match (base_page, head_page) {
        (None, Some(hp)) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Added,
                node_id: target,
                property: None,
                before: None,
                after: Some(page_summary(hp, head_idx)),
            },
        ),
        (Some(bp), None) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Removed,
                node_id: target,
                property: None,
                before: Some(page_summary(bp, base_idx)),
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
                        before: Some(DiffValue::from_serializable(&bp.name)),
                        after: Some(DiffValue::from_serializable(&hp.name)),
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
            push_prop_change(
                changes,
                &target,
                "background_token",
                &bp.background_token.as_deref().map(authored_ref),
                &hp.background_token.as_deref().map(authored_ref),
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
                        before: Some(DiffValue::from_serializable(&b_root_labels)),
                        after: Some(DiffValue::from_serializable(&h_root_labels)),
                    },
                );
            }
        }
        (None, None) => {}
    }
}

pub(super) fn diff_pages(
    base_idx: &DocIndex<'_>,
    head_idx: &DocIndex<'_>,
    changes: &mut Vec<DiffChange>,
) {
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
        .map(|p| display_scoped_id(p.id.as_str()).into_owned())
        .collect();
    let head_page_order: Vec<String> = head_idx
        .doc
        .pages
        .iter()
        .map(|p| display_scoped_id(p.id.as_str()).into_owned())
        .collect();
    if common_subsequence_reordered(&base_page_order, &head_page_order) {
        push_change(
            changes,
            DiffChange {
                kind: DiffKind::Reordered,
                node_id: "document".to_owned(),
                property: Some("pages".to_owned()),
                before: Some(DiffValue::from_serializable(&base_page_order)),
                after: Some(DiffValue::from_serializable(&head_page_order)),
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
                before: Some(DiffValue::from_serializable(&b_parent)),
                after: Some(DiffValue::from_serializable(&h_parent)),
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
                    before: Some(DiffValue::from_serializable(&SiblingOrderDiff {
                        index: b_pos,
                        order_key: &b.order_key,
                    })),
                    after: Some(DiffValue::from_serializable(&SiblingOrderDiff {
                        index: h_pos,
                        order_key: &h.order_key,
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
                before: Some(DiffValue::from_serializable(&b.name)),
                after: Some(DiffValue::from_serializable(&h.name)),
            },
        );
    }

    push_prop_change(changes, key, "source_id", &b.source_id, &h.source_id);
    push_prop_change(changes, key, "kind", &b.kind, &h.kind);
    push_prop_change(changes, key, "is_artboard", &b.is_artboard, &h.is_artboard);
    push_prop_change(changes, key, "visible", &b.visible, &h.visible);
    push_prop_change(changes, key, "locked", &b.locked, &h.locked);
    push_prop_change(
        changes,
        key,
        "opacity",
        &b.shown_opacity(),
        &h.shown_opacity(),
    );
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
    push_prop_change(changes, key, "matrix", &b.matrix, &h.matrix);
    push_prop_change(changes, key, "constraints", &b.constraints, &h.constraints);
    push_prop_change(
        changes,
        key,
        "corner_radii",
        &b.shown_radii(),
        &h.shown_radii(),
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
    push_prop_change(
        changes,
        key,
        "export_presets",
        &b.export_presets,
        &h.export_presets,
    );
    push_prop_change(changes, key, "stroke_look", &b.stroke_look, &h.stroke_look);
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
    push_prop_change(changes, key, "proportions", &b.proportions, &h.proportions);
    push_prop_change(changes, key, "guides", &b.guides, &h.guides);
    push_prop_change(
        changes,
        key,
        "documentation",
        &b.documentation,
        &h.documentation,
    );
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
                before: Some(DiffValue::from_serializable(&b_col.default_mode)),
                after: Some(DiffValue::from_serializable(&h_col.default_mode)),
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
                before: Some(DiffValue::from_serializable(&b_col.modes)),
                after: Some(DiffValue::from_serializable(&h_col.modes)),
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
                    after: Some(DiffValue::from_serializable(hv)),
                },
            ),
            (Some(bv), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: token_target,
                    property: Some("variable".to_owned()),
                    before: Some(DiffValue::from_serializable(bv)),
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
                            before: Some(DiffValue::from_serializable(&bv.var_type)),
                            after: Some(DiffValue::from_serializable(&hv.var_type)),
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
                            before: Some(DiffValue::from_serializable(&bv.description)),
                            after: Some(DiffValue::from_serializable(&hv.description)),
                        },
                    );
                }
                if bv.usage != hv.usage {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: token_target.clone(),
                            property: Some("usage".to_owned()),
                            before: Some(DiffValue::from_serializable(&bv.usage)),
                            after: Some(DiffValue::from_serializable(&hv.usage)),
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
                                before: b_val.map(DiffValue::from_serializable),
                                after: h_val.map(DiffValue::from_serializable),
                            },
                        );
                    }
                }
            }
            (None, None) => {}
        }
    }
}

pub(super) fn diff_tokens_and_styles(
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
                    after: Some(DiffValue::from_serializable(hc)),
                },
            ),
            (Some(bc), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("collection".to_owned()),
                    before: Some(DiffValue::from_serializable(bc)),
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
                    after: Some(DiffValue::from_serializable(hs)),
                },
            ),
            (Some(bs), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::TokenChanged,
                    node_id: target,
                    property: Some("style".to_owned()),
                    before: Some(DiffValue::from_serializable(bs)),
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
                            before: Some(DiffValue::from_serializable(&bs.name)),
                            after: Some(DiffValue::from_serializable(&hs.name)),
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
                            before: Some(DiffValue::from_serializable(&bs.kind)),
                            after: Some(DiffValue::from_serializable(&hs.kind)),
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
                            before: Some(DiffValue::from_serializable(&bs.paints)),
                            after: Some(DiffValue::from_serializable(&hs.paints)),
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
                            before: Some(DiffValue::from_serializable(&bs.text_style)),
                            after: Some(DiffValue::from_serializable(&hs.text_style)),
                        },
                    );
                }
                if bs.guides != hs.guides {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("guides".to_owned()),
                            before: Some(DiffValue::from_serializable(&bs.guides)),
                            after: Some(DiffValue::from_serializable(&hs.guides)),
                        },
                    );
                }
                if bs.documentation != hs.documentation {
                    push_change(
                        changes,
                        DiffChange {
                            kind: DiffKind::TokenChanged,
                            node_id: target.clone(),
                            property: Some("documentation".to_owned()),
                            before: Some(DiffValue::from_serializable(&bs.documentation)),
                            after: Some(DiffValue::from_serializable(&hs.documentation)),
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
                            before: Some(DiffValue::from_serializable(&bs.effects)),
                            after: Some(DiffValue::from_serializable(&hs.effects)),
                        },
                    );
                }
            }
            (None, None) => {}
        }
    }
}

fn display_code_connect(entry: &CodeConnectEntry) -> CodeConnectEntry {
    let mut shown = entry.clone();
    shown.node_id = display_scoped_id(&entry.node_id).into_owned();
    shown
}

pub(super) fn diff_code_connect(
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
        let target = format!("code_connect:{}", display_scoped_id(key));
        match (base.code_connect.get(key), head.code_connect.get(key)) {
            (None, Some(he)) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: None,
                    after: Some(DiffValue::from_serializable(&display_code_connect(he))),
                },
            ),
            (Some(be), None) => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: Some(DiffValue::from_serializable(&display_code_connect(be))),
                    after: None,
                },
            ),
            (Some(be), Some(he)) if be != he => push_change(
                changes,
                DiffChange {
                    kind: DiffKind::CodeConnectChanged,
                    node_id: target,
                    property: Some("entry".to_owned()),
                    before: Some(DiffValue::from_serializable(&display_code_connect(be))),
                    after: Some(DiffValue::from_serializable(&display_code_connect(he))),
                },
            ),
            _ => {}
        }
    }
}

pub(super) fn diff_node_entry(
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
                after: Some(DiffValue::from(display_node_summary(hn))),
            },
        ),
        (Some(bn), None) => push_change(
            changes,
            DiffChange {
                kind: DiffKind::Removed,
                node_id: key.to_string(),
                property: None,
                before: Some(DiffValue::from(display_node_summary(bn))),
                after: None,
            },
        ),
        (Some(bn), Some(hn)) => {
            diff_node_pair(key, bn, hn, base_idx, head_idx, changes);
        }
        (None, None) => {}
    }
}
