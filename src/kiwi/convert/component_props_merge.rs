use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::DesignResult;
use crate::ir::{
    ComponentPropType as PT, LayerOverride, LayerTextBoxOverride, LineList, NodeId, NodeKind,
    NodeRecord, OverrideValue as OV, Paint, PropertyValue as PV, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue as K};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::MODELED_NODE_CHANGE_FIELDS;
use super::blob_table::{GuidAllocator, estimate_kiwi_value_bytes, rows_of};
use super::component_props::{
    alloc_det, component_prop_defs_from_nc, emb_guid, layer_export_error, layer_to_row_fields,
    parse_wire_guid_str, ref_g, res_id, split_prop, text_to_row, vguid, with_map,
};
use super::instance_root::is_root_row;
use super::node_import::NodeProjectionCtx;
use super::paints::paint_to_kiwi;
use super::text::lists::list_to_wire;
use super::utf::{fractional_position, guid_to_kiwi as g2k, vector_to_kiwi};
use super::variables::extract_alias_guid;
use super::wire_images::WireImages;

type GMap = BTreeMap<NodeId, WireGuid>;
/// The target path, the text and the list that overrides state for a text.
type StatedText<'a> = (&'a str, Option<&'a str>, Option<&'a [LineList]>);
type Row = (Vec<WireGuid>, BTreeMap<String, K>, Vec<K>);

macro_rules! kmap {
    () => { BTreeMap::new() };
    ($($k:expr => $v:expr),+ $(,)?) => {{ let mut m = BTreeMap::new(); $(m.insert($k.to_owned(), $v);)+ m }};
}
macro_rules! kobj { ($($k:expr => $v:expr),* $(,)?) => { K::Object(kmap!($($k => $v),*)) }; }

#[derive(Debug, Clone, PartialEq, Eq)]
enum ModeledAssignValue {
    Text(String),
    Bool(bool),
    Guid(WireGuid),
}

/// The value of a text property.
fn text_value(text: &str, list: &[LineList]) -> K {
    kobj!(
        "characters" => K::String(text.to_owned()),
        "lines" => list_to_wire(text, list),
    )
}

fn states_text(value: &OV) -> bool {
    matches!(value, OV::Text(_) | OV::Property(PV::String(_)))
}

/// The list that `layer` states, if it states nothing else.
fn only_list(layer: &LayerOverride) -> Option<&[LineList]> {
    let list = layer.text_box.as_ref()?.list.as_ref()?;
    let alone = LayerOverride {
        text_box: Some(LayerTextBoxOverride {
            list: Some(list.clone()),
            ..LayerTextBoxOverride::default()
        }),
        ..LayerOverride::default()
    };
    (*layer == alone).then_some(list)
}

/// `varValue`, the only value of a property that Figma still reads.
fn var_value(data_type: &str, value: K, schema: &KiwiSchema) -> Option<K> {
    let is_known = |definition| schema.enum_value(definition, data_type).is_some();
    (is_known("VariableDataType") && is_known("VariableResolvedDataType")).then(|| {
        kobj!(
            "dataType" => K::enum_named(data_type),
            "resolvedDataType" => K::enum_named(data_type),
            "value" => value,
        )
    })
}

fn prop_assign_kiwi(
    dg: WireGuid,
    val: &OV,
    list: &[LineList],
    ids: &GMap,
    sc: &KiwiSchema,
) -> Option<K> {
    let (pv, dt, av) = match val {
        OV::Text(s) | OV::Property(PV::String(s)) => {
            let td = text_value(s, list);
            let tv = kobj!("textValue" => td.clone());
            (tv, "TEXT_DATA", kobj!("textDataValue" => td))
        }
        OV::Visible(b) | OV::Property(PV::Bool(b)) => {
            let bv = kobj!("boolValue" => K::Bool(*b));
            (bv.clone(), "BOOLEAN", bv)
        }
        OV::ComponentSwap(tid) => {
            let tg = g2k(res_id(tid.as_str(), ids)?);
            let sv = kobj!("symbolIdValue" => kobj!("guid" => tg.clone()));
            (kobj!("guidValue" => tg), "SYMBOL_ID", sv)
        }
        OV::Icon(_) | OV::ImageAsset(_) | OV::Fills(_) | OV::StrokePaints(_) => return None,
        OV::Opacity(_) | OV::Size { .. } | OV::Property(_) | OV::Layer(_) => return None,
    };
    let mut m = kmap!("defID" => g2k(dg), "value" => pv);
    if let Some(value) = var_value(dt, av, sc) {
        m.insert("varValue".into(), value);
    }
    Some(K::Object(m))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_component_props_and_overrides(
    nc: &mut BTreeMap<String, K>,
    node: &NodeRecord,
    nid: &NodeId,
    ids: &GMap,
    schema: &KiwiSchema,
    rvar: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    s2w: &WireImages,
    alloc: &mut GuidAllocator,
) -> DesignResult<()> {
    if !node.component_props.is_empty() {
        let mut defs = Vec::with_capacity(node.component_props.len());
        for (i, (pn, pd)) in node.component_props.iter().enumerate() {
            let key = (nid.clone(), pn.clone());
            let (pg, par) = with_map(|m| m.def_ids.get(&key).copied()).unwrap_or_else(|| {
                let g = emb_guid(pn)
                    .unwrap_or_else(|| alloc_det(alloc, &format!("prop:{}:{pn}", nid.0)));
                (g, None)
            });
            let (dv, s) = (&pd.default_value, pd.default_value.as_str().unwrap_or(""));
            let empty = || K::Object(BTreeMap::new());
            let (pt, iv, dt, vv, preferred) = match pd.prop_type {
                PT::Boolean => {
                    let value = kobj!("boolValue" => K::Bool(dv.as_bool().unwrap_or(false)));
                    ("BOOL", value.clone(), "BOOLEAN", value, empty())
                }
                PT::Text => {
                    let def = par.unwrap_or(pg);
                    let list = with_map(|m| Some(m.prop_list(def).to_vec())).unwrap_or_default();
                    let (iv, vv) = (text_value(s, &list), text_value(s, &list));
                    let (iv, vv) = (kobj!("textValue" => iv), kobj!("textDataValue" => vv));
                    ("TEXT", iv, "TEXT_DATA", vv, empty())
                }
                PT::Variant => {
                    let iv = kobj!("textValue" => text_value(s, &[]));
                    let vv = kobj!("textValue" => K::String(s.into()));
                    ("VARIANT", iv, "STRING", vv, empty())
                }
                PT::InstanceSwap => {
                    let target = res_id(s, ids).map(g2k);
                    let iv = target
                        .clone()
                        .map_or_else(empty, |g| kobj!("guidValue" => g));
                    let vv =
                        target.map_or_else(empty, |g| kobj!("symbolIdValue" => kobj!("guid" => g)));
                    let preferred = kobj!("instanceSwapValues" => K::Array(vec![]));
                    ("INSTANCE_SWAP", iv, "SYMBOL_ID", vv, preferred)
                }
            };
            let mut dm = kmap!(
                "id" => g2k(pg),
                "name" => K::String(pn.clone()),
                "sortPosition" => K::String(fractional_position(i)),
                "type" => K::enum_named(pt),
                "initialValue" => iv,
                "preferredValues" => preferred,
            );
            if let Some(value) = var_value(dt, vv, schema) {
                dm.insert("varValue".into(), value);
            }
            if let Some(p) = par {
                dm.insert("parentPropDefId".into(), g2k(p));
            }
            defs.push(K::Object(dm));
        }
        nc.insert("componentPropDefs".into(), K::Array(defs));
    }
    if !node.component_prop_refs.is_empty()
        && let Ok(fe) = schema.definition("ComponentPropNodeField")
    {
        let mut refs = Vec::new();
        for (fnm, dr) in &node.component_prop_refs {
            if let Some(&ev) = fe.enum_by_name.get(fnm) {
                let dg = ref_g(Some(nid), None, dr, alloc);
                refs.push(kobj!(
                    "nodeField" => K::Uint(ev),
                    "defID" => g2k(dg),
                    "componentPropNodeField" => K::Enum(fnm.clone(), ev),
                ));
            }
        }
        if !refs.is_empty() {
            nc.insert("componentPropRefs".into(), K::Array(refs));
        }
    }
    let cid = (node.kind == NodeKind::Instance).then_some(node.component_id.as_ref());
    // A component that the file lacks is still named by its id.
    let Some((cid, comp_g)) = cid
        .flatten()
        .and_then(|c| Some((c, res_id(c.as_str(), ids)?)))
    else {
        return Ok(());
    };
    let (mut sd, mut top, mut rows) = (kmap!("symbolID" => g2k(comp_g)), vec![], Vec::<Row>::new());
    let path_gs = |p: &str| -> Vec<_> {
        p.split('/')
            .filter(|s| !s.is_empty())
            .filter_map(|s| res_id(s, ids))
            .collect()
    };
    let enc = |ps: &[Paint]| -> DesignResult<Vec<_>> {
        ps.iter()
            .map(|p| paint_to_kiwi(p, schema, rvar, s2w))
            .collect()
    };
    let row_i = |rs: &mut Vec<Row>, gs| match rs.iter().position(|r| r.0 == gs) {
        Some(i) => i,
        None => {
            rs.push((gs, BTreeMap::new(), vec![]));
            rs.len() - 1
        }
    };
    // Text and list of a row, which share one field.
    let mut texts: BTreeMap<usize, StatedText<'_>> = BTreeMap::new();
    for ov in &node.instance_overrides {
        if let Some((pfx, key)) = split_prop(&ov.target_path) {
            let ncid = with_map(|m| m.nested(pfx).cloned());
            let dg = ref_g(ncid.as_ref(), Some(cid), key, alloc);
            let on_same = || {
                let all = node.instance_overrides.iter();
                all.filter(|other| other.target_path == ov.target_path)
            };
            if let OV::Layer(layer) = &ov.value {
                if only_list(layer).is_none() {
                    let why = "of the layer fields, a component property has only `list`";
                    return Err(layer_export_error(&ov.target_path, why));
                }
                if !on_same().any(|other| states_text(&other.value)) {
                    let why = "the list of a component property needs its text";
                    return Err(layer_export_error(&ov.target_path, why));
                }
                continue;
            }
            let stated = on_same().rev().find_map(|other| match &other.value {
                OV::Layer(layer) => only_list(layer).map(<[LineList]>::to_vec),
                _ => None,
            });
            let list = stated.or_else(|| with_map(|m| Some(m.prop_list(dg).to_vec())));
            let list = list.unwrap_or_default();
            let Some(a) = prop_assign_kiwi(dg, &ov.value, &list, ids, schema) else {
                continue;
            };
            if pfx.is_empty() {
                top.push(a);
            } else {
                let gs = path_gs(pfx);
                if !gs.is_empty() {
                    let i = row_i(&mut rows, gs);
                    rows[i].2.push(a);
                }
            }
            continue;
        }
        let gs = path_gs(&ov.target_path);
        if let OV::Layer(layer) = &ov.value {
            let segments = ov.target_path.split('/').filter(|s| !s.is_empty());
            if gs.len() != segments.count() {
                let why = "a layer on its path has no wire GUID";
                return Err(layer_export_error(&ov.target_path, why));
            }
            if gs.is_empty() || gs == [comp_g] {
                let why = "it targets the instance itself, whose own fields carry this";
                return Err(layer_export_error(&ov.target_path, why));
            }
            let fields = layer_to_row_fields(layer, &ov.target_path, schema)?;
            let i = row_i(&mut rows, gs);
            rows[i].1.extend(fields);
            let text_box = layer.text_box.as_ref();
            if let Some(list) = text_box.and_then(|text_box| text_box.list.as_deref()) {
                texts.entry(i).or_insert((&ov.target_path, None, None)).2 = Some(list);
            }
            continue;
        }
        if gs.is_empty() {
            continue;
        }
        let kv: Option<(&str, K)> = match &ov.value {
            OV::Text(s) => {
                let i = row_i(&mut rows, gs);
                texts.entry(i).or_insert((&ov.target_path, None, None)).1 = Some(s);
                continue;
            }
            OV::Visible(v) => Some(("visible", K::Bool(*v))),
            OV::Fills(ps) => Some(("fillPaints", K::Array(enc(ps)?))),
            OV::StrokePaints(ps) => Some(("strokePaints", K::Array(enc(ps)?))),
            OV::ComponentSwap(t) => res_id(&t.0, ids).map(|g| ("overriddenSymbolID", g2k(g))),
            OV::Opacity(op) if op.is_finite() => Some(("opacity", K::Float(*op))),
            OV::Size {
                width: w,
                height: h,
            } if w.is_finite() && h.is_finite() => Some(("size", vector_to_kiwi(*w, *h))),
            OV::Opacity(_) | OV::Size { .. } => None,
            OV::Icon(_) | OV::ImageAsset(_) | OV::Property(_) | OV::Layer(_) => None,
        };
        if let Some((k, v)) = kv {
            let i = row_i(&mut rows, gs);
            rows[i].1.insert(k.into(), v);
        }
    }
    for (i, (path, text, list)) in texts {
        let value = text_to_row(text, list, path)?;
        rows[i].1.insert("textData".into(), value);
    }
    if !top.is_empty() {
        nc.insert("componentPropAssignments".into(), K::Array(top));
    }
    let mut ovs = Vec::new();
    for (gs, mut e, nested) in rows {
        if !nested.is_empty() {
            e.insert("componentPropAssignments".into(), K::Array(nested));
        }
        if !e.is_empty() {
            let guids = K::Array(gs.into_iter().map(g2k).collect());
            e.insert("guidPath".into(), kobj!("guids" => guids));
            ovs.push(K::Object(e));
        }
    }
    if !ovs.is_empty() {
        sd.insert("symbolOverrides".into(), K::Array(ovs));
    }
    nc.insert("symbolData".into(), K::Object(sd));
    Ok(())
}

fn canonical_def_guid(g: WireGuid, def_to_canonical: &BTreeMap<String, String>) -> WireGuid {
    def_to_canonical
        .get(&g.to_string())
        .and_then(|s| parse_wire_guid_str(s))
        .unwrap_or(g)
}

fn entry_canon_def_id(entry: &K, def_to_canonical: &BTreeMap<String, String>) -> Option<WireGuid> {
    let g = entry.field("defID").and_then(vguid)?;
    Some(canonical_def_guid(g, def_to_canonical))
}

fn extract_modeled_assign_value(entry: &K) -> Option<ModeledAssignValue> {
    let txt = |v: &K, k: &str| {
        v.field(k)?
            .field("characters")?
            .as_str()
            .map(|s| ModeledAssignValue::Text(s.to_owned()))
    };
    let bl = |v: &K| {
        v.field("boolValue")
            .and_then(K::as_bool)
            .map(ModeledAssignValue::Bool)
    };
    let from_value = entry.field("value").and_then(|v| {
        let g = || {
            v.field("guidValue")
                .and_then(vguid)
                .map(ModeledAssignValue::Guid)
        };
        txt(v, "textValue").or_else(|| bl(v)).or_else(g)
    });
    from_value.or_else(|| {
        let vv = entry.field("varValue")?.field("value")?;
        let ts = || {
            vv.field("textValue")
                .and_then(K::as_str)
                .map(|s| ModeledAssignValue::Text(s.to_owned()))
        };
        let sg = || vguid(vv.field("symbolIdValue")?.field("guid")?).map(ModeledAssignValue::Guid);
        txt(vv, "textDataValue")
            .or_else(ts)
            .or_else(|| bl(vv))
            .or_else(sg)
    })
}

fn merge_matched_assignment(raw_entry: &K, mod_entry: &K, unchanged: bool) -> K {
    let Some(raw_obj) = raw_entry.as_object() else {
        return mod_entry.clone();
    };
    let Some(mod_obj) = mod_entry.as_object() else {
        return raw_entry.clone();
    };
    let mut out = raw_obj.clone();
    if unchanged {
        if let Some(mod_val) = mod_obj.get("value") {
            match out.get_mut("value") {
                Some(K::Object(raw_val_map)) if !raw_val_map.is_empty() => {
                    if let Some(mod_val_map) = mod_val.as_object() {
                        for (k, v) in mod_val_map {
                            raw_val_map.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
                _ => {
                    out.insert("value".to_owned(), mod_val.clone());
                }
            }
        }
        if let Some(mod_vv) = mod_obj.get("varValue")
            && !out.contains_key("varValue")
        {
            out.insert("varValue".to_owned(), mod_vv.clone());
        }
        return K::Object(out);
    }
    // Drop stale derived text when the modeled value changed while preserving unrelated fields.
    out.remove("legacyDerivedTextData");
    if let Some(def_id) = mod_obj.get("defID") {
        out.insert("defID".to_owned(), def_id.clone());
    }
    if let Some(mod_val) = mod_obj.get("value") {
        let merged_val = match (out.get("value").and_then(K::as_object), mod_val.as_object()) {
            (Some(raw_val_map), Some(mod_val_map)) => {
                let mut m = raw_val_map.clone();
                for stale in ["textValue", "boolValue", "guidValue"] {
                    m.remove(stale);
                }
                for (k, v) in mod_val_map {
                    m.insert(k.clone(), v.clone());
                }
                K::Object(m)
            }
            _ => mod_val.clone(),
        };
        out.insert("value".to_owned(), merged_val);
    }
    match mod_obj.get("varValue") {
        Some(mod_vv) => {
            out.insert("varValue".to_owned(), mod_vv.clone());
        }
        None => {
            out.remove("varValue");
        }
    }
    K::Object(out)
}

fn merge_assignment_arrays<'a>(
    modeled: Vec<K>,
    raw_entries: impl IntoIterator<Item = &'a K>,
    def_to_canonical: &BTreeMap<String, String>,
) -> Vec<K> {
    let mut mod_slots: Vec<Option<K>> = modeled.into_iter().map(Some).collect();
    let mut by_def: BTreeMap<WireGuid, VecDeque<usize>> = BTreeMap::new();
    for (idx, slot) in mod_slots.iter().enumerate() {
        if let Some(entry) = slot.as_ref()
            && let Some(cid) = entry_canon_def_id(entry, def_to_canonical)
        {
            by_def.entry(cid).or_default().push_back(idx);
        }
    }

    let raw_iter = raw_entries.into_iter();
    let mut out = Vec::with_capacity(raw_iter.size_hint().0.max(mod_slots.len()));
    for raw_entry in raw_iter {
        let Some(raw_val) = extract_modeled_assign_value(raw_entry) else {
            out.push(raw_entry.clone());
            continue;
        };
        let raw_cid = entry_canon_def_id(raw_entry, def_to_canonical);
        let matched_idx = raw_cid.and_then(|cid| by_def.get_mut(&cid)?.pop_front());
        if let Some(idx) = matched_idx
            && let Some(mod_entry) = mod_slots[idx].take()
        {
            let unchanged = extract_modeled_assign_value(&mod_entry) == Some(raw_val);
            out.push(merge_matched_assignment(raw_entry, &mod_entry, unchanged));
        }
    }
    for entry in mod_slots.into_iter().flatten() {
        out.push(entry);
    }
    out
}

fn symbol_override_guid_path_iter(ov: &K) -> impl Iterator<Item = WireGuid> {
    ov.field("guidPath")
        .and_then(|g| g.field("guids"))
        .and_then(K::as_array)
        .into_iter()
        .flatten()
        .filter_map(vguid)
}

fn is_empty_symbol_override_guid_path(ov: &K) -> bool {
    symbol_override_guid_path_iter(ov).next().is_none()
}

fn symbol_override_guid_path(ov: &K) -> Option<Vec<WireGuid>> {
    let path: Vec<WireGuid> = symbol_override_guid_path_iter(ov).collect();
    (!path.is_empty()).then_some(path)
}

fn raw_top_prop_assignments(raw: &K) -> impl Iterator<Item = &K> {
    let direct = raw
        .field("componentPropAssignments")
        .and_then(K::as_array)
        .into_iter()
        .flatten();
    let from_empty_overrides = raw
        .field("symbolData")
        .and_then(|sd| sd.field("symbolOverrides"))
        .and_then(K::as_array)
        .into_iter()
        .flatten()
        .filter(|ov| is_empty_symbol_override_guid_path(ov))
        .filter_map(|ov| ov.field("componentPropAssignments").and_then(K::as_array))
        .flatten();
    direct.chain(from_empty_overrides)
}

/// Whether the written instance `nc` has the value of `field` that the stored one had.
fn is_left_alone(field: &str, nc: &BTreeMap<String, K>, raw: &K) -> bool {
    let (written, stored) = (nc.get(field), raw.field(field));
    match field {
        // The order of the entries and what is no binding say nothing here.
        "variableConsumptionMap" | "parameterConsumptionMap" => bound(written) == bound(stored),
        // The text has no place for the style of a stroke that is not painted.
        "strokeWeight" | "strokeAlign" | "strokeCap" | "strokeJoin" | "miterLimit"
        | "dashPattern" => written == stored || !nc.contains_key("strokePaints"),
        _ => written == stored,
    }
}

/// The variables that a consumption map binds, by field.
fn bound(map: Option<&K>) -> BTreeSet<(String, WireGuid)> {
    let entries = rows_of(map, "entries").iter();
    let bound = entries.filter_map(|entry| {
        let variable = extract_alias_guid(entry.field("variableData")?)?;
        Some((entry.field("variableField")?.as_str()?.to_owned(), variable))
    });
    bound.collect()
}

/// What stays of the stored row in which an instance changes itself: every field that the document left alone, even one that repeats the component.
fn kept_root_fields(nc: &BTreeMap<String, K>, raw: &K) -> BTreeMap<String, K> {
    let symbol = raw
        .field("symbolData")
        .and_then(|data| data.field("symbolID"));
    let Some(symbol) = symbol.and_then(vguid) else {
        return BTreeMap::new();
    };
    let rows = rows_of(raw.field("symbolData"), "symbolOverrides").iter();
    let fields = rows
        .filter(|row| is_root_row(row, symbol))
        .filter_map(K::as_object)
        .flatten();
    let kept = fields.filter_map(|(field, stored)| {
        // The document has an override of its own for this one, and does not read the assignments of this row.
        if field == "fillPaints" {
            return None;
        }
        let is_modeled = field != "componentPropAssignments"
            && MODELED_NODE_CHANGE_FIELDS.contains(&field.as_str());
        let value = if !is_modeled || is_left_alone(field, nc, raw) {
            stored
        } else {
            nc.get(field)?
        };
        Some((field.clone(), value.clone()))
    });
    kept.collect()
}

fn merge_symbol_overrides(
    nc: &mut BTreeMap<String, K>,
    raw_ref: Option<&K>,
    proj_ctx: &NodeProjectionCtx<'_>,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let raw_ovs = raw_ref
        .and_then(|raw| {
            raw.field("symbolData")?
                .field("symbolOverrides")?
                .as_array()
        })
        .unwrap_or(&[]);
    let mut kept_root = raw_ref.map_or_else(BTreeMap::new, |raw| kept_root_fields(nc, raw));
    let Some(K::Object(sd_map)) = nc.get_mut("symbolData") else {
        return Ok(());
    };
    let symbol = sd_map.get("symbolID").and_then(vguid);
    let prev_bytes = sd_map
        .get("symbolOverrides")
        .map_or(0, estimate_kiwi_value_bytes);
    let existing_ovs = match sd_map.remove("symbolOverrides") {
        Some(K::Array(items)) => items,
        _ => Vec::new(),
    };

    let mut mod_slots: Vec<Option<K>> = existing_ovs.into_iter().map(Some).collect();
    let mut by_path: BTreeMap<Vec<WireGuid>, VecDeque<usize>> = BTreeMap::new();
    for (idx, slot) in mod_slots.iter().enumerate() {
        if let Some(ov) = slot.as_ref()
            && let Some(gp) = symbol_override_guid_path(ov)
        {
            by_path.entry(gp).or_default().push_back(idx);
        }
    }

    let (paths, def_to_canonical) = (proj_ctx.override_paths, proj_ctx.prop_def_to_canonical);
    let scope = raw_ref
        .filter(|_| !raw_ovs.is_empty())
        .map(|raw| paths.instance_scope(raw, proj_ctx.guid_to_node_id));
    let mut merged_ovs = Vec::with_capacity(raw_ovs.len().max(mod_slots.len()));
    for raw_ov in raw_ovs {
        // Empty-guidPath assignments are flattened on import and reconciled at top level.
        let Some(raw_gp) = symbol_override_guid_path(raw_ov) else {
            continue;
        };
        let raw_assigns = raw_ov
            .field("componentPropAssignments")
            .and_then(K::as_array);
        // Raw segments may be override keys, while modeled rows name nodes by GUID.
        let node_gp = scope.as_ref().map_or_else(Vec::new, |scope| {
            paths.resolve_guids(scope, &raw_gp, proj_ctx.guid_to_node_id)
        });
        let matched_idx = by_path.get_mut(&node_gp).and_then(VecDeque::pop_front);

        if let Some(idx) = matched_idx
            && let Some(mut mod_ov) = mod_slots[idx].take()
        {
            if let K::Object(ref mut mod_map) = mod_ov {
                if let Some(raw_a) = raw_assigns {
                    let mod_a = match mod_map.remove("componentPropAssignments") {
                        Some(K::Array(items)) => items,
                        _ => Vec::new(),
                    };
                    let merged_a = merge_assignment_arrays(mod_a, raw_a, def_to_canonical);
                    if !merged_a.is_empty() {
                        mod_map.insert("componentPropAssignments".to_owned(), K::Array(merged_a));
                    }
                }
                if let Some(raw_path) = raw_ov.field("guidPath") {
                    mod_map.insert("guidPath".to_owned(), raw_path.clone());
                }
                if symbol.is_some_and(|symbol| is_root_row(raw_ov, symbol)) {
                    mod_map.append(&mut kept_root);
                }
            }
            merged_ovs.push(mod_ov);
            continue;
        }

        if symbol.is_some_and(|symbol| is_root_row(raw_ov, symbol)) {
            if kept_root.len() > 1 {
                merged_ovs.push(K::Object(std::mem::take(&mut kept_root)));
            }
            continue;
        }
        if let Some(raw_a) = raw_assigns {
            let preserved_a = merge_assignment_arrays(Vec::new(), raw_a, def_to_canonical);
            if !preserved_a.is_empty()
                && let Some(gp_val) = raw_ov.field("guidPath")
            {
                let entry = kobj!(
                    "guidPath" => gp_val.clone(),
                    "componentPropAssignments" => K::Array(preserved_a),
                );
                merged_ovs.push(entry);
            }
        }
    }
    for mut ov in mod_slots.into_iter().flatten() {
        if let Some(gp) = symbol_override_guid_path(&ov)
            && !(gp.len() == 1 && symbol == Some(gp[0]))
            && let K::Object(ref mut map) = ov
        {
            let guids = paths.wire_path(&gp).into_iter().map(g2k).collect();
            let path = kobj!("guids" => K::Array(guids));
            map.insert("guidPath".to_owned(), path);
        }
        merged_ovs.push(ov);
    }

    if !merged_ovs.is_empty() {
        let arr_val = K::Array(merged_ovs);
        let new_bytes = estimate_kiwi_value_bytes(&arr_val);
        if new_bytes > prev_bytes {
            reserve_additional(budget, nc_res, new_bytes - prev_bytes)?;
        }
        sd_map.insert("symbolOverrides".to_owned(), arr_val);
    }
    Ok(())
}

pub(super) fn merge_raw_component_prop_assignments(
    nc: &mut BTreeMap<String, K>,
    raw_ref: Option<&K>,
    proj_ctx: &NodeProjectionCtx<'_>,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let mut raw_assigns = raw_ref
        .into_iter()
        .flat_map(raw_top_prop_assignments)
        .peekable();
    if raw_assigns.peek().is_some() {
        let prev_bytes = nc
            .get("componentPropAssignments")
            .map_or(0, estimate_kiwi_value_bytes);
        let mod_assigns = match nc.remove("componentPropAssignments") {
            Some(K::Array(items)) => items,
            _ => Vec::new(),
        };
        let merged =
            merge_assignment_arrays(mod_assigns, raw_assigns, proj_ctx.prop_def_to_canonical);
        if !merged.is_empty() {
            let arr_val = K::Array(merged);
            let new_bytes = estimate_kiwi_value_bytes(&arr_val);
            if new_bytes > prev_bytes {
                reserve_additional(budget, nc_res, new_bytes - prev_bytes)?;
            }
            nc.insert("componentPropAssignments".to_owned(), arr_val);
        }
    }
    merge_raw_prop_defs(nc, raw_ref, budget, nc_res)?;
    merge_symbol_overrides(nc, raw_ref, proj_ctx, budget, nc_res)
}

/// Keeps each stored definition that the document did not change, as the text says less of it, and those without a name.
fn merge_raw_prop_defs(
    nc: &mut BTreeMap<String, K>,
    raw_ref: Option<&K>,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    let raw_defs = rows_of(raw_ref, "componentPropDefs");
    if raw_defs.is_empty() {
        return Ok(());
    }
    let mut defs = match nc.remove("componentPropDefs") {
        Some(K::Array(defs)) => defs,
        _ => Vec::new(),
    };
    let read = |def: &K| {
        component_prop_defs_from_nc(&kobj!("componentPropDefs" => K::Array(vec![def.clone()])))
    };
    for raw in raw_defs {
        let id = raw.field("id").and_then(vguid);
        let is_nameless = raw
            .field("name")
            .and_then(K::as_str)
            .is_none_or(str::is_empty);
        let at = defs
            .iter()
            .position(|def| def.field("id").and_then(vguid) == id);
        match at {
            Some(at) if read(&defs[at]) != read(raw) => continue,
            None if !is_nameless => continue,
            _ => reserve_additional(budget, nc_res, estimate_kiwi_value_bytes(raw))?,
        }
        match at {
            Some(at) => defs[at] = raw.clone(),
            None => defs.push(raw.clone()),
        }
    }
    if !defs.is_empty() {
        nc.insert("componentPropDefs".to_owned(), K::Array(defs));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::super::absent_refs::AbsentRefs;
    use super::super::component_props::import_native_instance_overrides;
    use super::super::import_pass::ImportPurpose;
    use super::super::override_paths::OverridePathIndex;
    use super::*;
    use crate::ir::{ImportDiagnostics, InstanceOverride, LayerOverride};
    use crate::kiwi::schema_table::{
        decode_message_exact, encode_message_strict, try_default_fig_schema,
    };

    const CARD: WireGuid = guid(1, 10);
    const CARD_KEY: WireGuid = guid(9, 1);
    const LABEL: WireGuid = guid(1, 20);
    const LABEL_KEY: WireGuid = guid(9, 5);

    const fn guid(session_id: u32, local_id: u32) -> WireGuid {
        WireGuid {
            session_id,
            local_id,
        }
    }

    #[derive(Default)]
    struct NoMaps {
        names: BTreeMap<WireGuid, String>,
        modes: BTreeMap<(WireGuid, WireGuid), String>,
        strings: BTreeMap<String, String>,
        grids: BTreeMap<WireGuid, BTreeMap<WireGuid, u32>>,
    }

    /// Runs `test` on a component `card` with one child `label`, both carrying override keys.
    fn with_card(test: impl FnOnce(&NodeProjectionCtx<'_>, &RequestMemoryBudget)) {
        let budget = RequestMemoryBudget::default();
        let mut index = OverridePathIndex::default();
        for (node, key, kind, parent) in [
            (CARD, CARD_KEY, "SYMBOL", None),
            (LABEL, LABEL_KEY, "TEXT", Some(CARD)),
        ] {
            let nc = kobj!("type" => K::enum_named(kind), "overrideKey" => g2k(key));
            index.record_node(&nc, node, parent, &budget).unwrap();
        }
        let ids = BTreeMap::from([(CARD, "card".into()), (LABEL, "label".into())]);
        let no = NoMaps::default();
        let absent_refs = AbsentRefs::inactive();
        let style_paints = BTreeMap::new();
        let diagnostics = RefCell::new(ImportDiagnostics::default());
        let ctx = NodeProjectionCtx {
            schema: try_default_fig_schema().unwrap(),
            guid_to_node_id: &ids,
            col_guid_to_name: &no.names,
            mode_guid_to_id: &no.modes,
            var_guid_to_token: &no.names,
            style_guid_to_name: &no.names,
            wire_to_sha256: &no.strings,
            grid_parent_row_index: &no.grids,
            grid_parent_col_index: &no.grids,
            prop_def_to_canonical: &no.strings,
            max_prop_entries: 100,
            max_nesting_depth: 8,
            cumulative_prop_entries: Cell::new(0),
            override_paths: &index,
            absent_refs: &absent_refs,
            purpose: ImportPurpose::Editable,
            style_paints: &style_paints,
            diagnostics: &diagnostics,
        };
        test(&ctx, &budget);
    }

    fn path(guids: &[WireGuid]) -> K {
        kobj!("guids" => K::Array(guids.iter().copied().map(g2k).collect()))
    }

    fn instance(rows: Vec<K>) -> BTreeMap<String, K> {
        let symbol = kobj!("symbolID" => g2k(CARD), "symbolOverrides" => K::Array(rows));
        kmap!("guid" => g2k(guid(1, 30)), "symbolData" => symbol)
    }

    fn rows_of(nc: &BTreeMap<String, K>) -> &[K] {
        let rows = nc["symbolData"].field("symbolOverrides").unwrap();
        rows.as_array().unwrap()
    }

    fn import(
        nc: &K,
        ctx: &NodeProjectionCtx<'_>,
        b: &RequestMemoryBudget,
    ) -> Vec<InstanceOverride> {
        let mut res = b.try_reserve(0).unwrap();
        import_native_instance_overrides(nc, NodeKind::Instance, ctx, b, &mut res).unwrap()
    }

    fn export(value: OV, target_path: &str) -> DesignResult<BTreeMap<String, K>> {
        let target_path = target_path.into();
        let node = NodeRecord {
            kind: NodeKind::Instance,
            component_id: Some("card".into()),
            instance_overrides: vec![InstanceOverride { target_path, value }],
            ..NodeRecord::default()
        };
        let ids = BTreeMap::from([("card".into(), CARD), ("label".into(), LABEL)]);
        let mut nc = BTreeMap::new();
        export_component_props_and_overrides(
            &mut nc,
            &node,
            &"inst".into(),
            &ids,
            try_default_fig_schema()?,
            &|_| None,
            &WireImages::default(),
            &mut GuidAllocator::new(),
        )?;
        Ok(nc)
    }

    #[test]
    fn only_an_empty_root_fill_list_is_imported_as_a_clear() {
        with_card(|ctx, b| {
            let clear = |gs: &[WireGuid]| kobj!("guidPath" => path(gs), "fillPaints" => K::Array(vec![]), "opacity" => K::Float(0.1));
            let want = vec![InstanceOverride {
                target_path: "card".into(),
                value: OV::Fills(vec![]),
            }];
            for root in [CARD, CARD_KEY] {
                let nc = K::Object(instance(vec![clear(&[root])]));
                assert_eq!(import(&nc, ctx, b), want);
            }

            let mut filled = instance(vec![clear(&[CARD])]);
            filled.insert("fillPaints".into(), K::Array(vec![kobj!()]));
            assert_eq!(import(&K::Object(filled), ctx, b), vec![]);
            let unstated = kobj!("guidPath" => path(&[CARD]), "opacity" => K::Float(0.1));
            let nc = K::Object(instance(vec![unstated]));
            assert_eq!(import(&nc, ctx, b), vec![]);
        });
    }

    #[test]
    fn root_fill_clear_survives_export_merge_and_the_wire() {
        with_card(|ctx, b| {
            let mut res = b.try_reserve(0).unwrap();
            let row = kobj!("guidPath" => path(&[CARD]), "fillPaints" => K::Array(vec![]));
            let raw = K::Object(instance(vec![row.clone()]));
            for raw_ref in [None, Some(&raw)] {
                let mut nc = export(OV::Fills(vec![]), "card").unwrap();
                merge_raw_component_prop_assignments(&mut nc, raw_ref, ctx, b, &mut res).unwrap();
                assert_eq!(rows_of(&nc), std::slice::from_ref(&row));
                let bytes =
                    encode_message_strict(ctx.schema, "NodeChange", &K::Object(nc)).unwrap();
                let back = decode_message_exact(ctx.schema, "NodeChange", &bytes).unwrap();
                assert_eq!(import(&back, ctx, b)[0].value, OV::Fills(vec![]));
            }
        });
    }

    #[test]
    fn layer_row_is_written_and_unwritable_targets_fail() {
        let layer = || {
            OV::Layer(Box::new(LayerOverride {
                stroke_weight: Some(3.0),
                ..LayerOverride::default()
            }))
        };
        let nc = export(layer(), "label").unwrap();
        let row = kobj!("guidPath" => path(&[LABEL]), "strokeWeight" => K::Float(3.0));
        assert_eq!(rows_of(&nc), [row]);
        for target in ["", "card", "missing", "label/missing", "@prop:Label"] {
            assert!(export(layer(), target).is_err(), "{target}");
        }
    }

    #[test]
    fn keyed_raw_rows_match_modeled_rows_once() {
        with_card(|ctx, b| {
            let mut res = b.try_reserve(0).unwrap();
            let row = |g, opacity| kobj!("guidPath" => path(&[g]), "opacity" => K::Float(opacity));
            let raw = K::Object(instance(vec![row(LABEL_KEY, 0.5)]));
            let bare = kobj!("symbolData" => kobj!("symbolID" => g2k(CARD)));
            for raw_ref in [Some(&raw), Some(&bare), None] {
                let mut nc = instance(vec![row(LABEL, 0.25), row(CARD, 0.75)]);
                merge_raw_component_prop_assignments(&mut nc, raw_ref, ctx, b, &mut res).unwrap();
                assert_eq!(rows_of(&nc), [row(LABEL_KEY, 0.25), row(CARD, 0.75)]);
            }
        });
    }
}
