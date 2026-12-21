use super::*;
use crate::kiwi::schema_table::{default_fig_schema, encode_message};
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

fn kv_obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn add_field(sc: &mut KiwiSchema, def: &str, name: &str, ft: KiwiFieldType, arr: bool, id: u32) {
    let d = &mut sc.defs[sc.defs_by_name[def]];
    let idx = d.fields.len();
    d.fields.push(KiwiField {
        name: name.into(),
        field_type: Some(ft),
        is_array: arr,
        value: id,
    });
    d.fields_by_id.insert(id, idx);
    d.fields_by_name.insert(name.into(), idx);
}
fn f_u32(v: &KiwiValue, k: &str) -> Option<u32> {
    v.field(k).and_then(KiwiValue::as_u32)
}
fn assert_peak_err<T>(res: DesignResult<T>) {
    assert!(matches!(
        res,
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
}

#[test]
fn compose_wire_stores_dedup_remap_and_mixed_schema() {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let dst_schema = default_fig_schema().clone();
    let mut src_schema = dst_schema.clone();
    add_field(
        &mut src_schema,
        "NodeChange",
        "srcOnly",
        KiwiFieldType::String,
        false,
        9999,
    );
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
            KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(1))])]),
        );
        m.insert(
            "vectorData".into(),
            kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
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
        f_u32(
            &dec.field("fillGeometry")
                .and_then(KiwiValue::as_array)
                .unwrap()[0],
            "commandsBlob"
        ),
        Some(2)
    );
    assert_eq!(
        f_u32(dec.field("vectorData").unwrap(), "vectorNetworkBlob"),
        Some(1)
    );
    drop(rd);
    let mut bad_f = kv_nc((1, 3), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut bad_f {
        m.insert("srcOnly".into(), KiwiValue::String("boom".into()));
    }
    for bad in [
        build(&src_schema, vec![bad_f], vec![]),
        build(
            &src_schema,
            vec![kv_nc((1, 4), "CREATED", "ONLY_IN_SRC", None)],
            vec![],
        ),
    ] {
        let r = compose_wire_stores(
            &dst_schema,
            &mut dst,
            &src_schema,
            &bad,
            false,
            &budget,
            &limits,
        );
        assert!(matches!(r, Err(DesignError::Codec(_))));
    }
}

#[test]
fn splicer_and_compose_enforce_peak_memory_budget() {
    let (schema, limits) = (default_fig_schema(), DesignLimits::default());
    let mut big_nc = kv_nc((1, 1), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut big_nc {
        m.insert("name".into(), KiwiValue::String("x".repeat(1024)));
    }
    let big_blob = kv_obj([("bytes", KiwiValue::Bytes(vec![7_u8; 1024]))]);
    let tight_sp = RequestMemoryBudget::new(512);
    {
        let mut sp = WireMessageSplicer::new(&tight_sp).unwrap();
        assert_peak_err(sp.push_node_change_value(schema, &big_nc));
        assert_peak_err(sp.push_node_change_strict(schema, &big_nc));
        assert_peak_err(sp.push_blob_value_strict(schema, &big_blob));
    }
    assert_eq!(tight_sp.current_bytes(), 0);

    let full = RequestMemoryBudget::default();
    let mut sp_big = WireMessageSplicer::new(&full).unwrap();
    for i in 1..=2_500_u32 {
        sp_big
            .push_node_change_value(schema, &kv_nc((1, i), "CREATED", "FRAME", None))
            .unwrap();
    }
    let (src_big, _r) = sp_big.finish_compact_store(schema, &limits).unwrap();
    assert!(
        src_big.estimated_heap_bytes()
            > DEFLATE_INFLATE_SCRATCH_BYTES + src_big.message_uncompressed_len as usize
    );
    let mut empty_dst = CompactWireStore::default();
    let tight_fast = RequestMemoryBudget::new(src_big.estimated_heap_bytes() - 1);
    assert_peak_err(compose_wire_stores(
        schema,
        &mut empty_dst,
        schema,
        &src_big,
        true,
        &tight_fast,
        &limits,
    ));
    assert!(empty_dst.is_empty() && tight_fast.current_bytes() == 0);
    let ok_fast = RequestMemoryBudget::new(src_big.estimated_heap_bytes());
    compose_wire_stores(
        schema,
        &mut empty_dst,
        schema,
        &src_big,
        true,
        &ok_fast,
        &limits,
    )
    .unwrap();
    assert_eq!(ok_fast.current_bytes(), 0);

    let small_blob = kv_obj([("bytes", KiwiValue::Bytes(vec![7_u8; 64]))]);
    let tc_probe = RequestMemoryBudget::default();
    let (_tv, tres) =
        transcode_value_between_schemas_with_budget(schema, schema, "Blob", &small_blob, &tc_probe)
            .unwrap();
    let tc_used = tres.bytes();
    assert!(tc_used >= 640 + 64);
    drop(tres);
    let tc_tight = RequestMemoryBudget::new(tc_used - 1);
    assert_peak_err(transcode_value_between_schemas_with_budget(
        schema,
        schema,
        "Blob",
        &small_blob,
        &tc_tight,
    ));
    assert_eq!(tc_tight.current_bytes(), 0);
    let tc_ok = RequestMemoryBudget::new(tc_used);
    transcode_value_between_schemas_with_budget(schema, schema, "Blob", &small_blob, &tc_ok)
        .unwrap();
    assert_eq!(tc_ok.current_bytes(), 0);

    let mut sp_d = WireMessageSplicer::new(&full).unwrap();
    sp_d.push_node_change_value(schema, &kv_nc((1, 1), "CREATED", "FRAME", None))
        .unwrap();
    sp_d.push_blob_payload(schema, b"d").unwrap();
    let dst_mix = sp_d.finish_compact_store(schema, &limits).unwrap().0;
    let mut sp_s = WireMessageSplicer::new(&full).unwrap();
    sp_s.push_node_change_value(schema, &kv_nc((1, 2), "CREATED", "FRAME", None))
        .unwrap();
    sp_s.push_blob_payload(schema, &vec![0_u8; 300 * 1024])
        .unwrap();
    let src_mix = sp_s.finish_compact_store(schema, &limits).unwrap().0;
    let open_floor = DEFLATE_INFLATE_SCRATCH_BYTES
        + dst_mix.message_uncompressed_len as usize
        + src_mix.message_uncompressed_len as usize;
    let probe_mix = RequestMemoryBudget::default();
    let mut dst_probe_mix = dst_mix.clone();
    compose_wire_stores(
        schema,
        &mut dst_probe_mix,
        schema,
        &src_mix,
        false,
        &probe_mix,
        &limits,
    )
    .unwrap();
    assert_eq!(probe_mix.current_bytes(), 0);
    let mix_peak = probe_mix.peak_bytes();
    assert!(mix_peak > open_floor + 640);
    assert!(mix_peak > DEFLATE_ENCODE_SCRATCH_BYTES + src_mix.message_uncompressed_len as usize);
    let tight_mix = RequestMemoryBudget::new(mix_peak - 1);
    let mut dst_tight_mix = dst_mix.clone();
    assert_peak_err(compose_wire_stores(
        schema,
        &mut dst_tight_mix,
        schema,
        &src_mix,
        false,
        &tight_mix,
        &limits,
    ));
    assert_eq!(tight_mix.current_bytes(), 0);
    let ok_mix = RequestMemoryBudget::new(mix_peak);
    let mut dst_ok_mix = dst_mix.clone();
    compose_wire_stores(
        schema,
        &mut dst_ok_mix,
        schema,
        &src_mix,
        false,
        &ok_mix,
        &limits,
    )
    .unwrap();
    assert_eq!(ok_mix.current_bytes(), 0);

    let build_n = |base: u32, tag: u8| {
        let mut sp = WireMessageSplicer::new(&full).unwrap();
        for i in 0..40_u32 {
            sp.push_node_change_value(schema, &kv_nc((1, base + i), "CREATED", "FRAME", None))
                .unwrap();
        }
        for i in 0..48_u16 {
            let mut payload = vec![tag; 8_192];
            payload[1] = (i & 0xff) as u8;
            payload[2] = (i >> 8) as u8;
            sp.push_blob_payload(schema, &payload).unwrap();
        }
        sp.finish_compact_store(schema, &limits).unwrap().0
    };
    let (dst_orig, src_merge) = (build_n(1, 10), build_n(100, 20));
    let combined_raw =
        dst_orig.message_uncompressed_len as usize + src_merge.message_uncompressed_len as usize;
    let same_open_floor = DEFLATE_INFLATE_SCRATCH_BYTES + combined_raw;
    let probe = RequestMemoryBudget::default();
    let mut dst_probe = dst_orig.clone();
    compose_wire_stores(
        schema,
        &mut dst_probe,
        schema,
        &src_merge,
        true,
        &probe,
        &limits,
    )
    .unwrap();
    assert_eq!(probe.current_bytes(), 0);
    // Final compression holds `out_msg (~combined_raw) + DEFLATE_ENCODE_SCRATCH_BYTES + compressed_out`.
    // Staging holds `dst_raw + src_raw + splicer buffers (~combined_raw) + work maps`.
    // Because combined_raw (~786 KiB) >> DEFLATE_ENCODE_SCRATCH_BYTES (384 KiB), peak MUST
    // exceed the compression-phase ceiling by at least combined_raw / 4 (~196 KiB), proving
    // splicer staging buffers themselves are actively charged.
    let compression_phase_ceiling = DEFLATE_ENCODE_SCRATCH_BYTES
        + dst_probe.message_uncompressed_len as usize
        + dst_probe.message_deflated.len()
        + 64 * 1024;
    assert!(probe.peak_bytes() > same_open_floor + combined_raw / 2);
    assert!(
        probe.peak_bytes() > compression_phase_ceiling + combined_raw / 4,
        "peak {} must exceed compression ceiling {} + staging margin (combined_raw={})",
        probe.peak_bytes(),
        compression_phase_ceiling,
        combined_raw
    );
    let tight_merge = RequestMemoryBudget::new(probe.peak_bytes() - 1);
    let mut dst_tight = dst_orig.clone();
    assert_peak_err(compose_wire_stores(
        schema,
        &mut dst_tight,
        schema,
        &src_merge,
        true,
        &tight_merge,
        &limits,
    ));
    assert_eq!(tight_merge.current_bytes(), 0);
    let ok_same = RequestMemoryBudget::new(probe.peak_bytes());
    let mut dst_ok = dst_orig.clone();
    compose_wire_stores(
        schema,
        &mut dst_ok,
        schema,
        &src_merge,
        true,
        &ok_same,
        &limits,
    )
    .unwrap();
    assert_eq!(ok_same.current_bytes(), 0);
}

#[test]
fn compose_remaps_schema_aware_blob_fields_and_preserves_unknown_enums() {
    let (schema, budget, limits) = (
        default_fig_schema(),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let mut sp_dst = WireMessageSplicer::new(&budget).unwrap();
    sp_dst
        .push_node_change_value(schema, &kv_nc((1, 1), "CREATED", "FRAME", None))
        .unwrap();
    for b in [b"d0".as_slice(), b"d1"] {
        sp_dst.push_blob_payload(schema, b).unwrap();
    }
    let (mut dst, _rd) = sp_dst.finish_compact_store(schema, &limits).unwrap();

    let mut nc_refs = kv_nc((1, 2), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut nc_refs {
        let img0 = kv_obj([("dataBlob", KiwiValue::Uint(0))]);
        let img2 = kv_obj([("dataBlob", KiwiValue::Uint(2))]);
        m.insert(
            "fillPaints".into(),
            KiwiValue::Array(vec![kv_obj([("image", img0), ("imageThumbnail", img2)])]),
        );
        m.insert(
            "fillGeometry".into(),
            KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(2))])]),
        );
        m.insert(
            "vectorData".into(),
            kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
        );
        m.insert(
            "textData".into(),
            kv_obj([(
                "glyphs",
                KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(1))])]),
            )]),
        );
        m.insert("blobRef".into(), KiwiValue::Bytes(vec![0, 1, 2]));
        m.insert(
            "blendMode".into(),
            KiwiValue::Enum("UNKNOWN_777".into(), 777),
        );
    }
    let mut nc_unchanged = kv_nc((1, 3), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut nc_unchanged {
        m.insert(
            "blendMode".into(),
            KiwiValue::Enum("UNKNOWN_888".into(), 888),
        );
    }
    let mut sp_src = WireMessageSplicer::new(&budget).unwrap();
    sp_src.push_node_change_value(schema, &nc_refs).unwrap();
    sp_src
        .push_node_change_value(schema, &nc_unchanged)
        .unwrap();
    for b in [b"s0".as_slice(), b"d1", b"s2"] {
        sp_src.push_blob_payload(schema, b).unwrap();
    }
    let (src, _rs) = sp_src.finish_compact_store(schema, &limits).unwrap();

    let res = compose_wire_stores(schema, &mut dst, schema, &src, true, &budget, &limits).unwrap();
    assert_eq!(res.blob_index_remap, BTreeMap::from([(0, 2), (2, 3)]));
    let rd = WireStoreReader::open(&dst, &budget, &limits).unwrap();
    let (d1, _r1) = rd
        .decode_primary_node_change(schema, &dst, WireGuid::new(1, 2), &budget, &limits)
        .unwrap()
        .unwrap();
    let p0 = &d1
        .field("fillPaints")
        .and_then(KiwiValue::as_array)
        .unwrap()[0];
    let g0 = &d1
        .field("fillGeometry")
        .and_then(KiwiValue::as_array)
        .unwrap()[0];
    let gl0 = &d1
        .field("textData")
        .unwrap()
        .field("glyphs")
        .and_then(KiwiValue::as_array)
        .unwrap()[0];
    assert_eq!(f_u32(p0.field("image").unwrap(), "dataBlob"), Some(2));
    assert_eq!(
        f_u32(p0.field("imageThumbnail").unwrap(), "dataBlob"),
        Some(3)
    );
    assert_eq!(f_u32(g0, "commandsBlob"), Some(3));
    assert_eq!(
        f_u32(d1.field("vectorData").unwrap(), "vectorNetworkBlob"),
        Some(2)
    );
    assert_eq!(f_u32(gl0, "commandsBlob"), Some(1));
    assert_eq!(
        d1.field("blobRef").and_then(KiwiValue::as_bytes),
        Some(&[0, 1, 2][..])
    );
    assert_eq!(
        d1.field("blendMode"),
        Some(&KiwiValue::Enum("UNKNOWN_777".into(), 777))
    );
    let (d2, _r2) = rd
        .decode_primary_node_change(schema, &dst, WireGuid::new(1, 3), &budget, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(
        d2.field("blendMode"),
        Some(&KiwiValue::Enum("UNKNOWN_888".into(), 888))
    );
    let mut custom = schema.clone();
    add_field(
        &mut custom,
        "NodeChange",
        "customBlob",
        KiwiFieldType::Int,
        false,
        9991,
    );
    add_field(
        &mut custom,
        "NodeChange",
        "extraBlobs",
        KiwiFieldType::Uint,
        true,
        9992,
    );
    add_field(
        &mut custom,
        "NodeChange",
        "numBlobRef",
        KiwiFieldType::Uint,
        false,
        9993,
    );
    let mut safe_nc = kv_nc((1, 4), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut safe_nc {
        m.insert("customBlob".into(), KiwiValue::Int(1));
        m.insert(
            "extraBlobs".into(),
            KiwiValue::Array(vec![KiwiValue::Uint(1), KiwiValue::Uint(99)]),
        );
        m.insert("numBlobRef".into(), KiwiValue::Uint(7));
    }
    let mut sp_safe = WireMessageSplicer::new(&budget).unwrap();
    sp_safe.push_node_change_value(&custom, &safe_nc).unwrap();
    for b in [b"s0".as_slice(), b"d1", b"s2"] {
        sp_safe.push_blob_payload(&custom, b).unwrap();
    }
    let src_safe = sp_safe.finish_compact_store(&custom, &limits).unwrap().0;
    let mut dst_safe = dst.clone();
    compose_wire_stores(
        &custom,
        &mut dst_safe,
        &custom,
        &src_safe,
        true,
        &budget,
        &limits,
    )
    .unwrap();
    let rd_safe = WireStoreReader::open(&dst_safe, &budget, &limits).unwrap();
    let (ds, _rsf) = rd_safe
        .decode_primary_node_change(&custom, &dst_safe, WireGuid::new(1, 4), &budget, &limits)
        .unwrap()
        .unwrap();
    assert_eq!(ds.field("customBlob"), Some(&KiwiValue::Int(1)));
    assert_eq!(
        ds.field("extraBlobs"),
        Some(&KiwiValue::Array(vec![
            KiwiValue::Uint(1),
            KiwiValue::Uint(99)
        ]))
    );
    assert_eq!(ds.field("numBlobRef"), Some(&KiwiValue::Uint(7)));
    drop(rd_safe);

    for (field, bad_val) in [
        ("customBlob", KiwiValue::Int(0)),
        (
            "extraBlobs",
            KiwiValue::Array(vec![KiwiValue::Uint(1), KiwiValue::Uint(2)]),
        ),
        ("numBlobRef", KiwiValue::Uint(0)),
    ] {
        let mut bad_nc = kv_nc((1, 5), "CREATED", "FRAME", None);
        if let KiwiValue::Object(m) = &mut bad_nc {
            m.insert(field.into(), bad_val);
        }
        let mut sp_bad = WireMessageSplicer::new(&budget).unwrap();
        sp_bad.push_node_change_value(&custom, &bad_nc).unwrap();
        for b in [b"s0".as_slice(), b"d1", b"s2"] {
            sp_bad.push_blob_payload(&custom, b).unwrap();
        }
        let src_bad = sp_bad.finish_compact_store(&custom, &limits).unwrap().0;
        let mut dst_bad = dst.clone();
        let err = compose_wire_stores(
            &custom,
            &mut dst_bad,
            &custom,
            &src_bad,
            true,
            &budget,
            &limits,
        );
        assert!(
            matches!(err, Err(DesignError::Codec(_))),
            "field {field} must fail closed"
        );
    }
}

#[test]
fn compose_preserves_blob_metadata_dedup_and_mixed_schema() {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let mut dst_schema = default_fig_schema().clone();
    dst_schema.defs[dst_schema.defs_by_name["Blob"]].kind = KiwiDefKind::Message;
    add_field(
        &mut dst_schema,
        "Blob",
        "tag",
        KiwiFieldType::String,
        false,
        2,
    );
    let mut src_schema = dst_schema.clone();
    {
        let bd = &mut src_schema.defs[src_schema.defs_by_name["Blob"]];
        let tag_idx = bd.fields_by_name["tag"];
        bd.fields_by_id.remove(&2);
        bd.fields[tag_idx].value = 9;
        bd.fields_by_id.insert(9, tag_idx);
    }
    add_field(
        &mut src_schema,
        "Blob",
        "srcOnlyMeta",
        KiwiFieldType::String,
        false,
        10,
    );
    let mk_blob = |bytes: &[u8], tag: &str, extra: Option<&str>| {
        let mut m = BTreeMap::from([
            ("bytes".into(), KiwiValue::Bytes(bytes.to_vec())),
            ("tag".into(), KiwiValue::String(tag.into())),
        ]);
        if let Some(e) = extra {
            m.insert("srcOnlyMeta".into(), KiwiValue::String(e.into()));
        }
        KiwiValue::Object(m)
    };
    let build_blobs = |sc: &KiwiSchema, id: u32, blobs: Vec<KiwiValue>| {
        let mut sp = WireMessageSplicer::new(&budget).unwrap();
        sp.push_node_change_value(sc, &kv_nc((1, id), "CREATED", "FRAME", None))
            .unwrap();
        for b in blobs {
            sp.push_blob_value_strict(sc, &b).unwrap();
        }
        sp.finish_compact_store(sc, &limits).unwrap().0
    };
    let mut dst = build_blobs(&dst_schema, 1, vec![mk_blob(b"same", "a", None)]);
    let src_same = build_blobs(&dst_schema, 2, vec![mk_blob(b"same", "b", None)]);
    let r_same = compose_wire_stores(
        &dst_schema,
        &mut dst,
        &dst_schema,
        &src_same,
        true,
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(
        (dst.blob_slices.len(), r_same.blob_index_remap),
        (2, BTreeMap::from([(0, 1)]))
    );

    let src_mix = build_blobs(
        &src_schema,
        3,
        vec![mk_blob(b"same", "b", None), mk_blob(b"same", "c", None)],
    );
    let r_mix = compose_wire_stores(
        &dst_schema,
        &mut dst,
        &src_schema,
        &src_mix,
        false,
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(
        (dst.blob_slices.len(), r_mix.blob_index_remap),
        (3, BTreeMap::from([(0, 1), (1, 2)]))
    );
    let rd = WireStoreReader::open(&dst, &budget, &limits).unwrap();
    let (b2, _br) = decode_message_with_limits(
        &dst_schema,
        "Blob",
        rd.blob_entry_bytes(&dst, 2).unwrap().unwrap(),
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(
        b2.field("bytes").and_then(KiwiValue::as_bytes),
        Some(&b"same"[..])
    );
    assert_eq!(b2.field("tag").and_then(KiwiValue::as_str), Some("c"));
    drop(rd);

    let src_drop = build_blobs(
        &src_schema,
        4,
        vec![mk_blob(b"x", "t", Some("must-not-drop"))],
    );
    assert!(matches!(
        compose_wire_stores(
            &dst_schema,
            &mut dst,
            &src_schema,
            &src_drop,
            false,
            &budget,
            &limits
        ),
        Err(DesignError::Codec(_))
    ));
}
