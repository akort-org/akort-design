use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BindingField, BindingKeyTarget, DiagnosticList, NodeId, NodeRecord,
    OPACITY_PERCENT_KEY, PreservedFigData, SharedStyleKind, TEXT_LEVEL, TextCase, TextDecoration,
    TextStyle, Transform2D, VariableMode, VariableType, VariableValue, WireGuid, binding_key,
    effective_binding, expand_shorthand_fields, token_name_for_fig,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::blob_table::{
    GuidAllocator, apply_preserved_unmodeled, apply_raw_unmodeled_fields, rows_of,
};
use super::compile_pass::{
    PendingNodeEmissions, splice_all_records_for_guid, splice_primary_with_companions,
};
use super::component_props::export_component_props_and_overrides;
use super::older_text::{self, StoredStyle};
use super::paints::{
    effect_from_kiwi, effect_to_kiwi, paint_from_kiwi, paint_to_kiwi, text_color_paint,
};
use super::raw_match::{collection_matches_raw_nc, style_matches_raw_nc, variable_matches_raw_nc};
use super::text::{
    FontFaces, emit_decoration, emit_font_axes, emit_ot_features, font_name_to_kiwi,
    letter_spacing_to_kiwi, line_height_to_kiwi, text_case_to_wire, text_decoration_to_wire,
    text_style_from_nc,
};
use super::utf::{
    color_from_kiwi, color_to_kiwi, emit_plugin_and_shared_data, fractional_position,
    guid_from_kiwi, guid_to_kiwi, matrix_to_kiwi,
};
use super::wire_images::WireImages;
use super::wire_names::wire_name;
use super::{documentation, guides};

pub(super) fn variable_field_to_ir(vf: &str) -> String {
    match vf {
        "CORNER_RADIUS" => "corner_radius".to_owned(),
        "RECTANGLE_TOP_LEFT_CORNER_RADIUS" => "top_left_radius".to_owned(),
        "RECTANGLE_TOP_RIGHT_CORNER_RADIUS" => "top_right_radius".to_owned(),
        "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS" => "bottom_left_radius".to_owned(),
        "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS" => "bottom_right_radius".to_owned(),
        "STROKE_WEIGHT" => "stroke_weight".to_owned(),
        "BORDER_TOP_WEIGHT" => "border_top_weight".to_owned(),
        "BORDER_RIGHT_WEIGHT" => "border_right_weight".to_owned(),
        "BORDER_BOTTOM_WEIGHT" => "border_bottom_weight".to_owned(),
        "BORDER_LEFT_WEIGHT" => "border_left_weight".to_owned(),
        "STACK_SPACING" => "gap".to_owned(),
        "STACK_PADDING_LEFT" => "padding_left".to_owned(),
        "STACK_PADDING_TOP" => "padding_top".to_owned(),
        "STACK_PADDING_RIGHT" => "padding_right".to_owned(),
        "STACK_PADDING_BOTTOM" => "padding_bottom".to_owned(),
        "STACK_COUNTER_SPACING" => "counter_axis_spacing".to_owned(),
        "GRID_ROW_GAP" => "grid_row_gap".to_owned(),
        "GRID_COLUMN_GAP" => "grid_column_gap".to_owned(),
        "TEXT_DATA" => "text".to_owned(),
        "VISIBLE" => "visible".to_owned(),
        "OPACITY" => OPACITY_PERCENT_KEY.to_owned(),
        "WIDTH" => "width".to_owned(),
        "HEIGHT" => "height".to_owned(),
        "MIN_WIDTH" => "min_width".to_owned(),
        "MAX_WIDTH" => "max_width".to_owned(),
        "MIN_HEIGHT" => "min_height".to_owned(),
        "MAX_HEIGHT" => "max_height".to_owned(),
        "FONT_SIZE" => "font_size".to_owned(),
        "LETTER_SPACING" => "letter_spacing".to_owned(),
        "LINE_HEIGHT" => "line_height".to_owned(),
        "FONT_FAMILY" => "font_family".to_owned(),
        "FONT_STYLE" => "font_style".to_owned(),
        "PARAGRAPH_SPACING" => "paragraph_spacing".to_owned(),
        "PARAGRAPH_INDENT" => "paragraph_indent".to_owned(),
        other => other.to_owned(),
    }
}

/// Wire `VariableField` of a binding; `None` for colours, which travel as paint `colorVar`.
fn binding_wire_field(field: BindingField) -> Option<&'static str> {
    Some(match field {
        BindingField::Width => "WIDTH",
        BindingField::Height => "HEIGHT",
        BindingField::MinWidth => "MIN_WIDTH",
        BindingField::MaxWidth => "MAX_WIDTH",
        BindingField::MinHeight => "MIN_HEIGHT",
        BindingField::MaxHeight => "MAX_HEIGHT",
        BindingField::Gap => "STACK_SPACING",
        BindingField::CounterAxisSpacing => "STACK_COUNTER_SPACING",
        BindingField::GridRowGap => "GRID_ROW_GAP",
        BindingField::GridColumnGap => "GRID_COLUMN_GAP",
        BindingField::PaddingTop => "STACK_PADDING_TOP",
        BindingField::PaddingRight => "STACK_PADDING_RIGHT",
        BindingField::PaddingBottom => "STACK_PADDING_BOTTOM",
        BindingField::PaddingLeft => "STACK_PADDING_LEFT",
        BindingField::CornerRadiusTopLeft => "RECTANGLE_TOP_LEFT_CORNER_RADIUS",
        BindingField::CornerRadiusTopRight => "RECTANGLE_TOP_RIGHT_CORNER_RADIUS",
        BindingField::CornerRadiusBottomRight => "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS",
        BindingField::CornerRadiusBottomLeft => "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS",
        BindingField::Opacity => "OPACITY",
        BindingField::Visible => "VISIBLE",
        BindingField::StrokeWeight => "STROKE_WEIGHT",
        BindingField::BorderTopWeight => "BORDER_TOP_WEIGHT",
        BindingField::BorderRightWeight => "BORDER_RIGHT_WEIGHT",
        BindingField::BorderBottomWeight => "BORDER_BOTTOM_WEIGHT",
        BindingField::BorderLeftWeight => "BORDER_LEFT_WEIGHT",
        BindingField::FontSize => "FONT_SIZE",
        BindingField::LineHeight => "LINE_HEIGHT",
        BindingField::LetterSpacing => "LETTER_SPACING",
        BindingField::ParagraphSpacing => "PARAGRAPH_SPACING",
        BindingField::ParagraphIndent => "PARAGRAPH_INDENT",
        BindingField::FontFamily => "FONT_FAMILY",
        BindingField::FontStyle => "FONT_STYLE",
        BindingField::TextContent => "TEXT_DATA",
        BindingField::TextColor
        | BindingField::TextRunColor(_)
        | BindingField::Fill(_)
        | BindingField::Stroke(_)
        | BindingField::FillStop { .. }
        | BindingField::StrokeStop { .. } => return None,
    })
}

fn is_uniform_corner_key(key: &str) -> bool {
    matches!(key, "corner_radius" | "cornerRadius" | "CORNER_RADIUS")
}

/// Wire field and token of every bound field, once each, in first-seen key order.
fn binding_wire_entries(fields: &BTreeMap<String, String>) -> Vec<(&'static str, &str)> {
    let mut seen = BTreeSet::new();
    let mut entries = Vec::with_capacity(fields.len());
    for key in fields.keys() {
        if is_uniform_corner_key(key) {
            // Among native aliases the last key wins, as in `effective_binding`.
            if seen.insert("CORNER_RADIUS")
                && let Some((_, token)) =
                    fields.iter().rev().find(|(k, _)| is_uniform_corner_key(k))
            {
                entries.push(("CORNER_RADIUS", token.as_str()));
            }
            continue;
        }
        let single;
        let targets: &[BindingField] = match binding_key(key) {
            Some(BindingKeyTarget::Field(field)) => {
                single = [field];
                &single
            }
            Some(_) => expand_shorthand_fields(key),
            None => &[],
        };
        for &field in targets {
            if let Some(wire) = binding_wire_field(field)
                && seen.insert(wire)
                && let Some(token) = effective_binding(fields, field)
            {
                entries.push((wire, token));
            }
        }
    }
    entries
}

pub(super) fn extract_alias_guid(var_data: &KiwiValue) -> Option<WireGuid> {
    let val = var_data.field("value")?;
    if let Some(alias) = val.field("alias").and_then(|a| a.field("guid")) {
        return guid_from_kiwi(alias);
    }
    if let Some(args) = val
        .field("expressionValue")
        .and_then(|e| e.field("expressionArguments"))
        .and_then(KiwiValue::as_array)
    {
        for arg in args {
            if let Some(g) = extract_alias_guid(arg) {
                return Some(g);
            }
        }
    }
    None
}

fn kv_map<const N: usize>(entries: [(&str, KiwiValue); N]) -> BTreeMap<String, KiwiValue> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn kv_obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(kv_map(entries))
}

fn new_resource_nc(
    guid: WireGuid,
    parent_guid: WireGuid,
    pos: usize,
    node_type: &str,
    name: String,
) -> BTreeMap<String, KiwiValue> {
    kv_map([
        ("guid", guid_to_kiwi(guid)),
        ("phase", KiwiValue::enum_named("CREATED")),
        (
            "parentIndex",
            kv_obj([
                ("guid", guid_to_kiwi(parent_guid)),
                ("position", KiwiValue::String(fractional_position(pos))),
            ]),
        ),
        ("type", KiwiValue::enum_named(node_type)),
        ("name", KiwiValue::String(name)),
    ])
}

pub(super) fn make_variable_alias_data(var_guid: WireGuid, resolved_type: &str) -> KiwiValue {
    kv_obj([
        (
            "value",
            kv_obj([("alias", kv_obj([("guid", guid_to_kiwi(var_guid))]))]),
        ),
        ("dataType", KiwiValue::enum_named("ALIAS")),
        ("resolvedDataType", KiwiValue::enum_named(resolved_type)),
    ])
}

pub(super) fn import_variable_value(
    vd: &KiwiValue,
    var_guid_to_pair: &BTreeMap<WireGuid, (String, String)>,
) -> Option<VariableValue> {
    let val = vd.field("value")?;
    let dtype = vd
        .field("dataType")
        .and_then(KiwiValue::as_str)
        .or_else(|| vd.field("resolvedDataType").and_then(KiwiValue::as_str))?;
    match dtype {
        "ALIAS" => {
            let target_guid = val
                .field("alias")
                .and_then(|a| a.field("guid"))
                .and_then(guid_from_kiwi)?;
            let (collection, name) = var_guid_to_pair.get(&target_guid)?;
            Some(VariableValue::Alias {
                collection: collection.clone(),
                name: name.clone(),
            })
        }
        "COLOR" => val
            .field("colorValue")
            .and_then(color_from_kiwi)
            .map(VariableValue::Color),
        "FLOAT" => val
            .field("floatValue")
            .and_then(KiwiValue::as_f32)
            .map(VariableValue::Float),
        "STRING" => val
            .field("textValue")
            .and_then(KiwiValue::as_str)
            .map(|s| VariableValue::String(s.to_owned())),
        "BOOLEAN" => val
            .field("boolValue")
            .and_then(KiwiValue::as_bool)
            .map(VariableValue::Boolean),
        _ => None,
    }
}

pub(super) fn variable_type_to_wire(t: VariableType) -> &'static str {
    match t {
        VariableType::Color => "COLOR",
        VariableType::Float => "FLOAT",
        VariableType::String => "STRING",
        VariableType::Boolean => "BOOLEAN",
    }
}

pub(super) fn variable_value_to_kiwi(
    val: &VariableValue,
    var_type: VariableType,
    var_pair_to_guid: &BTreeMap<(String, String), WireGuid>,
) -> KiwiValue {
    let mut any_val = BTreeMap::new();
    let (dtype, resolved) = match val {
        VariableValue::Color(c) => {
            any_val.insert("colorValue".to_owned(), color_to_kiwi(*c));
            ("COLOR", "COLOR")
        }
        VariableValue::Float(f) => {
            any_val.insert("floatValue".to_owned(), KiwiValue::Float(*f));
            ("FLOAT", "FLOAT")
        }
        VariableValue::String(s) => {
            any_val.insert("textValue".to_owned(), KiwiValue::String(s.clone()));
            ("STRING", "STRING")
        }
        VariableValue::Boolean(b) => {
            any_val.insert("boolValue".to_owned(), KiwiValue::Bool(*b));
            ("BOOLEAN", "BOOLEAN")
        }
        VariableValue::Alias { collection, name } => {
            if let Some(&target_guid) = var_pair_to_guid.get(&(collection.clone(), name.clone())) {
                any_val.insert(
                    "alias".to_owned(),
                    kv_obj([("guid", guid_to_kiwi(target_guid))]),
                );
            }
            ("ALIAS", variable_type_to_wire(var_type))
        }
    };
    kv_obj([
        ("dataType", KiwiValue::enum_named(dtype)),
        ("resolvedDataType", KiwiValue::enum_named(resolved)),
        ("value", KiwiValue::Object(any_val)),
    ])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_node_props_overrides_vars_styles(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    nid: &NodeId,
    node_id_to_guid: &BTreeMap<NodeId, WireGuid>,
    col_name_to_guid: &BTreeMap<String, WireGuid>,
    mode_key_to_guid: &BTreeMap<(String, String), WireGuid>,
    style_name_to_guid: &BTreeMap<String, WireGuid>,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &WireImages,
    alloc: &mut GuidAllocator,
) -> DesignResult<()> {
    export_component_props_and_overrides(
        nc,
        node,
        nid,
        node_id_to_guid,
        schema,
        resolve_var_guid,
        sha256_to_wire,
        alloc,
    )?;

    if !node.variable_bindings.fields.is_empty() {
        let entries: Vec<KiwiValue> = binding_wire_entries(&node.variable_bindings.fields)
            .into_iter()
            .filter_map(|(vf, tok)| {
                let (vg, vtype) = resolve_var_guid(tok)?;
                Some(kv_obj([
                    ("variableField", KiwiValue::enum_named(vf)),
                    (
                        "variableData",
                        make_variable_alias_data(vg, variable_type_to_wire(vtype)),
                    ),
                ]))
            })
            .collect();
        if !entries.is_empty() {
            nc.insert(
                "variableConsumptionMap".to_owned(),
                kv_obj([("entries", KiwiValue::Array(entries.clone()))]),
            );
            nc.insert(
                "parameterConsumptionMap".to_owned(),
                kv_obj([("entries", KiwiValue::Array(entries))]),
            );
        }
    }

    if !node.pinned_modes.is_empty() {
        let entries: Vec<KiwiValue> = node
            .pinned_modes
            .iter()
            .filter_map(|(col_name, mode_id)| {
                let &cg = col_name_to_guid.get(col_name)?;
                let &mg = mode_key_to_guid.get(&(col_name.clone(), mode_id.clone()))?;
                Some(kv_obj([
                    ("variableSetID", kv_obj([("guid", guid_to_kiwi(cg))])),
                    ("variableModeID", guid_to_kiwi(mg)),
                ]))
            })
            .collect();
        if !entries.is_empty() {
            nc.insert(
                "variableModeBySetMap".to_owned(),
                kv_obj([("entries", KiwiValue::Array(entries))]),
            );
        }
    }

    let style_ref_slots = [
        ("fill", "styleIdForFill"),
        ("stroke", "styleIdForStrokeFill"),
        ("text", "styleIdForText"),
        ("effect", "styleIdForEffect"),
        ("grid", "styleIdForGrid"),
    ];
    for (slot, wire_field) in style_ref_slots {
        if let Some(sname) = node.style_refs.get(slot) {
            let clean_sname = sname
                .strip_prefix('@')
                .or_else(|| sname.strip_prefix('$'))
                .unwrap_or(sname);
            let known = style_name_to_guid.get(clean_sname).copied();
            // A style that the file lacks is still named by its id.
            if let Some(sg) = known.or_else(|| WireGuid::parse(clean_sname)) {
                nc.insert(wire_field.to_owned(), kv_obj([("guid", guid_to_kiwi(sg))]));
            }
        }
    }
    Ok(())
}

pub(super) struct InternalCanvasEmitCtx<'a> {
    pub(super) doc: &'a AkDesignDocument,
    pub(super) preserved: Option<&'a PreservedFigData>,
    pub(super) schema: &'a KiwiSchema,
    pub(super) font_faces: &'a FontFaces,
    pub(super) doc_guid: WireGuid,
    pub(super) internal_canvas_guid: WireGuid,
    pub(super) effective_page_count: usize,
    pub(super) col_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) mode_key_to_guid: &'a BTreeMap<(String, String), WireGuid>,
    pub(super) var_pair_to_guid: &'a BTreeMap<(String, String), WireGuid>,
    pub(super) style_name_to_guid: &'a BTreeMap<String, WireGuid>,
    pub(super) mode_guid_to_id: &'a BTreeMap<(WireGuid, WireGuid), String>,
    pub(super) var_guid_to_pair: &'a BTreeMap<WireGuid, (String, String)>,
    pub(super) var_guid_to_token: &'a BTreeMap<WireGuid, String>,
    pub(super) wire_to_sha256: &'a BTreeMap<String, String>,
    pub(super) sha256_to_wire: &'a WireImages,
    pub(super) resolve_var_guid: &'a dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
}

fn decode_raw_primary(
    schema: &KiwiSchema,
    preserved: Option<&PreservedFigData>,
    wire_reader: Option<&WireStoreReader>,
    guid: WireGuid,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<(KiwiValue, MemoryReservation)>> {
    let Some((p, reader)) = preserved.zip(wire_reader) else {
        return Ok(None);
    };
    reader.decode_primary_node_change(schema, &p.wire_store, guid, budget, limits)
}

#[allow(clippy::too_many_arguments)]
fn finish_and_splice_resource(
    ctx: &InternalCanvasEmitCtx<'_>,
    mut nc: BTreeMap<String, KiwiValue>,
    guid: WireGuid,
    raw_entry: Option<(KiwiValue, MemoryReservation)>,
    wire_reader: Option<&WireStoreReader>,
    pending: &mut PendingNodeEmissions<'_>,
    emitted_guids: &mut BTreeSet<WireGuid>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let mut nc_res = budget.try_reserve(0)?;
    let raw_ref = raw_entry.as_ref().map(|(v, _)| v);
    let plugins = ctx
        .preserved
        .and_then(|p| p.plugin_data.get(&guid))
        .cloned()
        .unwrap_or_default();
    emit_plugin_and_shared_data(
        &mut nc,
        plugins,
        ctx.preserved.and_then(|p| p.shared_plugin_data.get(&guid)),
        raw_ref,
        ctx.schema,
        budget,
        &mut nc_res,
    )?;
    apply_preserved_unmodeled(
        ctx.schema,
        ctx.preserved,
        guid,
        false,
        &mut nc,
        budget,
        limits,
        &mut nc_res,
    )?;
    apply_raw_unmodeled_fields(raw_ref, false, &mut nc, budget, &mut nc_res)?;
    drop(raw_entry);
    let val = KiwiValue::Object(nc);
    splice_primary_with_companions(
        wire_reader,
        ctx.preserved.map(|p| &p.wire_store),
        guid,
        &val,
        ctx.schema,
        pending,
    )?;
    drop((val, nc_res));
    emitted_guids.insert(guid);
    Ok(())
}

pub(super) fn emit_internal_canvas_resources(
    ctx: &InternalCanvasEmitCtx<'_>,
    wire_reader: Option<&WireStoreReader>,
    pending: &mut PendingNodeEmissions<'_>,
    emitted_guids: &mut BTreeSet<WireGuid>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    diagnostics: &mut DiagnosticList,
) -> DesignResult<usize> {
    let (preserved, schema, ic_guid) = (ctx.preserved, ctx.schema, ctx.internal_canvas_guid);
    let text_level = preserved.map_or(TEXT_LEVEL, |p| p.text_level);

    if let Some((p, _)) = preserved.zip(wire_reader)
        && p.has_wire_node(ic_guid)
    {
        splice_all_records_for_guid(&p.wire_store, ic_guid, pending)?;
        emitted_guids.insert(ic_guid);
    } else {
        let mut ic = new_resource_nc(
            ic_guid,
            ctx.doc_guid,
            ctx.effective_page_count,
            "CANVAS",
            "Internal Only Canvas".to_owned(),
        );
        ic.insert("visible".to_owned(), KiwiValue::Bool(true));
        ic.insert("opacity".to_owned(), KiwiValue::Float(1.0));
        ic.insert("internalOnly".to_owned(), KiwiValue::Bool(true));
        ic.insert(
            "transform".to_owned(),
            matrix_to_kiwi(Transform2D::identity()),
        );
        finish_and_splice_resource(
            ctx,
            ic,
            ic_guid,
            None,
            wire_reader,
            pending,
            emitted_guids,
            budget,
            limits,
        )?;
    }

    let mut internal_idx = 0_usize;

    for (col_name, col) in &ctx.doc.collections {
        let cg = ctx.col_name_to_guid[col_name];
        let raw_entry = decode_raw_primary(schema, preserved, wire_reader, cg, budget, limits)?;
        let col_matches = raw_entry
            .as_ref()
            .is_some_and(|(raw_col, _)| collection_matches_raw_nc(col, raw_col));
        if col_matches && let Some((p, _)) = preserved.zip(wire_reader) {
            drop(raw_entry);
            internal_idx += 1;
            splice_all_records_for_guid(&p.wire_store, cg, pending)?;
            emitted_guids.insert(cg);
        } else {
            let mut c_nc = new_resource_nc(
                cg,
                ic_guid,
                internal_idx,
                "VARIABLE_SET",
                wire_name(&col.name, cg).to_owned(),
            );
            internal_idx += 1;

            // Always place col.default_mode first; order remaining modes by preserved.mode_order when present.
            let mut ordered_modes: Vec<&VariableMode> = Vec::with_capacity(col.modes.len());
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            if let Some(def) = col
                .modes
                .iter()
                .find(|m| m.id == col.default_mode || m.name == col.default_mode)
            {
                seen.insert(def.id.as_str());
                ordered_modes.push(def);
            }
            if let Some(order) = preserved.and_then(|p| p.mode_order.get(col_name)) {
                for mid in order {
                    if let Some(m) = col.modes.iter().find(|m| &m.id == mid)
                        && seen.insert(m.id.as_str())
                    {
                        ordered_modes.push(m);
                    }
                }
            }
            for m in &col.modes {
                if seen.insert(m.id.as_str()) {
                    ordered_modes.push(m);
                }
            }

            let mode_vals: Vec<KiwiValue> = ordered_modes
                .iter()
                .enumerate()
                .map(|(midx, m)| {
                    let mg = ctx.mode_key_to_guid[&(col_name.clone(), m.id.clone())];
                    kv_obj([
                        ("id", guid_to_kiwi(mg)),
                        ("name", KiwiValue::String(m.name.clone())),
                        ("sortPosition", KiwiValue::String(fractional_position(midx))),
                    ])
                })
                .collect();
            c_nc.insert("variableSetModes".to_owned(), KiwiValue::Array(mode_vals));
            finish_and_splice_resource(
                ctx,
                c_nc,
                cg,
                raw_entry,
                wire_reader,
                pending,
                emitted_guids,
                budget,
                limits,
            )?;
        }

        for (vidx, (var_name, var_def)) in col.variables.iter().enumerate() {
            let vg = ctx.var_pair_to_guid[&(col_name.clone(), var_name.clone())];
            let raw_entry = decode_raw_primary(schema, preserved, wire_reader, vg, budget, limits)?;
            let raw = raw_entry.as_ref().map(|(raw, _)| raw);
            let var_def = &*older_text::completed_variable(var_def, raw, text_level);
            let var_matches = raw_entry.as_ref().is_some_and(|(raw_var, _)| {
                variable_matches_raw_nc(
                    var_def,
                    raw_var,
                    cg,
                    ctx.mode_guid_to_id,
                    ctx.var_guid_to_pair,
                )
            });
            if var_matches && let Some((p, _)) = preserved.zip(wire_reader) {
                drop(raw_entry);
                splice_all_records_for_guid(&p.wire_store, vg, pending)?;
                emitted_guids.insert(vg);
                continue;
            }
            let mut v_nc = new_resource_nc(
                vg,
                cg,
                vidx,
                "VARIABLE",
                token_name_for_fig(wire_name(&var_def.name, vg)).to_owned(),
            );
            if let Some(desc) = &var_def.description {
                v_nc.insert("description".to_owned(), KiwiValue::String(desc.clone()));
                // Figma stores the text twice.
                let plain = KiwiValue::String(desc.clone());
                v_nc.insert("symbolDescription".to_owned(), plain);
            }
            documentation::write_usage(&mut v_nc, var_def.usage.as_deref(), raw);
            v_nc.insert(
                "variableSetID".to_owned(),
                kv_obj([("guid", guid_to_kiwi(cg))]),
            );
            v_nc.insert(
                "variableResolvedType".to_owned(),
                KiwiValue::enum_named(variable_type_to_wire(var_def.var_type)),
            );

            let entries: Vec<KiwiValue> = var_def
                .values_by_mode
                .iter()
                .filter_map(|(mode_id, val)| {
                    let &mg = ctx
                        .mode_key_to_guid
                        .get(&(col_name.clone(), mode_id.clone()))?;
                    Some(kv_obj([
                        ("modeID", guid_to_kiwi(mg)),
                        (
                            "variableData",
                            variable_value_to_kiwi(val, var_def.var_type, ctx.var_pair_to_guid),
                        ),
                    ]))
                })
                .collect();
            v_nc.insert(
                "variableDataValues".to_owned(),
                kv_obj([("entries", KiwiValue::Array(entries))]),
            );
            finish_and_splice_resource(
                ctx,
                v_nc,
                vg,
                raw_entry,
                wire_reader,
                pending,
                emitted_guids,
                budget,
                limits,
            )?;
        }
    }

    for (style_name, style) in &ctx.doc.styles {
        let sg = ctx.style_name_to_guid[style_name];
        let raw_entry = decode_raw_primary(schema, preserved, wire_reader, sg, budget, limits)?;
        let raw = raw_entry.as_ref().map(|(raw, _)| raw);
        let read = |raw: &KiwiValue| {
            let (names, images) = (ctx.var_guid_to_token, ctx.wire_to_sha256);
            let paints = rows_of(Some(raw), "fillPaints").iter();
            let effects = rows_of(Some(raw), "effects").iter();
            StoredStyle {
                text: text_style_from_nc(raw, &TextStyle::default(), schema, names, images),
                paints: paints
                    .map(|paint| paint_from_kiwi(paint, schema, names, images))
                    .collect(),
                effects: effects
                    .map(|own| effect_from_kiwi(own, schema, names))
                    .collect(),
            }
        };
        let names = ctx.var_guid_to_token;
        let style = &*older_text::completed_style(style, raw, read, names, text_level, diagnostics);
        let style_matches = raw_entry.as_ref().is_some_and(|(raw_style, _)| {
            style_matches_raw_nc(
                style,
                raw_style,
                schema,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
                ctx.resolve_var_guid,
            )
        });
        if style_matches && let Some((p, _)) = preserved.zip(wire_reader) {
            drop(raw_entry);
            internal_idx += 1;
            splice_all_records_for_guid(&p.wire_store, sg, pending)?;
            emitted_guids.insert(sg);
            continue;
        }
        let (node_type, style_type) = match style.kind {
            SharedStyleKind::Paint => ("RECTANGLE", "FILL"),
            SharedStyleKind::Text => ("TEXT", "TEXT"),
            SharedStyleKind::Effect => ("RECTANGLE", "EFFECT"),
            SharedStyleKind::Grid => ("FRAME", "GRID"),
        };
        let mut s_nc = new_resource_nc(
            sg,
            ic_guid,
            internal_idx,
            node_type,
            wire_name(&style.name, sg).to_owned(),
        );
        internal_idx += 1;
        s_nc.insert("styleType".to_owned(), KiwiValue::enum_named(style_type));
        s_nc.insert("internalOnly".to_owned(), KiwiValue::Bool(true));
        documentation::write_style(&mut s_nc, style.documentation.as_deref(), raw);
        guides::write_layout(
            &mut s_nc,
            &style.guides,
            raw,
            ctx.var_guid_to_token,
            ctx.resolve_var_guid,
        )
        .map_err(|why| DesignError::Validation(format!("style `{style_name}`: {why}")))?;
        let sample =
            raw.filter(|_| matches!(style.kind, SharedStyleKind::Effect | SharedStyleKind::Grid));
        if let Some(sample) = sample.and_then(|raw| raw.field("fillPaints")) {
            s_nc.insert("fillPaints".to_owned(), sample.clone());
        } else if !style.paints.is_empty() {
            let kp: Vec<KiwiValue> = style
                .paints
                .iter()
                .map(|p| paint_to_kiwi(p, schema, ctx.resolve_var_guid, ctx.sha256_to_wire))
                .collect::<DesignResult<_>>()?;
            s_nc.insert("fillPaints".to_owned(), KiwiValue::Array(kp));
        } else if style.kind == SharedStyleKind::Text
            && let Some(ts) = &style.text_style
            && let Some(synth) =
                text_color_paint(ctx.doc, None, ts.color, ts.color_token.as_deref()).map_err(
                    |err| DesignError::Validation(format!("text style `{style_name}`: {err}")),
                )?
        {
            s_nc.insert(
                "fillPaints".to_owned(),
                KiwiValue::Array(vec![paint_to_kiwi(
                    &synth,
                    schema,
                    ctx.resolve_var_guid,
                    ctx.sha256_to_wire,
                )?]),
            );
        }
        if let Some(ts) = &style.text_style {
            let raw = raw_entry.as_ref().map(|(raw, _)| raw);
            let in_style =
                |err| DesignError::Validation(format!("text style `{style_name}`: {err}"));
            s_nc.insert(
                "fontName".to_owned(),
                font_name_to_kiwi(&ts.font, ctx.font_faces),
            );
            emit_font_axes(&mut s_nc, ts, ctx.font_faces, raw, false).map_err(in_style)?;
            s_nc.insert("fontSize".to_owned(), KiwiValue::Float(ts.font_size));
            s_nc.insert("lineHeight".to_owned(), line_height_to_kiwi(ts.line_height));
            s_nc.insert(
                "letterSpacing".to_owned(),
                letter_spacing_to_kiwi(ts.letter_spacing),
            );
            if ts.text_case != TextCase::Original {
                s_nc.insert(
                    "textCase".to_owned(),
                    KiwiValue::enum_named(text_case_to_wire(ts.text_case)),
                );
            }
            if ts.decoration != TextDecoration::None {
                s_nc.insert(
                    "textDecoration".to_owned(),
                    KiwiValue::enum_named(text_decoration_to_wire(ts.decoration)),
                );
            }
            emit_decoration(&mut s_nc, ts, |field| {
                raw.is_some_and(|raw| raw.field(field).is_some())
            });
            emit_ot_features(&mut s_nc, &ts.opentype_features, schema, |field| {
                raw.is_some_and(|raw| raw.field(field).is_some())
            })
            .map_err(in_style)?;
        }
        if !style.effects.is_empty() {
            let ke: Vec<KiwiValue> = style
                .effects
                .iter()
                .map(|e| effect_to_kiwi(e, schema, ctx.resolve_var_guid))
                .collect::<DesignResult<_>>()?;
            s_nc.insert("effects".to_owned(), KiwiValue::Array(ke));
        }
        finish_and_splice_resource(
            ctx,
            s_nc,
            sg,
            raw_entry,
            wire_reader,
            pending,
            emitted_guids,
            budget,
            limits,
        )?;
    }
    Ok(internal_idx)
}
