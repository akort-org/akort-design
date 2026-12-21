use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, Align, BooleanOp, ConstraintAxis, FontFaceData, LayoutMode, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PreparedRenderData, PreservedFigData, SizingMode, TextAutoResize,
    VariableType, VectorData, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{
    BlobBytesLookup, BlobTable, GuidAllocator, apply_preserved_unmodeled,
    emit_raw_records_for_guid, primary_raw_nc,
};
use super::geometry::{
    compose_export_transform, encode_commands_blob, expand_stroke_centerline_to_commands_blob,
    find_compiled_geometry, transforms_approx_eq,
};
use super::layout::{
    align_to_child_align_self_wire, align_to_stack_align_wire, build_grid_tracks_kiwi,
    constraint_to_wire, extract_grid_track_guids, justify_to_wire, reconcile_grid_anchors_on_nc,
    sizing_to_wire,
};
use super::node_import::{NodeProjectionCtx, project_node_record_from_nc};
use super::paints::export_node_fills_strokes_effects;
use super::raw_match::{
    canonicalize_node_for_raw_match, children_raw_positions_valid, match_preserved_stroke_geometry,
    raw_node_change_for, raw_parent_pos_from_json, set_parent_index_on_nc,
    text_shaping_matches_raw_nc,
};
use super::text::export_node_text_and_derived;
use super::utf::{
    export_node_base_props, export_node_plugins, fractional_position, guid_from_kiwi, guid_to_kiwi,
    matrix_from_kiwi, matrix_to_kiwi, should_omit_default, vector_from_kiwi, vector_to_kiwi,
};
use super::variables::export_node_props_overrides_vars_styles;

pub(super) struct ExportStackItem {
    pub(super) nid: NodeId,
    pub(super) parent_guid: WireGuid,
    pub(super) parent_node_id: Option<NodeId>,
    pub(super) parent_occ: Option<OccurrenceId>,
    pub(super) parent_world_origin: (f32, f32),
    pub(super) parent_resized: (bool, bool),
    pub(super) sibling_idx: usize,
    pub(super) keep_raw_positions: bool,
}

pub(super) struct NodeExportCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) prepared: Option<&'a PreparedRenderData>,
    pub(super) preserved: Option<&'a PreservedFigData>,
    pub(super) schema: &'a KiwiSchema,
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) invalidated_set: Option<&'a BTreeSet<NodeId>>,
    pub(super) font_faces: &'a BTreeMap<String, FontFaceData>,
    pub(super) node_id_to_guid: &'a BTreeMap<NodeId, WireGuid>,
    pub(super) col_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) mode_key_to_guid: &'a BTreeMap<(String, String), WireGuid>,
    pub(super) style_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) var_guid_to_token: &'a BTreeMap<WireGuid, String>,
    pub(super) wire_to_sha256: &'a BTreeMap<String, String>,
    pub(super) sha256_to_wire: &'a BTreeMap<String, String>,
    pub(super) raw_grid_parent_col_guids: &'a BTreeMap<WireGuid, Vec<WireGuid>>,
    pub(super) raw_grid_parent_row_guids: &'a BTreeMap<WireGuid, Vec<WireGuid>>,
    pub(super) proj_ctx: &'a NodeProjectionCtx<'a>,
    pub(super) resolve_var_guid: &'a dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
}

pub(super) struct NodeExportState<'a> {
    pub(super) alloc: &'a mut GuidAllocator,
    pub(super) blobs: &'a mut BlobTable,
    pub(super) blobs_reservation: &'a mut MemoryReservation,
    pub(super) node_changes: &'a mut Vec<KiwiValue>,
    pub(super) emitted_guids: &'a mut BTreeSet<WireGuid>,
    pub(super) emitted_nodes: &'a mut BTreeSet<NodeId>,
    pub(super) grid_col_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
    pub(super) grid_row_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
}

fn wire_geometry_entry(winding_rule: &str, commands_blob: u32) -> KiwiValue {
    let mut pm = BTreeMap::new();
    pm.insert(
        "windingRule".to_owned(),
        KiwiValue::enum_named(winding_rule),
    );
    pm.insert("commandsBlob".to_owned(), KiwiValue::Uint(commands_blob));
    KiwiValue::Object(pm)
}

fn normalize_wire_winding(raw: &str) -> Option<&'static str> {
    if raw.eq_ignore_ascii_case("odd") || raw.eq_ignore_ascii_case("evenodd") {
        Some("ODD")
    } else if raw.eq_ignore_ascii_case("nonzero") {
        Some("NONZERO")
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn export_node_layout_and_shapes(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    nid: &NodeId,
    guid: WireGuid,
    parent_node: Option<&NodeRecord>,
    parent_node_id: Option<&NodeId>,
    is_invalidated: bool,
    ctx: &NodeExportCtx<'_>,
    state: &mut NodeExportState<'_>,
) {
    let preserved = ctx.preserved;
    if let Some(al) = &node.auto_layout
        && al.mode != LayoutMode::None
    {
        let mode_wire = match al.mode {
            LayoutMode::Horizontal => "HORIZONTAL",
            LayoutMode::Vertical => "VERTICAL",
            LayoutMode::Grid => "GRID",
            LayoutMode::None => "NONE",
        };
        nc.insert("stackMode".to_owned(), KiwiValue::enum_named(mode_wire));
        nc.insert("stackSpacing".to_owned(), KiwiValue::Float(al.gap));
        nc.insert(
            "stackVerticalPadding".to_owned(),
            KiwiValue::Float(al.padding.top),
        );
        nc.insert(
            "stackHorizontalPadding".to_owned(),
            KiwiValue::Float(al.padding.left),
        );
        nc.insert(
            "stackPaddingBottom".to_owned(),
            KiwiValue::Float(al.padding.bottom),
        );
        nc.insert(
            "stackPaddingRight".to_owned(),
            KiwiValue::Float(al.padding.right),
        );
        let (prim_sizing, counter_sizing) = match al.mode {
            LayoutMode::Horizontal => (node.layout_sizing_h, node.layout_sizing_v),
            LayoutMode::Vertical => (node.layout_sizing_v, node.layout_sizing_h),
            LayoutMode::Grid | LayoutMode::None => (SizingMode::Fixed, SizingMode::Fixed),
        };
        nc.insert(
            "stackPrimarySizing".to_owned(),
            KiwiValue::enum_named(sizing_to_wire(prim_sizing)),
        );
        nc.insert(
            "stackCounterSizing".to_owned(),
            KiwiValue::enum_named(sizing_to_wire(counter_sizing)),
        );
        nc.insert(
            "stackPrimaryAlignItems".to_owned(),
            KiwiValue::enum_named(justify_to_wire(al.justify)),
        );
        nc.insert(
            "stackCounterAlignItems".to_owned(),
            KiwiValue::enum_named(align_to_stack_align_wire(al.align_items)),
        );
        if al.wrap {
            nc.insert("stackWrap".to_owned(), KiwiValue::enum_named("WRAP"));
        }
        if let Some(cs) = al.counter_axis_spacing {
            nc.insert("stackCounterSpacing".to_owned(), KiwiValue::Float(cs));
        } else if al.wrap
            || !should_omit_default(preserved, guid, is_invalidated, "stackCounterSpacing")
        {
            nc.insert("stackCounterSpacing".to_owned(), KiwiValue::Float(f32::NAN));
        }
        if let Some(ac) = al.align_content {
            let wire_ac = match ac {
                Align::Stretch => "STRETCH",
                Align::SpaceBetween => "SPACE_BETWEEN",
                _ => "AUTO",
            };
            nc.insert(
                "stackCounterAlignContent".to_owned(),
                KiwiValue::enum_named(wire_ac),
            );
        }
        if al.reverse_z_index {
            nc.insert("stackReverseZIndex".to_owned(), KiwiValue::Bool(true));
        }
        if al.strokes_included_in_layout
            || !should_omit_default(preserved, guid, is_invalidated, "bordersTakeSpace")
        {
            nc.insert(
                "bordersTakeSpace".to_owned(),
                KiwiValue::Bool(al.strokes_included_in_layout),
            );
        }
        if al.mode == LayoutMode::Grid {
            nc.insert("gridColumnGap".to_owned(), KiwiValue::Float(al.gap));
            nc.insert(
                "gridRowGap".to_owned(),
                KiwiValue::Float(al.counter_axis_spacing.unwrap_or(al.gap)),
            );
            let existing_col_guids = ctx
                .raw_grid_parent_col_guids
                .get(&guid)
                .map_or(&[][..], Vec::as_slice);
            let existing_row_guids = ctx
                .raw_grid_parent_row_guids
                .get(&guid)
                .map_or(&[][..], Vec::as_slice);
            if !al.grid_columns.is_empty() {
                let (col_guids, col_pos, col_sizing) = build_grid_tracks_kiwi(
                    &al.grid_columns,
                    "grid-col",
                    nid,
                    existing_col_guids,
                    state.alloc,
                );
                state.grid_col_track_guids.insert(nid.clone(), col_guids);
                nc.insert("gridColumns".to_owned(), col_pos);
                nc.insert("gridColumnsSizing".to_owned(), col_sizing);
            }
            if !al.grid_rows.is_empty() {
                let (row_guids, row_pos, row_sizing) = build_grid_tracks_kiwi(
                    &al.grid_rows,
                    "grid-row",
                    nid,
                    existing_row_guids,
                    state.alloc,
                );
                state.grid_row_track_guids.insert(nid.clone(), row_guids);
                nc.insert("gridRows".to_owned(), row_pos);
                nc.insert("gridRowsSizing".to_owned(), row_sizing);
            }
        }
    }

    if node.layout_positioning_absolute {
        nc.insert(
            "stackPositioning".to_owned(),
            KiwiValue::enum_named("ABSOLUTE"),
        );
    }
    let parent_al = parent_node.and_then(|p| p.auto_layout.as_ref());
    let fill_primary = parent_al.is_some_and(|pal| match pal.mode {
        LayoutMode::Horizontal => node.layout_sizing_h == SizingMode::Fill,
        LayoutMode::Vertical => node.layout_sizing_v == SizingMode::Fill,
        _ => false,
    });
    let grow_val = if node.layout_grow > 0.0 {
        node.layout_grow
    } else if fill_primary {
        1.0
    } else {
        0.0
    };
    if grow_val > 0.0 {
        nc.insert(
            "stackChildPrimaryGrow".to_owned(),
            KiwiValue::Float(grow_val),
        );
    }
    let fill_counter = parent_al.is_some_and(|pal| match pal.mode {
        LayoutMode::Horizontal => node.layout_sizing_v == SizingMode::Fill,
        LayoutMode::Vertical => node.layout_sizing_h == SizingMode::Fill,
        _ => false,
    });
    let parent_stretches = !node.layout_positioning_absolute
        && parent_al.is_some_and(|pal| {
            pal.align_items == Align::Stretch
                && matches!(pal.mode, LayoutMode::Horizontal | LayoutMode::Vertical)
        });
    if let Some(a) = node.align_self {
        nc.insert(
            "stackChildAlignSelf".to_owned(),
            KiwiValue::enum_named(align_to_child_align_self_wire(a)),
        );
    } else if parent_stretches || (fill_counter && !node.layout_positioning_absolute) {
        nc.insert(
            "stackChildAlignSelf".to_owned(),
            KiwiValue::enum_named("STRETCH"),
        );
    }

    if node.min_width.is_some() || node.min_height.is_some() {
        let mut ov = BTreeMap::new();
        ov.insert(
            "value".to_owned(),
            vector_to_kiwi(
                node.min_width.unwrap_or(0.0),
                node.min_height.unwrap_or(0.0),
            ),
        );
        nc.insert("minSize".to_owned(), KiwiValue::Object(ov));
    }
    if node.max_width.is_some() || node.max_height.is_some() {
        let mut ov = BTreeMap::new();
        ov.insert(
            "value".to_owned(),
            vector_to_kiwi(
                node.max_width.unwrap_or(f32::INFINITY),
                node.max_height.unwrap_or(f32::INFINITY),
            ),
        );
        nc.insert("maxSize".to_owned(), KiwiValue::Object(ov));
    }
    if let Some(gp) = node.grid_placement {
        nc.insert("gridRowSpan".to_owned(), KiwiValue::Uint(gp.row_span));
        nc.insert("gridColumnSpan".to_owned(), KiwiValue::Uint(gp.col_span));
        if let Some(row_line) = gp.row
            && row_line >= 1
            && let Some(parent_id) = parent_node_id
            && let Some(row_guids) = state.grid_row_track_guids.get(parent_id)
            && let Some(&row_guid) = row_guids.get((row_line - 1) as usize)
        {
            nc.insert("gridRowAnchor".to_owned(), guid_to_kiwi(row_guid));
        }
        if let Some(col_line) = gp.col
            && col_line >= 1
            && let Some(parent_id) = parent_node_id
            && let Some(col_guids) = state.grid_col_track_guids.get(parent_id)
            && let Some(&col_guid) = col_guids.get((col_line - 1) as usize)
        {
            nc.insert("gridColumnAnchor".to_owned(), guid_to_kiwi(col_guid));
        }
    }

    if let Some(bop) = node.boolean_op {
        let bop_wire = match bop {
            BooleanOp::Union => "UNION",
            BooleanOp::Subtract => "SUBTRACT",
            BooleanOp::Intersect => "INTERSECT",
            BooleanOp::Exclude => "XOR",
        };
        nc.insert(
            "booleanOperation".to_owned(),
            KiwiValue::enum_named(bop_wire),
        );
    }
    if let Some(arc) = node.ellipse_arc {
        let mut am = BTreeMap::new();
        am.insert(
            "startingAngle".to_owned(),
            KiwiValue::Float(arc.start_angle),
        );
        am.insert("endingAngle".to_owned(), KiwiValue::Float(arc.end_angle));
        am.insert("innerRadius".to_owned(), KiwiValue::Float(arc.inner_radius));
        nc.insert("arcData".to_owned(), KiwiValue::Object(am));
    }
    if let Some(sides) = node.polygon_sides {
        nc.insert("count".to_owned(), KiwiValue::Uint(sides));
    }
    if let Some(inner) = node.star_inner_radius {
        nc.insert("starInnerScale".to_owned(), KiwiValue::Float(inner));
    }
}

#[allow(clippy::too_many_arguments)]
fn export_node_vector_geometry(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    vec_data: &VectorData,
    guid: WireGuid,
    out_w: f32,
    out_h: f32,
    preserved: Option<&PreservedFigData>,
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable,
    blobs_reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let emit_vector_network_blob = !vec_data.fill_geometry_blobs.is_empty()
        || !vec_data.stroke_geometry_blobs.is_empty()
        || (vec_data.path_commands.is_empty()
            && vec_data.stroke_path_commands.is_empty()
            && vec_data.baked_stroke_paths.is_empty());
    if emit_vector_network_blob && let Some(net_idx) = vec_data.network_blob_index {
        let mut vd = BTreeMap::new();
        vd.insert("vectorNetworkBlob".to_owned(), KiwiValue::Uint(net_idx));
        let norm_size = preserved
            .and_then(|p| p.raw_node_changes.get(&guid))
            .and_then(primary_raw_nc)
            .and_then(|raw| raw.get("vectorData"))
            .and_then(|raw_vd| raw_vd.get("normalizedSize"))
            .and_then(|ns| {
                let x = ns.get("x")?.as_f64()? as f32;
                let y = ns.get("y")?.as_f64()? as f32;
                Some((x, y))
            })
            .unwrap_or((out_w, out_h));
        vd.insert(
            "normalizedSize".to_owned(),
            vector_to_kiwi(norm_size.0, norm_size.1),
        );
        nc.insert("vectorData".to_owned(), KiwiValue::Object(vd));
    }

    let winding = vec_data
        .winding_rule
        .as_deref()
        .and_then(normalize_wire_winding)
        .unwrap_or("NONZERO");
    let rule_for_idx = |i: usize| -> &'static str {
        vec_data
            .path_winding_rules
            .get(i)
            .and_then(|w| normalize_wire_winding(w.as_str()))
            .unwrap_or(winding)
    };
    let baked_stroke_rule_for_idx = |i: usize| -> &'static str {
        vec_data
            .baked_stroke_windings
            .get(i)
            .and_then(|w| normalize_wire_winding(w.as_str()))
            .unwrap_or(winding)
    };

    if !vec_data.fill_geometry_blobs.is_empty() {
        let fg: Vec<KiwiValue> = vec_data
            .fill_geometry_blobs
            .iter()
            .enumerate()
            .map(|(i, &idx)| wire_geometry_entry(rule_for_idx(i), idx))
            .collect();
        nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
    } else if !vec_data.path_commands.is_empty() {
        let mut fg = Vec::with_capacity(vec_data.path_commands.len());
        for (i, cmd) in vec_data.path_commands.iter().enumerate() {
            let idx = blobs.add(encode_commands_blob(cmd), budget, blobs_reservation)?;
            fg.push(wire_geometry_entry(rule_for_idx(i), idx));
        }
        nc.insert("fillGeometry".to_owned(), KiwiValue::Array(fg));
    }

    if !vec_data.stroke_geometry_blobs.is_empty() {
        let sg: Vec<KiwiValue> = vec_data
            .stroke_geometry_blobs
            .iter()
            .enumerate()
            .map(|(i, &idx)| wire_geometry_entry(baked_stroke_rule_for_idx(i), idx))
            .collect();
        nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
    } else if !vec_data.baked_stroke_paths.is_empty() {
        let mut sg = Vec::with_capacity(vec_data.baked_stroke_paths.len());
        for (i, cmd) in vec_data.baked_stroke_paths.iter().enumerate() {
            let idx = blobs.add(encode_commands_blob(cmd), budget, blobs_reservation)?;
            sg.push(wire_geometry_entry(baked_stroke_rule_for_idx(i), idx));
        }
        nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
    } else if !vec_data.stroke_path_commands.is_empty() {
        if let Some((preserved_sg, _preserved_sg_res)) = match_preserved_stroke_geometry(
            preserved,
            guid,
            blobs,
            &vec_data.stroke_path_commands,
            budget,
        )? {
            let sg: Vec<KiwiValue> = preserved_sg
                .into_iter()
                .map(|(rule, idx)| {
                    wire_geometry_entry(normalize_wire_winding(&rule).unwrap_or(winding), idx)
                })
                .collect();
            nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
        } else if let Some(active_stroke) = node.strokes.iter().find(|s| {
            s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
        }) {
            let mut sg = Vec::with_capacity(vec_data.stroke_path_commands.len());
            for cmd in &vec_data.stroke_path_commands {
                let Some(expanded_blob) =
                    expand_stroke_centerline_to_commands_blob(cmd, active_stroke, budget)?
                else {
                    continue;
                };
                let idx = blobs.add(expanded_blob, budget, blobs_reservation)?;
                sg.push(wire_geometry_entry("NONZERO", idx));
            }
            if !sg.is_empty() {
                nc.insert("strokeGeometry".to_owned(), KiwiValue::Array(sg));
            }
        }
    }
    Ok(())
}

pub(super) fn export_page_subtree_nodes(
    stack: &mut Vec<ExportStackItem>,
    ctx: &NodeExportCtx<'_>,
    state: &mut NodeExportState<'_>,
) -> DesignResult<()> {
    let doc = ctx.doc;
    let prepared = ctx.prepared;
    let preserved = ctx.preserved;
    let schema = ctx.schema;
    let budget = ctx.budget;

    while let Some(item) = stack.pop() {
        let nid = item.nid;
        let parent_guid = item.parent_guid;
        let parent_node_id = item.parent_node_id;
        let sibling_idx = item.sibling_idx;
        if !state.emitted_nodes.insert(nid.clone()) {
            continue;
        }
        let Some(node) = doc.nodes.get(&nid) else {
            continue;
        };
        if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
            continue;
        }
        let guid = ctx.node_id_to_guid[&nid];
        let occ_id = match &item.parent_occ {
            Some(parent_occ) => parent_occ.child(nid.as_str()),
            None => OccurrenceId::new(nid.as_str()),
        };
        let compiled_geom = find_compiled_geometry(&occ_id, node, prepared);
        let is_invalidated = ctx.invalidated_set.is_some_and(|set| set.contains(&nid));
        let parent_node = parent_node_id.as_ref().and_then(|pid| doc.nodes.get(pid));
        let parent_stack_mode = parent_node
            .and_then(|p| p.auto_layout.as_ref())
            .and_then(|al| match al.mode {
                LayoutMode::Horizontal => Some("HORIZONTAL"),
                LayoutMode::Vertical => Some("VERTICAL"),
                LayoutMode::Grid => Some("GRID"),
                LayoutMode::None => None,
            });

        let (parent_x, parent_y) = item.parent_world_origin;
        let raw_nc_opt = raw_node_change_for(schema, preserved, guid);
        let raw_size_opt = raw_nc_opt
            .as_ref()
            .and_then(|raw| raw.field("size").and_then(vector_from_kiwi))
            .or_else(|| {
                preserved
                    .and_then(|p| p.saved_geometry.get(&guid))
                    .map(|sg| (sg.size_x, sg.size_y))
            });
        let raw_tf_opt = raw_nc_opt
            .as_ref()
            .and_then(|raw| raw.field("transform").and_then(matrix_from_kiwi))
            .or_else(|| {
                preserved
                    .and_then(|p| p.saved_geometry.get(&guid))
                    .map(|sg| sg.transform)
            });
        let text_raw_shaping_matches = node.text.is_some()
            && parent_stack_mode.is_none()
            && raw_nc_opt.as_ref().is_some_and(|raw| {
                text_shaping_matches_raw_nc(
                    node,
                    raw,
                    schema,
                    ctx.var_guid_to_token,
                    ctx.wire_to_sha256,
                )
            });
        let compiled_layout_matches_raw = match (compiled_geom, raw_size_opt, raw_tf_opt) {
            (Some(cg), Some((raw_w, raw_h)), Some(raw_tf)) => {
                let (auto_w_unconstrained, auto_h_unconstrained) = if let Some(text) = &node.text
                    && !node.is_artboard
                    && text_raw_shaping_matches
                {
                    (
                        (text.auto_resize == TextAutoResize::WidthAndHeight
                            || node.layout_sizing_h == SizingMode::Hug)
                            && !(item.parent_resized.0
                                && matches!(
                                    node.constraints.horizontal,
                                    ConstraintAxis::Stretch | ConstraintAxis::Scale
                                )),
                        (matches!(
                            text.auto_resize,
                            TextAutoResize::WidthAndHeight | TextAutoResize::Height
                        ) || node.layout_sizing_v == SizingMode::Hug)
                            && !(item.parent_resized.1
                                && matches!(
                                    node.constraints.vertical,
                                    ConstraintAxis::Stretch | ConstraintAxis::Scale
                                )),
                    )
                } else {
                    (false, false)
                };
                let width_matches = auto_w_unconstrained || (cg.layout.width - raw_w).abs() <= 1e-3;
                let height_matches =
                    auto_h_unconstrained || (cg.layout.height - raw_h).abs() <= 1e-3;
                let rel_x = cg.layout.x - parent_x;
                let rel_y = cg.layout.y - parent_y;
                let check_w = if auto_w_unconstrained {
                    raw_w
                } else {
                    cg.layout.width
                };
                let check_h = if auto_h_unconstrained {
                    raw_h
                } else {
                    cg.layout.height
                };
                let compiled_tf = compose_export_transform(node, rel_x, rel_y, check_w, check_h);
                let tf_matches = (compiled_tf.m00 - raw_tf.m00).abs() <= 1e-3
                    && (compiled_tf.m01 - raw_tf.m01).abs() <= 1e-3
                    && (compiled_tf.m02 - raw_tf.m02).abs() <= 1e-3
                    && (compiled_tf.m10 - raw_tf.m10).abs() <= 1e-3
                    && (compiled_tf.m11 - raw_tf.m11).abs() <= 1e-3
                    && (compiled_tf.m12 - raw_tf.m12).abs() <= 1e-3;
                width_matches && height_matches && tf_matches
            }
            (Some(_), None, _) | (Some(_), _, None) if raw_nc_opt.is_some() => false,
            _ => true,
        };
        let matches_raw = if !is_invalidated
            && compiled_layout_matches_raw
            && let Some(raw_nc) = raw_nc_opt.as_ref()
        {
            let raw_parent_guid = raw_nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi)
                .or(Some(parent_guid));
            let mut raw_match_vec_res = budget.try_reserve(0)?;
            let mut projected = project_node_record_from_nc(
                raw_nc,
                guid,
                nid.clone(),
                parent_node_id.clone(),
                raw_parent_guid,
                parent_stack_mode,
                false,
                String::new(),
                Vec::new(),
                ctx.proj_ctx,
                BlobBytesLookup::Owned(&state.blobs.blobs),
                budget,
                &mut raw_match_vec_res,
            )?;
            canonicalize_node_for_raw_match(
                &mut projected,
                schema,
                ctx.resolve_var_guid,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
            );
            let mut current = node.clone();
            canonicalize_node_for_raw_match(
                &mut current,
                schema,
                ctx.resolve_var_guid,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
            );
            projected == current
        } else {
            false
        };
        let is_modified = is_invalidated || (raw_nc_opt.is_some() && !matches_raw);

        if matches_raw && let Some(mut raw_nc) = raw_nc_opt {
            let raw_parent_guid = raw_nc
                .field("parentIndex")
                .and_then(|pi| pi.field("guid"))
                .and_then(guid_from_kiwi);
            if !item.keep_raw_positions || raw_parent_guid != Some(parent_guid) {
                set_parent_index_on_nc(&mut raw_nc, parent_guid, fractional_position(sibling_idx));
            }
            let old_parent_cols = raw_parent_guid
                .and_then(|pg| ctx.raw_grid_parent_col_guids.get(&pg))
                .map_or(&[][..], Vec::as_slice);
            let old_parent_rows = raw_parent_guid
                .and_then(|pg| ctx.raw_grid_parent_row_guids.get(&pg))
                .map_or(&[][..], Vec::as_slice);
            reconcile_grid_anchors_on_nc(
                &mut raw_nc,
                node,
                parent_node_id.as_ref(),
                state.grid_col_track_guids,
                state.grid_row_track_guids,
                old_parent_cols,
                old_parent_rows,
            );
            if node
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.mode == LayoutMode::Grid)
            {
                let col_guids = extract_grid_track_guids(&raw_nc, "gridColumns");
                if !col_guids.is_empty() {
                    state.grid_col_track_guids.insert(nid.clone(), col_guids);
                }
                let row_guids = extract_grid_track_guids(&raw_nc, "gridRows");
                if !row_guids.is_empty() {
                    state.grid_row_track_guids.insert(nid.clone(), row_guids);
                }
            }
            emit_raw_records_for_guid(schema, preserved, guid, raw_nc, state.node_changes);
            state.emitted_guids.insert(guid);
            let next_parent_world_origin = match compiled_geom {
                Some(cg) => (cg.layout.x, cg.layout.y),
                None => (
                    item.parent_world_origin.0 + node.transform.m02,
                    item.parent_world_origin.1 + node.transform.m12,
                ),
            };
            let keep_child_positions =
                children_raw_positions_valid(&node.children, guid, ctx.node_id_to_guid, preserved);
            for (cidx, child_id) in node.children.iter().enumerate().rev() {
                stack.push(ExportStackItem {
                    nid: child_id.clone(),
                    parent_guid: guid,
                    parent_node_id: Some(nid.clone()),
                    parent_occ: Some(occ_id.clone()),
                    parent_world_origin: next_parent_world_origin,
                    parent_resized: (false, false),
                    sibling_idx: cidx,
                    keep_raw_positions: keep_child_positions,
                });
            }
            continue;
        }

        let mut nc = BTreeMap::new();
        nc.insert("guid".to_owned(), guid_to_kiwi(guid));
        nc.insert("phase".to_owned(), KiwiValue::enum_named("CREATED"));

        let pos_key = if item.keep_raw_positions
            && let Some(raw_pos) = preserved
                .and_then(|p| p.raw_node_changes.get(&guid))
                .and_then(primary_raw_nc)
                .and_then(raw_parent_pos_from_json)
        {
            raw_pos.to_owned()
        } else if item.keep_raw_positions && !node.order_key.is_empty() {
            node.order_key.clone()
        } else {
            fractional_position(sibling_idx)
        };
        let mut pi = BTreeMap::new();
        pi.insert("guid".to_owned(), guid_to_kiwi(parent_guid));
        pi.insert("position".to_owned(), KiwiValue::String(pos_key));
        nc.insert("parentIndex".to_owned(), KiwiValue::Object(pi));

        export_node_base_props(&mut nc, node, guid, is_invalidated, preserved);

        // Prefer PreparedRenderData when modified or newly authored without saved geometry.
        let text_shaping_unchanged =
            compiled_layout_matches_raw && (!is_modified || text_raw_shaping_matches);
        let expected_transform = compose_export_transform(
            node,
            node.transform.m02,
            node.transform.m12,
            node.width,
            node.height,
        );
        let use_compiled_geom = compiled_geom.is_some()
            && (!compiled_layout_matches_raw
                || (is_modified && !(node.text.is_some() && text_shaping_unchanged))
                || preserved
                    .and_then(|p| p.saved_geometry.get(&guid))
                    .is_none());
        let (out_w, out_h, out_transform) = if use_compiled_geom && let Some(cg) = compiled_geom {
            let rel_x = cg.layout.x - parent_x;
            let rel_y = cg.layout.y - parent_y;
            (
                cg.layout.width,
                cg.layout.height,
                compose_export_transform(node, rel_x, rel_y, cg.layout.width, cg.layout.height),
            )
        } else if (!is_modified || text_shaping_unchanged)
            && let Some(saved) = preserved.and_then(|p| p.saved_geometry.get(&guid))
            && (saved.size_x - node.width).abs() < 1e-4
            && (saved.size_y - node.height).abs() < 1e-4
            && transforms_approx_eq(saved.transform, expected_transform)
        {
            (saved.size_x, saved.size_y, saved.transform)
        } else {
            (node.width, node.height, expected_transform)
        };
        nc.insert("size".to_owned(), vector_to_kiwi(out_w, out_h));
        nc.insert("transform".to_owned(), matrix_to_kiwi(out_transform));

        if node.constraints.horizontal != ConstraintAxis::Min {
            nc.insert(
                "horizontalConstraint".to_owned(),
                KiwiValue::enum_named(constraint_to_wire(node.constraints.horizontal)),
            );
        }
        if node.constraints.vertical != ConstraintAxis::Min {
            nc.insert(
                "verticalConstraint".to_owned(),
                KiwiValue::enum_named(constraint_to_wire(node.constraints.vertical)),
            );
        }

        export_node_fills_strokes_effects(
            &mut nc,
            node,
            guid,
            is_invalidated,
            preserved,
            schema,
            ctx.resolve_var_guid,
            ctx.sha256_to_wire,
        )?;
        export_node_layout_and_shapes(
            &mut nc,
            node,
            &nid,
            guid,
            parent_node,
            parent_node_id.as_ref(),
            is_invalidated,
            ctx,
            state,
        );
        if let Some(vec_data) = &node.vector {
            export_node_vector_geometry(
                &mut nc,
                node,
                vec_data,
                guid,
                out_w,
                out_h,
                preserved,
                budget,
                state.blobs,
                state.blobs_reservation,
            )?;
        }
        if let Some(text) = &node.text {
            export_node_text_and_derived(
                &mut nc,
                text,
                guid,
                text_shaping_unchanged,
                compiled_geom,
                preserved,
                ctx.font_faces,
                schema,
                ctx.resolve_var_guid,
                ctx.sha256_to_wire,
                state.blobs,
                budget,
                state.blobs_reservation,
            )?;
        }
        export_node_props_overrides_vars_styles(
            &mut nc,
            node,
            &nid,
            ctx.node_id_to_guid,
            ctx.col_name_to_guid,
            ctx.mode_key_to_guid,
            ctx.style_name_to_guid,
            schema,
            ctx.resolve_var_guid,
            ctx.sha256_to_wire,
            state.alloc,
        )?;
        export_node_plugins(&mut nc, node, guid, preserved, ctx.sha256_to_wire, schema);

        apply_preserved_unmodeled(&mut nc, preserved, guid, is_invalidated, schema);
        emit_raw_records_for_guid(
            schema,
            preserved,
            guid,
            KiwiValue::Object(nc),
            state.node_changes,
        );
        state.emitted_guids.insert(guid);

        let next_parent_world_origin = match compiled_geom {
            Some(cg) => (cg.layout.x, cg.layout.y),
            None => (
                item.parent_world_origin.0 + node.transform.m02,
                item.parent_world_origin.1 + node.transform.m12,
            ),
        };
        let next_parent_resized = (
            (out_w - node.width).abs() > 1e-3
                || raw_size_opt.is_some_and(|(rw, _)| (out_w - rw).abs() > 1e-3),
            (out_h - node.height).abs() > 1e-3
                || raw_size_opt.is_some_and(|(_, rh)| (out_h - rh).abs() > 1e-3),
        );
        let keep_child_positions =
            children_raw_positions_valid(&node.children, guid, ctx.node_id_to_guid, preserved);
        for (cidx, child_id) in node.children.iter().enumerate().rev() {
            stack.push(ExportStackItem {
                nid: child_id.clone(),
                parent_guid: guid,
                parent_node_id: Some(nid.clone()),
                parent_occ: Some(occ_id.clone()),
                parent_world_origin: next_parent_world_origin,
                parent_resized: next_parent_resized,
                sibling_idx: cidx,
                keep_raw_positions: keep_child_positions,
            });
        }
    }

    Ok(())
}
