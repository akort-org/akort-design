use std::collections::BTreeMap;
use std::path::Path;

use akort_design::error::DesignError;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, NodeId, NodeKind, NodeRecord, PageMeta,
    PreservedFigData, RawBlobRef, WireGuid,
};
use akort_design::kiwi::{
    ByteReader, ByteWriter, DEFLATE_ENCODE_SCRATCH_BYTES, DEFLATE_INFLATE_SCRATCH_BYTES,
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler, KiwiValue, WireStoreReader,
    ZipWriteEntry, build_compact_wire_store, compile_fig_with_budget, compress_raw_deflate,
    compress_raw_deflate_with_budget, decode_binary_schema, decode_binary_schema_with_budget,
    decode_fig_container, decode_fig_container_with_budget, decode_message,
    decode_message_with_budget, decompress_raw_deflate_with_budget, encode_fig_container,
    encode_message, import_fig_with_budget, read_zip_archive, try_default_fig_schema,
    validate_zstd_frame_header, write_zip_archive,
};
use akort_design::limits::{
    DesignLimits, MAX_FIG_INPUT_BYTES, MAX_KIWI_DECOMPRESSED_BYTES, MAX_NODE_CHANGES,
    MAX_ZIP_ENTRIES, MAX_ZIP_UNCOMPRESSED_BYTES, MAX_ZSTD_WINDOW_BYTES, RequestMemoryBudget,
};
use akort_design::traits::FigCompiler;

use crate::common::{KITCHEN_SINK_FIG_BYTES, sha256_hex};

#[test]
fn security_limits_and_malformed_inputs_never_panic() {
    let compiler = KiwiFigCompiler::new();

    // 1. Oversized input > MAX_FIG_INPUT_BYTES
    let oversized = vec![0_u8; MAX_FIG_INPUT_BYTES + 1];
    assert!(matches!(
        compiler.import_fig(&oversized),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));

    // Oversized Zstd window header: exp=14 => 1 << 24 = 16 MiB > MAX_ZSTD_WINDOW_BYTES (8 MiB).
    let bad_zstd_window = [0x28_u8, 0xb5, 0x2f, 0xfd, 0x00, 14 << 3];
    assert!(matches!(
        validate_zstd_frame_header(
            &bad_zstd_window,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZSTD_WINDOW_BYTES",
            ..
        })
    ));

    // Embed bad zstd window as chunk 1 of a fig-kiwi container
    let schema_deflated = compress_raw_deflate(KIWI_SCHEMA_BIN).expect("deflate schema");
    let mut bad_container = Vec::new();
    bad_container.extend_from_slice(b"fig-kiwi");
    bad_container.extend_from_slice(&FIG_KIWI_DEFAULT_VERSION.to_le_bytes());
    bad_container.extend_from_slice(&(schema_deflated.len() as u32).to_le_bytes());
    bad_container.extend_from_slice(&schema_deflated);
    bad_container.extend_from_slice(&(bad_zstd_window.len() as u32).to_le_bytes());
    bad_container.extend_from_slice(&bad_zstd_window);
    assert!(matches!(
        compiler.import_fig(&bad_container),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZSTD_WINDOW_BYTES",
            ..
        })
    ));

    // 3. ZIP bomb (> MAX_ZIP_UNCOMPRESSED_BYTES)
    let bomb_raw = vec![0_u8; MAX_ZIP_UNCOMPRESSED_BYTES + 4096];
    let mut bomb_entries = BTreeMap::new();
    bomb_entries.insert(
        "canvas.fig".to_owned(),
        ZipWriteEntry {
            data: bomb_raw,
            deflate: true,
        },
    );
    let bomb_zip = write_zip_archive(&bomb_entries).expect("write bomb zip");
    assert!(bomb_zip.len() < MAX_FIG_INPUT_BYTES);
    assert!(matches!(
        read_zip_archive(&bomb_zip),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_UNCOMPRESSED_BYTES",
            ..
        })
    ));

    // 4. ZIP entry count > MAX_ZIP_ENTRIES (crafted EOCD declaring MAX_ZIP_ENTRIES + 1)
    let mut many_entries_zip = Vec::new();
    many_entries_zip.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    let over_count = (MAX_ZIP_ENTRIES + 1) as u16;
    many_entries_zip.extend_from_slice(&over_count.to_le_bytes());
    many_entries_zip.extend_from_slice(&over_count.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u32.to_le_bytes());
    many_entries_zip.extend_from_slice(&0_u16.to_le_bytes());
    assert!(matches!(
        read_zip_archive(&many_entries_zip),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZIP_ENTRIES",
            ..
        })
    ));

    // 5. Truncated / corrupt Kiwi streams & containers return Err without panicking
    let corrupt_samples: &[&[u8]] = &[
        b"",
        b"not-a-fig-file",
        b"fig-kiwi",
        b"fig-kiwi\x65\x00\x00\x00\xff\xff\xff\x7f",
        b"PK\x03\x04truncated",
    ];
    for sample in corrupt_samples {
        assert!(matches!(
            compiler.import_fig(sample),
            Err(DesignError::Codec(_) | DesignError::LimitExceeded { .. })
        ));
    }

    // Corrupt varint / unterminated string / truncated byte array
    let mut r_varint = ByteReader::new(&[0xff, 0xff, 0xff, 0xff, 0xff]);
    assert!(matches!(
        r_varint.read_var_uint(),
        Err(DesignError::Codec(_))
    ));

    let mut r_str = ByteReader::new(b"unterminated");
    assert!(matches!(r_str.read_string(), Err(DesignError::Codec(_))));

    let mut r_arr = ByteReader::new(&[100, 1, 2, 3]);
    assert!(matches!(
        r_arr.read_byte_array(),
        Err(DesignError::Codec(_))
    ));

    // Malicious huge array length inside Kiwi Message must fail cleanly without OOM
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    // Field 4 = nodeChanges (NodeChange[]), followed by varuint 0x0fffffff (268M elements)
    let malicious_msg = [4_u8, 0xff, 0xff, 0xff, 0x7f];
    assert!(matches!(
        decode_message(schema, "Message", &malicious_msg),
        Err(DesignError::Codec(_) | DesignError::LimitExceeded { .. })
    ));

    // Container round-trip sanity check
    let encoded_container =
        encode_fig_container(FigContainerKind::Design, 101, KIWI_SCHEMA_BIN, &[0_u8])
            .expect("encode container");
    let decoded_container = decode_fig_container(&encoded_container).expect("decode container");
    assert_eq!(decoded_container.version, 101);
    assert_eq!(decoded_container.schema_raw, KIWI_SCHEMA_BIN);
    assert_eq!(decoded_container.data_raw, vec![0_u8]);
}

#[test]
fn memory_budget_node_changes_limit_and_forged_blob_index_rejected() {
    let compiler = KiwiFigCompiler::new();

    // 1. Live KiwiSchema reservation charges and releases RequestMemoryBudget.
    let schema_budget = RequestMemoryBudget::new(2 * 1024 * 1024);
    assert_eq!(schema_budget.current_bytes(), 0);
    let (_schema_live, schema_res) =
        decode_binary_schema_with_budget(KIWI_SCHEMA_BIN, &schema_budget)
            .expect("decode schema with budget");
    assert!(
        schema_budget.current_bytes() > 0,
        "live KiwiSchema reservation must keep bytes accounted in RequestMemoryBudget"
    );
    drop(schema_res);
    assert_eq!(schema_budget.current_bytes(), 0);

    // 2. Shared RequestMemoryBudget rejects container when schema + data exceed combined budget.
    let schema_chunk = vec![b'A'; 40_000];
    let data_chunk = vec![b'B'; 40_000];
    let container_bytes = encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        &schema_chunk,
        &data_chunk,
    )
    .expect("encode container");
    let tight_budget = RequestMemoryBudget::new(60_000);
    assert!(matches!(
        decode_fig_container_with_budget(&container_bytes, &tight_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));

    // 3. MAX_NODE_CHANGES enforced in decode_message_with_budget BEFORE allocation.
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let mut bw = ByteWriter::new();
    bw.write_var_uint(4); // Message.nodeChanges field id
    bw.write_var_uint((MAX_NODE_CHANGES as u32) + 1);
    let over_nc_payload = bw.into_vec();
    let budget = RequestMemoryBudget::default();
    assert!(matches!(
        decode_message_with_budget(schema, "Message", &over_nc_payload, &budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));

    // 4. Forged huge blob index in PreservedFigData::extra_blobs rejected cleanly before allocation.
    let mut forged_preserved = PreservedFigData::default();
    forged_preserved.extra_blobs.insert(
        100_000_000,
        RawBlobRef {
            index: 100_000_000,
            sha256: sha256_hex(b"x"),
            bytes_b64: "eA==".to_owned(),
        },
    );
    let forged_doc = AkDesignDocument {
        name: "Forged Blob".to_owned(),
        version: 1,
        preserved: Some(forged_preserved.into()),
        ..Default::default()
    };
    assert!(matches!(
        compiler.compile_fig(&forged_doc, &AssetStore::new(), None),
        Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            ..
        })
    ));

    // 5. Base kitchen_sink succeeds under tight budget B while adding oversized video pushes import & export over B.
    let probe_import = RequestMemoryBudget::default();
    let (base_doc, base_assets) = import_fig_with_budget(KITCHEN_SINK_FIG_BYTES, &probe_import)
        .expect("probe base kitchen_sink import");
    let tight_import_limit = probe_import.peak_bytes().saturating_add(64 * 1024);
    assert!(
        import_fig_with_budget(
            KITCHEN_SINK_FIG_BYTES,
            &RequestMemoryBudget::new(tight_import_limit),
        )
        .is_ok(),
        "base fixture without large video must succeed under tight_import_limit"
    );

    let probe_export = RequestMemoryBudget::default();
    let _ = compile_fig_with_budget(&base_doc, &base_assets, None, &probe_export)
        .expect("probe base kitchen_sink export");
    let tight_export_limit = probe_export.peak_bytes().saturating_add(64 * 1024);
    assert!(
        compile_fig_with_budget(
            &base_doc,
            &base_assets,
            None,
            &RequestMemoryBudget::new(tight_export_limit),
        )
        .is_ok(),
        "base fixture export without large video must succeed under tight_export_limit"
    );

    let orig_zip = read_zip_archive(KITCHEN_SINK_FIG_BYTES).expect("read kitchen_sink zip");
    let mut video_entries = BTreeMap::new();
    for (k, v) in &orig_zip {
        video_entries.insert(
            k.clone(),
            ZipWriteEntry {
                data: v.clone(),
                deflate: k == "canvas.fig" || k == "meta.json",
            },
        );
    }
    let oversized_video_len = probe_import
        .peak_bytes()
        .max(probe_export.peak_bytes())
        .saturating_add(128 * 1024);
    video_entries.insert(
        "videos/big_clip.mp4".to_owned(),
        ZipWriteEntry {
            data: vec![0x5a_u8; oversized_video_len],
            deflate: false,
        },
    );
    let video_fig = write_zip_archive(&video_entries).expect("write video fig");
    assert!(matches!(
        import_fig_with_budget(&video_fig, &RequestMemoryBudget::new(tight_import_limit)),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));

    let (video_doc, video_assets) = compiler
        .import_fig(&video_fig)
        .expect("import video fig under default budget");
    assert!(matches!(
        compile_fig_with_budget(
            &video_doc,
            &video_assets,
            None,
            &RequestMemoryBudget::new(tight_export_limit),
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
}

#[test]
fn import_fig_with_budget_keeps_asset_reservation_alive_until_drop() {
    let budget = RequestMemoryBudget::default();
    let (doc, assets) = import_fig_with_budget(KITCHEN_SINK_FIG_BYTES, &budget)
        .expect("import kitchen_sink with budget");
    let total_asset_bytes: usize = assets.blobs.values().map(Vec::len).sum();
    assert!(
        total_asset_bytes > 0,
        "kitchen_sink fixture must contain embedded image assets"
    );
    assert!(
        budget.current_bytes() >= total_asset_bytes,
        "live AssetStore must keep resident media bytes ({}) reserved in budget (current: {})",
        total_asset_bytes,
        budget.current_bytes()
    );
    drop((doc, assets));
    assert_eq!(
        budget.current_bytes(),
        0,
        "dropping imported doc and assets must release reservation"
    );
}

#[test]
fn compile_fig_with_budget_rejects_archive_exceeding_max_fig_input_bytes() {
    let page_id = NodeId::new("page-1");
    let rect_id = NodeId::new("rect-1");
    let mut doc = AkDesignDocument {
        name: "Oversized Archive".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![rect_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(
        rect_id.clone(),
        NodeRecord {
            id: rect_id,
            parent: Some(page_id),
            kind: NodeKind::Rectangle,
            name: "Rect".to_owned(),
            width: 100.0,
            height: 100.0,
            ..Default::default()
        },
    );

    // 3 individually valid 6 MiB blobs exceed MAX_FIG_INPUT_BYTES (16 MiB) while staying under 64 MiB request budget.
    let mut assets = AssetStore::new();
    let blob_len = 6 * 1024 * 1024_usize;
    for tag in [1_u8, 2_u8, 3_u8] {
        let blob = vec![tag; blob_len];
        let sha = sha256_hex(&blob);
        assets.insert(
            sha.clone(),
            blob,
            AssetSnapshot {
                sha256: sha,
                ext: "png".to_owned(),
                width: Some(1),
                height: Some(1),
                byte_len: blob_len,
            },
        );
    }
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    assert!(matches!(
        compile_fig_with_budget(&doc, &assets, None, &budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));
    assert_eq!(budget.current_bytes(), 0);

    // Boundary case: stored blobs alone sit just under MAX_FIG_INPUT_BYTES, pushed over by compressed canvas.fig + meta.json.
    let mut boundary_assets = AssetStore::new();
    let half_len = (MAX_FIG_INPUT_BYTES - 4096) / 2;
    for tag in [4_u8, 5_u8] {
        let blob = vec![tag; half_len];
        let sha = sha256_hex(&blob);
        boundary_assets.insert(
            sha.clone(),
            blob,
            AssetSnapshot {
                sha256: sha,
                ext: "png".to_owned(),
                width: Some(1),
                height: Some(1),
                byte_len: half_len,
            },
        );
    }
    let boundary_budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    assert!(matches!(
        compile_fig_with_budget(&doc, &boundary_assets, None, &boundary_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));
    assert_eq!(boundary_budget.current_bytes(), 0);
}

fn kv_node(session_id: u32, local_id: u32, name: Option<String>) -> KiwiValue {
    let mut map = BTreeMap::from([
        (
            "guid".to_owned(),
            KiwiValue::Object(BTreeMap::from([
                ("sessionID".to_owned(), KiwiValue::Uint(session_id)),
                ("localID".to_owned(), KiwiValue::Uint(local_id)),
            ])),
        ),
        ("phase".to_owned(), KiwiValue::enum_named("CREATED")),
        ("type".to_owned(), KiwiValue::enum_named("FRAME")),
    ]);
    if let Some(n) = name {
        map.insert("name".to_owned(), KiwiValue::String(n));
    }
    KiwiValue::Object(map)
}

#[test]
fn cargo_lock_pins_deflate_scratch_and_wire_store_reader_guards() {
    let lock_text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock"))
            .expect("read Cargo.lock");
    let packages: Vec<&str> = lock_text.split("[[package]]").skip(1).collect();
    let flate2_pkg = packages
        .iter()
        .copied()
        .find(|p| p.contains("name = \"flate2\""))
        .expect("flate2 in Cargo.lock");
    assert!(
        flate2_pkg.contains("version = \"1.1.11\"") && flate2_pkg.contains("\"miniz_oxide 0.9.1\""),
        "flate2 1.1.11 -> miniz_oxide 0.9.1 pin drifted"
    );
    assert!(
        packages
            .iter()
            .any(|p| p.contains("name = \"miniz_oxide\"") && p.contains("version = \"0.9.1\"")),
        "miniz_oxide 0.9.1 pin missing in Cargo.lock"
    );
    assert!(
        packages
            .iter()
            .any(|p| p.contains("name = \"ruzstd\"") && p.contains("version = \"0.8.3\"")),
        "ruzstd 0.8.3 pin drifted"
    );

    assert_eq!(DEFLATE_ENCODE_SCRATCH_BYTES, 384 * 1024);
    assert_eq!(DEFLATE_INFLATE_SCRATCH_BYTES, 96 * 1024);
    let probe = b"akort-design deflate scratch guard payload";

    let enc_fail = RequestMemoryBudget::new(DEFLATE_ENCODE_SCRATCH_BYTES - 1);
    assert!(matches!(
        compress_raw_deflate_with_budget(probe, &enc_fail),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(enc_fail.current_bytes(), 0);
    let enc_ok = RequestMemoryBudget::new(DEFLATE_ENCODE_SCRATCH_BYTES + 4096);
    let deflated = compress_raw_deflate_with_budget(probe, &enc_ok).expect("deflate with scratch");
    assert!(enc_ok.peak_bytes() >= DEFLATE_ENCODE_SCRATCH_BYTES && enc_ok.current_bytes() == 0);

    let dec_fail = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES - 1);
    assert!(matches!(
        decompress_raw_deflate_with_budget(&deflated, 4096, &dec_fail),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(dec_fail.current_bytes(), 0);
    let dec_ok = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES + 4096);
    let inflated =
        decompress_raw_deflate_with_budget(&deflated, 4096, &dec_ok).expect("inflate with scratch");
    assert_eq!(inflated, probe);
    assert!(dec_ok.peak_bytes() >= DEFLATE_INFLATE_SCRATCH_BYTES && dec_ok.current_bytes() == 0);

    // WireStoreReader::open scratch-release, inflated.capacity() accounting, and corruption checks.
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
    let msg = KiwiValue::Object(BTreeMap::from([(
        "nodeChanges".to_owned(),
        KiwiValue::Array(vec![kv_node(1, 5, None)]),
    )]));
    let raw = encode_message(schema, "Message", &msg).expect("encode msg");
    let (store, _store_res) =
        build_compact_wire_store(schema, &raw, &RequestMemoryBudget::default(), &limits)
            .expect("build wire store");

    let open_budget = RequestMemoryBudget::default();
    let rd = WireStoreReader::open(schema, &store, &open_budget, &limits).expect("open reader");
    let expected_len = store.message_uncompressed_len as usize;
    assert_eq!(rd.raw_bytes().len(), expected_len);
    assert!(open_budget.current_bytes() >= expected_len);
    assert!(
        open_budget.peak_bytes() >= open_budget.current_bytes() + DEFLATE_INFLATE_SCRATCH_BYTES
    );
    drop(rd);
    assert_eq!(open_budget.current_bytes(), 0);

    let tight_open = RequestMemoryBudget::new(DEFLATE_INFLATE_SCRATCH_BYTES + expected_len - 1);
    assert!(matches!(
        WireStoreReader::open(schema, &store, &tight_open, &limits),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight_open.current_bytes(), 0);

    let (mut bad_sha, mut bad_trunc, mut bad_trail, mut bad_len) =
        (store.clone(), store.clone(), store.clone(), store.clone());
    bad_sha.data_sha256 = "0".repeat(64);
    bad_trunc.message_deflated.pop();
    bad_trail.message_deflated.push(0xaa);
    bad_len.message_uncompressed_len = (expected_len - 1) as u32;
    for bad in [&bad_sha, &bad_trunc, &bad_trail, &bad_len] {
        let b = RequestMemoryBudget::default();
        assert!(matches!(
            WireStoreReader::open(schema, bad, &b, &limits),
            Err(DesignError::Codec(_))
        ));
        assert_eq!(b.current_bytes(), 0);
    }
}

#[test]
fn single_wire_store_reader_reuse_across_nodes_blobs_and_compile() {
    let (schema, limits) = (
        try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
        DesignLimits::default(),
    );
    let ncs: Vec<KiwiValue> = (1..=32_u32)
        .map(|i| kv_node(1, i, Some(format!("Node{i}"))))
        .collect();
    let blobs: Vec<KiwiValue> = (0..4_u8)
        .map(|i| {
            KiwiValue::Object(BTreeMap::from([(
                "bytes".to_owned(),
                KiwiValue::Bytes(vec![i; 16]),
            )]))
        })
        .collect();
    let raw = encode_message(
        schema,
        "Message",
        &KiwiValue::Object(BTreeMap::from([
            ("nodeChanges".to_owned(), KiwiValue::Array(ncs)),
            ("blobs".to_owned(), KiwiValue::Array(blobs)),
        ])),
    )
    .expect("encode multi-node message");
    let (store, _sres) =
        build_compact_wire_store(schema, &raw, &RequestMemoryBudget::default(), &limits)
            .expect("build multi-node store");

    let budget = RequestMemoryBudget::default();
    let rd = WireStoreReader::open(schema, &store, &budget, &limits).expect("open single reader");
    let (peak_after_open, cur_after_open) = (budget.peak_bytes(), budget.current_bytes());
    for i in 1..=32_u32 {
        let g = WireGuid::new(1, i);
        assert_eq!(rd.node_slice_bytes(&store, g).len(), 1);
        assert!(
            rd.primary_node_slice_bytes(&store, g)
                .expect("primary")
                .is_some()
        );
    }
    for i in 0..4_u32 {
        assert!(
            rd.blob_entry_bytes(&store, i)
                .expect("blob entry")
                .is_some()
        );
        assert_eq!(
            rd.blob_payload(&store, i).expect("blob payload"),
            Some([i as u8; 16].as_slice())
        );
    }
    assert_eq!(
        (budget.peak_bytes(), budget.current_bytes()),
        (peak_after_open, cur_after_open)
    );
    for i in 1..=32_u32 {
        let expected_name = format!("Node{i}");
        let (nc, res) = rd
            .decode_primary_node_change(schema, &store, WireGuid::new(1, i), &budget, &limits)
            .expect("decode primary")
            .expect("present");
        assert_eq!(
            nc.field("name").and_then(KiwiValue::as_str),
            Some(expected_name.as_str())
        );
        drop((nc, res));
        assert_eq!(budget.current_bytes(), cur_after_open);
    }
    assert_eq!(budget.peak_bytes(), peak_after_open);
    drop(rd);
    assert_eq!(budget.current_bytes(), 0);

    // End-to-end compile_fig_with_budget reuses a single WireStoreReader across kitchen_sink.
    let (mut doc, assets) =
        import_fig_with_budget(KITCHEN_SINK_FIG_BYTES, &RequestMemoryBudget::default())
            .expect("import kitchen_sink");
    {
        let p = doc.preserved.as_ref().expect("preserved");
        let ks_schema = decode_binary_schema(&p.schema_blob).expect("decode ks schema");
        let ks_budget = RequestMemoryBudget::default();
        let ks_rd = WireStoreReader::open(&ks_schema, &p.wire_store, &ks_budget, &limits)
            .expect("open ks reader");
        let (ks_peak, ks_cur) = (ks_budget.peak_bytes(), ks_budget.current_bytes());
        for &g in p.wire_store.node_slices.keys() {
            assert!(
                ks_rd
                    .primary_node_slice_bytes(&p.wire_store, g)
                    .expect("ks slice")
                    .is_some()
            );
        }
        for i in 0..(p.wire_store.blob_count() as u32) {
            assert!(
                ks_rd
                    .blob_payload(&p.wire_store, i)
                    .expect("ks blob")
                    .is_some()
            );
        }
        assert_eq!(
            (ks_budget.peak_bytes(), ks_budget.current_bytes()),
            (ks_peak, ks_cur)
        );
        drop(ks_rd);
        assert_eq!(ks_budget.current_bytes(), 0);
    }
    if let Some(first_node) = doc.nodes.values_mut().next() {
        first_node.opacity = 0.77;
    }
    let compile_budget = RequestMemoryBudget::default();
    let compiled = compile_fig_with_budget(&doc, &assets, None, &compile_budget)
        .expect("compile edited kitchen_sink");
    assert!(!compiled.is_empty());
    assert_eq!(compile_budget.current_bytes(), 0);
}
