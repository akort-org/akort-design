use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ComponentPropDef, ComponentPropType as PT, InstanceOverride, NodeId,
    NodeKind, OverrideValue as OV, Paint, PaintKind as PK, PropertyValue as PV, WireGuid,
};
use crate::kiwi::schema_table::KiwiValue as K;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{GuidAllocator, push_budgeted_vec};
pub(super) use super::component_props_merge::export_component_props_and_overrides;
use super::node_import::NodeProjectionCtx;
use super::paints::paint_from_kiwi;
use super::utf::{guid_from_kiwi, is_unset_guid, vector_from_kiwi};

mod layer;
mod visual;

use layer::{LayerTarget, collect_layer_targets, layer_from_row};
pub(super) use layer::{layer_export_error, layer_to_row_fields};
use visual::{merge_visual, visual_from_row};

const STR_ENTRY: usize = std::mem::size_of::<String>() * 2 + 48;
const OWNER_ENTRY: usize = std::mem::size_of::<((WireGuid, String), WireGuid)>() + 48;
const DEF_ID_ENTRY: usize =
    std::mem::size_of::<((NodeId, String), (WireGuid, Option<WireGuid>))>() + 48;
const OWNER_LOOKUP_ENTRY: usize = std::mem::size_of::<((NodeId, String), WireGuid)>() + 48;
const NODE_PAIR_ENTRY: usize = std::mem::size_of::<(NodeId, NodeId)>() + 48;
const GLOBAL_REF_ENTRY: usize = std::mem::size_of::<(String, WireGuid)>() + 48;
const PROP_FIELDS: [&str; 5] = [
    "VISIBLE",
    "TEXT_DATA",
    "OVERRIDDEN_SYMBOL_ID",
    "INHERIT_FILL_STYLE_ID",
    "SLOT_CONTENT_ID",
];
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
    let (a, b) = s.split_once(':')?;
    if a.is_empty() || b.is_empty() || !a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let g = WireGuid::new(a.parse().ok()?, b.parse().ok()?);
    (!is_unset_guid(g)).then_some(g)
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
        out.def_to_canonical.insert(dk, ck);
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

/// The node field that a `componentPropRefs` entry drives.
fn prop_ref_field(e: &K) -> Option<&str> {
    let idx = e.field("nodeField").and_then(K::as_u32);
    let nf = idx.and_then(|n| PROP_FIELDS.get(n as usize).copied());
    let cf = e.field("componentPropNodeField").and_then(K::as_str);
    cf.filter(|s| !s.is_empty()).or(nf)
}

/// The raw definition GUID of the property that swaps the instance `nc`; the last entry wins, as in the import.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the instance swap lane is its first caller")
)]
pub(super) fn swap_prop_ref(nc: &K) -> Option<WireGuid> {
    let entries = arr(nc, "componentPropRefs")?.iter().rev();
    entries
        .filter(|e| live(e) && prop_ref_field(e) == Some("OVERRIDDEN_SYMBOL_ID"))
        .find_map(|e| e.field("defID").and_then(vguid))
}

pub(super) fn import_component_prop_refs(
    nc: &K,
    ctx: &NodeProjectionCtx<'_>,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for e in arr(nc, "componentPropRefs")
        .unwrap_or(&[])
        .iter()
        .filter(|e| live(e))
    {
        charge(ctx)?;
        if let (Some(f), Some(g)) = (prop_ref_field(e), e.field("defID").and_then(vguid)) {
            let c = canon(g, ctx);
            reserve_additional(b, res, STR_ENTRY + f.len() + c.len())?;
            out.insert(f.into(), c);
        }
    }
    Ok(out)
}

enum AssignValue {
    Plain(OV),
    Swap(WireGuid),
}

fn parse_assign(
    e: &K,
    instance: Option<WireGuid>,
    ctx: &NodeProjectionCtx<'_>,
) -> DesignResult<Option<(String, OV)>> {
    let Some(def) = e.field("defID").and_then(vguid) else {
        return Ok(None);
    };
    let plain_text = |s: &str| AssignValue::Plain(OV::Text(s.into()));
    let txt = |v: &K, k| Some(plain_text(v.field(k)?.field("characters")?.as_str()?));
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
        let ts = || Some(plain_text(vv.field("textValue")?.as_str()?));
        let sg = || vguid(vv.field("symbolIdValue")?.field("guid")?).map(AssignValue::Swap);
        txt(vv, "textDataValue")
            .or_else(ts)
            .or_else(|| bl(vv))
            .or_else(sg)
    });
    let value = match val {
        Some(AssignValue::Plain(value)) => Some(value),
        Some(AssignValue::Swap(target)) => ctx
            .absent_refs
            .swap_target(target, instance, ctx.guid_to_node_id)?
            .map(OV::ComponentSwap),
        None => None,
    };
    Ok(value.map(|value| (canon(def, ctx), value)))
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
    fn assigns(&mut self, a: &[K], pfx: &str) -> DesignResult<()> {
        for e in a {
            match parse_assign(e, self.instance, self.ctx)? {
                Some((c, v)) if pfx.is_empty() => self.push(&format!("@prop:{c}"), v)?,
                Some((c, v)) => self.push(&format!("{pfx}/@prop:{c}"), v)?,
                None => charge(self.ctx)?,
            }
        }
        Ok(())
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
    if kind == NodeKind::Instance
        && let Some(a) = arr(nc, "componentPropAssignments")
    {
        sink.assigns(a, "")?;
    }
    let sd = nc.field("symbolData");
    let sym = sd.and_then(|s| s.field("symbolID").and_then(vguid));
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
                sink.assigns(a, "")?;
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
            sink.assigns(a, &tp)?;
        }
        let td = ov.field("textData").and_then(|x| x.field("characters"));
        let t = td.and_then(K::as_str).map(|s| OV::Text(s.into()));
        let sz = ov.field("size").and_then(vector_from_kiwi);
        let sz = sz.filter(|(w, h)| w.is_finite() && h.is_finite());
        let op = ov.field("opacity").and_then(K::as_f32);
        let layer = merge_visual(
            layer_from_row(ov, own, parent),
            visual_from_row(ov, target, ctx),
        );
        let vals = [
            t,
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
}

impl ComponentPropIdMap {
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
                            if let std::collections::btree_map::Entry::Vacant(slot) =
                                m.owner_lookup.entry(lk)
                            {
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
mod swap_prop_ref_tests {
    use super::*;
    use crate::kiwi::convert::utf::guid_to_kiwi;

    fn entry(def: u32, extra: &[(&str, K)]) -> K {
        let id = ("defID", guid_to_kiwi(WireGuid::new(1, def)));
        let fields = extra.iter().cloned().chain([id]);
        K::Object(fields.map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn node(entries: Vec<K>) -> K {
        let refs = ("componentPropRefs".to_owned(), K::Array(entries));
        K::Object([refs].into_iter().collect())
    }

    #[test]
    fn swap_prop_ref_reads_both_field_spellings_of_live_entries() {
        let named = |name| ("componentPropNodeField", K::enum_named(name));
        let swap = || named("OVERRIDDEN_SYMBOL_ID");
        let deleted = ("isDeleted", K::Bool(true));
        let swap_index = ("nodeField", K::Uint(2));
        let guid = |def| Some(WireGuid::new(1, def));

        let visible = entry(1, &[named("VISIBLE"), swap_index.clone()]);
        let gone = entry(2, &[swap(), deleted]);
        assert_eq!(
            swap_prop_ref(&node(vec![visible.clone(), gone.clone()])),
            None
        );
        let by_name = entry(3, &[swap()]);
        let entries = vec![visible.clone(), by_name.clone(), gone];
        assert_eq!(swap_prop_ref(&node(entries)), guid(3));
        let by_index = entry(4, &[swap_index]);
        assert_eq!(
            swap_prop_ref(&node(vec![by_name, by_index, visible])),
            guid(4)
        );
        assert_eq!(swap_prop_ref(&K::Object(Default::default())), None);
    }
}

#[cfg(test)]
mod tests;
