use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, NodeId, NodeKind, NodeRecord, PageMeta,
    PreservedFigData, RawBlobRef,
};
use akort_design::kiwi::{
    ByteReader, ByteWriter, FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiFigCompiler,
    ZipWriteEntry, compile_fig_with_budget, compress_raw_deflate, decode_binary_schema_with_budget,
    decode_fig_container, decode_fig_container_with_budget, decode_message,
    decode_message_with_budget, decompress_zstd_with_budget, default_fig_schema,
    encode_fig_container, import_fig_with_budget, read_zip_archive, validate_zstd_frame_header,
    write_zip_archive,
};
use akort_design::limits::{
    MAX_FIG_INPUT_BYTES, MAX_KIWI_DECOMPRESSED_BYTES, MAX_NODE_CHANGES, MAX_ZIP_ENTRIES,
    MAX_ZIP_UNCOMPRESSED_BYTES, MAX_ZSTD_WINDOW_BYTES, RequestMemoryBudget,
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
    let schema = default_fig_schema();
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
    let schema = default_fig_schema();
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

    // 4. Forged huge blob index in PreservedFigData::blobs rejected cleanly before allocation.
    let mut forged_preserved = PreservedFigData::default();
    forged_preserved.blobs.insert(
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
fn zstd_decoder_window_is_reserved_against_request_memory_budget() {
    let payload = b"small-zstd-payload";
    let window_bytes = 4 * 1024 * 1024_usize;
    let mut frame = vec![0x28_u8, 0xb5, 0x2f, 0xfd, 0x00, 12 << 3];
    let block_hdr = 1_u32 | ((payload.len() as u32) << 3);
    frame.extend_from_slice(&[
        block_hdr as u8,
        (block_hdr >> 8) as u8,
        (block_hdr >> 16) as u8,
    ]);
    frame.extend_from_slice(payload);

    let tight_budget = RequestMemoryBudget::new(2 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(
            &frame,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES,
            &tight_budget,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let ok_budget = RequestMemoryBudget::new(20 * 1024 * 1024);
    let decoded = decompress_zstd_with_budget(
        &frame,
        MAX_ZSTD_WINDOW_BYTES,
        MAX_KIWI_DECOMPRESSED_BYTES,
        &ok_budget,
    )
    .expect("zstd decompress under sufficient budget");
    assert_eq!(decoded, payload);
    assert!(
        ok_budget.peak_bytes() >= window_bytes,
        "peak_bytes ({}) must include Zstd decoder window ({})",
        ok_budget.peak_bytes(),
        window_bytes
    );
    assert_eq!(ok_budget.current_bytes(), 0);

    // Single-segment frame with 4 MiB FCS requires 4 MiB window + 4 MiB output (> 5 MiB budget).
    let mut single_seg_frame = vec![0x28_u8, 0xb5, 0x2f, 0xfd, (2 << 6) | (1 << 5)];
    single_seg_frame.extend_from_slice(&(window_bytes as u32).to_le_bytes());
    const RLE_BLOCK_BYTES: u32 = 128 * 1024;
    let block_count = (window_bytes as u32) / RLE_BLOCK_BYTES;
    for idx in 0..block_count {
        let last_block = u32::from(idx + 1 == block_count);
        // Block_Type = 1 (RLE), Block_Size = 128 KiB (<= min(128 KiB, 4 MiB)).
        let block_hdr = last_block | (1_u32 << 1) | (RLE_BLOCK_BYTES << 3);
        single_seg_frame.extend_from_slice(&[
            block_hdr as u8,
            (block_hdr >> 8) as u8,
            (block_hdr >> 16) as u8,
            0x41_u8,
        ]);
    }
    let combined_tight = RequestMemoryBudget::new(5 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(
            &single_seg_frame,
            MAX_ZSTD_WINDOW_BYTES,
            MAX_KIWI_DECOMPRESSED_BYTES,
            &combined_tight,
        ),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert_eq!(combined_tight.current_bytes(), 0);

    // Budget large enough for the 4 MiB decoder peak (15,728,642 B) alone, but below
    // decoder peak + 4 MiB output (19,922,946 B), exercising the combined pre-decode check.
    let expected_decoder_peak = 8 * 1024 * 1024 + 1 + 4 * 1024 * 1024 + 1 + 3 * 1024 * 1024;
    let combined_limit = 19 * 1024 * 1024;
    let combined_budget = RequestMemoryBudget::new(combined_limit);
    let err = decompress_zstd_with_budget(
        &single_seg_frame,
        MAX_ZSTD_WINDOW_BYTES,
        MAX_KIWI_DECOMPRESSED_BYTES,
        &combined_budget,
    )
    .expect_err("combined decoder + 4 MiB output must exceed 19 MiB budget");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual,
                max,
            } if actual == (expected_decoder_peak + window_bytes) as u64
                && max == combined_limit as u64
        ),
        "unexpected error for combined decoder+output check: {err:?}"
    );
    assert_eq!(combined_budget.peak_bytes(), expected_decoder_peak);
    assert_eq!(combined_budget.current_bytes(), 0);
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
    let budget = RequestMemoryBudget::default();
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
    let boundary_budget = RequestMemoryBudget::default();
    assert!(matches!(
        compile_fig_with_budget(&doc, &boundary_assets, None, &boundary_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            ..
        })
    ));
    assert_eq!(boundary_budget.current_bytes(), 0);
}
