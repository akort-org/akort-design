use super::*;
use crate::kiwi::schema_table::default_fig_schema;
use crate::kiwi::wire::DEFLATE_ENCODE_SCRATCH_BYTES;

fn kv_guid(s: u32, l: u32) -> KiwiValue {
    KiwiValue::Object(BTreeMap::from([
        ("sessionID".into(), KiwiValue::Uint(s)),
        ("localID".into(), KiwiValue::Uint(l)),
    ]))
}
fn kv_nc(g: (u32, u32), phase: &str, ty: &str, parent: Option<((u32, u32), &str)>) -> KiwiValue {
    let mut m = BTreeMap::from([
        ("guid".into(), kv_guid(g.0, g.1)),
        ("phase".into(), KiwiValue::enum_named(phase)),
        ("type".into(), KiwiValue::enum_named(ty)),
    ]);
    if let Some((pg, pos)) = parent {
        m.insert(
            "parentIndex".into(),
            KiwiValue::Object(BTreeMap::from([
                ("guid".into(), kv_guid(pg.0, pg.1)),
                ("position".into(), KiwiValue::String(pos.into())),
            ])),
        );
    }
    KiwiValue::Object(m)
}

#[test]
fn scan_build_and_parent_index_tombstone_and_limits() {
    let schema = default_fig_schema();
    let msg = KiwiValue::Object(BTreeMap::from([
        ("sessionID".into(), KiwiValue::Uint(9)),
        (
            "nodeChanges".into(),
            KiwiValue::Array(vec![
                kv_nc((1, 1), "CREATED", "FRAME", None),
                kv_nc((1, 2), "CREATED", "FRAME", Some(((1, 1), "!"))),
                kv_nc((1, 2), "REMOVED", "FRAME", None),
            ]),
        ),
        (
            "blobs".into(),
            KiwiValue::Array(vec![
                KiwiValue::Object(BTreeMap::from([(
                    "bytes".into(),
                    KiwiValue::Bytes(vec![1, 2, 3]),
                )])),
                KiwiValue::Object(BTreeMap::from([(
                    "bytes".into(),
                    KiwiValue::Bytes(vec![4, 5]),
                )])),
            ]),
        ),
    ]));
    let raw = encode_message(schema, "Message", &msg).unwrap();
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let (store, sres) = build_compact_wire_store(schema, &raw, &budget, &limits).unwrap();
    assert_eq!(
        (
            store.node_slices.len(),
            store.blob_slices.len(),
            store.header_field_ranges.len()
        ),
        (2, 2, 1)
    );
    assert!(store.node_slices[&WireGuid::new(1, 2)][1].is_removed);
    let rd = WireStoreReader::open(&store, &budget, &limits).unwrap();
    assert_eq!(
        (
            rd.blob_payload(&store, 0).unwrap(),
            rd.blob_payload(&store, 1).unwrap()
        ),
        (Some(&[1, 2, 3][..]), Some(&[4, 5][..]))
    );
    assert_eq!(
        scan_parent_index(
            schema,
            rd.node_slice_bytes(&store, WireGuid::new(1, 1)).unwrap()[0]
        )
        .unwrap(),
        None
    );
    assert_eq!(
        scan_parent_index(
            schema,
            rd.node_slice_bytes(&store, WireGuid::new(1, 2)).unwrap()[0]
        )
        .unwrap(),
        Some((WireGuid::new(1, 1), "!".into()))
    );
    let (p, _pr) = rd
        .decode_primary_node_change(schema, &store, WireGuid::new(1, 2), &budget, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(
        p.field("phase").and_then(KiwiValue::as_str),
        Some("CREATED")
    );
    let tight = DesignLimits {
        max_node_changes: 2,
        ..limits
    };
    assert!(matches!(
        scan_message_wire(schema, &raw, &budget, &tight),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));
    drop((rd, sres));
}

#[test]
fn reader_open_budget_and_corruption_checks() {
    let (schema, limits) = (default_fig_schema(), DesignLimits::default());
    let raw = encode_message(
        schema,
        "Message",
        &KiwiValue::Object(BTreeMap::from([(
            "nodeChanges".into(),
            KiwiValue::Array(vec![kv_nc((1, 5), "CREATED", "FRAME", None)]),
        )])),
    )
    .unwrap();
    let (store, _r) =
        build_compact_wire_store(schema, &raw, &RequestMemoryBudget::default(), &limits).unwrap();
    let budget = RequestMemoryBudget::default();
    let rd = WireStoreReader::open(&store, &budget, &limits).unwrap();
    assert!(budget.peak_bytes() >= DEFLATE_INFLATE_SCRATCH_BYTES + rd.raw_message.capacity());
    assert_eq!(budget.current_bytes(), rd.raw_message.capacity());
    drop(rd);
    assert_eq!(budget.current_bytes(), 0);
    let tight = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES + raw.len() - 1);
    assert!(matches!(
        WireStoreReader::open(&store, &tight, &limits),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight.current_bytes(), 0);
    let (mut s_sha, mut s_trunc, mut s_over, mut s_oob) =
        (store.clone(), store.clone(), store.clone(), store.clone());
    s_sha.data_sha256 = "0".repeat(64);
    s_trunc.message_deflated.pop();
    s_over.message_uncompressed_len = (raw.len() - 1) as u32;
    s_oob
        .header_field_ranges
        .push(WireByteRange::new(raw.len() as u32, 4));
    for bad in [&s_sha, &s_trunc, &s_over, &s_oob] {
        assert!(matches!(
            WireStoreReader::open(bad, &budget, &limits),
            Err(DesignError::Codec(_))
        ));
    }
}

#[test]
fn splicer_verbatim_roundtrip_and_deflate_scratch() {
    let (schema, budget, limits) = (
        default_fig_schema(),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let mut sp = WireMessageSplicer::new(&budget).unwrap();
    sp.push_node_change_value(schema, &kv_nc((2, 1), "CREATED", "FRAME", None))
        .unwrap();
    assert_eq!(sp.push_blob_payload(schema, b"hello-blob").unwrap(), 0);
    let (s1, r1) = sp.finish_compact_store(schema, &limits).unwrap();
    assert!(
        budget.peak_bytes() >= DEFLATE_ENCODE_SCRATCH_BYTES && budget.current_bytes() == r1.bytes()
    );
    let rd = WireStoreReader::open(&s1, &budget, &limits).unwrap();
    let mut sp2 = WireMessageSplicer::new(&budget).unwrap();
    for &hr in &s1.header_field_ranges {
        sp2.push_header_field_raw(rd.slice(hr).unwrap()).unwrap();
    }
    for b in rd.node_slice_bytes(&s1, WireGuid::new(2, 1)).unwrap() {
        sp2.push_node_change_raw(b).unwrap();
    }
    sp2.push_blob_entry_raw(rd.blob_entry_bytes(&s1, 0).unwrap().unwrap())
        .unwrap();
    let (s2, r2) = sp2.finish_compact_store(schema, &limits).unwrap();
    assert_eq!(s1.data_sha256, s2.data_sha256);
    drop((rd, r1, r2));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn compose_wire_stores_dedup_remap_and_mixed_schema() {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let dst_schema = default_fig_schema().clone();
    let mut src_schema = dst_schema.clone();
    let nc = &mut src_schema.defs[src_schema.defs_by_name["NodeChange"]];
    let extra_i = nc.fields.len();
    nc.fields.push(KiwiField {
        name: "srcOnly".into(),
        field_type: Some(KiwiFieldType::String),
        is_array: false,
        value: 9999,
    });
    nc.fields_by_id.insert(9999, extra_i);
    nc.fields_by_name.insert("srcOnly".into(), extra_i);
    let dst_frame_id = dst_schema.enum_value("NodeType", "FRAME").unwrap();
    let nt = &mut src_schema.defs[src_schema.defs_by_name["NodeType"]];
    let old_f = nt.enum_by_name["FRAME"];
    nt.enum_by_value.remove(&old_f);
    nt.enum_by_value.insert(999, "FRAME".into());
    nt.enum_by_name.insert("FRAME".into(), 999);
    nt.enum_by_value.insert(998, "ONLY_IN_SRC".into());
    nt.enum_by_name.insert("ONLY_IN_SRC".into(), 998);
    let build = |sc: &KiwiSchema, nodes: Vec<KiwiValue>, blobs: Vec<&[u8]>| {
        let mut sp = WireMessageSplicer::new(&budget).unwrap();
        for n in nodes {
            sp.push_node_change_value(sc, &n).unwrap();
        }
        for b in blobs {
            sp.push_blob_payload(sc, b).unwrap();
        }
        sp.finish_compact_store(sc, &limits).unwrap().0
    };
    let mut dst = build(
        &dst_schema,
        vec![kv_nc((1, 1), "CREATED", "FRAME", None)],
        vec![b"a", b"b"],
    );
    let same = build(
        &dst_schema,
        vec![
            kv_nc((1, 1), "CREATED", "FRAME", None),
            kv_nc((1, 9), "CREATED", "FRAME", None),
        ],
        vec![b"a"],
    );
    let r0 = compose_wire_stores(
        &dst_schema,
        &mut dst,
        &dst_schema,
        &same,
        true,
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(
        (r0.appended_nodes, r0.blob_index_remap.is_empty()),
        (1, true)
    );
    let mut src_nc = kv_nc((1, 2), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut src_nc {
        m.insert(
            "fillGeometry".into(),
            KiwiValue::Array(vec![KiwiValue::Object(BTreeMap::from([(
                "commandsBlob".into(),
                KiwiValue::Uint(1),
            )]))]),
        );
        m.insert(
            "vectorData".into(),
            KiwiValue::Object(BTreeMap::from([(
                "vectorNetworkBlob".into(),
                KiwiValue::Uint(0),
            )])),
        );
    }
    let src = build(&src_schema, vec![src_nc], vec![b"b", b"c"]);
    let r1 = compose_wire_stores(
        &dst_schema,
        &mut dst,
        &src_schema,
        &src,
        false,
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(
        (r1.appended_nodes, r1.blob_index_remap),
        (1, BTreeMap::from([(0, 1), (1, 2)]))
    );
    let rd = WireStoreReader::open(&dst, &budget, &limits).unwrap();
    let (dec, _dr) = rd
        .decode_primary_node_change(&dst_schema, &dst, WireGuid::new(1, 2), &budget, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(
        dec.field("type"),
        Some(&KiwiValue::Enum("FRAME".into(), dst_frame_id))
    );
    assert_eq!(
        dec.field("fillGeometry")
            .and_then(KiwiValue::as_array)
            .unwrap()[0]
            .field("commandsBlob")
            .and_then(KiwiValue::as_u32),
        Some(2)
    );
    assert_eq!(
        dec.field("vectorData")
            .unwrap()
            .field("vectorNetworkBlob")
            .and_then(KiwiValue::as_u32),
        Some(1)
    );
    drop(rd);
    let mut bad_f = kv_nc((1, 3), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut bad_f {
        m.insert("srcOnly".into(), KiwiValue::String("boom".into()));
    }
    let src_only = build(&src_schema, vec![bad_f], vec![]);
    assert!(matches!(
        compose_wire_stores(
            &dst_schema,
            &mut dst,
            &src_schema,
            &src_only,
            false,
            &budget,
            &limits
        ),
        Err(DesignError::Codec(_))
    ));
    let bad_enum = build(
        &src_schema,
        vec![kv_nc((1, 4), "CREATED", "ONLY_IN_SRC", None)],
        vec![],
    );
    assert!(matches!(
        compose_wire_stores(
            &dst_schema,
            &mut dst,
            &src_schema,
            &bad_enum,
            false,
            &budget,
            &limits
        ),
        Err(DesignError::Codec(_))
    ));
}
