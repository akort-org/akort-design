use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, Align, BooleanOp, CompiledGeometry, ConstraintAxis, FontFaceData, LayoutMode,
    NodeId, NodeKind, NodeRecord, OccurrenceId, PreparedRenderData, PreservedFigData, SizingMode,
    SourceId, TextAutoResize, Transform2D, VariableType, VectorData, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::AKORT_SEMANTIC_ID_KEY;
use super::blob_table::{
    BlobBytesLookup, BlobTable, GuidAllocator, apply_preserved_unmodeled,
    apply_raw_unmodeled_fields,
};
use super::compile_pass::{
    PendingNodeEmissions, splice_all_records_for_guid, splice_primary_with_companions,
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
    raw_parent_pos, scan_primary_parent_index, set_parent_index_on_nc, text_shaping_matches_raw_nc,
};
use super::text::export_node_text_and_derived;
use super::utf::{
    export_node_base_props, export_node_plugins, fractional_position, guid_from_kiwi, guid_to_kiwi,
    matrix_from_kiwi, matrix_to_kiwi, read_akort_plugin, should_omit_default_with_raw,
    vector_from_kiwi, vector_to_kiwi,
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
    pub(super) wire_reader: Option<&'a WireStoreReader>,
    pub(super) schema: &'a KiwiSchema,
    pub(super) budget: &'a RequestMemoryBudget,
    pub(super) limits: &'a DesignLimits,
    pub(super) invalidated_set: Option<&'a BTreeSet<NodeId>>,
    pub(super) current_node_digests: &'a BTreeMap<NodeId, String>,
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

pub(super) struct NodeExportState<'a, 'b, 'c> {
    pub(super) alloc: &'a mut GuidAllocator,
    pub(super) blobs: &'a mut BlobTable<'b>,
    pub(super) pending: &'a mut PendingNodeEmissions<'c>,
    pub(super) emitted_guids: &'a mut BTreeSet<WireGuid>,
    pub(super) emitted_nodes: &'a mut BTreeSet<NodeId>,
    pub(super) grid_col_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
    pub(super) grid_row_track_guids: &'a mut BTreeMap<NodeId, Vec<WireGuid>>,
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

fn wire_geom(rule: &str, blob: u32) -> KiwiValue {
    kv([
        ("windingRule", KiwiValue::enum_named(rule)),
        ("commandsBlob", KiwiValue::Uint(blob)),
    ])
}

fn norm_winding(raw: &str) -> Option<&'static str> {
    if raw.eq_ignore_ascii_case("odd") || raw.eq_ignore_ascii_case("evenodd") {
        Some("ODD")
    } else if raw.eq_ignore_ascii_case("nonzero") {
        Some("NONZERO")
    } else {
        None
    }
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

fn push_children(
    stack: &mut Vec<ExportStackItem>,
    step: &NodeStep<'_>,
    resized: (bool, bool),
    ctx: &NodeExportCtx<'_>,
) {
    let origin = step.compiled_geom.map_or_else(
        || {
            (
                step.item.parent_world_origin.0 + step.node.transform.m02,
                step.item.parent_world_origin.1 + step.node.transform.m12,
            )
        },
        |cg| (cg.layout.x, cg.layout.y),
    );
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
            parent_world_origin: origin,
            parent_resized: resized,
            sibling_idx: cidx,
            keep_raw_positions: keep,
        });
    }
}

fn try_fast_splice(
    step: &NodeStep<'_>,
    c: &NodeExportCtx<'_>,
    s: &mut NodeExportState<'_, '_, '_>,
) -> DesignResult<bool> {
    if step.is_invalidated
        || step.has_override
        || !step.item.keep_raw_positions
        || !step.grid_stable
    {
        return Ok(false);
    }
    let Some((p, r)) = c.preserved.zip(c.wire_reader) else {
        return Ok(false);
    };
    let (nid, g) = (&step.item.nid, step.guid);
    let sid = p
        .plugin_data
        .get(&g)
        .and_then(|rc| read_akort_plugin(rc, AKORT_SEMANTIC_ID_KEY))
        .and_then(|v| SourceId::new(v).ok());
    let base_ok = p.wire_store.has_node(g)
        && p.source_to_wire.get(nid) == Some(&g)
        && p.baseline_node_digests
            .get(nid)
            .is_some_and(|b| c.current_node_digests.get(nid) == Some(b))
        && step.node.source_id == sid
        && scan_primary_parent_index(c.schema, r, &p.wire_store, g)
            .is_some_and(|(pg, _)| pg == step.item.parent_guid);
    let geom_ok = base_ok
        && step.compiled_geom.is_none_or(|cg| {
            p.saved_geometry.get(&g).is_some_and(|sg| {
                let (ox, oy) = step.item.parent_world_origin;
                let (w, h) = (cg.layout.width, cg.layout.height);
                let tf =
                    compose_export_transform(step.node, cg.layout.x - ox, cg.layout.y - oy, w, h);
                (w - sg.size_x).abs() <= 1e-3
                    && (h - sg.size_y).abs() <= 1e-3
                    && tf_close(tf, sg.transform)
            })
        });
    if !geom_ok {
        return Ok(false);
    }
    if step
        .node
        .auto_layout
        .as_ref()
        .is_some_and(|a| a.mode == LayoutMode::Grid)
    {
        if let Some(v) = c.raw_grid_parent_col_guids.get(&g) {
            s.grid_col_track_guids.insert(nid.clone(), v.clone());
        }
        if let Some(v) = c.raw_grid_parent_row_guids.get(&g) {
            s.grid_row_track_guids.insert(nid.clone(), v.clone());
        }
    }
    splice_all_records_for_guid(&p.wire_store, g, s.pending)?;
    s.emitted_guids.insert(g);
    Ok(true)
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
            let w_hug = t.auto_resize == TextAutoResize::WidthAndHeight
                || n.layout_sizing_h == SizingMode::Hug;
            let h_hug = matches!(
                t.auto_resize,
                TextAutoResize::WidthAndHeight | TextAutoResize::Height
            ) || n.layout_sizing_v == SizingMode::Hug;
            (w_hug && !hc, h_hug && !vc)
        }
        _ => (false, false),
    };
    let (cw, ch) = (
        if aw { rw } else { cg.layout.width },
        if ah { rh } else { cg.layout.height },
    );
    let (ox, oy) = it.parent_world_origin;
    let tf = compose_export_transform(n, cg.layout.x - ox, cg.layout.y - oy, cw, ch);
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
    parent_node: Option<&NodeRecord>,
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
        let (mode, prim, ctr) = match al.mode {
            LayoutMode::Horizontal => ("HORIZONTAL", node.layout_sizing_h, node.layout_sizing_v),
            LayoutMode::Vertical => ("VERTICAL", node.layout_sizing_v, node.layout_sizing_h),
            LayoutMode::Grid => ("GRID", SizingMode::Fixed, SizingMode::Fixed),
            LayoutMode::None => ("NONE", SizingMode::Fixed, SizingMode::Fixed),
        };
        for (k, v) in [
            ("stackMode", en(mode)),
            ("stackSpacing", fl(al.gap)),
            ("stackVerticalPadding", fl(al.padding.top)),
            ("stackHorizontalPadding", fl(al.padding.left)),
            ("stackPaddingBottom", fl(al.padding.bottom)),
            ("stackPaddingRight", fl(al.padding.right)),
            ("stackPrimarySizing", en(sizing_to_wire(prim))),
            ("stackCounterSizing", en(sizing_to_wire(ctr))),
            ("stackPrimaryAlignItems", en(justify_to_wire(al.justify))),
            (
                "stackCounterAlignItems",
                en(align_to_stack_align_wire(al.align_items)),
            ),
        ] {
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
    let pal = parent_node.and_then(|pn| pn.auto_layout.as_ref());
    let (h_fill, v_fill) = (
        node.layout_sizing_h == SizingMode::Fill,
        node.layout_sizing_v == SizingMode::Fill,
    );
    let (fill_p, fill_c) = pal.map_or((false, false), |a| match a.mode {
        LayoutMode::Horizontal => (h_fill, v_fill),
        LayoutMode::Vertical => (v_fill, h_fill),
        _ => (false, false),
    });
    let grow = if node.layout_grow > 0.0 {
        node.layout_grow
    } else {
        f32::from(u8::from(fill_p))
    };
    if grow > 0.0 {
        ins(nc, "stackChildPrimaryGrow", fl(grow));
    }
    let stretches = !node.layout_positioning_absolute
        && pal.is_some_and(|a| {
            a.align_items == Align::Stretch
                && matches!(a.mode, LayoutMode::Horizontal | LayoutMode::Vertical)
        });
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

fn export_node_vector_geometry(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    vd: &VectorData,
    raw_nc: Option<&KiwiValue>,
    out_sz: (f32, f32),
    budget: &RequestMemoryBudget,
    blobs: &mut BlobTable<'_>,
) -> DesignResult<()> {
    let emit_net = !vd.fill_geometry_blobs.is_empty()
        || !vd.stroke_geometry_blobs.is_empty()
        || (vd.path_commands.is_empty()
            && vd.stroke_path_commands.is_empty()
            && vd.baked_stroke_paths.is_empty());
    if emit_net && let Some(net_idx) = vd.network_blob_index {
        let (nx, ny) = raw_nc
            .and_then(|r| r.field("vectorData")?.field("normalizedSize"))
            .and_then(vector_from_kiwi)
            .unwrap_or(out_sz);
        ins(
            nc,
            "vectorData",
            kv([
                ("vectorNetworkBlob", KiwiValue::Uint(net_idx)),
                ("normalizedSize", vector_to_kiwi(nx, ny)),
            ]),
        );
    }
    let winding = vd
        .winding_rule
        .as_deref()
        .and_then(norm_winding)
        .unwrap_or("NONZERO");
    let mut emit_list =
        |key: &str, ids: &[u32], cmds: &[String], rules: &[String]| -> DesignResult<bool> {
            let rule = |i: usize| {
                rules
                    .get(i)
                    .and_then(|w| norm_winding(w))
                    .unwrap_or(winding)
            };
            if !ids.is_empty() {
                let v = ids
                    .iter()
                    .enumerate()
                    .map(|(i, &idx)| wire_geom(rule(i), idx))
                    .collect();
                ins(nc, key, KiwiValue::Array(v));
                return Ok(true);
            }
            if !cmds.is_empty() {
                let mut v = Vec::with_capacity(cmds.len());
                for (i, c) in cmds.iter().enumerate() {
                    v.push(wire_geom(rule(i), blobs.intern(encode_commands_blob(c))?));
                }
                ins(nc, key, KiwiValue::Array(v));
                return Ok(true);
            }
            Ok(false)
        };
    emit_list(
        "fillGeometry",
        &vd.fill_geometry_blobs,
        &vd.path_commands,
        &vd.path_winding_rules,
    )?;
    let got_stroke = emit_list(
        "strokeGeometry",
        &vd.stroke_geometry_blobs,
        &vd.baked_stroke_paths,
        &vd.baked_stroke_windings,
    )?;
    if !got_stroke && !vd.stroke_path_commands.is_empty() {
        let tbl = BlobBytesLookup::Table(blobs);
        if let Some((psg, _)) =
            match_preserved_stroke_geometry(raw_nc, tbl, &vd.stroke_path_commands, budget)?
        {
            let sg = psg
                .into_iter()
                .map(|(r, i)| wire_geom(norm_winding(&r).unwrap_or(winding), i))
                .collect();
            ins(nc, "strokeGeometry", KiwiValue::Array(sg));
        } else if let Some(active) = node.strokes.iter().find(|s| {
            s.paint.visible && s.paint.opacity > 0.0 && s.weight.is_finite() && s.weight > 0.0
        }) {
            let mut sg = Vec::with_capacity(vd.stroke_path_commands.len());
            for cmd in &vd.stroke_path_commands {
                if let Some(blob) = expand_stroke_centerline_to_commands_blob(cmd, active, budget)?
                {
                    sg.push(wire_geom("NONZERO", blobs.intern(blob)?));
                }
            }
            if !sg.is_empty() {
                ins(nc, "strokeGeometry", KiwiValue::Array(sg));
            }
        }
    }
    Ok(())
}

fn export_one_node(
    item: ExportStackItem,
    stack: &mut Vec<ExportStackItem>,
    c: &NodeExportCtx<'_>,
    s: &mut NodeExportState<'_, '_, '_>,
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
    let parent_stack_mode =
        parent_node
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

    if try_fast_splice(&step, c, s)? {
        push_children(stack, &step, (false, false), c);
        return Ok(());
    }

    let mut raw_pair = match preserved.zip(c.wire_reader) {
        Some((p, r)) => {
            r.decode_primary_node_change(schema, &p.wire_store, guid, budget, c.limits)?
        }
        None => None,
    };
    let saved_geom = preserved.and_then(|p| p.saved_geometry.get(&guid));
    let raw_size = raw_pair
        .as_ref()
        .and_then(|(r, _)| r.field("size").and_then(vector_from_kiwi))
        .or_else(|| saved_geom.map(|sg| (sg.size_x, sg.size_y)));
    let raw_tf = raw_pair
        .as_ref()
        .and_then(|(r, _)| r.field("transform").and_then(matrix_from_kiwi))
        .or_else(|| saved_geom.map(|sg| sg.transform));
    let text_shaping_ok = node.text.is_some()
        && parent_stack_mode.is_none()
        && raw_pair.as_ref().is_some_and(|(r, _)| {
            text_shaping_matches_raw_nc(node, r, schema, c.var_guid_to_token, c.wire_to_sha256)
        });
    let layout_ok =
        layout_matches_raw(&step, raw_size, raw_tf, raw_pair.is_some(), text_shaping_ok);
    let matches_raw = if !is_invalidated
        && layout_ok
        && let Some((raw_nc, _)) = raw_pair.as_ref()
    {
        let raw_pg = raw_nc
            .field("parentIndex")
            .and_then(|pi| pi.field("guid"))
            .and_then(guid_from_kiwi)
            .or(Some(item.parent_guid));
        let mut vec_res = budget.try_reserve(0)?;
        let mut proj = project_node_record_from_nc(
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
            BlobBytesLookup::Table(s.blobs),
            budget,
            &mut vec_res,
        )?;
        let mut cur = node.clone();
        for rec in [&mut proj, &mut cur] {
            canonicalize_node_for_raw_match(
                rec,
                schema,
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
        let (ox, oy) = item.parent_world_origin;
        let tf = compose_export_transform(
            node,
            cg.layout.x - ox,
            cg.layout.y - oy,
            cg.layout.width,
            cg.layout.height,
        );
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

    export_node_fills_strokes_effects(
        &mut nc,
        node,
        guid,
        is_invalidated,
        preserved,
        schema,
        c.resolve_var_guid,
        c.sha256_to_wire,
    )?;
    if node.strokes.is_empty() {
        for field in ["strokeAlign", "strokeJoin"] {
            if should_omit_default_with_raw(preserved, guid, raw_ref, is_invalidated, field) {
                nc.remove(field);
            }
        }
    }
    export_node_layout_and_shapes(&mut nc, &step, parent_node, raw_ref, c, s);
    if let Some(vd) = &node.vector {
        export_node_vector_geometry(&mut nc, node, vd, raw_ref, (out_w, out_h), budget, s.blobs)?;
    }
    if let Some(text) = &node.text {
        export_node_text_and_derived(
            &mut nc,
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
        is_invalidated,
        &mut nc,
        budget,
        c.limits,
        &mut nc_res,
    )?;
    apply_raw_unmodeled_fields(raw_ref, is_invalidated, &mut nc, budget, &mut nc_res)?;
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
    while let Some(item) = stack.pop() {
        export_one_node(item, stack, ctx, state)?;
    }
    Ok(())
}
