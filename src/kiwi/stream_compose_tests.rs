use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use super::tests::{assert_peak_err, kv_nc, kv_obj};
use super::*;
use crate::ir::{DerivedTextData, DerivedTextGlyph, PreservedFigData, RawBlobRef, RawWireField};
use crate::kiwi::schema_table::KiwiField;
use crate::kiwi::schema_table::{
    encode_binary_schema, encode_field_with_budget, transcode_value_between_schemas_with_budget,
    try_default_fig_schema,
};
use crate::kiwi::wire::DEFLATE_ENCODE_SCRATCH_BYTES;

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

fn mk_raw_blob(index: u32, payload: &[u8]) -> RawBlobRef {
    RawBlobRef {
        index,
        sha256: sha256_hex(payload),
        bytes_b64: BASE64_STANDARD.encode(payload),
    }
}

fn build_store(
    sc: &KiwiSchema,
    nodes: &[KiwiValue],
    blobs: &[&[u8]],
    b: &RequestMemoryBudget,
    l: &DesignLimits,
) -> CompactWireStore {
    let mut sp = WireMessageSplicer::new(b).unwrap();
    for n in nodes {
        sp.push_node_change_value(sc, n).unwrap();
    }
    for bl in blobs {
        sp.push_blob_payload(sc, bl).unwrap();
    }
    sp.finish_compact_store(sc, l).unwrap().0
}

fn renumber_field(sc: &mut KiwiSchema, def: &str, name: &str, new_id: u32) {
    let d = &mut sc.defs[sc.defs_by_name[def]];
    let idx = d.fields_by_name[name];
    let old = d.fields[idx].value;
    d.fields_by_id.remove(&old);
    d.fields[idx].value = new_id;
    d.fields_by_id.insert(new_id, idx);
}

#[test]
fn compose_wire_stores_dedup_remap_and_mixed_schema() {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let dst_schema = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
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
    let mut dst = build_store(
        &dst_schema,
        &[kv_nc((1, 1), "CREATED", "FRAME", None)],
        &[b"a", b"b"],
        &budget,
        &limits,
    );
    let same = build_store(
        &dst_schema,
        &[
            kv_nc((1, 1), "CREATED", "FRAME", None),
            kv_nc((1, 9), "CREATED", "FRAME", None),
        ],
        &[b"a"],
        &budget,
        &limits,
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
    let src = build_store(&src_schema, &[src_nc], &[b"b", b"c"], &budget, &limits);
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
    let rd = WireStoreReader::open(&dst_schema, &dst, &budget, &limits).unwrap();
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
        build_store(&src_schema, &[bad_f], &[], &budget, &limits),
        build_store(
            &src_schema,
            &[kv_nc((1, 4), "CREATED", "ONLY_IN_SRC", None)],
            &[],
            &budget,
            &limits,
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
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
    let run =
        |d: &mut CompactWireStore, s: &CompactWireStore, same: bool, b: &RequestMemoryBudget| {
            compose_wire_stores(schema, d, schema, s, same, b, &limits)
        };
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
    assert_peak_err(run(&mut empty_dst, &src_big, true, &tight_fast));
    assert!(empty_dst.is_empty() && tight_fast.current_bytes() == 0);
    let ok_fast = RequestMemoryBudget::new(src_big.estimated_heap_bytes());
    run(&mut empty_dst, &src_big, true, &ok_fast).unwrap();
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

    let dst_mix = build_store(
        schema,
        &[kv_nc((1, 1), "CREATED", "FRAME", None)],
        &[b"d"],
        &full,
        &limits,
    );
    let big_zero = vec![0_u8; 300 * 1024];
    let src_mix = build_store(
        schema,
        &[kv_nc((1, 2), "CREATED", "FRAME", None)],
        &[&big_zero],
        &full,
        &limits,
    );
    let open_floor = DEFLATE_INFLATE_SCRATCH_BYTES
        + dst_mix.message_uncompressed_len as usize
        + src_mix.message_uncompressed_len as usize;
    let probe_mix = RequestMemoryBudget::default();
    run(&mut dst_mix.clone(), &src_mix, false, &probe_mix).unwrap();
    assert_eq!(probe_mix.current_bytes(), 0);
    let mix_peak = probe_mix.peak_bytes();
    assert!(mix_peak > open_floor + 640);
    assert!(mix_peak > DEFLATE_ENCODE_SCRATCH_BYTES + src_mix.message_uncompressed_len as usize);
    let tight_mix = RequestMemoryBudget::new(mix_peak - 1);
    assert_peak_err(run(&mut dst_mix.clone(), &src_mix, false, &tight_mix));
    assert_eq!(tight_mix.current_bytes(), 0);
    let ok_mix = RequestMemoryBudget::new(mix_peak);
    run(&mut dst_mix.clone(), &src_mix, false, &ok_mix).unwrap();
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
    run(&mut dst_probe, &src_merge, true, &probe).unwrap();
    assert_eq!(probe.current_bytes(), 0);
    // Staging peak must exceed compression ceiling so splicer buffers are proven charged.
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
    assert_peak_err(run(&mut dst_orig.clone(), &src_merge, true, &tight_merge));
    assert_eq!(tight_merge.current_bytes(), 0);
    let ok_same = RequestMemoryBudget::new(probe.peak_bytes());
    run(&mut dst_orig.clone(), &src_merge, true, &ok_same).unwrap();
    assert_eq!(ok_same.current_bytes(), 0);
}

#[test]
fn compose_remaps_schema_aware_blob_fields_and_preserves_unknown_enums() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let mut dst = build_store(
        schema,
        &[kv_nc((1, 1), "CREATED", "FRAME", None)],
        &[b"d0", b"d1"],
        &budget,
        &limits,
    );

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
    let src = build_store(
        schema,
        &[nc_refs, nc_unchanged],
        &[b"s0", b"d1", b"s2"],
        &budget,
        &limits,
    );

    let res = compose_wire_stores(schema, &mut dst, schema, &src, true, &budget, &limits).unwrap();
    assert_eq!(res.blob_index_remap, BTreeMap::from([(0, 2), (2, 3)]));
    let rd = WireStoreReader::open(schema, &dst, &budget, &limits).unwrap();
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
    let src_safe = build_store(
        &custom,
        &[safe_nc],
        &[b"s0", b"d1", b"s2"],
        &budget,
        &limits,
    );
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
    let rd_safe = WireStoreReader::open(&custom, &dst_safe, &budget, &limits).unwrap();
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
        let src_bad = build_store(&custom, &[bad_nc], &[b"s0", b"d1", b"s2"], &budget, &limits);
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
    let mut dst_schema = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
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
    renumber_field(&mut src_schema, "Blob", "tag", 9);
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
    let rd = WireStoreReader::open(&dst_schema, &dst, &budget, &limits).unwrap();
    let (b2, _br) = decode_message_exact_with_limits(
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

#[test]
fn compose_preserved_adopts_empty_dst_and_remaps_extra_blobs_and_derived_text() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let schema_blob = encode_binary_schema(schema).unwrap();
    let src_store = build_store(
        schema,
        &[kv_nc((1, 1), "CREATED", "FRAME", None)],
        &[b"wire-0"],
        &budget,
        &limits,
    );

    let mut dst = PreservedFigData::default();
    let src = PreservedFigData {
        schema_blob: schema_blob.clone(),
        container_version: 21,
        wire_store: src_store,
        extra_blobs: BTreeMap::from([(1, mk_raw_blob(1, b"extra-1"))]),
        ..PreservedFigData::default()
    };
    let r1 = compose_preserved_wire_stores(&mut dst, &src, &budget, &limits).unwrap();
    assert_eq!(dst.schema_blob, schema_blob);
    assert_eq!(dst.container_version, 21);
    assert_eq!(dst.wire_store, src.wire_store);
    assert_eq!(dst.extra_blobs, src.extra_blobs);
    assert_eq!(
        (r1.appended_nodes, r1.blob_index_remap.is_empty()),
        (1, true)
    );
    assert_eq!(budget.current_bytes(), 0);

    let src2 = PreservedFigData {
        schema_blob,
        container_version: 21,
        extra_blobs: BTreeMap::from([
            (0, mk_raw_blob(0, b"collides-wire")),
            (1, mk_raw_blob(1, b"collides-extra")),
            (5, mk_raw_blob(5, b"extra-1")),
            (9, mk_raw_blob(9, b"free-9")),
        ]),
        ..PreservedFigData::default()
    };
    let r2 = compose_preserved_wire_stores(&mut dst, &src2, &budget, &limits).unwrap();
    assert_eq!(
        r2.blob_index_remap,
        BTreeMap::from([(0, 2), (1, 3), (5, 1)])
    );
    assert_eq!(dst.extra_blobs[&2].index, 2);
    assert_eq!(dst.extra_blobs[&3].index, 3);
    assert_eq!(dst.extra_blobs[&9].index, 9);
    assert!(!dst.extra_blobs.contains_key(&5));
    assert_eq!(budget.current_bytes(), 0);

    let dt_val = kv_obj([(
        "glyphs",
        KiwiValue::Array(vec![
            kv_obj([("commandsBlob", KiwiValue::Uint(0))]),
            kv_obj([("commandsBlob", KiwiValue::Uint(5))]),
        ]),
    )]);
    let (raw_dt, raw_dt_res) =
        encode_message_with_budget(schema, "DerivedTextData", &dt_val, &budget).unwrap();
    drop(raw_dt_res);
    let mut dt = DerivedTextData {
        glyphs: vec![
            DerivedTextGlyph {
                commands_blob: 0,
                ..DerivedTextGlyph::default()
            },
            DerivedTextGlyph {
                commands_blob: 5,
                ..DerivedTextGlyph::default()
            },
        ],
        glyph_blobs: vec![0, 5, 9],
        raw_kiwi_bytes: raw_dt,
        truncation_start_index: None,
        is_blank_layout: false,
        ..DerivedTextData::default()
    };
    assert!(
        remap_derived_text_blobs(schema, &mut dt, &r2.blob_index_remap, &budget, &limits).unwrap()
    );
    assert_eq!(
        (dt.glyphs[0].commands_blob, dt.glyphs[1].commands_blob),
        (2, 1)
    );
    assert_eq!(dt.glyph_blobs, vec![2, 1, 9]);
    let (dec_dt, dec_dt_res) = decode_message_exact_with_limits(
        schema,
        "DerivedTextData",
        &dt.raw_kiwi_bytes,
        &budget,
        &limits,
    )
    .unwrap();
    let glyphs = dec_dt
        .field("glyphs")
        .and_then(KiwiValue::as_array)
        .unwrap();
    assert_eq!(f_u32(&glyphs[0], "commandsBlob"), Some(2));
    assert_eq!(f_u32(&glyphs[1], "commandsBlob"), Some(1));
    drop((dec_dt, dec_dt_res));

    let vd_field = schema.field_of("NodeChange", "vectorData").unwrap();
    let (vd_bytes, vd_res) = encode_field_with_budget(
        schema,
        vd_field,
        &kv_obj([("vectorNetworkBlob", KiwiValue::Uint(1))]),
        &budget,
    )
    .unwrap();
    drop(vd_res);
    let mut raw_field = RawWireField {
        kiwi_bytes: vd_bytes,
    };
    assert!(
        remap_raw_wire_field_blobs(
            schema,
            "vectorData",
            &mut raw_field,
            &r2.blob_index_remap,
            &budget,
            &limits
        )
        .unwrap()
    );
    let (dec_vd, dec_vd_res) = decode_message_exact_with_limits(
        schema,
        "VectorData",
        &raw_field.kiwi_bytes,
        &budget,
        &limits,
    )
    .unwrap();
    assert_eq!(f_u32(&dec_vd, "vectorNetworkBlob"), Some(3));
    drop((dec_vd, dec_vd_res));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn compose_preserved_materializes_dst_extra_and_remaps_src_extra_in_nodes() {
    let (sc, b, l) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let sb = encode_binary_schema(sc).unwrap();
    let mut dst = PreservedFigData {
        schema_blob: sb.clone(),
        wire_store: build_store(
            sc,
            &[kv_nc((1, 1), "CREATED", "FRAME", None)],
            &[b"dw0"],
            &b,
            &l,
        ),
        extra_blobs: BTreeMap::from([(1, mk_raw_blob(1, b"de1"))]),
        ..PreservedFigData::default()
    };
    let mut src_nc = kv_nc((1, 2), "CREATED", "FRAME", None);
    if let KiwiValue::Object(m) = &mut src_nc {
        m.insert(
            "vectorData".into(),
            kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
        );
        m.insert(
            "fillGeometry".into(),
            KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(2))])]),
        );
    }
    let src = PreservedFigData {
        schema_blob: sb,
        wire_store: build_store(sc, &[src_nc], &[b"sw0"], &b, &l),
        extra_blobs: BTreeMap::from([(2, mk_raw_blob(2, b"se2"))]),
        ..PreservedFigData::default()
    };
    let res = compose_preserved_wire_stores(&mut dst, &src, &b, &l).unwrap();
    assert_eq!(
        (res.appended_nodes, res.blob_index_remap),
        (1, BTreeMap::from([(0, 2), (2, 3)]))
    );
    assert!(dst.extra_blobs.is_empty() && dst.wire_store.blob_count() == 4);
    let rd = WireStoreReader::open(sc, &dst.wire_store, &b, &l).unwrap();
    for (i, exp) in [
        (0, &b"dw0"[..]),
        (1, &b"de1"[..]),
        (2, &b"sw0"[..]),
        (3, &b"se2"[..]),
    ] {
        assert_eq!(rd.blob_payload(&dst.wire_store, i).unwrap(), Some(exp));
    }
    let (dec, _dr) = rd
        .decode_primary_node_change(sc, &dst.wire_store, WireGuid::new(1, 2), &b, &l)
        .unwrap()
        .unwrap();
    assert_eq!(
        f_u32(dec.field("vectorData").unwrap(), "vectorNetworkBlob"),
        Some(2)
    );
    assert_eq!(
        f_u32(
            &dec.field("fillGeometry")
                .and_then(KiwiValue::as_array)
                .unwrap()[0],
            "commandsBlob"
        ),
        Some(3)
    );
    drop((dec, _dr, rd));
    assert_eq!(b.current_bytes(), 0);
}

#[test]
fn transcode_and_remap_overlays_across_mixed_schemas() {
    let (b, l) = (RequestMemoryBudget::default(), DesignLimits::default());
    let ds = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
    let mut ss = ds.clone();
    renumber_field(&mut ss, "DerivedTextData", "glyphs", 777);
    renumber_field(&mut ss, "VectorData", "vectorNetworkBlob", 778);
    add_field(
        &mut ss,
        "NodeChange",
        "srcOnlyRaw",
        KiwiFieldType::String,
        false,
        9999,
    );
    let remap = BTreeMap::from([(0_u32, 4_u32)]);
    let dt_val = kv_obj([(
        "glyphs",
        KiwiValue::Array(vec![kv_obj([("commandsBlob", KiwiValue::Uint(0))])]),
    )]);
    let (dt_bytes, dtr) = encode_message_with_budget(&ss, "DerivedTextData", &dt_val, &b).unwrap();
    drop(dtr);
    let mut dt = DerivedTextData {
        glyphs: vec![DerivedTextGlyph {
            commands_blob: 0,
            ..DerivedTextGlyph::default()
        }],
        glyph_blobs: vec![0],
        raw_kiwi_bytes: dt_bytes,
        truncation_start_index: None,
        is_blank_layout: false,
        ..DerivedTextData::default()
    };
    assert!(transcode_and_remap_derived_text(&ss, &ds, false, &mut dt, &remap, &b, &l).unwrap());
    assert_eq!(
        (dt.glyphs[0].commands_blob, dt.glyph_blobs.as_slice()),
        (4, &[4][..])
    );
    let (dec_dt, r0) =
        decode_message_exact_with_limits(&ds, "DerivedTextData", &dt.raw_kiwi_bytes, &b, &l)
            .unwrap();
    assert_eq!(
        f_u32(
            &dec_dt
                .field("glyphs")
                .and_then(KiwiValue::as_array)
                .unwrap()[0],
            "commandsBlob"
        ),
        Some(4)
    );
    drop((dec_dt, r0));
    let (vd_b, r1) = encode_field_with_budget(
        &ss,
        ss.field_of("NodeChange", "vectorData").unwrap(),
        &kv_obj([("vectorNetworkBlob", KiwiValue::Uint(0))]),
        &b,
    )
    .unwrap();
    drop(r1);
    let mut raw_vd = RawWireField { kiwi_bytes: vd_b };
    assert!(
        transcode_and_remap_raw_wire_field(
            &ss,
            &ds,
            false,
            "vectorData",
            &mut raw_vd,
            &remap,
            &b,
            &l
        )
        .unwrap()
    );
    let (dec_vd, r2) =
        decode_message_exact_with_limits(&ds, "VectorData", &raw_vd.kiwi_bytes, &b, &l).unwrap();
    assert_eq!(f_u32(&dec_vd, "vectorNetworkBlob"), Some(4));
    drop((dec_vd, r2));
    let (bad_b, r3) = encode_field_with_budget(
        &ss,
        ss.field_of("NodeChange", "srcOnlyRaw").unwrap(),
        &KiwiValue::String("x".into()),
        &b,
    )
    .unwrap();
    drop(r3);
    let mut raw_bad = RawWireField { kiwi_bytes: bad_b };
    let err = transcode_and_remap_raw_wire_field(
        &ss,
        &ds,
        false,
        "srcOnlyRaw",
        &mut raw_bad,
        &BTreeMap::new(),
        &b,
        &l,
    );
    assert!(matches!(err, Err(DesignError::Codec(_))));
    assert_eq!(b.current_bytes(), 0);
}
