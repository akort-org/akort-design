use std::cell::RefCell;
use std::collections::{BTreeMap, btree_map::Entry};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ComponentPropDef, ComponentPropType as PT, InstanceOverride, LayerOverride,
    LayerVisualOverride, LineList, NodeId, NodeKind, OverrideValue as OV, Paint, PaintKind as PK,
    PropertyValue as PV, VisualField, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue as K;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{GuidAllocator, push_budgeted_vec};
pub(super) use super::component_props_merge::export_component_props_and_overrides;
use super::import_pass::ImportPurpose;
use super::node_import::NodeProjectionCtx;
use super::older_text::RelatedProps;
use super::paints::paint_from_kiwi;
use super::stroke_looks;
use super::text::lists::list_from_wire;
use super::text::{stated_style_overrides, stated_text_runs};
use super::utf::{guid_from_kiwi, is_unset_guid, vector_from_kiwi};

mod layer;
mod presets_and_guides;
mod prop_names;
mod prop_refs;
mod visual;

use layer::{LayerTarget, collect_layer_targets, layer_from_row, with_list};
pub(super) use layer::{layer_export_error, layer_to_row_fields, text_to_row};
use presets_and_guides::with_exports_and_guides;
use prop_names::PropNames;
pub(super) use prop_names::with_def_ids;
use prop_refs::TEXT_FIELD;
pub(super) use prop_refs::{import_component_prop_refs, swap_prop_ref, text_prop_ref};
use visual::{merge_visual, visual_from_row};

const STR_ENTRY: usize = std::mem::size_of::<String>() * 2 + 48;
const OWNER_ENTRY: usize = std::mem::size_of::<((WireGuid, String), WireGuid)>() + 48;
const DEF_ID_ENTRY: usize =
    std::mem::size_of::<((NodeId, String), (WireGuid, Option<WireGuid>))>() + 48;
const OWNER_LOOKUP_ENTRY: usize = std::mem::size_of::<((NodeId, String), WireGuid)>() + 48;
const NODE_PAIR_ENTRY: usize = std::mem::size_of::<(NodeId, NodeId)>() + 48;
const GLOBAL_REF_ENTRY: usize = std::mem::size_of::<(String, WireGuid)>() + 48;
pub(super) const SIBLING_VARIANT_PROP: &str = "SiblingVariantPropertyIgnored";
const SIBLING_VARIANT_PROP_MESSAGE: &str = "an instance assigns a property of another variant than the one it uses; the value has no effect";
const RUNS_IGNORED: &str = "InstanceTextRunStylesIgnored";
const RUNS_IGNORED_MESSAGE: &str = "an instance gives a text character styles that an editable import does not model; the original data is kept for export, but previews show the component's styles";
const SLOT_IGNORED: &str = "SlotContentIgnored";
const SLOT_IGNORED_MESSAGE: &str = "an instance fills a slot with content that an editable import does not model; the original data is kept for export, but previews show the component's own content";
const SLOT_MISSING: &str = "SlotContentMissing";
const SLOT_MISSING_MESSAGE: &str = "an instance fills a slot with content that was not found in the file; the slot shows the component's own content";
type GMap = BTreeMap<NodeId, WireGuid>;
type OMap = BTreeMap<(WireGuid, String), WireGuid>;

thread_local! {
    static ACTIVE_PROP_ID_MAP: RefCell<Option<ComponentPropIdMap>> = const { RefCell::new(None) };
}

pub(super) fn vguid(v: &K) -> Option<WireGuid> {
    guid_from_kiwi(v).filter(|g| !is_unset_guid(*g))
}
fn arr<'a>(v: &'a K, k: &str) -> Option<&'a [K]> {
    v.field(k).and_then(K::as_array)
}
fn live(v: &K) -> bool {
    v.field("isDeleted") != Some(&K::Bool(true))
}
fn lim(limit: &'static str, actual: usize, max: usize) -> DesignError {
    let (actual, max) = (actual as u64, max as u64);
    DesignError::LimitExceeded { limit, actual, max }
}

pub(super) fn parse_wire_guid_str(s: &str) -> Option<WireGuid> {
    WireGuid::parse(s)
}
pub(super) fn emb_guid(s: &str) -> Option<WireGuid> {
    parse_wire_guid_str(s).or_else(|| s.rsplit_once('#').and_then(|(_, x)| parse_wire_guid_str(x)))
}
fn base_name(s: &str) -> &str {
    match s.rsplit_once('#') {
        Some((p, x)) if parse_wire_guid_str(x).is_some() => p,
        _ => s,
    }
}
pub(super) fn split_prop(path: &str) -> Option<(&str, &str)> {
    let pair = path.strip_prefix("@prop:").map(|k| ("", k));
    let (p, k) = pair.or_else(|| path.rsplit_once("/@prop:"))?;
    (!k.is_empty()).then_some((p, k))
}

#[derive(Debug, Default)]
pub(super) struct PreservedPropDefs {
    pub(super) def_to_canonical: BTreeMap<String, String>,
    pub(super) owner_name_to_guid: OMap,
    pub(super) owner_name_to_parent_guid: OMap,
    /// Filled for texts without a level only.
    pub(super) related: RelatedProps,
}

pub(super) fn collect_prop_def_canonical_map(
    nc: &K,
    owner: WireGuid,
    out: &mut PreservedPropDefs,
    seen: &mut usize,
    max: usize,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    for d in arr(nc, "componentPropDefs")
        .unwrap_or(&[])
        .iter()
        .filter(|d| live(d))
    {
        *seen = seen.saturating_add(1);
        if *seen > max {
            return Err(lim("MAX_COMPONENT_PROP_ENTRIES", *seen, max));
        }
        let Some(did) = d.field("id").and_then(vguid) else {
            continue;
        };
        let pid = d.field("parentPropDefId").and_then(vguid);
        let (dk, ck) = (did.to_string(), pid.unwrap_or(did).to_string());
        reserve_additional(b, res, STR_ENTRY + dk.len() + ck.len())?;
        // Copies share ids: the choice must not follow the order in which a caller visits the owners.
        match out.def_to_canonical.entry(dk) {
            Entry::Vacant(slot) => {
                slot.insert(ck);
            }
            Entry::Occupied(mut slot) => {
                let is_alone = slot.get() == slot.key();
                if pid.is_some() && (is_alone || ck < *slot.get()) {
                    slot.insert(ck);
                }
            }
        }
        let nm = d.field("name").and_then(K::as_str).unwrap_or("");
        if !nm.is_empty() {
            let eb = OWNER_ENTRY + nm.len();
            reserve_additional(b, res, eb)?;
            out.owner_name_to_guid.insert((owner, nm.into()), did);
            if let Some(pg) = pid {
                reserve_additional(b, res, eb)?;
                out.owner_name_to_parent_guid.insert((owner, nm.into()), pg);
            }
        }
    }
    Ok(())
}

/// Relates each property that `nc` defines to the one of the set that it stands for.
pub(super) fn relate_props(
    nc: &K,
    related: &mut RelatedProps,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let defs = arr(nc, "componentPropDefs").unwrap_or(&[]).iter();
    for d in defs.filter(|d| live(d)) {
        let id = |field| d.field(field).and_then(vguid).map(|id| id.to_string());
        if let Some((own, parent)) = id("id").zip(id("parentPropDefId")) {
            reserve_additional(b, res, STR_ENTRY + own.len() + parent.len())?;
            related.relate(&own, &parent);
        }
    }
    Ok(())
}

pub(super) fn resolve_prop_def_canonical_chains(map: &mut BTreeMap<String, String>) {
    for key in map.keys().cloned().collect::<Vec<_>>() {
        if let Some(mut cur) = map.get(&key).cloned() {
            let mut seen = vec![key.clone()];
            for _ in 0..16 {
                let Some(next) = map.get(&cur) else { break };
                if next == &cur || seen.iter().any(|v| v == next) {
                    break;
                }
                seen.push(cur);
                cur = next.clone();
            }
            map.insert(key, cur);
        }
    }
}

fn mk_prop_def(name: &str, prop_type: PT, default_value: PV) -> ComponentPropDef {
    let (name, variant_options) = (name.into(), vec![]);
    ComponentPropDef {
        name,
        prop_type,
        default_value,
        variant_options,
    }
}

pub(super) fn component_prop_defs_from_nc(nc: &K) -> BTreeMap<String, ComponentPropDef> {
    fn f<'a>(o: Option<&'a K>, k: &str) -> Option<&'a K> {
        o.and_then(|x| x.field(k))
    }
    let mut out = BTreeMap::new();
    fn ch(o: Option<&K>) -> Option<&str> {
        f(o, "characters").and_then(K::as_str)
    }
    for d in arr(nc, "componentPropDefs")
        .unwrap_or(&[])
        .iter()
        .filter(|d| live(d))
    {
        let name = d.field("name").and_then(K::as_str).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let prop_type = match d.field("type").and_then(K::as_str) {
            Some("TEXT") => PT::Text,
            Some("INSTANCE_SWAP") => PT::InstanceSwap,
            Some("VARIANT") => PT::Variant,
            _ => PT::Boolean,
        };
        let (iv, vv) = (d.field("initialValue"), f(d.field("varValue"), "value"));
        let fb = |v: PV| if iv.is_some() { v } else { PV::Null };
        let default_value = match prop_type {
            PT::Boolean => {
                let b = f(iv, "boolValue").or_else(|| f(vv, "boolValue"));
                b.and_then(K::as_bool)
                    .map_or_else(|| fb(PV::Bool(false)), PV::Bool)
            }
            PT::Text | PT::Variant => {
                let t = ch(f(iv, "textValue")).or_else(|| ch(f(vv, "textDataValue")));
                let t = t.or_else(|| f(vv, "textValue").and_then(K::as_str));
                t.map_or_else(|| fb(PV::String(String::new())), |s| PV::String(s.into()))
            }
            PT::InstanceSwap => {
                let g = f(iv, "guidValue").and_then(vguid);
                let g = g.or_else(|| f(f(vv, "symbolIdValue"), "guid").and_then(vguid));
                g.map_or(PV::Null, |x| PV::String(x.to_string()))
            }
        };
        out.insert(name.into(), mk_prop_def(name, prop_type, default_value));
    }
    out
}

fn charge(ctx: &NodeProjectionCtx<'_>) -> DesignResult<()> {
    let n = ctx.cumulative_prop_entries.get().saturating_add(1);
    ctx.cumulative_prop_entries.set(n);
    if n > ctx.max_prop_entries {
        return Err(lim("MAX_COMPONENT_PROP_ENTRIES", n, ctx.max_prop_entries));
    }
    Ok(())
}
fn gnid(g: WireGuid, ctx: &NodeProjectionCtx<'_>) -> NodeId {
    let f = || NodeId::new(g.to_string());
    ctx.guid_to_node_id.get(&g).cloned().unwrap_or_else(f)
}
fn canon(g: WireGuid, ctx: &NodeProjectionCtx<'_>) -> String {
    let s = g.to_string();
    ctx.prop_def_to_canonical.get(&s).cloned().unwrap_or(s)
}

enum AssignValue<'a> {
    Plain(OV),
    /// A `TextData` value, which states character styles too.
    Styled(&'a str, &'a K),
    Swap(WireGuid),
    Slot(WireGuid),
}

/// The raw definition GUID and the value of an assignment.
fn parse_assign(e: &K) -> Option<(WireGuid, AssignValue<'_>)> {
    fn txt<'a>(v: &'a K, k: &str) -> Option<AssignValue<'a>> {
        let td = v.field(k)?;
        Some(AssignValue::Styled(td.field("characters")?.as_str()?, td))
    }
    let def = e.field("defID").and_then(vguid)?;
    let bl = |v: &K| {
        let b = v.field("boolValue").and_then(K::as_bool)?;
        Some(AssignValue::Plain(OV::Visible(b)))
    };
    let v1 = e.field("value").and_then(|v| {
        let g = || v.field("guidValue").and_then(vguid).map(AssignValue::Swap);
        txt(v, "textValue").or_else(|| bl(v)).or_else(g)
    });
    let val = v1.or_else(|| {
        let vv = e.field("varValue")?.field("value")?;
        let ts = || {
            let text = vv.field("textValue")?.as_str()?;
            Some(AssignValue::Plain(OV::Text(text.into())))
        };
        let guid = |k: &str| vguid(vv.field(k)?.field("guid")?);
        let sg = || guid("symbolIdValue").map(AssignValue::Swap);
        let slot = || guid("slotContentIdValue").map(AssignValue::Slot);
        txt(vv, "textDataValue")
            .or_else(ts)
            .or_else(|| bl(vv))
            .or_else(sg)
            .or_else(slot)
    });
    Some((def, val?))
}

fn visual_layer(field: VisualField) -> LayerOverride {
    LayerOverride {
        visual: Some(Box::new(LayerVisualOverride::new(vec![field]))),
        ..LayerOverride::default()
    }
}

/// Bytes charged for a clone of `p` in a list, its slot included; token names of gradient stops are not counted.
pub(super) fn paint_bytes(p: &Paint) -> usize {
    let ex = match &p.kind {
        PK::Solid { token_ref, .. } => token_ref.as_ref().map_or(0, String::len),
        PK::Image { asset_hash, .. } => asset_hash.len(),
        PK::Video {
            video_hash,
            poster_hash,
        } => video_hash.len() + poster_hash.as_ref().map_or(0, String::len),
        PK::Pattern { raw } => raw.kiwi_bytes.len(),
        PK::Custom { kind, raw } => kind.len() + raw.kiwi_bytes.len(),
        PK::GradientLinear { stops, .. }
        | PK::GradientRadial { stops, .. }
        | PK::GradientAngular { stops, .. }
        | PK::GradientDiamond { stops, .. } => stops.len() * 64,
    };
    std::mem::size_of::<Paint>() + ex
}

struct OvSink<'a, 'c, 'b> {
    out: Vec<InstanceOverride>,
    instance: Option<WireGuid>,
    ctx: &'a NodeProjectionCtx<'c>,
    b: &'b RequestMemoryBudget,
    res: &'b mut MemoryReservation,
}
impl OvSink<'_, '_, '_> {
    fn push(&mut self, tp: &str, value: OV) -> DesignResult<()> {
        charge(self.ctx)?;
        let vbytes = match &value {
            OV::Text(s) | OV::Icon(s) | OV::ImageAsset(s) => s.len(),
            OV::ComponentSwap(id) => id.as_str().len(),
            OV::Fills(ps) | OV::StrokePaints(ps) => ps.iter().map(paint_bytes).sum(),
            OV::Property(pv) => pv.estimated_heap_bytes(),
            OV::Layer(layer) => layer.heap_bytes(),
            OV::Visible(_) | OV::Opacity(_) | OV::Size { .. } => 0,
        };
        reserve_additional(self.b, self.res, tp.len() + vbytes)?;
        let target_path = tp.into();
        push_budgeted_vec(
            &mut self.out,
            InstanceOverride { target_path, value },
            self.b,
            self.res,
        )
    }
    /// `symbols` are those selected for the instance at `pfx`.
    fn assigns(&mut self, a: &[K], pfx: &str, symbols: &[WireGuid]) -> DesignResult<()> {
        for e in a {
            let mut values = [None, None];
            let parsed = parse_assign(e);
            if let Some((def, value)) = &parsed {
                values = self.assigned(*def, value)?;
            }
            let Some((def, _)) = parsed.filter(|_| values.iter().any(Option::is_some)) else {
                charge(self.ctx)?;
                continue;
            };
            let key = if self.ctx.override_paths.is_sibling_variant_def(def, symbols) {
                self.note(SIBLING_VARIANT_PROP, SIBLING_VARIANT_PROP_MESSAGE);
                // No layer names the definition of a variant, so the value is kept for export but inert.
                def.to_string()
            } else {
                canon(def, self.ctx)
            };
            let target = if pfx.is_empty() {
                format!("@prop:{key}")
            } else {
                format!("{pfx}/@prop:{key}")
            };
            for value in values.into_iter().flatten() {
                self.push(&target, value)?;
            }
        }
        Ok(())
    }

    /// The overrides that give `value` to a property, in the order they apply.
    fn assigned(&self, def: WireGuid, value: &AssignValue<'_>) -> DesignResult<[Option<OV>; 2]> {
        let (refs, ids) = (self.ctx.absent_refs, self.ctx.guid_to_node_id);
        Ok(match value {
            AssignValue::Plain(value) => [Some(value.clone()), None],
            AssignValue::Styled(text, td) => {
                let list = list_from_wire(td);
                let has_list = !list.is_empty() || self.fills_a_list(def);
                let list = has_list.then_some(list);
                let layer = with_list(self.text_runs(td, has_list), list);
                let layer = layer.map(|layer| OV::Layer(Box::new(layer)));
                [Some(OV::Text((*text).into())), layer]
            }
            AssignValue::Swap(target) => {
                let id = refs.swap_target(*target, self.instance, ids)?;
                [id.map(OV::ComponentSwap), None]
            }
            AssignValue::Slot(content) => [self.slot_content(*content), None],
        })
    }

    /// Whether the text that the property `def` fills has a list, which its value then replaces.
    fn fills_a_list(&self, def: WireGuid) -> bool {
        let paths = self.ctx.override_paths;
        let canonical = parse_wire_guid_str(&canon(def, self.ctx));
        paths.fills_a_list(def) || canonical.is_some_and(|def| paths.fills_a_list(def))
    }

    /// The character styles of the `TextData` value `td`, which follow its text; `None` if all is in one style.
    fn text_runs(&self, td: &K, has_list: bool) -> Option<LayerOverride> {
        let has_runs = arr(td, "characterStyleIDs")
            .is_some_and(|ids| ids.iter().any(|id| id.as_u32().unwrap_or(0) != 0));
        let has_styles =
            has_list && arr(td, "styleOverrideTable").is_some_and(|rows| !rows.is_empty());
        if !has_runs && !has_styles {
            return None;
        }
        if self.ctx.purpose == ImportPurpose::Editable {
            if has_runs {
                self.note(RUNS_IGNORED, RUNS_IGNORED_MESSAGE);
            }
            return None;
        }
        let node = self.instance.map(|guid| gnid(guid, self.ctx));
        let mut fields = Vec::new();
        if has_runs {
            let runs = stated_text_runs(td, node.as_ref().map(NodeId::as_str), self.ctx);
            if !runs.is_empty() {
                fields.push(VisualField::TextRuns(runs.into()));
            }
        }
        if has_styles {
            let styles = stated_style_overrides(td, self.ctx);
            if !styles.is_empty() {
                fields.push(VisualField::TextStyleOverrides(styles.into()));
            }
        }
        (!fields.is_empty()).then(|| LayerOverride {
            visual: Some(Box::new(LayerVisualOverride::new(fields))),
            ..LayerOverride::default()
        })
    }

    fn slot_content(&self, content: WireGuid) -> Option<OV> {
        if self.ctx.purpose == ImportPurpose::Editable {
            self.note(SLOT_IGNORED, SLOT_IGNORED_MESSAGE);
            return None;
        }
        let Some(id) = self.ctx.guid_to_node_id.get(&content) else {
            self.note(SLOT_MISSING, SLOT_MISSING_MESSAGE);
            return None;
        };
        let layer = visual_layer(VisualField::SlotContent(id.as_str().into()));
        Some(OV::Layer(Box::new(layer)))
    }

    /// Reports something about the instance whose overrides are read.
    fn note(&self, code: &str, message: &str) {
        let node = self.instance.map(|guid| gnid(guid, self.ctx));
        let mut diagnostics = self.ctx.diagnostics.borrow_mut();
        diagnostics.record(code, message, node.as_ref().map(NodeId::as_str));
    }
}

pub(super) fn import_native_instance_overrides(
    nc: &K,
    kind: NodeKind,
    ctx: &NodeProjectionCtx<'_>,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<Vec<InstanceOverride>> {
    let mut sink = OvSink {
        out: vec![],
        instance: nc.field("guid").and_then(vguid),
        ctx,
        b,
        res,
    };
    let sd = nc.field("symbolData");
    let sym = sd.and_then(|s| s.field("symbolID").and_then(vguid));
    if kind == NodeKind::Instance
        && let Some(a) = arr(nc, "componentPropAssignments")
    {
        sink.assigns(a, "", sym.as_slice())?;
    }
    let dec = |a: &[K]| -> Vec<Paint> {
        let (sc, vt, ws) = (ctx.schema, ctx.var_guid_to_token, ctx.wire_to_sha256);
        a.iter().map(|p| paint_from_kiwi(p, sc, vt, ws)).collect()
    };
    let rows = sd.and_then(|s| arr(s, "symbolOverrides")).unwrap_or(&[]);
    if rows.is_empty() {
        return Ok(sink.out);
    }
    let (paths, gn) = (ctx.override_paths, ctx.guid_to_node_id);
    let scope = paths.instance_scope(nc, gn);
    let filled = arr(nc, "fillPaints").is_some_and(|a| !a.is_empty());
    for ov in rows {
        let rgs = ov.field("guidPath").and_then(|g| arr(g, "guids"));
        if let Some(gs) = rgs
            && gs.len() > ctx.max_nesting_depth
        {
            return Err(lim("MAX_INSTANCE_DEPTH", gs.len(), ctx.max_nesting_depth));
        }
        let gs: Vec<_> = rgs.map_or_else(Vec::new, |a| a.iter().filter_map(vguid).collect());
        let node_gs = paths.resolve_guids(&scope, &gs, gn);
        let Some(&target) = node_gs.last() else {
            if let Some(a) = arr(ov, "componentPropAssignments") {
                sink.assigns(a, "", sym.as_slice())?;
            }
            continue;
        };
        if node_gs.len() == 1 && sym == Some(target) {
            // Everything else on a root row repeats what the instance's own nodeChange carries.
            if !filled && arr(ov, "fillPaints").is_some_and(<[K]>::is_empty) {
                sink.push(gnid(target, ctx).as_str(), OV::Fills(vec![]))?;
            }
            continue;
        }
        let (look, says_more) = stroke_looks::from_kiwi(ov);
        if ctx.purpose == ImportPurpose::Editable && (look.is_some() || says_more) {
            sink.note(stroke_looks::UNREADABLE, stroke_looks::UNREADABLE_MESSAGE);
        }
        let ids = paths.resolve_path(&scope, &gs, gn);
        let (own, parent) = paths.stack_modes(target);
        let pts: Vec<_> = ids.iter().map(NodeId::as_str).collect();
        let tp = pts.join("/");
        if let Some(sg) = ov.field("overriddenSymbolID").and_then(vguid)
            && let Some(id) = ctx.absent_refs.swap_target(sg, sink.instance, gn)?
        {
            sink.push(&tp, OV::ComponentSwap(id))?;
        }
        if let Some(a) = arr(ov, "componentPropAssignments") {
            sink.assigns(a, &tp, &paths.instance_symbols(&scope, &gs, gn))?;
        }
        let td = ov.field("textData");
        let t = td.and_then(|td| td.field("characters")?.as_str());
        let t = t.map(|s| OV::Text(s.into()));
        let list = td.map(list_from_wire);
        let list = list.filter(|list| !list.is_empty() || paths.has_list(target));
        let runs = td
            .filter(|_| t.is_some())
            .and_then(|td| sink.text_runs(td, list.is_some()));
        let runs = runs.map(|runs| OV::Layer(Box::new(runs)));
        let sz = ov.field("size").and_then(vector_from_kiwi);
        let sz = sz.filter(|(w, h)| w.is_finite() && h.is_finite());
        let op = ov.field("opacity").and_then(K::as_f32);
        let mut layer = with_list(layer_from_row(ov, own, parent), list);
        if ctx.purpose == ImportPurpose::Editable {
            layer = with_exports_and_guides(layer, ov, &|code, message| sink.note(code, message));
        }
        let layer = merge_visual(layer, visual_from_row(ov, target, ctx));
        let vals = [
            t,
            runs,
            ov.field("visible").and_then(K::as_bool).map(OV::Visible),
            arr(ov, "fillPaints").map(|a| OV::Fills(dec(a))),
            arr(ov, "strokePaints").map(|a| OV::StrokePaints(dec(a))),
            sz.map(|(width, height)| OV::Size { width, height }),
            op.filter(|v| v.is_finite()).map(OV::Opacity),
            layer.map(|l| OV::Layer(Box::new(l))),
        ];
        for v in vals.into_iter().flatten() {
            sink.push(&tp, v)?;
        }
    }
    Ok(sink.out)
}

#[derive(Debug, Default)]
pub(super) struct ComponentPropIdMap {
    pub(super) def_ids: BTreeMap<(NodeId, String), (WireGuid, Option<WireGuid>)>,
    owner_lookup: BTreeMap<(NodeId, String), WireGuid>,
    node_parents: BTreeMap<NodeId, NodeId>,
    instance_components: BTreeMap<NodeId, NodeId>,
    global_ref_ids: BTreeMap<String, WireGuid>,
    layer_targets: BTreeMap<NodeId, LayerTarget>,
    /// The lists of the texts that a property fills, by its definition.
    prop_lists: BTreeMap<WireGuid, Vec<LineList>>,
    names: PropNames,
}

impl ComponentPropIdMap {
    /// The list of the text that the property `def` fills; empty if it has none.
    pub(super) fn prop_list(&self, def: WireGuid) -> &[LineList] {
        self.prop_lists.get(&def).map_or(&[], Vec::as_slice)
    }
    fn on_owner(&self, o: &NodeId, k: &str) -> Option<WireGuid> {
        let get = |x: &str| self.owner_lookup.get(&(o.clone(), x.to_owned())).copied();
        get(k).or_else(|| (base_name(k) != k).then(|| get(base_name(k))).flatten())
    }
    fn walk<'a>(&'a self, mut cur: Option<&'a NodeId>, k: &str) -> Option<WireGuid> {
        for _ in 0..64 {
            let nid = cur?;
            if let Some(g) = self.on_owner(nid, k) {
                return Some(g);
            }
            cur = self.node_parents.get(nid);
        }
        None
    }
    fn resolve(&self, a: Option<&NodeId>, b: Option<&NodeId>, k: &str) -> Option<WireGuid> {
        let g = self.walk(a, k).or_else(|| self.walk(b, k));
        let g = g.or_else(|| self.global_ref_ids.get(k).copied());
        g.or_else(|| {
            let eg = emb_guid(k)?;
            let cg = self.global_ref_ids.get(&eg.to_string()).copied();
            Some(cg.unwrap_or(eg))
        })
    }
    pub(super) fn nested(&self, pfx: &str) -> Option<&NodeId> {
        let last = pfx.rsplit('/').next().filter(|s| !s.is_empty())?;
        self.instance_components.get(&NodeId::new(last))
    }

    pub(super) fn build(
        doc: &AkDesignDocument,
        id_to_g: &GMap,
        pres: &PreservedPropDefs,
        alloc: &mut GuidAllocator,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Self, MemoryReservation)> {
        let mut m = Self::default();
        let mut res = budget.try_reserve(0)?;
        m.layer_targets = collect_layer_targets(doc, budget, &mut res)?;
        for (ds, cs) in &pres.def_to_canonical {
            if let Some(dg) = parse_wire_guid_str(ds) {
                alloc.reserve(dg);
            }
            if let Some(cg) = parse_wire_guid_str(cs) {
                alloc.reserve(cg);
                if !m.global_ref_ids.contains_key(ds) {
                    reserve_additional(budget, &mut res, GLOBAL_REF_ENTRY + ds.len())?;
                    m.global_ref_ids.insert(ds.clone(), cg);
                }
            }
        }
        let pvals = pres.owner_name_to_guid.values();
        for &g in pvals.chain(pres.owner_name_to_parent_guid.values()) {
            alloc.reserve(g);
        }
        let mut rsv = |s: &str| {
            if let Some(g) = emb_guid(s) {
                alloc.reserve(g);
            }
        };
        for (nid, n) in &doc.nodes {
            if let Some(p) = &n.parent {
                reserve_additional(budget, &mut res, NODE_PAIR_ENTRY + nid.0.len() + p.0.len())?;
                m.node_parents.insert(nid.clone(), p.clone());
            }
            if let Some(c) = &n.component_id {
                reserve_additional(budget, &mut res, NODE_PAIR_ENTRY + nid.0.len() + c.0.len())?;
                m.instance_components.insert(nid.clone(), c.clone());
            }
            for (k, d) in &n.component_props {
                rsv(k);
                rsv(&d.name);
            }
            for r in n.component_prop_refs.values() {
                rsv(r);
            }
            for (_, k) in n
                .instance_overrides
                .iter()
                .filter_map(|o| split_prop(&o.target_path))
            {
                rsv(k);
            }
        }
        let ns = &doc.nodes;
        let is_set = |p: &NodeId| ns.get(p).is_some_and(|x| x.kind == NodeKind::ComponentSet);
        // Assign non-variant owners first so ComponentSet prop GUIDs exist before variants.
        for variants in [false, true] {
            for (nid, n) in ns {
                let pset = n.parent.as_ref().filter(|p| is_set(p));
                if n.component_props.is_empty() || pset.is_some() != variants {
                    continue;
                }
                let og = id_to_g.get(nid).copied();
                let pget = |mp: &OMap, k: &str| og.and_then(|g| mp.get(&(g, k.into())).copied());
                for (pn, pd) in &n.component_props {
                    let fs =
                        pset.and_then(|s| m.on_owner(s, pn).or_else(|| m.on_owner(s, &pd.name)));
                    let pg = fs.or_else(|| pget(&pres.owner_name_to_parent_guid, pn));
                    let emb = emb_guid(pn).or_else(|| emb_guid(&pd.name));
                    let raw = pget(&pres.owner_name_to_guid, pn);
                    let cand = match pg {
                        Some(p) => raw.filter(|&g| g != p).or_else(|| emb.filter(|&g| g != p)),
                        None => emb.or(raw),
                    };
                    let key = format!("prop:{}:{pn}", nid.0);
                    let dg = cand.unwrap_or_else(|| alloc_det(alloc, &key));
                    reserve_additional(budget, &mut res, DEF_ID_ENTRY + nid.0.len() + pn.len())?;
                    m.def_ids.insert((nid.clone(), pn.clone()), (dg, pg));
                    let (c, ds) = (pg.unwrap_or(dg), dg.to_string());
                    let (b1, b2) = (base_name(pn), base_name(&pd.name));
                    for k in [pn.as_str(), b1, &pd.name, b2, &ds] {
                        if !k.is_empty() {
                            let lk = (nid.clone(), k.to_owned());
                            if let Entry::Vacant(slot) = m.owner_lookup.entry(lk) {
                                reserve_additional(
                                    budget,
                                    &mut res,
                                    OWNER_LOOKUP_ENTRY + nid.0.len() + k.len(),
                                )?;
                                slot.insert(c);
                            }
                        }
                    }
                }
            }
        }
        for (nid, n) in ns {
            for r in n.component_prop_refs.values() {
                if m.resolve(Some(nid), None, r).is_none() && !m.global_ref_ids.contains_key(r) {
                    reserve_additional(budget, &mut res, GLOBAL_REF_ENTRY + r.len())?;
                    m.global_ref_ids
                        .insert(r.clone(), alloc_det(alloc, &format!("prop-ref:{r}")));
                }
            }
            let filled = n.text.as_ref().filter(|text| text.has_list());
            if let Some(text) = filled
                && let Some(def) = n.component_prop_refs.get(TEXT_FIELD)
                && let Some(def) = m.resolve(Some(nid), None, def)
            {
                let bytes = std::mem::size_of_val(&*text.list) + GLOBAL_REF_ENTRY;
                reserve_additional(budget, &mut res, bytes)?;
                m.prop_lists.insert(def, text.list.clone());
            }
            for ov in &n.instance_overrides {
                if let Some((pfx, k)) = split_prop(&ov.target_path)
                    && m.resolve(m.nested(pfx), n.component_id.as_ref(), k)
                        .is_none()
                    && !m.global_ref_ids.contains_key(k)
                {
                    reserve_additional(budget, &mut res, GLOBAL_REF_ENTRY + k.len())?;
                    m.global_ref_ids
                        .insert(k.to_owned(), alloc_det(alloc, &format!("prop-ref:{k}")));
                }
            }
        }
        m.names = PropNames::build(doc, &m, budget, &mut res)?;
        Ok((m, res))
    }
}

pub(super) struct ScopedPropIdMapGuard {
    prev: Option<ComponentPropIdMap>,
    _reservation: MemoryReservation,
}
impl ScopedPropIdMapGuard {
    pub(super) fn install(map: ComponentPropIdMap, reservation: MemoryReservation) -> Self {
        let prev = ACTIVE_PROP_ID_MAP.with(|c| c.borrow_mut().replace(map));
        Self {
            prev,
            _reservation: reservation,
        }
    }
}
impl Drop for ScopedPropIdMapGuard {
    fn drop(&mut self) {
        let p = self.prev.take();
        ACTIVE_PROP_ID_MAP.with(|c| *c.borrow_mut() = p);
    }
}

pub(super) fn with_map<R>(f: impl FnOnce(&ComponentPropIdMap) -> Option<R>) -> Option<R> {
    ACTIVE_PROP_ID_MAP.with(|c| c.borrow().as_ref().and_then(f))
}
pub(super) fn alloc_det(a: &mut GuidAllocator, k: &str) -> WireGuid {
    a.alloc_deterministic(k, 3)
}
pub(super) fn res_id(s: &str, ids: &GMap) -> Option<WireGuid> {
    ids.get(&NodeId::new(s))
        .copied()
        .or_else(|| parse_wire_guid_str(s))
}
pub(super) fn ref_g(
    a: Option<&NodeId>,
    b: Option<&NodeId>,
    k: &str,
    al: &mut GuidAllocator,
) -> WireGuid {
    let g = with_map(|m| m.resolve(a, b, k)).or_else(|| emb_guid(k));
    g.unwrap_or_else(|| alloc_det(al, &format!("prop-ref:{k}")))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod assigned_value_tests {
    use crate::kiwi::convert::export_presets;
    use std::cell::Cell;

    use super::*;
    use crate::ir::ImportDiagnostics;
    use crate::kiwi::convert::absent_refs::AbsentRefs;
    use crate::kiwi::convert::override_paths::OverridePathIndex;
    use crate::kiwi::convert::utf::guid_to_kiwi;
    use crate::kiwi::schema_table::try_default_fig_schema;

    fn obj(fields: Vec<(&str, K)>) -> K {
        K::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn guid(local_id: u32) -> K {
        guid_to_kiwi(WireGuid::new(1, local_id))
    }

    fn import(nc: &K, purpose: ImportPurpose) -> (Vec<InstanceOverride>, ImportDiagnostics) {
        let ids = BTreeMap::from([(WireGuid::new(1, 50), NodeId::new("fill"))]);
        let diagnostics = RefCell::default();
        let ctx = NodeProjectionCtx {
            schema: try_default_fig_schema().unwrap(),
            guid_to_node_id: &ids,
            col_guid_to_name: &BTreeMap::new(),
            mode_guid_to_id: &BTreeMap::new(),
            var_guid_to_token: &BTreeMap::new(),
            style_guid_to_name: &BTreeMap::new(),
            wire_to_sha256: &BTreeMap::new(),
            grid_parent_row_index: &BTreeMap::new(),
            grid_parent_col_index: &BTreeMap::new(),
            prop_def_to_canonical: &BTreeMap::new(),
            max_prop_entries: 100,
            max_nesting_depth: 32,
            cumulative_prop_entries: Cell::new(0),
            override_paths: &OverridePathIndex::default(),
            absent_refs: &AbsentRefs::inactive(),
            purpose,
            style_paints: &BTreeMap::new(),
            diagnostics: &diagnostics,
        };
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).unwrap();
        let out = import_native_instance_overrides(nc, NodeKind::Instance, &ctx, &budget, &mut res);
        let found = diagnostics.borrow().clone();
        (out.unwrap(), found)
    }

    /// An instance that assigns a text with one large letter to 1:9 and fills the slot 1:8 with `content`.
    fn instance(content: u32) -> K {
        let row = obj(vec![("styleID", K::Uint(3)), ("fontSize", K::Float(9.0))]);
        let text = obj(vec![
            ("characters", K::String("ab".to_owned())),
            ("characterStyleIDs", K::Array(vec![K::Uint(0), K::Uint(3)])),
            ("styleOverrideTable", K::Array(vec![row])),
        ]);
        let slot = obj(vec![(
            "slotContentIdValue",
            obj(vec![("guid", guid(content))]),
        )]);
        let assignments = vec![
            obj(vec![
                ("defID", guid(9)),
                ("value", obj(vec![("textValue", text)])),
            ]),
            obj(vec![
                ("defID", guid(8)),
                ("value", obj(vec![])),
                ("varValue", obj(vec![("value", slot)])),
            ]),
        ];
        obj(vec![
            ("guid", guid(1)),
            ("componentPropAssignments", K::Array(assignments)),
        ])
    }

    fn ov(target_path: &str, value: OV) -> InstanceOverride {
        let target_path = target_path.to_owned();
        InstanceOverride { target_path, value }
    }

    #[test]
    fn a_render_only_import_keeps_run_styles_and_slot_content() {
        let (out, diagnostics) = import(&instance(50), ImportPurpose::RenderOnly);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let run = crate::ir::TextRunOverride {
            start: 1,
            end: 2,
            font_size: Some(9.0),
            ..Default::default()
        };
        let expected = [
            ov("@prop:1:9", OV::Text("ab".to_owned())),
            ov(
                "@prop:1:9",
                OV::Layer(Box::new(visual_layer(VisualField::TextRuns([run].into())))),
            ),
            ov(
                "@prop:1:8",
                OV::Layer(Box::new(visual_layer(VisualField::SlotContent(
                    "fill".into(),
                )))),
            ),
        ];
        assert_eq!(out, expected);
    }

    #[test]
    fn what_is_not_imported_is_reported() {
        let text = [ov("@prop:1:9", OV::Text("ab".to_owned()))];
        let codes = |found: &ImportDiagnostics| found.entries().keys().cloned().collect::<Vec<_>>();
        let (out, found) = import(&instance(50), ImportPurpose::Editable);
        assert_eq!(out, text);
        assert_eq!(codes(&found), [RUNS_IGNORED, SLOT_IGNORED]);
        let (out, found) = import(&instance(51), ImportPurpose::RenderOnly);
        assert_eq!(out.len(), 2);
        assert_eq!(codes(&found), [SLOT_MISSING]);
    }

    #[test]
    fn presets_for_a_layer_inside_an_instance_that_say_more_are_reported() {
        let path = obj(vec![("guids", K::Array(vec![guid(50)]))]);
        let presets = K::Array(vec![obj(vec![("imageType", K::enum_named("LATER"))])]);
        let row = obj(vec![("guidPath", path), (export_presets::FIELD, presets)]);
        let symbol = vec![
            ("symbolID", guid(2)),
            ("symbolOverrides", K::Array(vec![row])),
        ];
        let nc = obj(vec![("guid", guid(1)), ("symbolData", obj(symbol))]);
        let (_, found) = import(&nc, ImportPurpose::Editable);
        let codes: Vec<_> = found.entries().keys().cloned().collect();
        assert_eq!(codes, [export_presets::UNREADABLE]);
        assert!(import(&nc, ImportPurpose::RenderOnly).1.is_empty());
    }
}
