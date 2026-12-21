use super::*;
use crate::kiwi::schema_table::{encode_message, try_default_fig_schema};
use crate::kiwi::wire::DEFLATE_ENCODE_SCRATCH_BYTES;

fn kv_guid(s: u32, l: u32) -> KiwiValue {
    KiwiValue::Object(BTreeMap::from([
        ("sessionID".into(), KiwiValue::Uint(s)),
        ("localID".into(), KiwiValue::Uint(l)),
    ]))
}

pub(super) fn kv_nc(
    g: (u32, u32),
    phase: &str,
    ty: &str,
    parent: Option<((u32, u32), &str)>,
) -> KiwiValue {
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

pub(super) fn kv_obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

pub(super) fn assert_peak_err<T>(res: DesignResult<T>) {
    assert!(matches!(
        res,
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
}

#[test]
fn scan_build_and_parent_index_tombstone_and_limits() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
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
    let rd = WireStoreReader::open(schema, &store, &budget, &limits).unwrap();
    assert_eq!(
        (
            rd.blob_payload(&store, 0).unwrap(),
            rd.blob_payload(&store, 1).unwrap()
        ),
        (Some(&[1, 2, 3][..]), Some(&[4, 5][..]))
    );
    let g1 = rd
        .node_slice_bytes(&store, WireGuid::new(1, 1))
        .collect::<DesignResult<Vec<_>>>()
        .unwrap();
    let g2 = rd
        .node_slice_bytes(&store, WireGuid::new(1, 2))
        .collect::<DesignResult<Vec<_>>>()
        .unwrap();
    assert_eq!(scan_parent_index(schema, g1[0]).unwrap(), None);
    assert_eq!(
        scan_parent_index(schema, g2[0]).unwrap(),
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
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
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
    let rd = WireStoreReader::open(schema, &store, &budget, &limits).unwrap();
    assert!(budget.peak_bytes() >= DEFLATE_INFLATE_SCRATCH_BYTES + rd.raw_message.capacity());
    assert_eq!(budget.current_bytes(), rd.raw_message.capacity());
    drop(rd);
    assert_eq!(budget.current_bytes(), 0);
    let tight = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES + raw.len() - 1);
    assert_peak_err(WireStoreReader::open(schema, &store, &tight, &limits));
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
            WireStoreReader::open(schema, bad, &budget, &limits),
            Err(DesignError::Codec(_))
        ));
    }
}

#[test]
fn splicer_verbatim_roundtrip_and_deflate_scratch() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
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
    let rd = WireStoreReader::open(schema, &s1, &budget, &limits).unwrap();
    let mut sp2 = WireMessageSplicer::new(&budget).unwrap();
    for &hr in &s1.header_field_ranges {
        sp2.push_header_field_raw(rd.slice(hr).unwrap()).unwrap();
    }
    for b in rd.node_slice_bytes(&s1, WireGuid::new(2, 1)) {
        sp2.push_node_change_raw(b.unwrap()).unwrap();
    }
    sp2.push_blob_entry_raw(rd.blob_entry_bytes(&s1, 0).unwrap().unwrap())
        .unwrap();
    let (s2, r2) = sp2.finish_compact_store(schema, &limits).unwrap();
    assert_eq!(s1.data_sha256, s2.data_sha256);
    drop((rd, r1, r2));
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn scan_duplicate_guid_geometric_growth_under_tight_budget() {
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
    let dup_guid = WireGuid::new(1, 7);
    let encode_dups = |count: usize| {
        let records = (0..count)
            .map(|_| kv_nc((1, 7), "CREATED", "FRAME", None))
            .collect();
        encode_message(
            schema,
            "Message",
            &kv_obj([("nodeChanges", KiwiValue::Array(records))]),
        )
        .unwrap()
    };

    let raw_unique = encode_message(
        schema,
        "Message",
        &kv_obj([(
            "nodeChanges",
            KiwiValue::Array(
                (1..=10_u32)
                    .map(|i| kv_nc((1, i), "CREATED", "FRAME", None))
                    .collect(),
            ),
        )]),
    )
    .unwrap();
    let unique_scan = scan_message_wire(
        schema,
        &raw_unique,
        &RequestMemoryBudget::default(),
        &limits,
    )
    .unwrap();
    assert!(unique_scan.node_slices.values().all(|v| v.capacity() == 1));
    drop(unique_scan);

    let raw_128 = encode_dups(128);
    let probe = RequestMemoryBudget::default();
    let scanned = scan_message_wire(schema, &raw_128, &probe, &limits).unwrap();
    assert_eq!(scanned.total_node_changes, 128);
    assert_eq!(scanned.node_slices[&dup_guid].len(), 128);
    assert_eq!(scanned.node_slices[&dup_guid].capacity(), 128);
    let used = scanned.reservation.bytes();
    let btree_overhead = btree_first_leaf_bytes::<WireGuid, Vec<WireNodeSlice>>()
        + btree_entry_bytes::<WireGuid, Vec<WireNodeSlice>>();
    assert_eq!(
        used,
        btree_overhead + 128 * std::mem::size_of::<WireNodeSlice>()
    );
    drop(scanned);
    assert_eq!(probe.current_bytes(), 0);

    let tight_ok = RequestMemoryBudget::new(used);
    let scanned_ok = scan_message_wire(schema, &raw_128, &tight_ok, &limits).unwrap();
    assert_eq!(scanned_ok.node_slices[&dup_guid].len(), 128);
    drop(scanned_ok);
    assert_eq!(tight_ok.current_bytes(), 0);

    let tight_fail = RequestMemoryBudget::new(used - 1);
    assert_peak_err(scan_message_wire(schema, &raw_128, &tight_fail, &limits));
    assert_eq!(tight_fail.current_bytes(), 0);

    let raw_90 = encode_dups(90);
    let exact_90 = btree_overhead + 90 * std::mem::size_of::<WireNodeSlice>();
    assert!(exact_90 < used);
    let capped_budget = RequestMemoryBudget::new(exact_90);
    let scanned_90 = scan_message_wire(schema, &raw_90, &capped_budget, &limits).unwrap();
    assert_eq!(scanned_90.node_slices[&dup_guid].len(), 90);
    drop(scanned_90);
    assert_eq!(capped_budget.current_bytes(), 0);
}

#[test]
fn reader_open_rejects_tampered_index_and_trailing_bytes() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let raw = encode_message(
        schema,
        "Message",
        &kv_obj([
            ("sessionID", KiwiValue::Uint(42)),
            (
                "nodeChanges",
                KiwiValue::Array(vec![
                    kv_nc((1, 1), "CREATED", "FRAME", None),
                    kv_nc((1, 2), "CREATED", "FRAME", None),
                    kv_nc((1, 2), "REMOVED", "FRAME", None),
                ]),
            ),
            (
                "blobs",
                KiwiValue::Array(vec![kv_obj([("bytes", KiwiValue::Bytes(vec![9, 8, 7]))])]),
            ),
        ]),
    )
    .unwrap();
    let mut raw_trailing = raw.clone();
    raw_trailing.push(0xAA);
    assert!(matches!(
        scan_message_wire(schema, &raw_trailing, &budget, &limits),
        Err(DesignError::Codec(_))
    ));

    let (store, res) = build_compact_wire_store(schema, &raw, &budget, &limits).unwrap();
    let g1 = WireGuid::new(1, 1);
    let g2 = WireGuid::new(1, 2);

    let mut flipped = store.clone();
    flipped.node_slices.get_mut(&g2).unwrap()[1].is_removed = false;

    let mut swapped = store.clone();
    let v1 = swapped.node_slices.remove(&g1).unwrap();
    let v2 = swapped.node_slices.remove(&g2).unwrap();
    swapped.node_slices.insert(g1, v2);
    swapped.node_slices.insert(g2, v1);

    let mut dropped = store.clone();
    dropped.node_slices.get_mut(&g2).unwrap().pop();

    let mut shifted = store.clone();
    shifted.node_slices.get_mut(&g1).unwrap()[0].range = store.node_slices[&g2][0].range;

    let mut extra_slice = store.clone();
    let dup = extra_slice.node_slices[&g1][0];
    extra_slice.node_slices.insert(
        WireGuid::new(9, 9),
        vec![WireNodeSlice {
            record_order: 99,
            ..dup
        }],
    );

    let mut empty_vec = store.clone();
    empty_vec
        .node_slices
        .insert(WireGuid::new(9, 8), Vec::new());

    let mut unsorted = store.clone();
    unsorted.node_slices.get_mut(&g2).unwrap().reverse();

    let mut bad_blob = store.clone();
    bad_blob.blob_slices[0].payload_range.len -= 1;

    let mut bad_header = store.clone();
    bad_header.header_field_ranges[0].len = 1;

    for (label, bad) in [
        ("flipped is_removed", &flipped),
        ("swapped GUID", &swapped),
        ("dropped slice", &dropped),
        ("shifted offset", &shifted),
        ("extra slice", &extra_slice),
        ("empty slice vec", &empty_vec),
        ("unsorted record_order", &unsorted),
        ("tampered blob slice", &bad_blob),
        ("tampered header range", &bad_header),
    ] {
        assert_eq!(bad.data_sha256, store.data_sha256);
        assert!(
            matches!(
                WireStoreReader::open(schema, bad, &budget, &limits),
                Err(DesignError::Codec(_))
            ),
            "tampered case `{label}` must be rejected"
        );
    }
    assert_eq!(budget.current_bytes(), res.bytes());
}

#[test]
fn node_slice_bytes_borrows_without_budget_and_primary_slice() {
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
    let raw = encode_message(
        schema,
        "Message",
        &kv_obj([(
            "nodeChanges",
            KiwiValue::Array(vec![
                kv_nc((1, 1), "CREATED", "FRAME", None),
                kv_nc((1, 1), "REMOVED", "FRAME", None),
                kv_nc((1, 2), "REMOVED", "FRAME", None),
            ]),
        )]),
    )
    .unwrap();
    let (store, _sres) =
        build_compact_wire_store(schema, &raw, &RequestMemoryBudget::default(), &limits).unwrap();
    let budget = RequestMemoryBudget::default();
    let rd = WireStoreReader::open(schema, &store, &budget, &limits).unwrap();
    let peak_after_open = budget.peak_bytes();
    let cur_after_open = budget.current_bytes();

    let iter = rd.node_slice_bytes(&store, WireGuid::new(1, 1));
    assert_eq!(iter.len(), 2);
    let forward = iter.collect::<DesignResult<Vec<_>>>().unwrap();
    let reversed = rd
        .node_slice_bytes(&store, WireGuid::new(1, 1))
        .rev()
        .collect::<DesignResult<Vec<_>>>()
        .unwrap();
    assert_eq!(forward.len(), 2);
    assert_eq!(reversed, vec![forward[1], forward[0]]);
    assert_eq!(rd.node_slice_bytes(&store, WireGuid::new(9, 9)).len(), 0);
    assert_eq!(
        rd.primary_node_slice_bytes(&store, WireGuid::new(1, 1))
            .unwrap(),
        Some(forward[0])
    );
    let removed_only = rd
        .node_slice_bytes(&store, WireGuid::new(1, 2))
        .next()
        .transpose()
        .unwrap();
    assert_eq!(
        rd.primary_node_slice_bytes(&store, WireGuid::new(1, 2))
            .unwrap(),
        removed_only
    );
    assert_eq!(
        rd.primary_node_slice_bytes(&store, WireGuid::new(9, 9))
            .unwrap(),
        None
    );
    assert_eq!(budget.peak_bytes(), peak_after_open);
    assert_eq!(budget.current_bytes(), cur_after_open);
    drop(rd);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn reader_open_rejects_trailing_compressed_bytes() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let raw = encode_message(
        schema,
        "Message",
        &kv_obj([(
            "nodeChanges",
            KiwiValue::Array(vec![kv_nc((1, 5), "CREATED", "FRAME", None)]),
        )]),
    )
    .unwrap();
    let (mut store, res) = build_compact_wire_store(schema, &raw, &budget, &limits).unwrap();
    store.message_deflated.push(0xAA);
    assert!(matches!(
        WireStoreReader::open(schema, &store, &budget, &limits),
        Err(DesignError::Codec(_))
    ));
    assert_eq!(budget.current_bytes(), res.bytes());
}

#[test]
fn missing_node_changes_field_is_tracked_and_rejected_when_required() {
    let (schema, budget, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        RequestMemoryBudget::default(),
        DesignLimits::default(),
    );
    let missing_raw = encode_message(
        schema,
        "Message",
        &kv_obj([("sessionID", KiwiValue::Uint(7))]),
    )
    .unwrap();
    let scanned_missing = scan_message_wire(schema, &missing_raw, &budget, &limits).unwrap();
    assert!(!scanned_missing.has_node_changes_field);
    drop(scanned_missing);
    assert!(matches!(
        build_compact_wire_store_requiring_node_changes(schema, &missing_raw, &budget, &limits),
        Err(DesignError::Codec(_))
    ));
    assert_eq!(budget.current_bytes(), 0);

    let empty_raw = encode_message(
        schema,
        "Message",
        &kv_obj([("nodeChanges", KiwiValue::Array(Vec::new()))]),
    )
    .unwrap();
    let scanned_empty = scan_message_wire(schema, &empty_raw, &budget, &limits).unwrap();
    assert!(scanned_empty.has_node_changes_field);
    drop(scanned_empty);
    let (_store, res) =
        build_compact_wire_store_requiring_node_changes(schema, &empty_raw, &budget, &limits)
            .unwrap();
    drop(res);
    assert_eq!(budget.current_bytes(), 0);
}
