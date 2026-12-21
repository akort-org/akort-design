use ruzstd::decoding::FrameDecoder;

use akort_design::error::DesignError;
use akort_design::kiwi::{
    ZSTD_MAX_BLOCK_SIZE, decompress_zstd_with_budget, preflight_zstd_frame_blocks,
    validate_zstd_frame_header, zstd_decoder_peak_bytes,
};
use akort_design::limits::{
    MAX_KIWI_DECOMPRESSED_BYTES, MAX_ZSTD_WINDOW_BYTES, RequestMemoryBudget,
};

fn zstd_frame_header(window_desc: u8) -> Vec<u8> {
    vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, window_desc]
}

fn push_zstd_block(out: &mut Vec<u8>, last: bool, btype: u8, size: u32, payload: &[u8]) {
    let hdr = u32::from(last) | (u32::from(btype) << 1) | (size << 3);
    out.extend_from_slice(&hdr.to_le_bytes()[..3]);
    out.extend_from_slice(payload);
}

fn comp_lit_hdr(ls_type: u8, regen: u32, comp: u32) -> [u8; 3] {
    [
        (((regen & 0xf) << 4) as u8) | (ls_type & 0x3),
        (((regen >> 4) & 0x3f) as u8) | (((comp & 0x3) << 6) as u8),
        (comp >> 2) as u8,
    ]
}

fn decode_with_ruzstd_oracle(frame: &[u8], cap: usize) -> Vec<u8> {
    let mut fd = FrameDecoder::new();
    let mut out = Vec::with_capacity(cap);
    fd.decode_all_to_vec(frame, &mut out)
        .expect("ruzstd FrameDecoder oracle decode");
    out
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

    // Budget covers the 4 MiB decoder peak (15,728,642 B) alone, but not decoder peak + 4 MiB output (19,922,946 B).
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
fn zstd_concatenated_frame_output_limit_without_fcs_checked_per_frame() {
    let mut single = zstd_frame_header(0x50);
    let mut zero_seq = vec![16 << 3];
    zero_seq.extend_from_slice(&[b'a'; 16]);
    zero_seq.push(0x00);
    push_zstd_block(&mut single, true, 2, zero_seq.len() as u32, &zero_seq);

    // Single frame exceeding max_output rejects pre-growth at zero peak.
    let b_single = RequestMemoryBudget::new(32 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(&single, 2 * 1024 * 1024, 8, &b_single),
        Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DECOMPRESSED_BYTES",
            actual: 16,
            max: 8,
        })
    ));
    assert_eq!((b_single.peak_bytes(), b_single.current_bytes()), (0, 0));

    // Concatenated second frame without declared FCS hits zero-sequence output check after frame 1.
    let mut concat = single.clone();
    concat.extend_from_slice(&single);
    let b_concat = RequestMemoryBudget::new(32 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(&concat, 2 * 1024 * 1024, 24, &b_concat),
        Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DECOMPRESSED_BYTES",
            ..
        })
    ));
    assert!(b_concat.peak_bytes() >= zstd_decoder_peak_bytes(1024 * 1024));
    assert_eq!(b_concat.current_bytes(), 0);

    let b_ok = RequestMemoryBudget::new(32 * 1024 * 1024);
    let decoded = decompress_zstd_with_budget(&concat, 2 * 1024 * 1024, 32, &b_ok)
        .expect("exact concatenated output limit succeeds");
    assert_eq!(decoded, vec![b'a'; 32]);
    assert_eq!(b_ok.current_bytes(), 0);
}

#[test]
fn zstd_malformed_and_oversized_blocks_rejected_pre_growth_at_zero_peak() {
    let assert_codec_zero_peak = |label: &str, frame: &[u8]| {
        let b = RequestMemoryBudget::new(32 * 1024 * 1024);
        let res = decompress_zstd_with_budget(frame, 2 * 1024 * 1024, 2 * 1024 * 1024, &b);
        assert!(
            matches!(res, Err(DesignError::Codec(_))),
            "{label}: expected Codec error, got {res:?}"
        );
        assert_eq!((b.peak_bytes(), b.current_bytes()), (0, 0), "{label}");
    };

    // 1. >128 KiB match-expansion block (confirmed >128 KiB via ruzstd FrameDecoder).
    let mut ml_frame = zstd_frame_header(0x50);
    let ml_body: [u8; 13] = [0x10, b'A', b'A', 2, 0x54, 1, 2, 52, 0, 0, 0, 0, 0x10];
    push_zstd_block(&mut ml_frame, true, 2, ml_body.len() as u32, &ml_body);
    let oracle_ml = decode_with_ruzstd_oracle(&ml_frame, 256 * 1024);
    assert_eq!(oracle_ml.len(), 131_080);
    assert!(oracle_ml.len() > ZSTD_MAX_BLOCK_SIZE);
    assert_codec_zero_peak(">128KiB match-expansion", &ml_frame);

    // 2. Exact 128 KiB literals accepted; 128 KiB + 1 and 200k literals rejected pre-growth.
    let mut lit_exact = zstd_frame_header(0x50);
    let lit_128k = [0x0d, 0x00, 0x20, b'X', 0x00];
    push_zstd_block(&mut lit_exact, true, 2, lit_128k.len() as u32, &lit_128k);
    let b_exact = RequestMemoryBudget::new(32 * 1024 * 1024);
    let dec_exact =
        decompress_zstd_with_budget(&lit_exact, 2 * 1024 * 1024, 2 * 1024 * 1024, &b_exact)
            .expect("exact 128KiB literals block succeeds");
    assert_eq!(dec_exact.len(), ZSTD_MAX_BLOCK_SIZE);
    assert_eq!(dec_exact, decode_with_ruzstd_oracle(&lit_exact, 256 * 1024));
    assert_eq!(b_exact.current_bytes(), 0);
    for (label, body) in [
        ("128KiB+1 literals", [0x1d, 0x00, 0x20, b'X', 0x00]),
        ("200k literals", [0x0d, 0xd4, 0x30, b'X', 0x00]),
    ] {
        let mut lit_frame = zstd_frame_header(0x50);
        push_zstd_block(&mut lit_frame, true, 2, body.len() as u32, &body);
        assert_codec_zero_peak(label, &lit_frame);
    }

    // 3. 98,046 sequences and exact max_block/3 + 1 (43,691) boundary.
    for (label, seq_body) in [
        ("98,046 sequences", [0x00, 0xff, 0xfe, 0xff, 0x54]),
        ("43,691 sequences", [0x00, 0xff, 0xab, 0x2b, 0x54]),
    ] {
        let mut seq_frame = zstd_frame_header(0x50);
        push_zstd_block(&mut seq_frame, true, 2, seq_body.len() as u32, &seq_body);
        assert_codec_zero_peak(label, &seq_frame);
    }

    // 4. Compressed and Treeless Huffman literal-count mismatches.
    let mut huff_comp = zstd_frame_header(0x50);
    let mut hc_body = comp_lit_hdr(2, 4, 5).to_vec();
    hc_body.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 0x00]);
    push_zstd_block(&mut huff_comp, true, 2, hc_body.len() as u32, &hc_body);
    assert_codec_zero_peak("Compressed Huffman mismatch", &huff_comp);

    let mut huff_treeless = zstd_frame_header(0x50);
    let mut blk1 = comp_lit_hdr(2, 16, 5).to_vec();
    blk1.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 0x00]);
    push_zstd_block(&mut huff_treeless, false, 2, blk1.len() as u32, &blk1);
    let mut blk2 = comp_lit_hdr(3, 4, 3).to_vec();
    blk2.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    push_zstd_block(&mut huff_treeless, true, 2, blk2.len() as u32, &blk2);
    assert_codec_zero_peak("Treeless Huffman mismatch", &huff_treeless);

    // 5. Header-only truncated frame passes header validation but fails pre-growth.
    let truncated_hdr = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x10];
    assert!(validate_zstd_frame_header(&truncated_hdr, 1024 * 1024, 1024 * 1024).is_ok());
    assert_codec_zero_peak("header-only truncated frame", &truncated_hdr);
}

#[test]
fn zstd_multiblock_modes_exact_boundaries_and_prefix_frame_decoder_oracle() {
    // 6-block stream exercising Raw, RLE, Compressed+Treeless Huffman, and all 4 sequence modes.
    let mut b_comp_rle = comp_lit_hdr(2, 16, 5).to_vec();
    b_comp_rle.extend_from_slice(&[0x80, 0x10, 0x00, 0x00, 0x01, 1, 0x54, 1, 2, 0, 0x04]);
    let mut b_treeless_rep = comp_lit_hdr(3, 8, 2).to_vec();
    b_treeless_rep.extend_from_slice(&[0xff, 0x01, 1, 0xfc, 0x04]);
    let b_predef = vec![4 << 3, b'a', b'b', b'c', b'd', 1, 0x00, 0x00, 0x00, 0x02];
    let b_fse = vec![2 << 3, b'y', b'z', 1, 0x58, 1, 2, 0x10, 0x3f, 0x80];
    let mode_blocks: Vec<(u8, u32, Vec<u8>)> = vec![
        (0, 6, b"hello ".to_vec()),
        (1, 4, b"!".to_vec()),
        (2, b_comp_rle.len() as u32, b_comp_rle),
        (2, b_treeless_rep.len() as u32, b_treeless_rep),
        (2, b_predef.len() as u32, b_predef),
        (2, b_fse.len() as u32, b_fse),
    ];

    let check_prefix_oracle = |wdesc: u8, win: usize, blocks: &[(u8, u32, Vec<u8>)], cap: usize| {
        let peak_dec = zstd_decoder_peak_bytes(win);
        for prefix_len in 1..=blocks.len() {
            let mut frame = zstd_frame_header(wdesc);
            for (idx, (btype, size, payload)) in blocks[..prefix_len].iter().enumerate() {
                push_zstd_block(&mut frame, idx + 1 == prefix_len, *btype, *size, payload);
            }
            let oracle = decode_with_ruzstd_oracle(&frame, cap);
            let s = preflight_zstd_frame_blocks(&frame, win, oracle.len()).expect("preflight");
            assert_eq!(
                (
                    s.block_count,
                    s.window_bytes,
                    s.exact_decoded_bytes,
                    s.frame_bytes
                ),
                (prefix_len, win, oracle.len(), frame.len())
            );

            let ok_limit = peak_dec + oracle.len();
            let b_ok = RequestMemoryBudget::new(ok_limit);
            let dec = decompress_zstd_with_budget(&frame, win, oracle.len(), &b_ok)
                .expect("exact tight budget succeeds");
            assert_eq!(dec, oracle);
            assert_eq!((b_ok.peak_bytes(), b_ok.current_bytes()), (ok_limit, 0));

            let b_short = RequestMemoryBudget::new(ok_limit - 1);
            assert!(matches!(
                decompress_zstd_with_budget(&frame, win, oracle.len(), &b_short),
                Err(DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    ..
                })
            ));
            assert_eq!(b_short.current_bytes(), 0);

            let b_out = RequestMemoryBudget::new(ok_limit);
            assert!(matches!(
                decompress_zstd_with_budget(&frame, win, oracle.len() - 1, &b_out),
                Err(DesignError::LimitExceeded {
                    limit: "MAX_KIWI_DECOMPRESSED_BYTES",
                    ..
                })
            ));
            assert_eq!(b_out.peak_bytes(), 0);
        }
    };

    check_prefix_oracle(0x50, 1024 * 1024, &mode_blocks, 1024);

    let mut full_modes = zstd_frame_header(0x50);
    for (idx, (btype, size, payload)) in mode_blocks.iter().enumerate() {
        push_zstd_block(
            &mut full_modes,
            idx + 1 == mode_blocks.len(),
            *btype,
            *size,
            payload,
        );
    }
    let b_win = RequestMemoryBudget::new(32 * 1024 * 1024);
    assert!(matches!(
        decompress_zstd_with_budget(&full_modes, 1024 * 1024 - 1, 1024, &b_win),
        Err(DesignError::LimitExceeded {
            limit: "MAX_ZSTD_WINDOW_BYTES",
            ..
        })
    ));
    assert_eq!(b_win.peak_bytes(), 0);

    // Multi-chunk (>16 KiB read chunk) multiblock stream under 64 KiB window and tight budget.
    let chunked_blocks: Vec<(u8, u32, Vec<u8>)> = vec![
        (1, 16 * 1024, vec![b'A']),
        (1, 20 * 1024, vec![b'B']),
        (1, 12 * 1024, vec![b'C']),
    ];
    check_prefix_oracle(0x30, 64 * 1024, &chunked_blocks, 64 * 1024);
}
