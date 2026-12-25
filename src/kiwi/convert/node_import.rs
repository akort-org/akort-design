use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, BooleanOp, Constraints, CornerRadii, Effect, EllipseArc, ImportDiagnostics,
    InstanceOverride, MaskKind, NodeId, NodeKind, NodeRecord, OverrideValue,
    PROGRESSIVE_APPROXIMATED, PROGRESSIVE_APPROXIMATED_MESSAGE, Paint, PaintKind, PluginDataRecord,
    SourceId, Stroke, StrokeWeights, UnpaintedStrokeStyle, VariableBindings, VectorData, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::vector_outline::rounded;

use super::absent_refs::AbsentRefs;
use super::asset_refs::note_absent_library_style_ref;
use super::blob_table::{
    BlobBytesLookup, alloc_str, finite, finite_transform, is_finite_vector, push_budgeted_rule,
    push_budgeted_vec, rows_of, shrink_budgeted,
};
use super::component_props::{
    component_prop_defs_from_nc, import_component_prop_refs, import_native_instance_overrides,
};
use super::geometry::{
    StatedPlacement, corner_radii_from_kiwi, decode_commands_blob_with_budget,
    decode_vector_network_blob_into_reservation, decompose_wire_transform,
};
use super::import_pass::ImportPurpose;
use super::layout::{constraint_from_wire, import_node_layout_and_grid};
use super::override_paths::OverridePathIndex;
use super::paints::{effect_for, paint_from_kiwi, resolve_imported_image_hash};
use super::text::{links, lists, report_decoration_paints, text_data_from_nc_with_styles};
use super::utf::{
    blend_mode_from_wire, guid_from_kiwi, is_known_stroke_cap, is_unset_guid, matrix_from_kiwi,
    plugin_data_from_nc, read_akort_plugin, stroke_align_from_wire, stroke_cap_from_wire,
    stroke_join_from_wire, vector_from_kiwi,
};
use super::variables::{extract_alias_guid, variable_field_to_ir};
use super::vertex_styles::{self, VertexData};
use super::{
    AKORT_FLIP_KEY, AKORT_ICON_NAME_KEY, AKORT_IMAGE_ASSET_KEY, AKORT_NODE_KIND_KEY,
    AKORT_OVERRIDES_KEY, AKORT_SEMANTIC_ID_KEY, AKORT_SLOT_NAME_KEY, documentation, export_presets,
    guides, pattern_sources, proportions, stroke_looks,
};

/// Rounds the corners of paths that were read from the network, as the stored fill outline is rounded.
fn round_network(vector: &mut VectorData, radius: f32, id: &NodeId, ctx: &NodeProjectionCtx<'_>) {
    match rounded(vector, &vector.outline, radius) {
        Ok(paths) => {
            // The paths of regions come first in the outline, and the lines without a region follow.
            let regions = vector.path_commands.len().min(paths.len());
            if !vector.stroke_path_commands.is_empty() {
                vector.stroke_path_commands.clone_from(&paths);
                vector.path_commands = paths.into_iter().take(regions).collect();
            } else {
                vector.path_commands = paths;
            }
        }
        Err(error) => ctx.diagnostics.borrow_mut().record(
            "VectorRadiusIgnored",
            &format!("the corners of a vector without a stored outline stay sharp: {error}"),
            Some(id.as_str()),
        ),
    }
}

pub(super) struct NodeProjectionCtx<'a> {
    pub(super) schema: &'a KiwiSchema,
    pub(super) guid_to_node_id: &'a BTreeMap<WireGuid, NodeId>,
    pub(super) col_guid_to_name: &'a BTreeMap<WireGuid, String>,
    pub(super) mode_guid_to_id: &'a BTreeMap<(WireGuid, WireGuid), String>,
    pub(super) var_guid_to_token: &'a BTreeMap<WireGuid, String>,
    pub(super) style_guid_to_name: &'a BTreeMap<WireGuid, String>,
    pub(super) wire_to_sha256: &'a BTreeMap<String, String>,
    pub(super) grid_parent_row_index: &'a BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    pub(super) grid_parent_col_index: &'a BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    pub(super) prop_def_to_canonical: &'a BTreeMap<String, String>,
    pub(super) max_prop_entries: usize,
    pub(super) max_nesting_depth: usize,
    pub(super) cumulative_prop_entries: Cell<usize>,
    pub(super) override_paths: &'a OverridePathIndex,
    pub(super) absent_refs: &'a AbsentRefs<'a>,
    pub(super) purpose: ImportPurpose,
    /// Paints of the shared paint styles by style GUID; empty unless `purpose` is render-only.
    pub(super) style_paints: &'a BTreeMap<WireGuid, Vec<Paint>>,
    pub(super) diagnostics: &'a RefCell<ImportDiagnostics>,
}

/// The overrides that we wrote beside those of Figma.
fn own_instance_overrides(
    plugins: &[PluginDataRecord],
    wire_to_sha256: &BTreeMap<String, String>,
) -> Option<Vec<InstanceOverride>> {
    let json = read_akort_plugin(plugins, AKORT_OVERRIDES_KEY)?;
    let mut parsed = serde_json::from_str::<Vec<InstanceOverride>>(json).ok()?;
    for ov in &mut parsed {
        match &mut ov.value {
            OverrideValue::ImageAsset(h) => {
                *h = resolve_imported_image_hash(h, wire_to_sha256);
            }
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                for paint in paints {
                    match &mut paint.kind {
                        PaintKind::Image { asset_hash, .. } => {
                            *asset_hash = resolve_imported_image_hash(asset_hash, wire_to_sha256);
                        }
                        PaintKind::Video {
                            poster_hash: Some(poster),
                            ..
                        } => {
                            *poster = resolve_imported_image_hash(poster, wire_to_sha256);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some(parsed)
}

fn has_no_place_in_a_fig(own: &InstanceOverride) -> bool {
    matches!(
        own.value,
        OverrideValue::Icon(_) | OverrideValue::ImageAsset(_)
    )
}

/// The fields that shape a stroke whatever paints it.
const STROKE_GEOMETRY_FIELDS: [&str; 6] = [
    "strokeWeight",
    "strokeAlign",
    "strokeCap",
    "strokeJoin",
    "miterLimit",
    "dashPattern",
];

/// What a render-only import keeps of the stored outlines of a node that is not drawn from path strings.
///
/// The renderer builds such a shape from its size, radii and arc. Only dashes and strokes around smoothed corners
/// are drawn straight from their blobs, so entry `i` of `baked_stroke_windings` belongs to stroke blob `i`.
fn plain_shape_vector(
    nc: &KiwiValue,
    draws_stored_stroke: bool,
    budget: &RequestMemoryBudget,
    retained: &mut MemoryReservation,
) -> DesignResult<Option<VectorData>> {
    fn rule_of(p: &KiwiValue) -> Option<&str> {
        p.field("windingRule").and_then(KiwiValue::as_str)
    }
    let fill_rule = rows_of(Some(nc), "fillGeometry").iter().find_map(rule_of);
    let mut kept = VectorData::default();
    if let Some(rule) = fill_rule.filter(|rule| *rule != "NONZERO") {
        kept.winding_rule = Some(alloc_str(rule, budget, retained)?);
    }
    if draws_stored_stroke {
        for p in rows_of(Some(nc), "strokeGeometry") {
            let Some(blob) = p.field("commandsBlob").and_then(KiwiValue::as_u32) else {
                continue;
            };
            let rule = rule_of(p).or(fill_rule).unwrap_or("NONZERO");
            push_budgeted_vec(&mut kept.stroke_geometry_blobs, blob, budget, retained)?;
            push_budgeted_rule(&mut kept.baked_stroke_windings, rule, budget, retained)?;
        }
        shrink_budgeted(&mut kept.stroke_geometry_blobs, retained)?;
        shrink_budgeted(&mut kept.baked_stroke_windings, retained)?;
    }
    Ok((kept != VectorData::default()).then_some(kept))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_node_record_from_nc(
    nc: &KiwiValue,
    guid: WireGuid,
    node_id: NodeId,
    parent: Option<NodeId>,
    parent_guid: Option<WireGuid>,
    parent_stack_mode: Option<&str>,
    parent_is_canvas_or_section: bool,
    order_key: String,
    children: Vec<NodeId>,
    ctx: &NodeProjectionCtx<'_>,
    blobs: BlobBytesLookup<'_>,
    budget: &RequestMemoryBudget,
    retained_vector_res: &mut MemoryReservation,
) -> DesignResult<NodeRecord> {
    let plugins = plugin_data_from_nc(nc);
    let source_id =
        read_akort_plugin(&plugins, AKORT_SEMANTIC_ID_KEY).and_then(|s| SourceId::new(s).ok());
    let raw_type = nc
        .field("type")
        .and_then(KiwiValue::as_str)
        .unwrap_or("FRAME");
    let stack_mode_str = nc.field("stackMode").and_then(KiwiValue::as_str);
    let resize_to_fit = nc.field("resizeToFit").and_then(KiwiValue::as_bool) == Some(true);
    let is_state_group = nc.field("isStateGroup").and_then(KiwiValue::as_bool) == Some(true);
    let akort_kind_hint = read_akort_plugin(&plugins, AKORT_NODE_KIND_KEY);

    // An icon has no outline in the file; one that got its own in Figma is a vector now.
    let has_outline = || {
        let fields = ["fillGeometry", "strokeGeometry", "vectorData"];
        fields.into_iter().any(|field| nc.field(field).is_some())
    };
    let kind = match akort_kind_hint {
        Some("icon") if !has_outline() => NodeKind::Icon,
        Some("image") => NodeKind::Image,
        _ => match raw_type {
            "SECTION" => NodeKind::Section,
            "GROUP" => NodeKind::Group,
            "FRAME" if is_state_group => NodeKind::ComponentSet,
            "FRAME"
                if resize_to_fit
                    && (stack_mode_str.is_none() || stack_mode_str == Some("NONE")) =>
            {
                NodeKind::Group
            }
            "FRAME" => NodeKind::Frame,
            "RECTANGLE" => NodeKind::Rectangle,
            "ROUNDED_RECTANGLE" => NodeKind::RoundedRectangle,
            "ELLIPSE" => NodeKind::Ellipse,
            "LINE" => NodeKind::Line,
            "REGULAR_POLYGON" => NodeKind::Polygon,
            "STAR" => NodeKind::Star,
            "VECTOR" => NodeKind::Vector,
            "BOOLEAN_OPERATION" => NodeKind::BooleanOperation,
            "TEXT" => NodeKind::Text,
            "TEXT_PATH" => NodeKind::TextPath,
            "SYMBOL" => NodeKind::Component,
            "INSTANCE" => NodeKind::Instance,
            _ => NodeKind::Frame,
        },
    };

    let is_artboard = kind == NodeKind::Frame && parent_is_canvas_or_section;

    let (width, height) = nc
        .field("size")
        .and_then(vector_from_kiwi)
        .map(|(w, h)| (finite(w).unwrap_or(0.0), finite(h).unwrap_or(0.0)))
        .unwrap_or((0.0, 0.0));
    let wire_transform = nc
        .field("transform")
        .and_then(matrix_from_kiwi)
        .map(finite_transform)
        .unwrap_or_default();
    let force_flip_xy = read_akort_plugin(&plugins, AKORT_FLIP_KEY) == Some("xy");
    let StatedPlacement {
        transform,
        rotation,
        flips: [flip_x, flip_y],
        matrix,
    } = decompose_wire_transform(wire_transform, width, height, force_flip_xy);

    let corner_radii = corner_radii_from_kiwi(nc);
    let corner_smoothing = nc
        .field("cornerSmoothing")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let mut fills: Vec<Paint> = nc
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| paint_from_kiwi(p, ctx.schema, ctx.var_guid_to_token, ctx.wire_to_sha256))
                .collect()
        })
        .unwrap_or_default();

    let stroke_weight = nc
        .field("strokeWeight")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0);
    let stroke_align = stroke_align_from_wire(nc.field("strokeAlign").and_then(KiwiValue::as_str));
    let cap_name = nc.field("strokeCap").and_then(KiwiValue::as_str);
    if let Some(name) = cap_name.filter(|name| !is_known_stroke_cap(name)) {
        ctx.diagnostics.borrow_mut().record(
            "UnknownStrokeCap",
            &format!("a stroke has the cap {name}, which the text cannot say; only the preserved file data keeps it"),
            Some(node_id.as_str()),
        );
    }
    let stroke_cap = stroke_cap_from_wire(cap_name);
    let stroke_join = stroke_join_from_wire(nc.field("strokeJoin").and_then(KiwiValue::as_str));
    let miter_limit = nc
        .field("miterLimit")
        .and_then(KiwiValue::as_f32)
        .filter(|v| v.is_finite())
        .unwrap_or(4.0);
    let dash_pattern: Vec<f32> = nc
        .field("dashPattern")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(KiwiValue::as_f32)
                .filter(|v| v.is_finite())
                .collect()
        })
        .unwrap_or_default();
    let mut strokes: Vec<Stroke> = nc
        .field("strokePaints")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| Stroke {
                    paint: paint_from_kiwi(
                        p,
                        ctx.schema,
                        ctx.var_guid_to_token,
                        ctx.wire_to_sha256,
                    ),
                    weight: stroke_weight,
                    align: stroke_align,
                    cap: stroke_cap,
                    join: stroke_join,
                    miter_limit,
                    dash_pattern: dash_pattern.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    // An editable import has no syntax for this geometry, and Akort's own records get authored defaults.
    let unpainted_stroke_style = if strokes.is_empty()
        && ctx.purpose == ImportPurpose::RenderOnly
        && source_id.is_none()
        && STROKE_GEOMETRY_FIELDS
            .iter()
            .any(|key| nc.field(key).is_some())
    {
        let style = UnpaintedStrokeStyle::unless_default(&Stroke {
            paint: Paint::default(),
            weight: stroke_weight,
            align: stroke_align,
            cap: stroke_cap,
            join: stroke_join,
            miter_limit,
            dash_pattern: dash_pattern.clone(),
        });
        if let Some(style) = &style {
            let bytes = size_of::<UnpaintedStrokeStyle>()
                + style.dash_pattern.capacity() * size_of::<f32>();
            reserve_additional(budget, retained_vector_res, bytes)?;
        }
        style
    } else {
        None
    };

    let stroke_weights = if nc
        .field("borderStrokeWeightsIndependent")
        .and_then(KiwiValue::as_bool)
        == Some(true)
    {
        let weight = |name| {
            nc.field(name)
                .and_then(KiwiValue::as_f32)
                .and_then(finite)
                .unwrap_or(0.0)
        };
        Some(StrokeWeights {
            top: weight("borderTopWeight"),
            right: weight("borderRightWeight"),
            bottom: weight("borderBottomWeight"),
            left: weight("borderLeftWeight"),
        })
    } else {
        None
    };

    let effects: Vec<Effect> = nc
        .field("effects")
        .and_then(KiwiValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|e| {
                    let (effect, is_approximated) = effect_for(e, ctx.schema, ctx.purpose);
                    if is_approximated {
                        let (code, message) =
                            (PROGRESSIVE_APPROXIMATED, PROGRESSIVE_APPROXIMATED_MESSAGE);
                        let mut diagnostics = ctx.diagnostics.borrow_mut();
                        diagnostics.record(code, message, Some(node_id.as_str()));
                    }
                    effect
                })
                .collect()
        })
        .unwrap_or_default();

    let layout = import_node_layout_and_grid(
        nc,
        stack_mode_str,
        parent_guid,
        parent_stack_mode,
        ctx.grid_parent_row_index,
        ctx.grid_parent_col_index,
    );

    let text =
        if matches!(kind, NodeKind::Text | NodeKind::TextPath) || nc.field("textData").is_some() {
            report_decoration_paints(nc, &node_id, ctx);
            if links::says_more(nc) {
                let mut diagnostics = ctx.diagnostics.borrow_mut();
                let node = Some(node_id.as_str());
                diagnostics.record(links::UNREADABLE, links::UNREADABLE_MESSAGE, node);
            }
            if nc.field("textData").is_some_and(lists::says_more) {
                let mut diagnostics = ctx.diagnostics.borrow_mut();
                let node = Some(node_id.as_str());
                diagnostics.record(lists::LINE_IGNORED, lists::LINE_IGNORED_MESSAGE, node);
            }
            Some(text_data_from_nc_with_styles(
                nc,
                ctx.schema,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
                Some(ctx.style_paints),
            ))
        } else {
            None
        };

    let drawn_from_paths = matches!(kind, NodeKind::Vector | NodeKind::BooleanOperation);
    let vector = if ctx.purpose == ImportPurpose::RenderOnly && !drawn_from_paths {
        let CornerRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        } = corner_radii;
        let radii = [top_left, top_right, bottom_right, bottom_left];
        let is_round = radii.iter().any(|&r| r > 0.0);
        let draws_stored_stroke = !dash_pattern.is_empty() || (corner_smoothing > 0.0 && is_round);
        plain_shape_vector(nc, draws_stored_stroke, budget, retained_vector_res)?
    } else if kind == NodeKind::Vector
        || nc.field("vectorData").is_some()
        || nc.field("fillGeometry").is_some()
        || nc.field("strokeGeometry").is_some()
    {
        let network_blob_index = nc
            .field("vectorData")
            .and_then(|vd| vd.field("vectorNetworkBlob"))
            .and_then(KiwiValue::as_u32);
        let mut winding_rule = None;
        let mut path_commands = Vec::new();
        let mut path_winding_rules = Vec::new();
        let mut stroke_path_commands = Vec::new();
        let mut baked_stroke_paths = Vec::new();
        let mut baked_stroke_windings = Vec::new();
        let mut fill_geometry_blobs = Vec::new();
        let limit_overflow = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        };
        if let Some(fg) = nc.field("fillGeometry").and_then(KiwiValue::as_array) {
            let mut fg_rules: Vec<String> = Vec::new();
            let mut fg_rules_scratch = budget.try_reserve(0)?;
            for p in fg {
                let entry_rule = p.field("windingRule").and_then(KiwiValue::as_str);
                if winding_rule.is_none()
                    && let Some(r) = entry_rule
                {
                    reserve_additional(budget, retained_vector_res, r.len())?;
                    let mut owned = String::with_capacity(r.len());
                    owned.push_str(r);
                    if owned.capacity() > r.len() {
                        reserve_additional(
                            budget,
                            retained_vector_res,
                            owned.capacity() - r.len(),
                        )?;
                    }
                    winding_rule = Some(owned);
                }
                if let Some(bidx) = p.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    push_budgeted_vec(&mut fill_geometry_blobs, bidx, budget, retained_vector_res)?;
                    if let Some((blob, blob_res)) = blobs.get_payload(bidx, budget)? {
                        let decoded =
                            decode_commands_blob_with_budget(&blob, budget, retained_vector_res)?;
                        drop((blob, blob_res));
                        if let Some(cmd) = decoded {
                            let rule = entry_rule.or(winding_rule.as_deref()).unwrap_or("NONZERO");
                            push_budgeted_rule(&mut fg_rules, rule, budget, &mut fg_rules_scratch)?;
                            push_budgeted_vec(
                                &mut path_commands,
                                cmd,
                                budget,
                                retained_vector_res,
                            )?;
                        }
                    }
                }
            }
            if fg_rules.len() > 1 && fg_rules.iter().any(|r| r != &fg_rules[0]) {
                retained_vector_res.absorb(fg_rules_scratch);
                path_winding_rules = fg_rules;
            } else {
                drop(fg_rules);
                drop(fg_rules_scratch);
            }
        }
        let mut stroke_geometry_blobs = Vec::new();
        if let Some(sg) = nc.field("strokeGeometry").and_then(KiwiValue::as_array) {
            let mut sg_rules: Vec<String> = Vec::new();
            let mut sg_rules_scratch = budget.try_reserve(0)?;
            for p in sg {
                let entry_rule = p.field("windingRule").and_then(KiwiValue::as_str);
                if let Some(bidx) = p.field("commandsBlob").and_then(KiwiValue::as_u32) {
                    push_budgeted_vec(
                        &mut stroke_geometry_blobs,
                        bidx,
                        budget,
                        retained_vector_res,
                    )?;
                    if let Some((blob, blob_res)) = blobs.get_payload(bidx, budget)? {
                        let decoded =
                            decode_commands_blob_with_budget(&blob, budget, retained_vector_res)?;
                        drop((blob, blob_res));
                        if let Some(cmd) = decoded {
                            let rule = entry_rule.or(winding_rule.as_deref()).unwrap_or("NONZERO");
                            push_budgeted_rule(&mut sg_rules, rule, budget, &mut sg_rules_scratch)?;
                            push_budgeted_vec(
                                &mut baked_stroke_paths,
                                cmd,
                                budget,
                                retained_vector_res,
                            )?;
                        }
                    }
                }
            }
            let default_winding = winding_rule.as_deref().unwrap_or("NONZERO");
            if !sg_rules.is_empty()
                && (sg_rules.iter().any(|r| r != default_winding)
                    || (sg_rules.len() > 1 && sg_rules.iter().any(|r| r != &sg_rules[0])))
            {
                retained_vector_res.absorb(sg_rules_scratch);
                baked_stroke_windings = sg_rules;
            } else {
                drop(sg_rules);
                drop(sg_rules_scratch);
            }
        }
        if path_commands.is_empty()
            && stroke_path_commands.is_empty()
            && baked_stroke_paths.is_empty()
            && fill_geometry_blobs.is_empty()
            && stroke_geometry_blobs.is_empty()
            && let Some(net_idx) = network_blob_index
            && let Some((blob, blob_res)) = blobs.get_payload(net_idx, budget)?
        {
            let (scale_x, scale_y) = nc
                .field("vectorData")
                .and_then(|vd| vd.field("normalizedSize"))
                .and_then(vector_from_kiwi)
                .filter(is_finite_vector)
                .filter(|(nx, ny)| *nx > 0.0 && *ny > 0.0 && width > 0.0 && height > 0.0)
                .map(|(nx, ny)| (width / nx, height / ny))
                .filter(is_finite_vector)
                .unwrap_or((1.0, 1.0));
            let decoded_net = decode_vector_network_blob_into_reservation(
                &blob,
                scale_x,
                scale_y,
                budget,
                retained_vector_res,
            )?;
            drop((blob, blob_res));
            if let Some(net) = decoded_net {
                if !net.fill_regions.is_empty() {
                    let region_count = net.fill_regions.len();
                    let has_mixed_winding = region_count > 1
                        && net
                            .fill_regions
                            .iter()
                            .any(|(w, _)| w != &net.fill_regions[0].0);
                    let unpack_vecs = if has_mixed_winding { 2_usize } else { 1_usize };
                    let unpack_scratch_bytes = region_count
                        .checked_mul(unpack_vecs)
                        .and_then(|n| n.checked_mul(std::mem::size_of::<String>()))
                        .ok_or_else(limit_overflow)?;
                    let unpack_scratch_res = budget.try_reserve(unpack_scratch_bytes)?;
                    path_commands = Vec::with_capacity(region_count);
                    if has_mixed_winding {
                        path_winding_rules = Vec::with_capacity(region_count);
                    }
                    let unpack_cap_slots = path_commands.capacity() + path_winding_rules.capacity();
                    let covered_slots = region_count.saturating_mul(2);
                    if unpack_cap_slots > covered_slots {
                        let extra = (unpack_cap_slots - covered_slots)
                            .checked_mul(std::mem::size_of::<String>())
                            .ok_or_else(limit_overflow)?;
                        reserve_additional(budget, retained_vector_res, extra)?;
                    }
                    for (w, p) in net.fill_regions {
                        path_commands.push(p);
                        if has_mixed_winding {
                            if winding_rule.is_none() {
                                reserve_additional(budget, retained_vector_res, w.len())?;
                                let mut cloned = String::with_capacity(w.len());
                                cloned.push_str(&w);
                                if cloned.capacity() > w.len() {
                                    reserve_additional(
                                        budget,
                                        retained_vector_res,
                                        cloned.capacity() - w.len(),
                                    )?;
                                }
                                winding_rule = Some(cloned);
                            }
                            path_winding_rules.push(w);
                        } else if winding_rule.is_none() {
                            winding_rule = Some(w);
                        }
                    }
                    drop(unpack_scratch_res);
                    if stroke_geometry_blobs.is_empty() && !net.stroke_paths.is_empty() {
                        stroke_path_commands = net.stroke_paths;
                    }
                } else {
                    path_commands = net.stroke_paths;
                }
            }
        }
        // Without a stored outline the stroke is computed, and then its vertices matter for the picture too.
        let computes_stroke = !strokes.is_empty() && stroke_geometry_blobs.is_empty();
        let mut vertices = VertexData::default();
        if (ctx.purpose == ImportPurpose::Editable || computes_stroke)
            && kind == NodeKind::Vector
            && let Some(network) = network_blob_index
            && let Some((blob, _blob_res)) = blobs.get_payload(network, budget)?
        {
            // As `VectorData::lacks_its_line` asks of the finished record.
            let needs_line = path_commands.is_empty()
                && stroke_path_commands.is_empty()
                && !baked_stroke_paths.is_empty();
            vertices = vertex_styles::of_node(
                nc,
                &blob,
                None,
                needs_line,
                &node_id,
                budget,
                retained_vector_res,
                &mut ctx.diagnostics.borrow_mut(),
            )?;
        }
        let mut vector = VectorData {
            winding_rule,
            path_commands,
            outline: vertices.outline,
            vertex_styles: vertices.styles,
            path_winding_rules,
            stroke_path_commands,
            baked_stroke_paths,
            baked_stroke_windings,
            network_blob_index,
            fill_geometry_blobs,
            stroke_geometry_blobs,
        };
        if computes_stroke && vector.fill_geometry_blobs.is_empty() && !vector.outline.is_empty() {
            round_network(&mut vector, corner_radii.top_left, &node_id, ctx);
            let text = vector
                .path_commands
                .iter()
                .chain(&vector.stroke_path_commands);
            let bytes = text.map(String::capacity).sum();
            reserve_additional(budget, retained_vector_res, bytes)?;
        }
        Some(vector)
    } else {
        None
    };

    let boolean_op = if kind == NodeKind::BooleanOperation {
        Some(
            match nc.field("booleanOperation").and_then(KiwiValue::as_str) {
                Some("SUBTRACT") => BooleanOp::Subtract,
                Some("INTERSECT") => BooleanOp::Intersect,
                Some("XOR" | "EXCLUDE") => BooleanOp::Exclude,
                _ => BooleanOp::Union,
            },
        )
    } else {
        None
    };

    let ellipse_arc = nc.field("arcData").map(|ad| {
        let part = |name, default| {
            ad.field(name)
                .and_then(KiwiValue::as_f32)
                .and_then(finite)
                .unwrap_or(default)
        };
        EllipseArc {
            start_angle: part("startingAngle", 0.0),
            end_angle: part("endingAngle", std::f32::consts::TAU),
            inner_radius: part("innerRadius", 0.0),
        }
    });

    let polygon_sides = if matches!(kind, NodeKind::Polygon | NodeKind::Star) {
        nc.field("count").and_then(KiwiValue::as_u32)
    } else {
        None
    };
    let star_inner_radius = if kind == NodeKind::Star {
        nc.field("starInnerScale")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
    } else {
        None
    };

    let is_mask = nc
        .field("mask")
        .and_then(KiwiValue::as_bool)
        .unwrap_or(false);
    let mask_kind = if is_mask {
        Some(match nc.field("maskType").and_then(KiwiValue::as_str) {
            Some("OUTLINE") => MaskKind::Vector,
            Some("LUMINANCE") => MaskKind::Luminance,
            _ => MaskKind::Alpha,
        })
    } else {
        None
    };

    let clips_content =
        nc.field("frameMaskDisabled").and_then(KiwiValue::as_bool) == Some(false) && !resize_to_fit;

    let symbol_guid = nc
        .field("symbolData")
        .and_then(|sd| sd.field("symbolID"))
        .and_then(guid_from_kiwi)
        .filter(|g| !is_unset_guid(*g));
    let component_id = match symbol_guid {
        Some(g) => ctx.absent_refs.master(g, guid, ctx.guid_to_node_id)?,
        None => None,
    };

    let component_props = component_prop_defs_from_nc(nc);
    let component_prop_refs = import_component_prop_refs(nc, ctx, budget, retained_vector_res)?;

    let own_overrides = own_instance_overrides(&plugins, ctx.wire_to_sha256);
    // Figma leaves our data alone when somebody edits the instance, so its own rows count once it saved the file.
    let is_saved_by_figma = nc.field("derivedSymbolData").is_some();
    let instance_overrides = match own_overrides {
        Some(own) if !is_saved_by_figma => own,
        own => {
            let mut stored =
                import_native_instance_overrides(nc, kind, ctx, budget, retained_vector_res)?;
            let extra = own.into_iter().flatten().filter(has_no_place_in_a_fig);
            stored.extend(extra);
            stored
        }
    };

    let mut variable_bindings = VariableBindings::default();
    for map_key in ["variableConsumptionMap", "parameterConsumptionMap"] {
        if let Some(entries) = nc
            .field(map_key)
            .and_then(|m| m.field("entries"))
            .and_then(KiwiValue::as_array)
        {
            for entry in entries {
                let Some(vf) = entry.field("variableField").and_then(KiwiValue::as_str) else {
                    continue;
                };
                if let Some(vd) = entry.field("variableData")
                    && let Some(vg) = extract_alias_guid(vd)
                {
                    let tok = ctx
                        .var_guid_to_token
                        .get(&vg)
                        .cloned()
                        .unwrap_or_else(|| vg.to_string());
                    variable_bindings
                        .fields
                        .insert(variable_field_to_ir(vf), tok);
                }
            }
        }
    }

    let mut pinned_modes = BTreeMap::new();
    if let Some(entries) = nc
        .field("variableModeBySetMap")
        .and_then(|m| m.field("entries"))
        .and_then(KiwiValue::as_array)
    {
        for entry in entries {
            let Some(cg) = entry
                .field("variableSetID")
                .and_then(|vs| vs.field("guid"))
                .and_then(guid_from_kiwi)
            else {
                continue;
            };
            let Some(mg) = entry.field("variableModeID").and_then(guid_from_kiwi) else {
                continue;
            };
            let col_key = ctx
                .col_guid_to_name
                .get(&cg)
                .cloned()
                .unwrap_or_else(|| cg.to_string());
            let mode_val = ctx
                .mode_guid_to_id
                .get(&(cg, mg))
                .cloned()
                .unwrap_or_else(|| mg.to_string());
            pinned_modes.insert(col_key, mode_val);
        }
    }

    let mut style_refs = BTreeMap::new();
    let style_pairs = [
        ("fill", "styleIdForFill", "inheritFillStyleID"),
        (
            "stroke",
            "styleIdForStrokeFill",
            "inheritFillStyleIDForStroke",
        ),
        ("text", "styleIdForText", "inheritTextStyleID"),
        ("effect", "styleIdForEffect", "inheritEffectStyleID"),
        ("grid", "styleIdForGrid", "inheritGridStyleID"),
    ];
    for (slot, modern_field, legacy_field) in style_pairs {
        let sguid = nc
            .field(modern_field)
            .and_then(|s| s.field("guid"))
            .and_then(guid_from_kiwi)
            .or_else(|| nc.field(legacy_field).and_then(guid_from_kiwi))
            .filter(|g| !is_unset_guid(*g));
        if let Some(sg) = sguid {
            let sname = ctx
                .style_guid_to_name
                .get(&sg)
                .cloned()
                .unwrap_or_else(|| sg.to_string());
            style_refs.insert(slot.to_owned(), sname);
        } else {
            note_absent_library_style_ref(slot, nc.field(modern_field), &node_id, ctx);
        }
    }

    let icon_name = read_akort_plugin(&plugins, AKORT_ICON_NAME_KEY)
        .filter(|_| kind != NodeKind::Vector)
        .map(str::to_owned);
    let is_filled_with = |hash: &String| {
        let mut paints = fills.iter();
        paints.any(|paint| matches!(&paint.kind, PaintKind::Image { asset_hash, .. } if asset_hash == hash))
    };
    let image_asset = read_akort_plugin(&plugins, AKORT_IMAGE_ASSET_KEY)
        .map(|h| resolve_imported_image_hash(h, ctx.wire_to_sha256))
        .filter(is_filled_with)
        .or_else(|| {
            if kind == NodeKind::Image {
                fills.iter().find_map(|f| match &f.kind {
                    PaintKind::Image { asset_hash, .. } if !asset_hash.is_empty() => {
                        Some(asset_hash.clone())
                    }
                    _ => None,
                })
            } else {
                None
            }
        });
    let slot_name = read_akort_plugin(&plugins, AKORT_SLOT_NAME_KEY).map(str::to_owned);

    if ctx.purpose == ImportPurpose::Editable {
        let strokes = strokes.iter_mut().map(|stroke| &mut stroke.paint);
        let paints = fills.iter_mut().chain(strokes);
        pattern_sources::put_into_words(paints, ctx.schema, ctx.guid_to_node_id);
    }

    let export_presets = export_presets::presets_from_kiwi(nc).unwrap_or_else(|| {
        if ctx.purpose == ImportPurpose::Editable {
            let mut diagnostics = ctx.diagnostics.borrow_mut();
            let (code, message) = (
                export_presets::UNREADABLE,
                export_presets::UNREADABLE_MESSAGE,
            );
            diagnostics.record(code, message, Some(node_id.as_str()));
        }
        Vec::new()
    });

    let (stroke_look, says_more) = stroke_looks::from_kiwi(nc);
    if says_more && ctx.purpose == ImportPurpose::Editable {
        let (code, message) = (stroke_looks::UNREADABLE, stroke_looks::UNREADABLE_MESSAGE);
        let mut diagnostics = ctx.diagnostics.borrow_mut();
        diagnostics.record(code, message, Some(node_id.as_str()));
    }

    Ok(NodeRecord {
        id: node_id,
        source_id,
        wire_guid: Some(guid),
        parent,
        order_key,
        children,
        kind,
        is_artboard,
        name: nc
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or("")
            .to_owned(),
        visible: nc
            .field("visible")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(true),
        locked: nc
            .field("locked")
            .and_then(KiwiValue::as_bool)
            .unwrap_or(false),
        opacity: nc
            .field("opacity")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0),
        blend_mode: nc
            .field("blendMode")
            .and_then(KiwiValue::as_str)
            .map_or(BlendMode::PassThrough, blend_mode_from_wire),
        clips_content,
        is_mask,
        mask_kind,
        transform,
        width,
        height,
        rotation,
        flip_x,
        flip_y,
        matrix,
        constraints: Constraints {
            horizontal: constraint_from_wire(
                nc.field("horizontalConstraint").and_then(KiwiValue::as_str),
            ),
            vertical: constraint_from_wire(
                nc.field("verticalConstraint").and_then(KiwiValue::as_str),
            ),
        },
        corner_radii,
        corner_smoothing,
        fills,
        strokes,
        stroke_weights,
        unpainted_stroke_style,
        effects,
        export_presets,
        stroke_look,
        auto_layout: layout.auto_layout,
        explicit_layout: crate::ir::ExplicitLayoutFields::default(),
        layout_sizing_h: layout.layout_sizing_h,
        layout_sizing_v: layout.layout_sizing_v,
        layout_grow: layout.layout_grow,
        align_self: layout.align_self,
        layout_positioning_absolute: layout.layout_positioning_absolute,
        min_width: layout.min_width,
        max_width: layout.max_width,
        min_height: layout.min_height,
        max_height: layout.max_height,
        proportions: proportions::from_node(nc),
        documentation: documentation::from_node(nc, ctx.purpose),
        guides: guides::from_node(nc, ctx),
        grid_placement: layout.grid_placement,
        text,
        vector,
        boolean_op,
        ellipse_arc,
        polygon_sides,
        star_inner_radius,
        icon_name,
        image_asset,
        component_id,
        component_props,
        component_prop_refs,
        instance_overrides,
        slot_name,
        variable_bindings,
        pinned_modes,
        style_refs,
    })
}

#[cfg(test)]
mod tests;
