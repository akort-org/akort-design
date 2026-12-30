use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, Align, BooleanOp, CompiledGeometry, ConstraintAxis, DiagnosticList,
    FontFaceData, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, PreparedRenderData,
    PreservedFigData, SizingMode, TEXT_LEVEL, TextGrowth, Transform2D, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::stream::WireStoreReader;
use crate::layout::{compose_transform2d, transform_point_2d};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

mod container_flow;
mod vector_geometry;

use super::component_props::with_def_ids;
use super::documentation;
use super::export_presets::write_presets;
use super::guides;
use super::instance_root::write_root_row;
use super::text::links;
use super::wire_images::{WireImages, names_refused_image};
use container_flow::{ContainerFlow, InstanceChildFlows, flow_of};
use vector_geometry::export_node_vector_geometry;

use super::blob_table::{
    BlobBytesLookup, BlobTable, GuidAllocator, apply_preserved_unmodeled,
    apply_raw_unmodeled_fields, finite, finite_transform,
};
use super::compile_pass::{
    PendingNodeEmissions, splice_all_records_for_guid, splice_primary_with_companions,
};
use super::component_props_merge::merge_raw_component_prop_assignments;
use super::geometry::{compose_export_transform, find_compiled_geometry, transforms_approx_eq};
use super::layer_kinds::strip_slice;
use super::layout::{
    align_to_child_align_self_wire, build_grid_tracks_kiwi, constraint_to_wire,
    emit_grid_child_align, extract_grid_track_guids, reconcile_grid_anchors_on_nc, stack_fields,
};
use super::node_import::{NodeProjectionCtx, project_node_record_from_nc};
use super::older_text::{self, RelatedProps};
use super::paints::export_node_fills_strokes_effects;
use super::pattern_sources;
use super::proportions;
use super::raw_match::{
    canonicalize_node_for_raw_match, children_raw_positions_valid, raw_parent_pos,
    set_parent_index_on_nc, text_shaping_matches_raw_nc,
};
use super::semantic_id::raw_semantic_id_matches;
use super::stated_look;
use super::stroke_looks;
use super::text::export_node_text_and_derived;
use super::utf::{
    export_node_base_props, export_node_plugins, fractional_position, guid_from_kiwi, guid_to_kiwi,
    matrix_from_kiwi, matrix_to_kiwi, should_omit_default_with_raw, vector_from_kiwi,
    vector_to_kiwi,
};
use super::variables::export_node_props_overrides_vars_styles;

pub(super) struct ExportStackItem {
    pub(super) nid: NodeId,
    pub(super) parent_guid: WireGuid,
    pub(super) parent_node_id: Option<NodeId>,
    pub(super) parent_occ: Option<OccurrenceId>,
    pub(super) parent_world: Transform2D,
    pub(super) parent_resized: (bool, bool),
    pub(super) sibling_idx: usize,
    pub(super) keep_raw_positions: bool,
}

pub(super) struct NodeExportCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) prepared: Option<&'a PreparedRenderData>,
    pub(super) preserved: Option<&'a PreservedFigData>,
    pub(super) wire_reader: Option<&'a WireStoreReader>,
    pub(super) schema: &'a KiwiSchema,
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) limits: &'a DesignLimits,
    pub(super) invalidated_set: Option<&'a BTreeSet<NodeId>>,
    pub(super) font_faces: &'a BTreeMap<String, FontFaceData>,
    pub(super) node_id_to_guid: &'a BTreeMap<NodeId, WireGuid>,
    pub(super) page_id_to_guid: &'a BTreeMap<NodeId, WireGuid>,
    pub(super) col_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) mode_key_to_guid: &'a BTreeMap<(String, String), WireGuid>,
    pub(super) style_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) var_guid_to_token: &'a BTreeMap<WireGuid, String>,
    pub(super) wire_to_sha256: &'a BTreeMap<String, String>,
    pub(super) sha256_to_wire: &'a WireImages,
    pub(super) raw_grid_parent_col_guids: &'a BTreeMap<WireGuid, Vec<WireGuid>>,
    pub(super) raw_grid_parent_row_guids: &'a BTreeMap<WireGuid, Vec<WireGuid>>,
    pub(super) proj_ctx: &'a NodeProjectionCtx<'a>,
    pub(super) related_props: &'a RelatedProps,
    pub(super) resolve_var_guid: &'a dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
}

pub(super) struct NodeExportState<'a, 'b, 'c> {
    pub(super) alloc: &'a mut GuidAllocator,
    pub(super) blobs: &'a mut BlobTable<'b>,
    pub(super) pending: &'a mut PendingNodeEmissions<'c>,
    pub(super) emitted_guids: &'a mut BTreeSet<WireGuid>,
    pub(super) emitted_nodes: &'a mut BTreeSet<NodeId>,
    pub(super) grid_col_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
    pub(super) grid_row_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
    pub(super) diagnostics: &'a mut DiagnosticList,
}

struct NodeStep<'a> {
    item: &'a ExportStackItem,
    node: &'a NodeRecord,
    guid: WireGuid,
    occ_id: OccurrenceId,
    compiled_geom: Option<&'a CompiledGeometry>,
    is_invalidated: bool,
    has_override: bool,
    grid_stable: bool,
}

fn ins(map: &mut BTreeMap<String, KiwiValue>, k: &str, v: KiwiValue) {
    map.insert(k.to_owned(), v);
}

fn kv<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn tf_close(a: Transform2D, b: Transform2D) -> bool {
    [
        a.m00 - b.m00,
        a.m01 - b.m01,
        a.m02 - b.m02,
        a.m10 - b.m10,
        a.m11 - b.m11,
        a.m12 - b.m12,
    ]
    .into_iter()
    .all(|d| d.abs() <= 1e-3)
}

/// Where the layout put `node` in its parent, whose space may be turned, scaled or mirrored in the world.
fn local_position(node: &NodeRecord, cg: &CompiledGeometry, parent: Transform2D) -> (f32, f32) {
    let (x, y) = (cg.layout.x, cg.layout.y);
    let stated = (node.transform.m02, node.transform.m12);
    let (stated_x, stated_y) = transform_point_2d(parent, stated.0, stated.1);
    // World positions far from the origin have fewer bits than the stated one they came from.
    let rounding = 4.0 * f32::EPSILON;
    let is_same = |a: f32, b: f32, origin: f32, local: f32| {
        (a - b).abs() <= rounding * a.abs().max(origin.abs()).max(local.abs())
    };
    if is_same(x, stated_x, parent.m02, stated.0) && is_same(y, stated_y, parent.m12, stated.1) {
        return stated;
    }
    let (dx, dy) = (x - parent.m02, y - parent.m12);
    if [parent.m00, parent.m01, parent.m10, parent.m11] == [1.0, 0.0, 0.0, 1.0] {
        return (dx, dy);
    }
    let [a, b, c, d, dx, dy] =
        [parent.m00, parent.m01, parent.m10, parent.m11, dx, dy].map(f64::from);
    let det = a * d - b * c;
    let local = ((d * dx - b * dy) / det, (a * dy - c * dx) / det);
    if local.0.is_finite() && local.1.is_finite() {
        (local.0 as f32, local.1 as f32)
    } else {
        // A parent that is flat in the world shows no position.
        stated
    }
}

fn push_children(
    stack: &mut Vec<ExportStackItem>,
    step: &NodeStep<'_>,
    resized: (bool, bool),
    ctx: &NodeExportCtx<'_>,
) {
    let (node, parent) = (step.node, step.item.parent_world);
    let local = match step.compiled_geom {
        Some(cg) => {
            let (x, y) = local_position(node, cg, parent);
            compose_export_transform(node, x, y, cg.layout.width, cg.layout.height)
        }
        None => {
            let at = node.transform;
            compose_export_transform(node, at.m02, at.m12, node.width, node.height)
        }
    };
    let world = compose_transform2d(parent, local);
    let keep = ctx.preserved.zip(ctx.wire_reader).is_some_and(|(p, r)| {
        children_raw_positions_valid(
            ctx.schema,
            r,
            &p.wire_store,
            &step.node.children,
            step.guid,
            ctx.node_id_to_guid,
        )
    });
    for (cidx, cid) in step.node.children.iter().enumerate().rev() {
        stack.push(ExportStackItem {
            nid: cid.clone(),
            parent_guid: step.guid,
            parent_node_id: Some(step.item.nid.clone()),
            parent_occ: Some(step.occ_id.clone()),
            parent_world: world,
            parent_resized: resized,
            sibling_idx: cidx,
            keep_raw_positions: keep,
        });
    }
}

fn layout_matches_raw(
    step: &NodeStep<'_>,
    raw_sz: Option<(f32, f32)>,
    raw_tf: Option<Transform2D>,
    has_raw: bool,
    shaping_ok: bool,
) -> bool {
    let (n, it) = (step.node, step.item);
    let stretched = |ax| matches!(ax, ConstraintAxis::Stretch | ConstraintAxis::Scale);
    let (Some(cg), Some((rw, rh)), Some(rtf)) = (step.compiled_geom, raw_sz, raw_tf) else {
        return !(step.compiled_geom.is_some() && has_raw);
    };
    let (aw, ah) = match &n.text {
        Some(t) if !n.is_artboard && shaping_ok => {
            let hc = it.parent_resized.0 && stretched(n.constraints.horizontal);
            let vc = it.parent_resized.1 && stretched(n.constraints.vertical);
            let w_hug = t.auto_resize.growth() == TextGrowth::WidthAndHeight
                || n.layout_sizing_h == SizingMode::Hug;
            let h_hug =
                t.auto_resize.growth() != TextGrowth::None || n.layout_sizing_v == SizingMode::Hug;
            (w_hug && !hc, h_hug && !vc)
        }
        _ => (false, false),
    };
    let (cw, ch) = (
        if aw { rw } else { cg.layout.width },
        if ah { rh } else { cg.layout.height },
    );
    let (x, y) = local_position(n, cg, it.parent_world);
    let tf = compose_export_transform(n, x, y, cw, ch);
    (aw || (cg.layout.width - rw).abs() <= 1e-3)
        && (ah || (cg.layout.height - rh).abs() <= 1e-3)
        && tf_close(tf, rtf)
}

fn emit_matched_raw(
    mut raw_nc: KiwiValue,
    mut raw_res: MemoryReservation,
    step: &NodeStep<'_>,
    c: &NodeExportCtx<'_>,
    s: &mut NodeExportState<'_, '_, '_>,
) -> DesignResult<()> {
    let (it, g) = (step.item, step.guid);
    let raw_pg = raw_nc
        .field("parentIndex")
        .and_then(|pi| pi.field("guid"))
        .and_then(guid_from_kiwi);
    let reparent = !it.keep_raw_positions || raw_pg != Some(it.parent_guid);
    if step
        .node
        .auto_layout
        .as_ref()
        .is_some_and(|a| a.mode == LayoutMode::Grid)
    {
        for (f, map) in [
            ("gridColumns", &mut *s.grid_col_track_guids),
            ("gridRows", &mut *s.grid_row_track_guids),
        ] {
            let t = extract_grid_track_guids(&raw_nc, f);
            if !t.is_empty() {
                map.insert(it.nid.clone(), t);
            }
        }
    }
    if !reparent
        && step.grid_stable
        && !step.has_override
        && let Some((p, _)) = c.preserved.zip(c.wire_reader)
    {
        drop((raw_nc, raw_res));
        splice_all_records_for_guid(&p.wire_store, g, s.pending)?;
    } else {
        if reparent {
            set_parent_index_on_nc(
                &mut raw_nc,
                it.parent_guid,
                fractional_position(it.sibling_idx),
            );
        }
        let oc = raw_pg
            .and_then(|pg| c.raw_grid_parent_col_guids.get(&pg))
            .map_or(&[][..], Vec::as_slice);
        let or = raw_pg
            .and_then(|pg| c.raw_grid_parent_row_guids.get(&pg))
            .map_or(&[][..], Vec::as_slice);
        reconcile_grid_anchors_on_nc(
            &mut raw_nc,
            step.node,
            it.parent_node_id.as_ref(),
            s.grid_col_track_guids,
            s.grid_row_track_guids,
            oc,
            or,
        );
        if step.has_override
            && let KiwiValue::Object(ref mut map) = raw_nc
        {
            apply_preserved_unmodeled(
                c.schema,
                c.preserved,
                g,
                false,
                map,
                c.budget,
                c.limits,
                &mut raw_res,
            )?;
        }
        let store = c.preserved.map(|p| &p.wire_store);
        splice_primary_with_companions(c.wire_reader, store, g, &raw_nc, c.schema, s.pending)?;
        drop((raw_nc, raw_res));
    }
    s.emitted_guids.insert(g);
    Ok(())
}

fn export_node_layout_and_shapes(
    nc: &mut BTreeMap<String, KiwiValue>,
    step: &NodeStep<'_>,
    container: ContainerFlow,
    raw_nc: Option<&KiwiValue>,
    ctx: &NodeExportCtx<'_>,
    state: &mut NodeExportState<'_, '_, '_>,
) {
    let (node, nid, g, inv, p) = (
        step.node,
        &step.item.nid,
        step.guid,
        step.is_invalidated,
        ctx.preserved,
    );
    let (en, fl, bl) = (KiwiValue::enum_named, KiwiValue::Float, KiwiValue::Bool);
    if let Some(al) = &node.auto_layout
        && al.mode != LayoutMode::None
    {
        for (k, v) in stack_fields(al, node.layout_sizing_h, node.layout_sizing_v) {
            ins(nc, k, v);
        }
        if al.wrap {
            ins(nc, "stackWrap", en("WRAP"));
        }
        if let Some(cs) = al.counter_axis_spacing {
            ins(nc, "stackCounterSpacing", fl(cs));
        } else if al.wrap || !should_omit_default_with_raw(p, g, raw_nc, inv, "stackCounterSpacing")
        {
            ins(nc, "stackCounterSpacing", fl(f32::NAN));
        }
        if let Some(ac) = al.align_content {
            let w = match ac {
                Align::Stretch => "STRETCH",
                Align::SpaceBetween => "SPACE_BETWEEN",
                _ => "AUTO",
            };
            ins(nc, "stackCounterAlignContent", en(w));
        }
        if al.reverse_z_index {
            ins(nc, "stackReverseZIndex", bl(true));
        }
        if al.strokes_included_in_layout
            || !should_omit_default_with_raw(p, g, raw_nc, inv, "bordersTakeSpace")
        {
            ins(nc, "bordersTakeSpace", bl(al.strokes_included_in_layout));
        }
        if al.mode == LayoutMode::Grid {
            ins(nc, "gridColumnGap", fl(al.gap));
            ins(
                nc,
                "gridRowGap",
                fl(al.counter_axis_spacing.unwrap_or(al.gap)),
            );
            let ec = ctx
                .raw_grid_parent_col_guids
                .get(&g)
                .map_or(&[][..], Vec::as_slice);
            let er = ctx
                .raw_grid_parent_row_guids
                .get(&g)
                .map_or(&[][..], Vec::as_slice);
            if !al.grid_columns.is_empty() {
                let (tg, p, sz) =
                    build_grid_tracks_kiwi(&al.grid_columns, "grid-col", nid, ec, state.alloc);
                state.grid_col_track_guids.insert(nid.clone(), tg);
                ins(nc, "gridColumns", p);
                ins(nc, "gridColumnsSizing", sz);
            }
            if !al.grid_rows.is_empty() {
                let (tg, p, sz) =
                    build_grid_tracks_kiwi(&al.grid_rows, "grid-row", nid, er, state.alloc);
                state.grid_row_track_guids.insert(nid.clone(), tg);
                ins(nc, "gridRows", p);
                ins(nc, "gridRowsSizing", sz);
            }
        }
    }

    if node.layout_positioning_absolute {
        ins(nc, "stackPositioning", en("ABSOLUTE"));
    }
    let (h_fill, v_fill) = (
        node.layout_sizing_h == SizingMode::Fill,
        node.layout_sizing_v == SizingMode::Fill,
    );
    let (fill_p, fill_c) = match container {
        Some((LayoutMode::Horizontal, _)) => (h_fill, v_fill),
        Some((LayoutMode::Vertical, _)) => (v_fill, h_fill),
        _ => (false, false),
    };
    let grow = if node.layout_grow > 0.0 {
        node.layout_grow
    } else {
        f32::from(u8::from(fill_p))
    };
    if grow > 0.0 {
        ins(nc, "stackChildPrimaryGrow", fl(grow));
    }
    let stretches = !node.layout_positioning_absolute
        && matches!(
            container,
            Some((
                LayoutMode::Horizontal | LayoutMode::Vertical,
                Align::Stretch
            ))
        );
    if let Some(a) = node.align_self {
        ins(
            nc,
            "stackChildAlignSelf",
            en(align_to_child_align_self_wire(a)),
        );
    } else if stretches || (fill_c && !node.layout_positioning_absolute) {
        ins(nc, "stackChildAlignSelf", en("STRETCH"));
    }

    for (key, a, b, def) in [
        ("minSize", node.min_width, node.min_height, 0.0),
        ("maxSize", node.max_width, node.max_height, f32::INFINITY),
    ] {
        if a.is_some() || b.is_some() {
            let v = vector_to_kiwi(a.unwrap_or(def), b.unwrap_or(def));
            ins(nc, key, kv([("value", v)]));
        }
    }
    let states_lock = raw_nc.is_some_and(|raw| raw.field(proportions::LOCK).is_some());
    proportions::write_node(nc, node.proportions, states_lock);
    documentation::write_node(nc, node, raw_nc);
    if let Some(gp) = node.grid_placement {
        ins(nc, "gridRowSpan", KiwiValue::Uint(gp.row_span));
        ins(nc, "gridColumnSpan", KiwiValue::Uint(gp.col_span));
        if let Some(pid) = step.item.parent_node_id.as_ref() {
            for (line, key, map) in [
                (gp.row, "gridRowAnchor", &*state.grid_row_track_guids),
                (gp.col, "gridColumnAnchor", &*state.grid_col_track_guids),
            ] {
                if let Some(l) = line.filter(|&l| l >= 1)
                    && let Some(&tg) = map.get(pid).and_then(|v| v.get((l - 1) as usize))
                {
                    ins(nc, key, guid_to_kiwi(tg));
                }
            }
        }
    }
    if let Some(bop) = node.boolean_op {
        let w = match bop {
            BooleanOp::Union => "UNION",
            BooleanOp::Subtract => "SUBTRACT",
            BooleanOp::Intersect => "INTERSECT",
            BooleanOp::Exclude => "XOR",
        };
        ins(nc, "booleanOperation", en(w));
    }
    if let Some(arc) = node.ellipse_arc {
        ins(
            nc,
            "arcData",
            kv([
                ("startingAngle", fl(arc.start_angle)),
                ("endingAngle", fl(arc.end_angle)),
                ("innerRadius", fl(arc.inner_radius)),
            ]),
        );
    }
    if let Some(sides) = node.polygon_sides {
        ins(nc, "count", KiwiValue::Uint(sides));
    }
    if let Some(inner) = node.star_inner_radius {
        ins(nc, "starInnerScale", fl(inner));
    }
}

fn export_one_node(
    item: ExportStackItem,
    stack: &mut Vec<ExportStackItem>,
    c: &NodeExportCtx<'_>,
    s: &mut NodeExportState<'_, '_, '_>,
    flows: &mut InstanceChildFlows,
) -> DesignResult<()> {
    let (doc, preserved, schema, budget) = (c.doc, c.preserved, c.schema, c.budget);
    if !s.emitted_nodes.insert(item.nid.clone()) {
        return Ok(());
    }
    let Some(node) = doc.nodes.get(&item.nid) else {
        return Ok(());
    };
    if matches!(node.kind, NodeKind::Document | NodeKind::Canvas) {
        return Ok(());
    }
    s.pending.check_cap()?;
    let guid = c.node_id_to_guid[&item.nid];
    let occ_id = match &item.parent_occ {
        Some(po) => po.child(item.nid.as_str()),
        None => OccurrenceId::new(item.nid.as_str()),
    };
    let compiled_geom = find_compiled_geometry(&occ_id, node, c.prepared);
    let is_invalidated = c.invalidated_set.is_some_and(|set| set.contains(&item.nid));
    let has_override = preserved
        .and_then(|p| p.node_unmodeled_fields.get(&guid))
        .is_some_and(|m| !m.is_empty());
    let parent_node = item
        .parent_node_id
        .as_ref()
        .and_then(|pid| doc.nodes.get(pid));
    // Mirrors import, which knows no stack axis for an instance's children.
    let parent_stack_mode = parent_node
        .filter(|p| p.kind != NodeKind::Instance)
        .and_then(|p| p.auto_layout.as_ref())
        .and_then(|al| match al.mode {
            LayoutMode::Horizontal => Some("HORIZONTAL"),
            LayoutMode::Vertical => Some("VERTICAL"),
            LayoutMode::Grid => Some("GRID"),
            LayoutMode::None => None,
        });
    let grid_stable = item.parent_node_id.as_ref().is_none_or(|pid| {
        s.grid_col_track_guids.get(pid).map(Vec::as_slice)
            == c.raw_grid_parent_col_guids
                .get(&item.parent_guid)
                .map(Vec::as_slice)
            && s.grid_row_track_guids.get(pid).map(Vec::as_slice)
                == c.raw_grid_parent_row_guids
                    .get(&item.parent_guid)
                    .map(Vec::as_slice)
    });
    let mut raw_pair = match preserved.zip(c.wire_reader) {
        Some((p, r)) => {
            r.decode_primary_node_change(schema, &p.wire_store, guid, budget, c.limits)?
        }
        None => None,
    };
    // The stored record as a node with the place of this one.
    let project = |raw_nc: &KiwiValue, blobs: &BlobTable<'_>| {
        let raw_pg = raw_nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
            .or(Some(item.parent_guid));
        project_node_record_from_nc(
            raw_nc,
            guid,
            item.nid.clone(),
            item.parent_node_id.clone(),
            raw_pg,
            parent_stack_mode,
            false,
            String::new(),
            Vec::new(),
            c.proj_ctx,
            BlobBytesLookup::Table(blobs),
            budget,
            &mut budget.try_reserve(0)?,
        )
    };
    let text_level = preserved.map_or(TEXT_LEVEL, |p| p.text_level);
    let older = match &raw_pair {
        Some((raw_nc, _)) if text_level < TEXT_LEVEL => {
            let stored = project(raw_nc, s.blobs)?;
            older_text::completed(node, &stored, text_level, c.related_props, s.diagnostics)
        }
        _ => None,
    };
    let node = older.as_ref().unwrap_or(node);
    let documented = documentation::with_component(c.doc, node);
    let node = documented.as_ref();
    let linked = links::with_guids(node, c.node_id_to_guid, c.page_id_to_guid);
    let node = linked.as_ref().unwrap_or(node);
    let by_id = with_def_ids(node, s.diagnostics);
    let node = by_id.as_ref().unwrap_or(node);
    let copied = stated_look::with_copies(c.doc, node);
    let node = copied.as_ref().unwrap_or(node);
    let step = NodeStep {
        item: &item,
        node,
        guid,
        occ_id,
        compiled_geom,
        is_invalidated,
        has_override,
        grid_stable,
    };

    let saved_geom = preserved.and_then(|p| p.saved_geometry.get(&guid));
    let raw_size = raw_pair
        .as_ref()
        .and_then(|(r, _)| r.field("size").and_then(vector_from_kiwi))
        .or_else(|| saved_geom.map(|sg| (sg.size_x, sg.size_y)))
        .map(|(w, h)| (finite(w).unwrap_or(0.0), finite(h).unwrap_or(0.0)));
    let raw_tf = raw_pair
        .as_ref()
        .and_then(|(r, _)| r.field("transform").and_then(matrix_from_kiwi))
        .or_else(|| saved_geom.map(|sg| sg.transform))
        .map(finite_transform);
    let text_shaping_ok = node.text.is_some()
        && parent_node
            .and_then(flow_of)
            .is_none_or(|(mode, _)| mode == LayoutMode::None)
        && raw_pair.as_ref().is_some_and(|(r, _)| {
            text_shaping_matches_raw_nc(node, r, schema, c.var_guid_to_token, c.wire_to_sha256)
        });
    let layout_ok =
        layout_matches_raw(&step, raw_size, raw_tf, raw_pair.is_some(), text_shaping_ok);
    let matches_raw = if !is_invalidated
        && layout_ok
        && let Some((raw_nc, _)) = raw_pair.as_ref()
        && !names_refused_image(raw_nc)
        && raw_semantic_id_matches(node, raw_nc)
    {
        let mut proj = project(raw_nc, s.blobs)?;
        let mut cur = node.clone();
        for rec in [&mut proj, &mut cur] {
            canonicalize_node_for_raw_match(
                rec,
                schema,
                c.node_id_to_guid,
                c.style_name_to_guid,
                c.resolve_var_guid,
                c.var_guid_to_token,
                c.wire_to_sha256,
            );
        }
        proj == cur
    } else {
        false
    };
    let is_modified = is_invalidated || (raw_pair.is_some() && !matches_raw);

    if matches_raw && let Some((raw_nc, raw_res)) = raw_pair.take() {
        emit_matched_raw(raw_nc, raw_res, &step, c, s)?;
        push_children(stack, &step, (false, false), c);
        return Ok(());
    }

    let raw_ref = raw_pair.as_ref().map(|(v, _)| v);
    let mut nc_res = budget.try_reserve(0)?;
    let mut nc = BTreeMap::new();
    ins(&mut nc, "guid", guid_to_kiwi(guid));
    ins(&mut nc, "phase", KiwiValue::enum_named("CREATED"));
    let pos_key = if item.keep_raw_positions
        && let Some((p, r)) = preserved.zip(c.wire_reader)
        && let Some(rp) = raw_parent_pos(schema, r, &p.wire_store, guid)
    {
        rp
    } else if item.keep_raw_positions && !node.order_key.is_empty() {
        node.order_key.clone()
    } else {
        fractional_position(item.sibling_idx)
    };
    let pi = kv([
        ("guid", guid_to_kiwi(item.parent_guid)),
        ("position", KiwiValue::String(pos_key)),
    ]);
    ins(&mut nc, "parentIndex", pi);
    export_node_base_props(&mut nc, node, guid, is_invalidated, preserved, raw_ref);

    // Prefer PreparedRenderData when modified or newly authored without saved geometry.
    let text_shaping_unchanged = layout_ok && (!is_modified || text_shaping_ok);
    let expected_tf = compose_export_transform(
        node,
        node.transform.m02,
        node.transform.m12,
        node.width,
        node.height,
    );
    let use_compiled = compiled_geom.is_some()
        && (!layout_ok
            || (is_modified && !(node.text.is_some() && text_shaping_unchanged))
            || saved_geom.is_none());
    let (out_w, out_h, out_tf) = if use_compiled && let Some(cg) = compiled_geom {
        let (x, y) = local_position(node, cg, item.parent_world);
        let tf = compose_export_transform(node, x, y, cg.layout.width, cg.layout.height);
        (cg.layout.width, cg.layout.height, tf)
    } else if (!is_modified || text_shaping_unchanged)
        && let Some(saved) = saved_geom
        && (saved.size_x - node.width).abs() < 1e-4
        && (saved.size_y - node.height).abs() < 1e-4
        && transforms_approx_eq(saved.transform, expected_tf)
    {
        (saved.size_x, saved.size_y, saved.transform)
    } else {
        (node.width, node.height, expected_tf)
    };
    ins(&mut nc, "size", vector_to_kiwi(out_w, out_h));
    ins(&mut nc, "transform", matrix_to_kiwi(out_tf));
    for (k, ax) in [
        ("horizontalConstraint", node.constraints.horizontal),
        ("verticalConstraint", node.constraints.vertical),
    ] {
        if ax != ConstraintAxis::Min {
            ins(&mut nc, k, KiwiValue::enum_named(constraint_to_wire(ax)));
        }
    }

    let painted = pattern_sources::with_guids(node, c.node_id_to_guid)?;
    export_node_fills_strokes_effects(
        &mut nc,
        doc,
        painted.as_ref().unwrap_or(node),
        guid,
        is_invalidated,
        preserved,
        schema,
        c.resolve_var_guid,
        c.sha256_to_wire,
    )?;
    write_presets(&mut nc, node, raw_ref, schema)?;
    guides::write_node(
        &mut nc,
        node,
        raw_ref,
        c.var_guid_to_token,
        c.resolve_var_guid,
        s.alloc,
    )?;
    stroke_looks::write(&mut nc, node, raw_ref, schema)?;
    if node.strokes.is_empty() {
        for field in ["strokeAlign", "strokeJoin"] {
            if should_omit_default_with_raw(preserved, guid, raw_ref, is_invalidated, field) {
                nc.remove(field);
            }
        }
    }
    let container = flows.resolve(doc, &item.nid, parent_node, c.limits)?;
    export_node_layout_and_shapes(&mut nc, &step, container, raw_ref, c, s);
    emit_grid_child_align(&mut nc, node)?;
    if let Some(vd) = &node.vector {
        export_node_vector_geometry(
            &mut nc,
            node,
            vd,
            raw_ref,
            (out_w, out_h),
            budget,
            s.blobs,
            s.diagnostics,
        )?;
    }
    if let Some(text) = &node.text {
        export_node_text_and_derived(
            &mut nc,
            doc,
            node,
            text,
            guid,
            text_shaping_unchanged,
            compiled_geom,
            preserved,
            raw_ref,
            c.font_faces,
            schema,
            c.resolve_var_guid,
            c.sha256_to_wire,
            s.blobs,
            budget,
            &mut nc_res,
        )?;
    }
    export_node_props_overrides_vars_styles(
        &mut nc,
        node,
        &item.nid,
        c.node_id_to_guid,
        c.col_name_to_guid,
        c.mode_key_to_guid,
        c.style_name_to_guid,
        schema,
        c.resolve_var_guid,
        c.sha256_to_wire,
        s.alloc,
    )?;
    write_root_row(&mut nc, doc, node);
    if node.kind == NodeKind::Slice {
        strip_slice(&mut nc, raw_ref);
    }
    merge_raw_component_prop_assignments(&mut nc, raw_ref, c.proj_ctx, budget, &mut nc_res)?;
    stated_look::drop_unstated(&mut nc, node);
    export_node_plugins(
        &mut nc,
        node,
        guid,
        preserved,
        raw_ref,
        c.sha256_to_wire,
        schema,
        budget,
        &mut nc_res,
    )?;
    apply_preserved_unmodeled(
        schema,
        preserved,
        guid,
        is_modified,
        &mut nc,
        budget,
        c.limits,
        &mut nc_res,
    )?;
    apply_raw_unmodeled_fields(raw_ref, is_modified, &mut nc, budget, &mut nc_res)?;
    drop(raw_pair);

    let val = KiwiValue::Object(nc);
    let store = preserved.map(|p| &p.wire_store);
    splice_primary_with_companions(c.wire_reader, store, guid, &val, schema, s.pending)?;
    drop((val, nc_res));
    s.emitted_guids.insert(guid);

    let next_resized = (
        (out_w - node.width).abs() > 1e-3
            || raw_size.is_some_and(|(rw, _)| (out_w - rw).abs() > 1e-3),
        (out_h - node.height).abs() > 1e-3
            || raw_size.is_some_and(|(_, rh)| (out_h - rh).abs() > 1e-3),
    );
    push_children(stack, &step, next_resized, c);
    Ok(())
}

pub(super) fn export_page_subtree_nodes(
    stack: &mut Vec<ExportStackItem>,
    ctx: &NodeExportCtx<'_>,
    state: &mut NodeExportState<'_, '_, '_>,
) -> DesignResult<()> {
    let mut flows = InstanceChildFlows::default();
    while let Some(item) = stack.pop() {
        export_one_node(item, stack, ctx, state, &mut flows)?;
    }
    Ok(())
}
