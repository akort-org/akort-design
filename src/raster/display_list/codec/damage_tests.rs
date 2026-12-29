//! Adversarial, corruption, boundary-cap, and 2 MiB stack-safety tests for the codec.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::tests::{cpu_replay, encode_to_vec, every_variant_list};
use super::{
    ListDecodeError, ListEncodeError, MAX_BOOLEAN_DEPTH, MAX_LIST_NESTING, MAX_REPLAY_DEPTH,
    Writer, decode_list, decode_nodes, encode_list, encode_nodes,
};
use crate::ir::{BlendMode, BooleanOp, ColorRgba, MaskKind, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::provenance::{MarkedNode, NodeFacts, NodeMarks};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, MAX_FRAME_METADATA_BYTES, NodesLost,
    PaintCmd, PathFillRule, ProgressiveBlurSpec, ResolvedPaint,
};
use crate::raster::pattern_picture::PatternCell;
use crate::traits::AssetLookup;

const MIB: usize = 1024 * 1024;
const STACK_2MIB: usize = 2 * MIB;
const BIG_LIMIT: usize = 64 * MIB;

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}

fn try_fast_replay(list: &DisplayList) {
    let mut pixmap = Pixmap::new(4, 4).expect("pixmap");
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::One(0),
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(16 * MIB);
    let mut diags = Vec::new();
    let _ = CpuTinySkiaBackend::new(&NoAssets, budget).replay_into_pixmap(
        list,
        &mut pixmap,
        params,
        &mut diags,
    );
}

fn run_on_2mib_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    std::thread::Builder::new()
        .name("codec-2mib-stack".to_owned())
        .stack_size(STACK_2MIB)
        .spawn(f)
        .expect("spawn 2 MiB thread")
        .join()
        .expect("2 MiB thread must not panic")
}

fn nested_blurred_layers_list(depth: usize) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(1.0, 1.0, 4.0, 4.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    for _ in 0..depth {
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(1.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    }
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [8.0, 8.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    for _ in 0..depth {
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }
    b.finish()
}

fn nested_pattern_cells_list(depth: usize, size: [f64; 2], shorter: f64) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut inner = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap());
    let path = inner.push_tiny_skia_path(&rect).unwrap();
    inner
        .push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [4.0, 4.0],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 1.0, 0.0, 1.0)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    let mut current = inner.finish();

    for level in 0..depth {
        let cell = Arc::new(PatternCell::new(
            current,
            size,
            shorter,
            format!("cell-{level}"),
        ));
        let mut outer =
            DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
        let p = outer.push_tiny_skia_path(&rect).unwrap();
        outer
            .push_cmd(PaintCmd::FillPath {
                path: p,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [4.0, 4.0],
                paint: ResolvedPaint::Pattern {
                    cell,
                    start: [0.0, 0.0],
                },
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        current = outer.finish();
    }
    current
}

fn nested_boolean_list(height: usize) -> DisplayList {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    let mut expr = BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
    };
    for _ in 1..height {
        expr = BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![expr],
        };
    }
    b.push_boolean(expr).unwrap();
    b.finish()
}

fn write_empty_list_header(out: &mut Vec<u8>) {
    let mut w = Writer::new(out, BIG_LIMIT);
    w.write_f32_4([0.0, 0.0, 8.0, 8.0]).unwrap();
    w.write_u8(0).unwrap(); // page_origin: None
    w.write_u8(0).unwrap(); // background: None
    w.write_bool(false).unwrap(); // is_bicubic
    w.write_bool(false).unwrap(); // uses_emoji_fonts
}

#[test]
fn codec_every_truncation_returns_error() {
    let original = every_variant_list();
    let (list_bytes, _) = encode_to_vec(&original);
    let mut node_bytes = Vec::new();
    encode_nodes(&original, &mut Writer::new(&mut node_bytes, BIG_LIMIT)).unwrap();
    let budget = RequestMemoryBudget::new(16 * MIB);
    let meta = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);

    for cut in 0..list_bytes.len() {
        assert!(
            decode_list(&list_bytes[..cut], &budget).is_err(),
            "truncated list at {cut} must fail"
        );
    }

    let mut target = decode_list(&list_bytes, &budget).unwrap();
    for cut in 0..node_bytes.len() {
        assert!(
            decode_nodes(&mut target, &node_bytes[..cut], &meta).is_err(),
            "truncated nodes at {cut} must fail"
        );
    }

    // Trailing byte must also fail.
    let mut with_tail = list_bytes.clone();
    with_tail.push(0);
    assert!(matches!(
        decode_list(&with_tail, &budget),
        Err(ListDecodeError::Invalid {
            what: "trailing bytes",
            ..
        })
    ));
}

#[test]
fn codec_every_flipped_byte_errors_or_replays_safely() {
    let mut fast_list = every_variant_list();
    // Test progressive blurs in their own compact list so sweeping all bytes stays fast in debug.
    fast_list.clear_progressive_for_test();
    let (fast_bytes, _) = encode_to_vec(&fast_list);

    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut pb = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget).unwrap();
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0).unwrap());
    let path = pb.push_tiny_skia_path(&rect).unwrap();
    let l_idx = pb
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(1.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    pb.mark_progressive_layer_blur(
        l_idx,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 2.0,
            start: [0.0, 0.0],
            end: [8.0, 8.0],
        },
    )
    .unwrap();
    pb.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let bg_idx = pb
        .push_cmd(PaintCmd::BackgroundBlur {
            spec: BgBlurSpec {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                radius: 2.0,
                is_rect: true,
                is_in_round_clip: false,
                cut: None,
                ink: None,
                clip_shadow: None,
            },
            opacity: 1.0,
        })
        .unwrap();
    pb.mark_progressive_bg_blur(
        bg_idx,
        0,
        ProgressiveBlurSpec {
            start_radius: 0.0,
            end_radius: 2.0,
            start: [0.0, 0.0],
            end: [8.0, 8.0],
        },
    )
    .unwrap();
    let (prog_bytes, _) = encode_to_vec(&pb.finish());

    let mut node_bytes = Vec::new();
    encode_nodes(&fast_list, &mut Writer::new(&mut node_bytes, BIG_LIMIT)).unwrap();

    run_on_2mib_stack(move || {
        let budget = RequestMemoryBudget::new(16 * MIB);
        let meta = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
        let start = Instant::now();
        for pos in 0..fast_bytes.len() {
            let mut damaged = fast_bytes.clone();
            damaged[pos] ^= 0xFF;
            let t0 = Instant::now();
            if let Ok(decoded) = decode_list(&damaged, &budget) {
                try_fast_replay(&decoded);
            }
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "flipped byte at fast:{pos} took {:?}",
                t0.elapsed()
            );
        }
        for pos in 0..prog_bytes.len() {
            let mut damaged = prog_bytes.clone();
            damaged[pos] ^= 0xFF;
            let t0 = Instant::now();
            if let Ok(decoded) = decode_list(&damaged, &budget) {
                try_fast_replay(&decoded);
            }
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "flipped byte at prog:{pos} took {:?}",
                t0.elapsed()
            );
        }
        let mut target = decode_list(&fast_bytes, &budget).unwrap();
        for pos in 0..node_bytes.len() {
            let mut damaged = node_bytes.clone();
            damaged[pos] ^= 0xFF;
            let _ = decode_nodes(&mut target, &damaged, &meta);
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "flipped-byte sweep took {:?}",
            start.elapsed()
        );
    });
}

#[test]
fn codec_huge_counts_reject_immediately_under_tiny_budget() {
    let tiny = RequestMemoryBudget::new(64 * 1024);
    for section in 0..11 {
        let mut buf = Vec::new();
        write_empty_list_header(&mut buf);
        for _ in 0..section {
            buf.extend_from_slice(&0_u32.to_le_bytes());
        }
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        let err = decode_list(&buf, &tiny).expect_err("u32::MAX count must fail");
        assert!(
            matches!(err, ListDecodeError::Truncated { .. }),
            "section {section} got {err:?}"
        );
    }
}

#[test]
fn codec_rejects_bad_pattern_scales_including_near_f64_max_around_nested_cell() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let bad_cases = [
        ([8.0, 8.0], -1.0),
        ([8.0, 8.0], 0.0),
        ([8.0, 8.0], 1e-30),
        ([8.0, 8.0], f64::NAN),
        ([8.0, 8.0], f64::INFINITY),
        ([f64::MAX / 2.0, f64::MAX / 2.0], 8.0),
        ([-4.0, 8.0], 8.0),
    ];
    for (size, shorter) in bad_cases {
        let list = nested_pattern_cells_list(2, size, shorter);
        let mut buf = Vec::new();
        let err = encode_list(&list, &mut Writer::new(&mut buf, BIG_LIMIT))
            .expect_err("invalid pattern scale must fail encode");
        assert!(
            matches!(err, ListEncodeError::BadScale { .. }),
            "({size:?}, {shorter}) gave {err:?}"
        );

        let valid = nested_pattern_cells_list(2, [8.0, 8.0], 8.0);
        let (mut wire, _) = encode_to_vec(&valid);
        let needle = 8.0_f64.to_le_bytes();
        let pos = wire
            .windows(8)
            .position(|w| w == needle)
            .expect("find cell size f64");
        wire[pos..pos + 8].copy_from_slice(&size[0].to_le_bytes());
        wire[pos + 8..pos + 16].copy_from_slice(&size[1].to_le_bytes());
        wire[pos + 16..pos + 24].copy_from_slice(&shorter.to_le_bytes());
        let dec = decode_list(&wire, &budget).expect_err("decoder must reject bad pattern scale");
        assert!(matches!(dec, ListDecodeError::Invalid { .. }));
    }
}

#[test]
fn codec_rejects_100k_nested_blurred_layers_cells_and_booleans() {
    let budget = RequestMemoryBudget::new(64 * MIB);

    let deep_layers = nested_blurred_layers_list(100_000);
    let mut out = Vec::new();
    let enc_err = encode_list(&deep_layers, &mut Writer::new(&mut out, BIG_LIMIT))
        .expect_err("100k blurred layers must fail encode");
    assert_eq!(
        enc_err,
        ListEncodeError::TooDeep {
            limit: MAX_REPLAY_DEPTH
        }
    );

    let mut wire_layers = Vec::new();
    write_empty_list_header(&mut wire_layers);
    let mut w = Writer::new(&mut wire_layers, BIG_LIMIT);
    // Images, cells, paths, stops, Booleans and their anchors.
    for _ in 0..6 {
        w.write_u32(0).unwrap();
    }
    w.write_u32(200_000).unwrap();
    for _ in 0..100_000 {
        w.write_u8(6).unwrap(); // PushIsolatedLayer
        w.write_f32(1.0).unwrap();
        w.write_u8(1).unwrap(); // Normal
        w.write_u8(1).unwrap(); // layer_blur_radius: Some
        w.write_f32(1.0).unwrap();
        w.write_u32(0).unwrap(); // bg_blurs: []
        w.write_u8(0).unwrap(); // bounds_hint: None
    }
    for _ in 0..100_000 {
        w.write_u8(7).unwrap(); // PopIsolatedLayer
    }
    for _ in 0..7 {
        w.write_u32(0).unwrap();
    }
    w.write_u8(0).unwrap();
    let dec_layers = decode_list(&wire_layers, &budget).expect_err("100k blurred layers wire");
    assert!(matches!(
        dec_layers,
        ListDecodeError::TooDeep {
            limit: MAX_REPLAY_DEPTH,
            ..
        }
    ));

    let mut wire_cells = Vec::new();
    for _ in 0..100_000 {
        write_empty_list_header(&mut wire_cells);
        let mut w = Writer::new(&mut wire_cells, 256 * MIB);
        w.write_u32(0).unwrap();
        w.write_u32(1).unwrap();
        w.write_f64_2([4.0, 4.0]).unwrap();
        w.write_f64(4.0).unwrap();
        w.write_str("c").unwrap();
    }
    let dec_cells = decode_list(&wire_cells, &budget).expect_err("100k nested cells wire");
    assert!(matches!(
        dec_cells,
        ListDecodeError::TooDeep {
            limit: MAX_LIST_NESTING,
            ..
        }
    ));

    let mut wire_bools = Vec::new();
    write_empty_list_header(&mut wire_bools);
    {
        let mut w = Writer::new(&mut wire_bools, 256 * MIB);
        for _ in 0..4 {
            w.write_u32(0).unwrap();
        }
        w.write_u32(1).unwrap();
        for _ in 0..100_000 {
            w.write_u8(1).unwrap();
            w.write_u8(0).unwrap();
            w.write_u32(1).unwrap();
        }
    }
    let dec_bools = decode_list(&wire_bools, &budget).expect_err("100k nested booleans wire");
    assert!(matches!(
        dec_bools,
        ListDecodeError::TooDeep {
            limit: MAX_BOOLEAN_DEPTH,
            ..
        }
    ));
}

#[test]
fn codec_exact_cap_boundaries_pass_and_one_deeper_fails() {
    let budget = RequestMemoryBudget::new(64 * MIB);

    // 1. Pattern cell nesting cap (MAX_LIST_NESTING).
    let at_cell_cap = nested_pattern_cells_list(MAX_LIST_NESTING, [4.0, 4.0], 4.0);
    let (bytes, _) = encode_to_vec(&at_cell_cap);
    let decoded_cells = decode_list(&bytes, &budget).expect("at MAX_LIST_NESTING must decode");
    run_on_2mib_stack(move || {
        let _ = cpu_replay(&decoded_cells, 8, 8);
    });

    let over_cell_cap = nested_pattern_cells_list(MAX_LIST_NESTING + 1, [4.0, 4.0], 4.0);
    let mut out = Vec::new();
    let err = encode_list(&over_cell_cap, &mut Writer::new(&mut out, BIG_LIMIT))
        .expect_err("MAX_LIST_NESTING + 1 must fail");
    assert_eq!(
        err,
        ListEncodeError::TooDeep {
            limit: MAX_LIST_NESTING
        }
    );

    // 2. Boolean tree depth cap (MAX_BOOLEAN_DEPTH).
    let at_bool_cap = nested_boolean_list(MAX_BOOLEAN_DEPTH);
    let (bytes, _) = encode_to_vec(&at_bool_cap);
    decode_list(&bytes, &budget).expect("at MAX_BOOLEAN_DEPTH must decode");

    let over_bool_cap = nested_boolean_list(MAX_BOOLEAN_DEPTH + 1);
    let mut out = Vec::new();
    let err = encode_list(&over_bool_cap, &mut Writer::new(&mut out, BIG_LIMIT))
        .expect_err("MAX_BOOLEAN_DEPTH + 1 must fail");
    assert_eq!(
        err,
        ListEncodeError::TooDeep {
            limit: MAX_BOOLEAN_DEPTH
        }
    );

    // 3. Replay depth cap (MAX_REPLAY_DEPTH): must round-trip AND replay safely on a 2 MiB stack.
    let at_replay_cap = nested_blurred_layers_list(MAX_REPLAY_DEPTH);
    let (bytes, _) = encode_to_vec(&at_replay_cap);
    let decoded_layers = decode_list(&bytes, &budget).expect("at MAX_REPLAY_DEPTH must decode");
    run_on_2mib_stack(move || {
        let _ = cpu_replay(&decoded_layers, 8, 8);
    });

    let over_replay_cap = nested_blurred_layers_list(MAX_REPLAY_DEPTH + 1);
    let mut out = Vec::new();
    let err = encode_list(&over_replay_cap, &mut Writer::new(&mut out, BIG_LIMIT))
        .expect_err("MAX_REPLAY_DEPTH + 1 must fail");
    assert_eq!(
        err,
        ListEncodeError::TooDeep {
            limit: MAX_REPLAY_DEPTH
        }
    );
}

#[test]
fn codec_shared_pattern_dag_and_validation_invariants() {
    let budget = RequestMemoryBudget::new(32 * MIB);

    // 32-level binary DAG of shared pattern cells must encode/decode in O(32), not O(2^32).
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap());
    let mut leaf = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
    let p = leaf.push_tiny_skia_path(&rect).unwrap();
    leaf.push_cmd(PaintCmd::FillPath {
        path: p,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [4.0, 4.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 1.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    let mut current = leaf.finish();
    for level in 0..MAX_LIST_NESTING {
        let cell = Arc::new(PatternCell::new(
            current,
            [4.0, 4.0],
            4.0,
            format!("dag-{level}"),
        ));
        let mut outer =
            DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
        let op = outer.push_tiny_skia_path(&rect).unwrap();
        for x in [0.0, 1.0] {
            outer
                .push_cmd(PaintCmd::FillPath {
                    path: op,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [4.0, 4.0],
                    paint: ResolvedPaint::Pattern {
                        cell: Arc::clone(&cell),
                        start: [x, 0.0],
                    },
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
        }
        current = outer.finish();
    }
    let t0 = Instant::now();
    let (bytes, _) = encode_to_vec(&current);
    let decoded = decode_list(&bytes, &budget).expect("32-level shared DAG must decode");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "shared DAG took {:?}",
        t0.elapsed()
    );
    assert_eq!(decoded.reserved_bytes(), current.reserved_bytes());

    // Invalid crop_bounds (negative side, NaN) rejected by decoder.
    for bad_crop in [
        [0.0, 0.0, -1.0, 4.0],
        [0.0, 0.0, 4.0, -0.1],
        [f32::NAN, 0.0, 4.0, 4.0],
        [0.0, 0.0, f32::INFINITY, 4.0],
    ] {
        let list = DisplayListBuilder::new(bad_crop, None, budget.clone())
            .unwrap()
            .finish();
        let (wire, _) = encode_to_vec(&list);
        assert!(matches!(
            decode_list(&wire, &budget),
            Err(ListDecodeError::Invalid {
                what: "crop_bounds",
                ..
            })
        ));
    }

    // Missing BeginMaskContent rejected by decoder.
    let mut mb = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget.clone()).unwrap();
    mb.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    mb.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    let (wire, _) = encode_to_vec(&mb.finish());
    assert!(matches!(
        decode_list(&wire, &budget),
        Err(ListDecodeError::Invalid {
            what: "unmatched PopMaskGroup",
            ..
        })
    ));

    // Lost node table returns ListEncodeError::NoNodes.
    let tiny_meta = RequestMemoryBudget::new(1);
    let mut nb = DisplayListBuilder::new([0.0, 0.0, 4.0, 4.0], None, budget).unwrap();
    nb.marks = NodeMarks::new(&tiny_meta);
    let root = nb.begin_subtree(None).unwrap();
    nb.marks.note_node(|| MarkedNode {
        facts: NodeFacts {
            occurrence_id: crate::ir::OccurrenceId::new("a"),
            node_id: crate::ir::NodeId::new("1:1"),
            kind: crate::ir::NodeKind::Frame,
            transform: Transform2D::identity(),
            size: [4.0, 4.0],
            scene_bounds: [0.0, 0.0, 4.0, 4.0],
        },
        details: None,
    });
    nb.end_subtree(root).unwrap();
    let lost_list = nb.finish();
    let mut node_out = Vec::new();
    let err = encode_nodes(&lost_list, &mut Writer::new(&mut node_out, BIG_LIMIT))
        .expect_err("lost node table must return NoNodes");
    assert_eq!(
        err,
        ListEncodeError::NoNodes(NodesLost::TooMuchMemory { limit: 1 })
    );
}
