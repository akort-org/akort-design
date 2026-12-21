use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, ComponentPropDef, ComponentPropType as PT, InstanceOverride, NodeId,
    NodeKind, NodeRecord, OverrideValue as OV, Paint, PaintKind as PK, PropertyValue as PV,
    VariableType, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue as K};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{GuidAllocator, push_budgeted_vec};
use super::node_import::NodeProjectionCtx;
use super::paints::{paint_from_kiwi, paint_to_kiwi};
use super::utf::{
    fractional_position, guid_from_kiwi, guid_to_kiwi as g2k, is_unset_guid, vector_from_kiwi,
    vector_to_kiwi,
};

const STR_ENTRY: usize = std::mem::size_of::<String>() * 2 + 48;
const OWNER_ENTRY: usize = std::mem::size_of::<((WireGuid, String), WireGuid)>() + 48;
const PROP_FIELDS: [&str; 5] = [
    "VISIBLE",
    "TEXT_DATA",
    "OVERRIDDEN_SYMBOL_ID",
    "INHERIT_FILL_STYLE_ID",
    "SLOT_CONTENT_ID",
];
type GMap = BTreeMap<NodeId, WireGuid>;
type OMap = BTreeMap<(WireGuid, String), WireGuid>;
type Row = (Vec<WireGuid>, BTreeMap<String, K>, Vec<K>);

thread_local! {
    static ACTIVE_PROP_ID_MAP: RefCell<Option<ComponentPropIdMap>> = const { RefCell::new(None) };
}

macro_rules! kmap {
    () => { BTreeMap::new() };
    ($($k:expr => $v:expr),+ $(,)?) => {{ let mut m = BTreeMap::new(); $(m.insert($k.to_owned(), $v);)+ m }};
}
macro_rules! kobj { ($($k:expr => $v:expr),* $(,)?) => { K::Object(kmap!($($k => $v),*)) }; }

fn vguid(v: &K) -> Option<WireGuid> {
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
fn emb_guid(s: &str) -> Option<WireGuid> {
    parse_wire_guid_str(s).or_else(|| s.rsplit_once('#').and_then(|(_, x)| parse_wire_guid_str(x)))
}
fn base_name(s: &str) -> &str {
    match s.rsplit_once('#') {
        Some((p, x)) if parse_wire_guid_str(x).is_some() => p,
        _ => s,
    }
}
fn split_prop(path: &str) -> Option<(&str, &str)> {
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
        let idx = e.field("nodeField").and_then(K::as_u32);
        let nf = idx.and_then(|n| PROP_FIELDS.get(n as usize).copied());
        let cf = e.field("componentPropNodeField").and_then(K::as_str);
        let f = cf.filter(|s| !s.is_empty()).or(nf);
        if let (Some(f), Some(g)) = (f, e.field("defID").and_then(vguid)) {
            let c = canon(g, ctx);
            reserve_additional(b, res, STR_ENTRY + f.len() + c.len())?;
            out.insert(f.into(), c);
        }
    }
    Ok(out)
}

fn parse_assign(e: &K, ctx: &NodeProjectionCtx<'_>) -> Option<(String, OV)> {
    let c = canon(e.field("defID").and_then(vguid)?, ctx);
    let sw = |g| OV::ComponentSwap(gnid(g, ctx));
    let txt = |v: &K, k| Some(OV::Text(v.field(k)?.field("characters")?.as_str()?.into()));
    let bl = |v: &K| v.field("boolValue").and_then(K::as_bool).map(OV::Visible);
    let v1 = e.field("value").and_then(|v| {
        let g = || v.field("guidValue").and_then(vguid).map(sw);
        txt(v, "textValue").or_else(|| bl(v)).or_else(g)
    });
    let val = v1.or_else(|| {
        let vv = e.field("varValue")?.field("value")?;
        let ts = || Some(OV::Text(vv.field("textValue")?.as_str()?.into()));
        let sg = || Some(sw(vguid(vv.field("symbolIdValue")?.field("guid")?)?));
        txt(vv, "textDataValue")
            .or_else(ts)
            .or_else(|| bl(vv))
            .or_else(sg)
    })?;
    Some((c, val))
}

fn paint_bytes(p: &Paint) -> usize {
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
            match parse_assign(e, self.ctx) {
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
    for ov in sd.and_then(|s| arr(s, "symbolOverrides")).unwrap_or(&[]) {
        let rgs = ov.field("guidPath").and_then(|g| arr(g, "guids"));
        if let Some(gs) = rgs
            && gs.len() > ctx.max_nesting_depth
        {
            return Err(lim("MAX_INSTANCE_DEPTH", gs.len(), ctx.max_nesting_depth));
        }
        let gs: Vec<_> = rgs.map_or_else(Vec::new, |a| a.iter().filter_map(vguid).collect());
        if gs.is_empty() || (gs.len() == 1 && sym == Some(gs[0])) {
            if gs.is_empty()
                && let Some(a) = arr(ov, "componentPropAssignments")
            {
                sink.assigns(a, "")?;
            }
            continue;
        }
        let pts: Vec<_> = gs.iter().map(|g| gnid(*g, ctx).0).collect();
        let tp = pts.join("/");
        if let Some(sg) = ov.field("overriddenSymbolID").and_then(vguid) {
            sink.push(&tp, OV::ComponentSwap(gnid(sg, ctx)))?;
        }
        if let Some(a) = arr(ov, "componentPropAssignments") {
            sink.assigns(a, &tp)?;
        }
        let td = ov.field("textData").and_then(|x| x.field("characters"));
        let t = td.and_then(K::as_str).map(|s| OV::Text(s.into()));
        let sz = ov.field("size").and_then(vector_from_kiwi);
        let sz = sz.filter(|(w, h)| w.is_finite() && h.is_finite());
        let op = ov.field("opacity").and_then(K::as_f32);
        let vals = [
            t,
            ov.field("visible").and_then(K::as_bool).map(OV::Visible),
            arr(ov, "fillPaints").map(|a| OV::Fills(dec(a))),
            arr(ov, "strokePaints").map(|a| OV::StrokePaints(dec(a))),
            sz.map(|(width, height)| OV::Size { width, height }),
            op.filter(|v| v.is_finite()).map(OV::Opacity),
        ];
        for v in vals.into_iter().flatten() {
            sink.push(&tp, v)?;
        }
    }
    Ok(sink.out)
}

#[derive(Debug, Default)]
pub(super) struct ComponentPropIdMap {
    def_ids: BTreeMap<(NodeId, String), (WireGuid, Option<WireGuid>)>,
    owner_lookup: BTreeMap<(NodeId, String), WireGuid>,
    node_parents: BTreeMap<NodeId, NodeId>,
    instance_components: BTreeMap<NodeId, NodeId>,
    global_ref_ids: BTreeMap<String, WireGuid>,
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
    fn nested(&self, pfx: &str) -> Option<&NodeId> {
        let last = pfx.rsplit('/').next().filter(|s| !s.is_empty())?;
        self.instance_components.get(&NodeId::new(last))
    }

    pub(super) fn build(
        doc: &AkDesignDocument,
        id_to_g: &GMap,
        pres: &PreservedPropDefs,
        alloc: &mut GuidAllocator,
    ) -> Self {
        let mut m = Self::default();
        for (ds, cs) in &pres.def_to_canonical {
            if let Some(dg) = parse_wire_guid_str(ds) {
                alloc.reserve(dg);
            }
            if let Some(cg) = parse_wire_guid_str(cs) {
                alloc.reserve(cg);
                m.global_ref_ids.insert(ds.clone(), cg);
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
                m.node_parents.insert(nid.clone(), p.clone());
            }
            if let Some(c) = &n.component_id {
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
                    m.def_ids.insert((nid.clone(), pn.clone()), (dg, pg));
                    let (c, ds) = (pg.unwrap_or(dg), dg.to_string());
                    let (b1, b2) = (base_name(pn), base_name(&pd.name));
                    for k in [pn.as_str(), b1, &pd.name, b2, &ds] {
                        if !k.is_empty() {
                            m.owner_lookup.entry((nid.clone(), k.into())).or_insert(c);
                        }
                    }
                }
            }
        }
        for (nid, n) in ns {
            for r in n.component_prop_refs.values() {
                if m.resolve(Some(nid), None, r).is_none() {
                    m.global_ref_ids
                        .entry(r.into())
                        .or_insert_with(|| alloc_det(alloc, &format!("prop-ref:{r}")));
                }
            }
            for ov in &n.instance_overrides {
                if let Some((pfx, k)) = split_prop(&ov.target_path)
                    && m.resolve(m.nested(pfx), n.component_id.as_ref(), k)
                        .is_none()
                {
                    m.global_ref_ids
                        .entry(k.into())
                        .or_insert_with(|| alloc_det(alloc, &format!("prop-ref:{k}")));
                }
            }
        }
        m
    }
}

pub(super) struct ScopedPropIdMapGuard {
    prev: Option<ComponentPropIdMap>,
}
impl ScopedPropIdMapGuard {
    pub(super) fn install(map: ComponentPropIdMap) -> Self {
        let prev = ACTIVE_PROP_ID_MAP.with(|c| c.borrow_mut().replace(map));
        Self { prev }
    }
}
impl Drop for ScopedPropIdMapGuard {
    fn drop(&mut self) {
        let p = self.prev.take();
        ACTIVE_PROP_ID_MAP.with(|c| *c.borrow_mut() = p);
    }
}

fn with_map<R>(f: impl FnOnce(&ComponentPropIdMap) -> Option<R>) -> Option<R> {
    ACTIVE_PROP_ID_MAP.with(|c| c.borrow().as_ref().and_then(f))
}
fn alloc_det(a: &mut GuidAllocator, k: &str) -> WireGuid {
    a.alloc_deterministic(k, 3)
}
fn res_id(s: &str, ids: &GMap) -> Option<WireGuid> {
    ids.get(&NodeId::new(s))
        .copied()
        .or_else(|| parse_wire_guid_str(s))
}
fn ref_g(a: Option<&NodeId>, b: Option<&NodeId>, k: &str, al: &mut GuidAllocator) -> WireGuid {
    let g = with_map(|m| m.resolve(a, b, k)).or_else(|| emb_guid(k));
    g.unwrap_or_else(|| alloc_det(al, &format!("prop-ref:{k}")))
}

fn prop_assign_kiwi(dg: WireGuid, val: &OV, ids: &GMap, sc: &KiwiSchema) -> Option<K> {
    let (pv, dt, av) = match val {
        OV::Text(s) | OV::Property(PV::String(s)) => {
            let td = kobj!("characters" => K::String(s.clone()));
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
        OV::Opacity(_) | OV::Size { .. } | OV::Property(_) => return None,
    };
    let mut m = kmap!("defID" => g2k(dg), "value" => pv);
    let ok = sc.enum_value("VariableDataType", dt).is_some()
        && sc.enum_value("VariableResolvedDataType", dt).is_some();
    if ok {
        let vv = kobj!("dataType" => K::enum_named(dt), "resolvedDataType" => K::enum_named(dt), "value" => av);
        m.insert("varValue".into(), vv);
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
    s2w: &BTreeMap<String, String>,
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
            let tv = || kobj!("textValue" => kobj!("characters" => K::String(s.into())));
            let (pt, iv) = match pd.prop_type {
                PT::Boolean => (
                    "BOOL",
                    kobj!("boolValue" => K::Bool(dv.as_bool().unwrap_or(false))),
                ),
                PT::Text => ("TEXT", tv()),
                PT::Variant => ("VARIANT", tv()),
                PT::InstanceSwap => {
                    let g = res_id(s, ids);
                    (
                        "INSTANCE_SWAP",
                        g.map_or_else(|| kobj!(), |x| kobj!("guidValue" => g2k(x))),
                    )
                }
            };
            let mut dm = kmap!("id" => g2k(pg), "name" => K::String(pn.clone()), "sortPosition" => K::String(fractional_position(i)), "type" => K::enum_named(pt), "initialValue" => iv);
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
                refs.push(kobj!("nodeField" => K::Uint(ev), "defID" => g2k(dg), "componentPropNodeField" => K::Enum(fnm.clone(), ev)));
            }
        }
        if !refs.is_empty() {
            nc.insert("componentPropRefs".into(), K::Array(refs));
        }
    }
    let cid = (node.kind == NodeKind::Instance).then_some(node.component_id.as_ref());
    let Some((cid, &comp_g)) = cid.flatten().and_then(|c| ids.get(c).map(|g| (c, g))) else {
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
    for ov in &node.instance_overrides {
        if let Some((pfx, key)) = split_prop(&ov.target_path) {
            let ncid = with_map(|m| m.nested(pfx).cloned());
            let dg = ref_g(ncid.as_ref(), Some(cid), key, alloc);
            let Some(a) = prop_assign_kiwi(dg, &ov.value, ids, schema) else {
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
        if gs.is_empty() {
            continue;
        }
        let kv: Option<(&str, K)> = match &ov.value {
            OV::Text(s) => Some(("textData", kobj!("characters" => K::String(s.clone())))),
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
            OV::Icon(_) | OV::ImageAsset(_) | OV::Property(_) => None,
        };
        if let Some((k, v)) = kv {
            let i = row_i(&mut rows, gs);
            rows[i].1.insert(k.into(), v);
        }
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use crate::ir::{NodeKind as NK, *};
    use crate::kiwi::convert::compile_fig;
    use crate::kiwi::schema_table::{
        KiwiValue as K, decode_binary_schema_with_limits as dec_sc,
        decode_message_exact_with_limits as dec_msg, try_default_fig_schema,
    };
    use crate::kiwi::wire::{
        decode_fig_container_with_limits as dec_fig, read_zip_archive_with_limits as read_zip,
    };
    use crate::limits::{DesignLimits, RequestMemoryBudget};

    use super::*;

    macro_rules! with_ctx {
        ($ctx:ident = ($sc:expr, $ids:expr, $vars:expr, $can:expr); $($body:tt)*) => {{
            let (es, em, ew, eg) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
            let $ctx = NodeProjectionCtx {
                schema: $sc, guid_to_node_id: $ids, col_guid_to_name: &es, mode_guid_to_id: &em,
                var_guid_to_token: $vars, style_guid_to_name: &es, wire_to_sha256: &ew,
                grid_parent_row_index: &eg, grid_parent_col_index: &eg, prop_def_to_canonical: $can,
                max_prop_entries: 1_000, max_nesting_depth: 32, cumulative_prop_entries: Cell::new(0),
            };
            $($body)*
        }};
    }

    fn ov(p: &str, value: OV) -> InstanceOverride {
        let target_path = p.into();
        InstanceOverride { target_path, value }
    }
    fn gid(v: &K, k: &str) -> WireGuid {
        guid_from_kiwi(v.field(k).unwrap()).unwrap()
    }
    macro_rules! node {
        ($d:expr, $id:expr, $k:expr, $p:expr) => {{
            let (nid, name, parent) = (NodeId::new($id), $id.to_owned(), $p.map(NodeId::new));
            $d.nodes.entry(nid.clone()).or_insert_with(|| NodeRecord {
                id: nid,
                name,
                kind: $k,
                parent,
                width: 100.0,
                height: 40.0,
                ..Default::default()
            })
        }};
    }
    fn by_name<'a>(list: &'a [K], name: &str) -> &'a K {
        list.iter()
            .find(|x| x.field("name").and_then(K::as_str) == Some(name))
            .unwrap()
    }

    #[test]
    fn edited_component_and_instance_native_kiwi_export_without_raw_or_plugin_data() {
        let mut doc = AkDesignDocument::default();
        let accent = ColorRgba::new(0.2, 0.4, 0.9, 1.0);
        let col = doc.collections.entry("Theme".into()).or_default();
        let lt: String = "Light".into();
        (col.name, col.default_mode) = ("Theme".into(), lt.clone());
        let (id, name) = (lt.clone(), lt.clone());
        col.modes.push(VariableMode { id, name });
        let vd = col.variables.entry("accent".into()).or_default();
        (vd.name, vd.var_type) = ("accent".into(), VariableType::Color);
        vd.values_by_mode.insert(lt, VariableValue::Color(accent));
        (doc.name, doc.version) = ("PropsExport".into(), 1);
        let mut props = BTreeMap::new();
        for (n, pt, dv) in [
            ("Label", PT::Text, PV::String("Click".into())),
            ("ShowBadge", PT::Boolean, PV::Bool(true)),
            ("Icon#100:5", PT::InstanceSwap, PV::String("icon-a".into())),
        ] {
            props.insert(n.into(), mk_prop_def(n, pt, dv));
        }
        let (color, token_ref) = (accent, Some("Theme/accent".into()));
        let kind = PK::Solid { color, token_ref };
        let stroke = Paint {
            kind,
            ..Default::default()
        };
        let s = node!(&mut doc, "btn-set", NK::ComponentSet, None::<&str>);
        (s.children, s.component_props) = (vec!["btn-var".into()], props.clone());
        let v = node!(&mut doc, "btn-var", NK::Component, Some("btn-set"));
        let kids = ["btn-text", "btn-badge", "btn-icon", "btn-border"].map(NodeId::new);
        (v.children, v.component_props) = (kids.into(), props);
        let t = node!(&mut doc, "btn-text", NK::Text, Some("btn-var"));
        t.text = Some(TextData {
            content: "Click".into(),
            ..Default::default()
        });
        node!(&mut doc, "btn-badge", NK::Frame, Some("btn-var"));
        let icn = node!(&mut doc, "btn-icon", NK::Instance, Some("btn-var"));
        icn.component_id = Some("icon-a".into());
        node!(&mut doc, "btn-border", NK::Rectangle, Some("btn-var"));
        node!(&mut doc, "icon-a", NK::Component, None::<&str>);
        node!(&mut doc, "icon-b", NK::Component, None::<&str>);
        for (id, rk, rv) in [
            ("btn-text", "TEXT_DATA", "Label"),
            ("btn-badge", "VISIBLE", "ShowBadge"),
            ("btn-icon", "OVERRIDDEN_SYMBOL_ID", "100:5"),
        ] {
            let n = doc.nodes.get_mut(&NodeId::new(id)).unwrap();
            n.component_prop_refs.insert(rk.into(), rv.into());
        }
        let inst = node!(&mut doc, "btn-inst", NK::Instance, None::<&str>);
        inst.component_id = Some("btn-var".into());
        let (width, height) = (120.0, 48.0);
        inst.instance_overrides = vec![
            ov("@prop:Label", OV::Text("Submit".into())),
            ov("@prop:ShowBadge", OV::Visible(false)),
            ov("@prop:100:5", OV::ComponentSwap("icon-b".into())),
            ov("btn-icon", OV::ComponentSwap("icon-b".into())),
            ov("btn-border", OV::StrokePaints(vec![stroke])),
            ov("btn-border", OV::Opacity(0.65)),
            ov("btn-border", OV::Size { width, height }),
        ];
        let rc = ["btn-set", "icon-a", "icon-b", "btn-inst"].map(NodeId::new);
        let (id, name, root_children) = ("page-1".into(), "Page 1".into(), rc.into());
        let pm = PageMeta {
            id,
            name,
            background: None,
            root_children,
        };
        doc.pages.push(pm);

        let (b, lim) = (RequestMemoryBudget::default(), DesignLimits::default());
        let fig = compile_fig(&doc, &AssetStore::new(), None).unwrap();
        let (zip, _) = read_zip(&fig, &b, &lim).unwrap();
        let (c, _) = dec_fig(&zip["canvas.fig"], &b, &lim).unwrap();
        let (sc, _) = dec_sc(&c.schema_raw, &b, &lim).unwrap();
        let (msg, _) = dec_msg(&sc, "Message", &c.data_raw, &b, &lim).unwrap();
        let ncs = arr(&msg, "nodeChanges").unwrap();

        let (mut pd, mut seen) = (PreservedPropDefs::default(), 0);
        let mut res = b.try_reserve(0).unwrap();
        let collect = collect_prop_def_canonical_map;
        for nc in ncs {
            if let Some(id) = nc.field("guid").and_then(guid_from_kiwi) {
                collect(nc, id, &mut pd, &mut seen, 1_000, &b, &mut res).unwrap();
            }
        }
        resolve_prop_def_canonical_chains(&mut pd.def_to_canonical);

        let dof = |o, n| by_name(arr(by_name(ncs, o), "componentPropDefs").unwrap(), n);
        let lg = gid(dof("btn-set", "Label"), "id");
        let bg = gid(dof("btn-set", "ShowBadge"), "id");
        let ig = gid(dof("btn-set", "Icon#100:5"), "id");
        assert_eq!(ig, WireGuid::new(100, 5));
        for (n, p) in [("Label", lg), ("ShowBadge", bg), ("Icon#100:5", ig)] {
            let vd = dof("btn-var", n);
            assert_eq!(gid(vd, "parentPropDefId"), p);
            assert_ne!(gid(vd, "id"), p);
        }

        let mut ids = BTreeMap::new();
        for i in doc.nodes.keys() {
            ids.insert(gid(by_name(ncs, &i.0), "guid"), i.clone());
        }
        let vars = BTreeMap::from([(gid(by_name(ncs, "accent"), "guid"), "Theme/accent".into())]);
        with_ctx!(ctx = (&sc, &ids, &vars, &pd.def_to_canonical); {
            for (o, k, exp) in [
                ("btn-text", "TEXT_DATA", lg.to_string()),
                ("btn-badge", "VISIBLE", bg.to_string()),
                ("btn-icon", "OVERRIDDEN_SYMBOL_ID", "100:5".into()),
            ] {
                assert_eq!(import_component_prop_refs(by_name(ncs, o), &ctx, &b, &mut res).unwrap()[k], exp);
            }
            let inc = by_name(ncs, "btn-inst");
            let aids: Vec<_> = arr(inc, "componentPropAssignments").unwrap().iter().map(|a| gid(a, "defID")).collect();
            assert_eq!(aids, vec![lg, bg, ig]);
            let sovs = arr(inc.field("symbolData").unwrap(), "symbolOverrides").unwrap();
            let ib = gid(by_name(ncs, "icon-b"), "guid");
            assert!(sovs.iter().any(|o| o.field("overriddenSymbolID").and_then(guid_from_kiwi) == Some(ib)));
            let bov = sovs.iter().find(|o| o.field("strokePaints").is_some()).unwrap();
            assert!(arr(bov, "strokePaints").unwrap()[0].field("colorVar").is_some());
            assert_eq!(bov.field("opacity").and_then(K::as_f32), Some(0.65));
            assert_eq!(bov.field("size").and_then(vector_from_kiwi), Some((120.0, 48.0)));

            let re = import_native_instance_overrides(inc, NK::Instance, &ctx, &b, &mut res).unwrap();
            let mut want = doc.nodes[&NodeId::new("btn-inst")].instance_overrides[3..].to_vec();
            want.extend([
                ov(&format!("@prop:{lg}"), OV::Text("Submit".into())),
                ov(&format!("@prop:{bg}"), OV::Visible(false)),
                ov("@prop:100:5", OV::ComponentSwap("icon-b".into())),
            ]);
            for exp in &want {
                assert!(re.contains(exp), "missing {exp:?}");
            }
        });
    }

    #[test]
    fn component_prop_assignment_var_value_fallback_and_parent_prop_def_canonicalization() {
        let sc = try_default_fig_schema().unwrap();
        let b = RequestMemoryBudget::default();
        let (mut res, mut pres, mut seen) =
            (b.try_reserve(0).unwrap(), PreservedPropDefs::default(), 0);
        let g = WireGuid::new;
        let gp =
            |gs: &[WireGuid]| kobj!("guids" => K::Array(gs.iter().copied().map(g2k).collect()));
        let trap = |dg, inner| kobj!("defID" => g2k(dg), "value" => kobj!(), "varValue" => kobj!("value" => inner));
        let txt = |s: &str| kobj!("textDataValue" => kobj!("characters" => K::String(s.into())));
        let sym = |sg| kobj!("symbolIdValue" => kobj!("guid" => g2k(sg)));
        let def = |id, n: &str, ty: &str, iv: bool, inner: K| {
            let mut m = kmap!("id" => g2k(id), "name" => K::String(n.into()), "type" => K::enum_named(ty), "varValue" => kobj!("value" => inner));
            if iv {
                m.insert("initialValue".into(), kobj!());
            }
            K::Object(m)
        };
        let set_nc = kobj!("componentPropDefs" => K::Array(vec![def(g(1, 100), "Title", "TEXT", false, txt("DefTitle")), def(g(1, 101), "Active", "BOOL", true, kobj!("boolValue" => K::Bool(true))), def(g(1, 102), "Icon", "INSTANCE_SWAP", true, sym(g(2, 50)))]));
        let p = component_prop_defs_from_nc(&set_nc);
        assert_eq!(p["Title"].default_value, PV::String("DefTitle".into()));
        assert_eq!(p["Active"].default_value, PV::Bool(true));
        assert_eq!(p["Icon"].default_value, PV::String("2:50".into()));

        let mk_vd = |(i, p)| kobj!("id" => g2k(g(1, i)), "parentPropDefId" => g2k(g(1, p)));
        let var_nc = kobj!("componentPropDefs" => K::Array([(200, 100), (300, 200), (201, 101), (202, 102)].map(mk_vd).into()));
        let collect = collect_prop_def_canonical_map;
        collect(&set_nc, g(1, 10), &mut pres, &mut seen, 100, &b, &mut res).unwrap();
        collect(&var_nc, g(1, 11), &mut pres, &mut seen, 100, &b, &mut res).unwrap();
        resolve_prop_def_canonical_chains(&mut pres.def_to_canonical);
        assert_eq!(pres.def_to_canonical["1:300"], "1:100");

        let mut ids = BTreeMap::new();
        ids.insert(g(1, 11), "var-1".into());
        ids.insert(g(1, 50), "child-50".into());
        ids.insert(g(2, 51), "swap-target".into());
        let ev = BTreeMap::new();
        with_ctx!(ctx = (sc, &ids, &ev, &pres.def_to_canonical); {
            let rnc = kobj!("componentPropRefs" => K::Array(vec![kobj!("nodeField" => K::Uint(1), "defID" => g2k(g(1, 300)))]));
            let refs = import_component_prop_refs(&rnc, &ctx, &b, &mut res).unwrap();
            assert_eq!(refs["TEXT_DATA"], "1:100");

            let rskip = kobj!("guidPath" => gp(&[g(1, 11)]), "size" => vector_to_kiwi(999.0, 999.0), "opacity" => K::Float(0.1), "visible" => K::Bool(false), "overriddenSymbolID" => g2k(g(2, 51)));
            let egp = kobj!("guidPath" => gp(&[]), "size" => vector_to_kiwi(777.0, 777.0), "componentPropAssignments" => K::Array(vec![trap(g(1, 200), kobj!("textValue" => K::String("EmptyPathText".into())))]));
            let nest = kobj!("guidPath" => gp(&[g(1, 11), g(1, 50)]), "componentPropAssignments" => K::Array(vec![trap(g(1, 201), kobj!("boolValue" => K::Bool(true)))]));
            let top = vec![trap(g(1, 300), txt("OverrideText")), trap(g(1, 201), kobj!("boolValue" => K::Bool(false))), trap(g(1, 202), sym(g(2, 51)))];
            let inc = kobj!("componentPropAssignments" => K::Array(top), "symbolData" => kobj!("symbolID" => g2k(g(1, 11)), "symbolOverrides" => K::Array(vec![rskip, egp, nest])));
            let got = import_native_instance_overrides(&inc, NK::Instance, &ctx, &b, &mut res).unwrap();
            let exp = vec![
                ov("@prop:1:100", OV::Text("OverrideText".into())),
                ov("@prop:1:101", OV::Visible(false)),
                ov("@prop:1:102", OV::ComponentSwap("swap-target".into())),
                ov("@prop:1:100", OV::Text("EmptyPathText".into())),
                ov("var-1/child-50/@prop:1:101", OV::Visible(true)),
            ];
            assert_eq!(got, exp);
        });
    }
}
