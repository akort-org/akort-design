use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, AssetStore, CompactWireStore, DocumentColorProfile, NodeId, NodeKind,
    NodeRecord, PageMeta, PreservedFigData, SourceId,
};
use akort_design::kiwi::{
    KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, WireStoreReader, compile_fig,
    compile_fig_with_budget, encode_binary_schema, import_fig, import_fig_with_budget,
    try_default_fig_schema,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::vcs::{merge_scenes, merge_scenes_with_budget, validate_document_invariants};

use crate::common::{make_node, plugin_rec, sample_base_document};
use crate::merge_preserved::{build_wire_store, has_conflict, kv_frame, kv_nc, wg};

type ExtraWireNode<'a> = (&'a str, Option<&'a str>, &'a str, (u32, u32));

fn with_str_field(mut nc: KiwiValue, key: &str, val: &str) -> KiwiValue {
    if let KiwiValue::Object(map) = &mut nc {
        map.insert(key.to_owned(), KiwiValue::String(val.to_owned()));
    }
    nc
}

fn add_str_field(schema: &mut KiwiSchema, def: &str, name: &str, id: u32) {
    let d = &mut schema.defs[schema.defs_by_name[def]];
    let idx = d.fields.len();
    d.fields.push(KiwiField {
        name: name.to_owned(),
        field_type: Some(KiwiFieldType::String),
        is_array: false,
        value: id,
    });
    d.fields_by_id.insert(id, idx);
    d.fields_by_name.insert(name.to_owned(), idx);
}

fn set_enum_disc(schema: &mut KiwiSchema, enum_name: &str, variant: &str, disc: u32) {
    let d = &mut schema.defs[schema.defs_by_name[enum_name]];
    match d.fields_by_name.get(variant).copied() {
        Some(idx) => d.fields[idx].value = disc,
        None => d.fields.push(KiwiField {
            name: variant.to_owned(),
            field_type: None,
            is_array: false,
            value: disc,
        }),
    }
    (d.fields_by_id, d.fields_by_name) = (BTreeMap::new(), BTreeMap::new());
    (d.enum_by_name, d.enum_by_value) = (BTreeMap::new(), BTreeMap::new());
    for (idx, field) in d.fields.iter().enumerate() {
        d.fields_by_id.insert(field.value, idx);
        d.fields_by_name.insert(field.name.clone(), idx);
        d.enum_by_name.insert(field.name.clone(), field.value);
        d.enum_by_value.insert(field.value, field.name.clone());
    }
}

fn build_wire_doc(
    schema: &KiwiSchema,
    ncs: &[KiwiValue],
    extras: &[ExtraWireNode<'_>],
) -> AkDesignDocument {
    let mk = |id: &str, par: Option<&str>, ok: &str, g: (u32, u32)| NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new(format!("root.{id}")).expect("source id")),
        kind: NodeKind::Frame,
        is_artboard: par.is_none(),
        name: id.to_owned(),
        parent: par.map(NodeId::new),
        width: 100.0,
        height: 80.0,
        order_key: ok.to_owned(),
        wire_guid: Some(wg(g.0, g.1)),
        ..NodeRecord::default()
    };
    let mut roots = vec![NodeId::new("n1")];
    let mut nodes = BTreeMap::from([(NodeId::new("n1"), mk("n1", None, "a0", (1, 1)))]);
    let mut s2w = BTreeMap::from([
        (NodeId::new("page-1"), wg(0, 1)),
        (NodeId::new("n1"), wg(1, 1)),
    ]);
    let mut digests = BTreeMap::from([(NodeId::new("n1"), "digest-n1".to_owned())]);
    for &(id, par, ok, g) in extras {
        let nid = NodeId::new(id);
        match par {
            Some(pid) => nodes
                .get_mut(&NodeId::new(pid))
                .expect("parent")
                .children
                .push(nid.clone()),
            None => roots.push(nid.clone()),
        }
        s2w.insert(nid.clone(), wg(g.0, g.1));
        digests.insert(nid.clone(), format!("digest-{id}"));
        nodes.insert(nid, mk(id, par, ok, g));
    }
    let preserved = PreservedFigData {
        schema_blob: encode_binary_schema(schema).expect("encode schema"),
        container_version: 21,
        wire_store: build_wire_store(schema, ncs),
        source_to_wire: s2w,
        baseline_node_digests: digests,
        ..PreservedFigData::default()
    };
    AkDesignDocument {
        name: "wire-merge-test".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "P1".to_owned(),
            background: None,
            background_token: None,
            root_children: roots,
        }],
        nodes,
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    }
}

fn decode_wire_node(
    schema: &KiwiSchema,
    store: &CompactWireStore,
    guid: (u32, u32),
) -> Option<KiwiValue> {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let reader = WireStoreReader::open(schema, store, &budget, &limits).expect("open wire store");
    reader
        .decode_primary_node_change(schema, store, wg(guid.0, guid.1), &budget, &limits)
        .expect("decode primary node")
        .map(|(v, _)| v)
}

#[test]
fn merge_remaps_non_colliding_branch_guids_and_colliding_page_guids() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let nc_dash = kv_frame((1, 1), "Dashboard", (0, 1));
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .wire_guid = Some(wg(1, 1));
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(wg(1, 2));
    base.preserved = Some(
        PreservedFigData {
            schema_blob: encode_binary_schema(schema).expect("encode schema"),
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            wire_store: build_wire_store(schema, std::slice::from_ref(&nc_dash)),
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), wg(0, 1)),
                (NodeId::new("dashboard"), wg(1, 1)),
                (NodeId::new("header"), wg(1, 2)),
            ]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    ours.pages.push(PageMeta {
        id: NodeId::new("page-ours"),
        name: "Ours Page".to_owned(),
        background: None,
        background_token: None,
        root_children: Vec::new(),
    });
    let ours_p = ours.preserved.as_mut().expect("ours");
    ours_p
        .source_to_wire
        .insert(NodeId::new("page-ours"), wg(0, 10));
    ours_p
        .plugin_data
        .insert(wg(0, 10), vec![plugin_rec("akort", "page_owner", "ours")]);

    let mut theirs = base.clone();
    let mut child = make_node(
        "theirs-page-child",
        Some("theirs.page-child"),
        NodeKind::Frame,
        "Theirs Child",
        None,
        320.0,
        200.0,
    );
    child.is_artboard = true;
    child.order_key = "a0".to_owned();
    child.wire_guid = Some(wg(1, 60));
    theirs.nodes.insert(child.id.clone(), child);
    theirs.pages.push(PageMeta {
        id: NodeId::new("page-theirs"),
        name: "Theirs Page".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![NodeId::new("theirs-page-child")],
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(wg(2, 99));
    let theirs_p = theirs.preserved.as_mut().expect("theirs");
    theirs_p
        .source_to_wire
        .insert(NodeId::new("page-theirs"), wg(0, 10));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("theirs-page-child"), wg(1, 60));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("header"), wg(2, 99));
    theirs_p
        .plugin_data
        .insert(wg(0, 10), vec![plugin_rec("akort", "page_owner", "theirs")]);
    theirs_p.plugin_data.insert(
        wg(2, 99),
        vec![plugin_rec("akort", "from_theirs", "merged_on_header")],
    );
    theirs_p.wire_store = build_wire_store(
        schema,
        &[nc_dash, kv_frame((1, 60), "Theirs Child", (0, 10))],
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge reconciles guids");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(
        merged.document.nodes[&NodeId::new("header")].wire_guid,
        Some(wg(1, 2))
    );
    assert!(preserved.plugin_data.get(&wg(1, 2)).is_some_and(|recs| {
        recs.iter()
            .any(|r| r.key == "from_theirs" && r.value == "merged_on_header")
    }));
    assert!(!preserved.plugin_data.contains_key(&wg(2, 99)));

    let g_ours = preserved.source_to_wire[&NodeId::new("page-ours")];
    let g_theirs = preserved.source_to_wire[&NodeId::new("page-theirs")];
    assert_ne!(g_ours, g_theirs);
    assert_eq!(preserved.plugin_data[&g_ours][0].value, "ours");
    assert_eq!(preserved.plugin_data[&g_theirs][0].value, "theirs");
    assert!(
        merged
            .document
            .nodes
            .contains_key(&NodeId::new("theirs-page-child"))
    );
    // Child's stale wire slice referencing reminted page GUID 0:10 must be dropped; untouched dashboard stays.
    assert!(!preserved.has_wire_node(wg(1, 60)));
    assert!(preserved.has_wire_node(wg(1, 1)));
}

#[test]
fn merge_mixed_schema_source_only_field_emits_wire_schema_conflict() {
    let dst_schema = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
    let mut src_schema = dst_schema.clone();
    add_str_field(&mut src_schema, "NodeChange", "srcOnlyNote", 9999);
    let n1 = kv_frame((1, 1), "n1", (0, 1));
    let base = build_wire_doc(&src_schema, std::slice::from_ref(&n1), &[]);
    let ours = build_wire_doc(&dst_schema, std::slice::from_ref(&n1), &[]);
    let theirs = build_wire_doc(
        &src_schema,
        &[
            with_str_field(n1, "srcOnlyNote", "cannot-drop"),
            with_str_field(kv_frame((1, 2), "n2", (0, 1)), "srcOnlyNote", "new"),
        ],
        &[("n2", None, "a1", (1, 2))],
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("mixed-schema merge");
    validate_document_invariants(&merged.document).expect("merged doc valid");
    assert!(has_conflict(
        &merged,
        "n1",
        "preserved.wire_schema.srcOnlyNote"
    ));
    assert!(has_conflict(
        &merged,
        "n2",
        "preserved.wire_schema.srcOnlyNote"
    ));
    let p = merged.document.preserved.as_ref().expect("preserved");
    assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n1")));
    assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n2")));
    assert!(p.has_wire_node(wg(1, 1)) && !p.has_wire_node(wg(1, 2)));
    assert!(decode_wire_node(&dst_schema, &p.wire_store, (1, 1)).is_some());
}

#[test]
fn merge_mixed_schema_enum_discriminant_remap_and_missing_variant_conflict() {
    let dst_schema = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
    let dst_frame = dst_schema.enum_value("NodeType", "FRAME").expect("FRAME");
    let dst_ellipse = dst_schema
        .enum_value("NodeType", "ELLIPSE")
        .expect("ELLIPSE");
    let mut src_schema = dst_schema.clone();
    set_enum_disc(&mut src_schema, "NodeType", "FRAME", 999);
    set_enum_disc(&mut src_schema, "NodeType", "ELLIPSE", 997);
    set_enum_disc(&mut src_schema, "NodeType", "ONLY_IN_SRC", dst_ellipse);

    let n1 = kv_frame((1, 1), "n1", (0, 1));
    let base = build_wire_doc(&src_schema, std::slice::from_ref(&n1), &[]);
    let ours = build_wire_doc(&dst_schema, std::slice::from_ref(&n1), &[]);
    let theirs_ok = build_wire_doc(
        &src_schema,
        &[n1.clone(), kv_frame((1, 2), "n2", (0, 1))],
        &[("n2", None, "a1", (1, 2))],
    );
    let merged_ok = merge_scenes(&base, &ours, &theirs_ok).expect("enum remap merge");
    assert!(merged_ok.conflicts.is_empty());
    validate_document_invariants(&merged_ok.document).expect("merged ok valid");
    let dec = decode_wire_node(
        &dst_schema,
        &merged_ok.document.preserved.as_ref().expect("p").wire_store,
        (1, 2),
    )
    .expect("1:2 decoded");
    assert_eq!(
        dec.field("type"),
        Some(&KiwiValue::Enum("FRAME".to_owned(), dst_frame))
    );

    let bad_nc = kv_nc((1, 3), "CREATED", "ONLY_IN_SRC", "n3", (0, 1));
    let theirs_bad = build_wire_doc(&src_schema, &[n1, bad_nc], &[("n3", None, "a2", (1, 3))]);
    let merged_bad = merge_scenes(&base, &ours, &theirs_bad).expect("missing variant conflict");
    validate_document_invariants(&merged_bad.document).expect("merged bad valid");
    assert!(has_conflict(
        &merged_bad,
        "n3",
        "preserved.wire_schema.type"
    ));
    let p_bad = merged_bad.document.preserved.as_ref().expect("p_bad");
    assert!(!p_bad.baseline_node_digests.contains_key(&NodeId::new("n3")));
    assert!(!p_bad.has_wire_node(wg(1, 3)));
}

#[test]
fn merge_guid_remint_binary_wire_store_drops_stale_without_corrupting_survivors() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let n1 = kv_frame((1, 1), "n1", (0, 1));
    let base = build_wire_doc(schema, std::slice::from_ref(&n1), &[]);
    let ours = build_wire_doc(
        schema,
        &[n1.clone(), kv_frame((1, 50), "ours-box", (0, 1))],
        &[("ours-box", None, "a1", (1, 50))],
    );
    let theirs = build_wire_doc(
        schema,
        &[
            n1,
            kv_frame((1, 50), "theirs-box", (0, 1)),
            kv_frame((1, 60), "theirs-child", (1, 50)),
        ],
        &[
            ("theirs-box", None, "a2", (1, 50)),
            ("theirs-child", Some("theirs-box"), "a0", (1, 60)),
        ],
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("guid remint merge");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged valid");
    let p = merged.document.preserved.as_ref().expect("preserved");
    let reminted = merged.document.nodes[&NodeId::new("theirs-box")]
        .wire_guid
        .expect("reminted guid");
    assert_ne!(reminted, wg(1, 50));
    assert!(!p.has_wire_node(reminted) && !p.has_wire_node(wg(1, 60)));
    assert!(p.has_wire_node(wg(1, 1)) && p.has_wire_node(wg(1, 50)));
    let kept = decode_wire_node(schema, &p.wire_store, (1, 50)).expect("1:50 decoded");
    assert_eq!(
        kept.field("name").and_then(KiwiValue::as_str),
        Some("ours-box")
    );
}

#[test]
fn merge_duplicate_guid_and_removed_tombstone_preserves_order() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let n1 = kv_frame((1, 1), "n1", (0, 1));
    let base = build_wire_doc(schema, std::slice::from_ref(&n1), &[]);
    let ours = build_wire_doc(
        schema,
        &[
            n1.clone(),
            kv_frame((1, 2), "tmp", (0, 1)),
            kv_frame((1, 2), "tmp2", (0, 1)),
            kv_nc((1, 2), "REMOVED", "FRAME", "tmp2", (0, 1)),
            kv_frame((1, 3), "after", (0, 1)),
        ],
        &[("after", None, "a1", (1, 3))],
    );
    let theirs = build_wire_doc(
        schema,
        &[n1, kv_frame((1, 4), "theirs-node", (0, 1))],
        &[("theirs-node", None, "a2", (1, 4))],
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("tombstone order merge");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged valid");
    let p = merged.document.preserved.as_ref().expect("preserved");
    let seq = &p.wire_store.node_slices[&wg(1, 2)];
    let removed_flags: Vec<bool> = seq.iter().map(|s| s.is_removed).collect();
    assert_eq!(removed_flags, vec![false, false, true]);
    assert!(seq[0].record_order < seq[1].record_order && seq[1].record_order < seq[2].record_order);
    assert!(seq[2].record_order < p.wire_store.node_slices[&wg(1, 3)][0].record_order);
    assert!(decode_wire_node(schema, &p.wire_store, (1, 4)).is_some());
}

#[test]
fn shared_request_memory_budget_across_import_merge_and_compile() {
    let mut dash = make_node(
        "dashboard",
        Some("dashboard"),
        NodeKind::Frame,
        "Dashboard",
        None,
        1440.0,
        900.0,
    );
    dash.is_artboard = true;
    dash.order_key = "a0".to_owned();
    dash.children = vec![NodeId::new("header"), NodeId::new("body")];
    let mut hdr = make_node(
        "header",
        Some("dashboard.header"),
        NodeKind::Frame,
        "Header",
        Some("dashboard"),
        1440.0,
        64.0,
    );
    hdr.order_key = "a0".to_owned();
    let mut bdy = make_node(
        "body",
        Some("dashboard.body"),
        NodeKind::Frame,
        "Body",
        Some("dashboard"),
        1440.0,
        836.0,
    );
    bdy.order_key = "a1".to_owned();
    let seed = AkDesignDocument {
        name: "BudgetPipeline".to_owned(),
        version: 1,
        color_profile: DocumentColorProfile::Srgb,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("dashboard")],
        }],
        nodes: BTreeMap::from([
            (dash.id.clone(), dash),
            (hdr.id.clone(), hdr),
            (bdy.id.clone(), bdy),
        ]),
        ..AkDesignDocument::default()
    };

    fn by_src<'a>(doc: &'a AkDesignDocument, src: &str) -> &'a NodeRecord {
        doc.nodes
            .values()
            .find(|n| n.source_id.as_ref().map(SourceId::as_str) == Some(src))
            .expect("node by source_id")
    }
    let base_fig = compile_fig(&seed, &AssetStore::default(), None).expect("compile base");
    let (base_seed, _) = import_fig(&base_fig).expect("import base");
    let mut ours_seed = base_seed.clone();
    let hdr_id = by_src(&ours_seed, "dashboard.header").id.clone();
    ours_seed.nodes.get_mut(&hdr_id).expect("header").width = 1280.0;
    let ours_fig = compile_fig(&ours_seed, &AssetStore::default(), None).expect("compile ours");
    let mut theirs_seed = base_seed;
    let bdy_id = by_src(&theirs_seed, "dashboard.body").id.clone();
    theirs_seed.nodes.get_mut(&bdy_id).expect("body").name = "Main Content".to_owned();
    let theirs_fig =
        compile_fig(&theirs_seed, &AssetStore::default(), None).expect("compile theirs");

    let run_pipeline = |budget: &RequestMemoryBudget| -> Result<Vec<u8>, DesignError> {
        let (b_doc, b_assets) = import_fig_with_budget(&base_fig, budget)?;
        let (o_doc, o_assets) = import_fig_with_budget(&ours_fig, budget)?;
        let (t_doc, t_assets) = import_fig_with_budget(&theirs_fig, budget)?;
        assert!(budget.current_bytes() > 0);
        let merged = merge_scenes_with_budget(&b_doc, &o_doc, &t_doc, budget)?;
        assert!(merged.conflicts.is_empty());
        validate_document_invariants(&merged.document)?;
        let compiled =
            compile_fig_with_budget(&merged.document, &AssetStore::default(), None, budget)?;
        drop((b_doc, b_assets, o_doc, o_assets, t_doc, t_assets, merged));
        Ok(compiled)
    };

    let cap = 8 * 1024 * 1024;
    let shared = RequestMemoryBudget::new(cap);
    let out_fig = run_pipeline(&shared).expect("constrained shared budget pipeline succeeds");
    assert!(!out_fig.is_empty());
    let peak = shared.peak_bytes();
    assert!(peak > 0 && peak <= cap);
    assert_eq!(shared.current_bytes(), 0);

    let (reimported, _) = import_fig(&out_fig).expect("reimport merged fig");
    assert_eq!(by_src(&reimported, "dashboard.header").width, 1280.0);
    assert_eq!(by_src(&reimported, "dashboard.body").name, "Main Content");

    let assert_peak = |budget: RequestMemoryBudget, res: Result<(), DesignError>| {
        assert!(matches!(
            res,
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert_eq!(budget.current_bytes(), 0);
    };
    let tight = RequestMemoryBudget::new(peak / 2);
    let r1 = run_pipeline(&tight).map(|_| ());
    assert_peak(tight, r1);
    let tiny_m = RequestMemoryBudget::new(64);
    let r2 = merge_scenes_with_budget(&ours_seed, &ours_seed, &theirs_seed, &tiny_m).map(|_| ());
    assert_peak(tiny_m, r2);
    let tiny_c = RequestMemoryBudget::new(64);
    let r3 = compile_fig_with_budget(&ours_seed, &AssetStore::default(), None, &tiny_c).map(|_| ());
    assert_peak(tiny_c, r3);
}
