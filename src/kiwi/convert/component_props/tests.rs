use std::cell::Cell;
use std::collections::BTreeMap;

use crate::ir::{NodeKind as NK, *};
use crate::kiwi::convert::compile_fig;
use crate::kiwi::convert::utf::{guid_to_kiwi as g2k, vector_to_kiwi};
use crate::kiwi::schema_table::{
    KiwiValue as K, decode_binary_schema_with_limits as dec_sc,
    decode_message_exact_with_limits as dec_msg, try_default_fig_schema,
};
use crate::kiwi::wire::{
    decode_fig_container_with_limits as dec_fig, read_zip_archive_with_limits as read_zip,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::super::absent_refs::AbsentRefs;
use super::super::import_pass::ImportPurpose;
use super::super::override_paths::OverridePathIndex;
use super::*;

macro_rules! kmap {
    () => { BTreeMap::new() };
    ($($k:expr => $v:expr),+ $(,)?) => {{ let mut m = BTreeMap::new(); $(m.insert($k.to_owned(), $v);)+ m }};
}
macro_rules! kobj { ($($k:expr => $v:expr),* $(,)?) => { K::Object(kmap!($($k => $v),*)) }; }

macro_rules! with_ctx {
    ($ctx:ident = ($sc:expr, $ids:expr, $vars:expr, $can:expr); $($body:tt)*) => {{
        let (es, em, ew, eg) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let $ctx = NodeProjectionCtx {
            schema: $sc, guid_to_node_id: $ids, col_guid_to_name: &es, mode_guid_to_id: &em,
            var_guid_to_token: $vars, style_guid_to_name: &es, wire_to_sha256: &ew,
            grid_parent_row_index: &eg, grid_parent_col_index: &eg, prop_def_to_canonical: $can,
            max_prop_entries: 1_000, max_nesting_depth: 32, cumulative_prop_entries: Cell::new(0),
            override_paths: &OverridePathIndex::default(),
            absent_refs: &AbsentRefs::inactive(),
            purpose: ImportPurpose::Editable, style_paints: &BTreeMap::new(),
            diagnostics: &RefCell::default(),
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
    let gp = |gs: &[WireGuid]| kobj!("guids" => K::Array(gs.iter().copied().map(g2k).collect()));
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
