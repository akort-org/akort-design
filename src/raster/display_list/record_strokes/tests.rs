use super::*;
use crate::ir::wire_render_only::RetainedMessageBuilder;
use crate::ir::{
    CompactWireStore, EllipseArc, FontFaceData, Paint, PaintKind, RawBlobRef, ResolvedView,
    ShapedText, SharedPreservedFigData, TextData, TextMetrics,
};
use crate::limits::DesignLimits;
use crate::raster::display_list::DisplayList;
use crate::raster::display_list::record_ctx::RecordInputs;
use crate::traits::{IconResolver, TextShaper};

type Opt = Option<f32>;
struct Noop;
impl IconResolver for Noop {
    fn resolve_svg(&self, _: &str) -> Option<&'static str> {
        None
    }
    fn list_icons(&self) -> Vec<&'static str> {
        Vec::new()
    }
}
impl TextShaper for Noop {
    fn measure_text(&self, _: &TextData, _: Opt, _: Opt) -> DesignResult<TextMetrics> {
        Ok(TextMetrics::default())
    }
    fn shape_text(&self, _: &TextData, _: Opt, _: Opt) -> DesignResult<ShapedText> {
        Ok(ShapedText::default())
    }
    fn font_face(&self, _: &str) -> Option<FontFaceData> {
        None
    }
    fn available_fonts(&self) -> Vec<String> {
        Vec::new()
    }
}

fn make_ctx<'a>(
    doc: &'a AkDesignDocument,
    resolved: &'a ResolvedView,
    noop: &'a Noop,
) -> RecordContext<'a> {
    let inputs = RecordInputs {
        doc,
        resolved,
        shaper: noop,
        icons: noop,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(4 * 1024 * 1024),
    };
    RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap()
}

/// Records the strokes of `n` as `record_scene` does; also returns its shape path.
fn record(doc: &AkDesignDocument, n: &NodeRecord) -> (DisplayList, Option<PathId>) {
    let (resolved, noop, w, h) = (ResolvedView::default(), Noop, n.width, n.height);
    let mut ctx = make_ctx(doc, &resolved, &noop);
    let occ_id = OccurrenceId::new(n.id.as_str());
    let prep = prepare_node_strokes(&mut ctx, n, &occ_id, &n.id, w, h).unwrap();
    let path = ctx.build_node_path_for_ctx(n, w, h).unwrap();
    assert!(path.is_some() || prep.has_geometry(), "strokes are dropped");
    let shape = path.map(|p| ctx.push_skia_path(&p).unwrap());
    let (ts, clip) = (
        Transform2D::identity(),
        shape.map(|p| (p, PathFillRule::NonZero)),
    );
    emit_node_strokes(&mut ctx, n, ts, w, h, clip, prep).unwrap();
    (ctx.finish(), shape)
}

/// `inverted` of the clip to `shape` around the filled outlines, and the rule of each outline.
fn outlines(dl: &DisplayList, shape: Option<PathId>) -> (Option<bool>, Vec<PathFillRule>) {
    use PaintCmd::{FillPath, PopClip, PushClip};
    let (clip, fills) = match dl.commands.as_slice() {
        [PushClip { path, inverted, .. }, fills @ .., PopClip] => {
            assert_eq!(Some(*path), shape);
            (Some(*inverted), fills)
        }
        fills => (None, fills),
    };
    let rule = |cmd: &PaintCmd| match cmd {
        FillPath { fill_rule, .. } => *fill_rule,
        other => panic!("not an outline: {other:?}"),
    };
    (clip, fills.iter().map(rule).collect())
}

fn only_stroke(dl: &DisplayList) -> (&PathData, &StrokeSpec) {
    match dl.commands.as_slice() {
        [PaintCmd::StrokePath { path, stroke, .. }] => (dl.path(*path).unwrap(), stroke),
        other => panic!("not a single stroke: {other:?}"),
    }
}

fn codes(dl: &DisplayList) -> String {
    let codes: Vec<_> = dl.diagnostics.iter().map(|d| d.code.as_str()).collect();
    codes.join(",")
}

fn doc_of(preserved: PreservedFigData) -> AkDesignDocument {
    AkDesignDocument {
        preserved: Some(SharedPreservedFigData::new(preserved)),
        ..AkDesignDocument::default()
    }
}

fn extra_blob_doc(index: u32, bytes: &[u8]) -> AkDesignDocument {
    use base64::Engine as _;
    let blob = RawBlobRef {
        index,
        sha256: String::new(),
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
    };
    let mut preserved = PreservedFigData::default();
    preserved.extra_blobs.insert(index, blob);
    doc_of(preserved)
}

/// A render-only import that holds `node` and `blobs`.
fn render_only_doc(node: &NodeRecord, blobs: &[&[u8]]) -> AkDesignDocument {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
    for blob in blobs {
        builder.push_blob(blob).unwrap();
    }
    let kept = builder.finish().unwrap();
    let mut doc = doc_of(PreservedFigData {
        wire_store: CompactWireStore {
            render_only: Some(kept.message),
            blob_slices: kept.blob_slices,
            ..CompactWireStore::default()
        },
        ..PreservedFigData::default()
    });
    doc.nodes.insert(node.id.clone(), node.clone());
    doc
}

fn triangle_blob() -> Vec<u8> {
    let mut bytes = Vec::new();
    for (op, x, y) in [(1_u8, 0.0_f32, 0.0_f32), (2, 40.0, 0.0), (2, 40.0, 30.0)] {
        bytes.push(op);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    bytes.push(0);
    bytes
}

/// A 40 x 30 rectangle with a dashed Outside stroke and stored outlines.
fn dashed_rect(blobs: Vec<u32>, rules: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new("dashed"),
        kind: NodeKind::Rectangle,
        width: 40.0,
        height: 30.0,
        strokes: vec![Stroke {
            align: StrokeAlign::Outside,
            dash_pattern: vec![4.0, 4.0],
            ..Stroke::default()
        }],
        vector: Some(VectorData {
            baked_stroke_windings: rules.iter().map(|&r| r.to_owned()).collect(),
            stroke_geometry_blobs: blobs,
            ..VectorData::default()
        }),
        ..NodeRecord::default()
    }
}

#[test]
fn per_side_annular_and_stroke_path_emissions() {
    use PathFillRule::{EvenOdd, NonZero};
    use StrokeAlign::{Center, Inside};
    let (doc, resolved, noop) = (AkDesignDocument::default(), ResolvedView::default(), Noop);
    let mut ctx = make_ctx(&doc, &resolved, &noop);
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap());
    let (pid, ts) = (ctx.push_skia_path(&rect).unwrap(), Transform2D::identity());
    let mut emit = |n: &NodeRecord, weight, align, dash: Vec<f32>, [w, h]: [f32; 2]| {
        let mut st = Stroke::default();
        (st.weight, st.align, st.dash_pattern) = (weight, align, dash);
        emit_single_stroke(&mut ctx, n, &st, pid, NonZero, ts, w, h, false).unwrap();
    };
    let sw = StrokeWeights {
        top: 2.0,
        right: 0.0,
        bottom: 4.0,
        left: 0.0,
    };
    let mut n = NodeRecord::default();
    (n.kind, n.corner_radii) = (NodeKind::Rectangle, CornerRadii::uniform(4.0));
    n.stroke_weights = Some(sw);
    emit(&n, 1.0, Inside, vec![], [40.0, 20.0]);
    n.stroke_weights = None;
    (n.corner_radii, n.corner_smoothing) = (CornerRadii::uniform(6.0), 0.5);
    emit(&n, 2.0, Center, vec![], [50.0, 30.0]);
    emit(&n, 2.0, Inside, vec![4.0, 2.0], [50.0, 30.0]);

    let dl = ctx.finish();
    assert_eq!((dl.commands.len(), dl.paths.len()), (3, 2));
    let ok = |c: &PaintCmd, a, dr| matches!(c, PaintCmd::StrokePath { stroke: s, .. } if s.align == a && s.dashed_rrect == dr && !s.open_shape);
    assert!(matches!(
        dl.commands[0],
        PaintCmd::FillPath {
            fill_rule: EvenOdd,
            ..
        }
    ));
    assert!(ok(&dl.commands[1], Center, None));
    assert!(ok(
        &dl.commands[2],
        Inside,
        Some((CornerRadii::uniform(6.0), 0.5))
    ));
}

#[test]
fn aligned_baked_vector_strokes_clip_to_the_fill_path() {
    use StrokeAlign::{Center, Inside, Outside};
    // `net` holds the network segments; an empty slice means the blob index does not resolve.
    let run = |cmd: Option<&str>, align, net: Option<&[(u32, u32)]>| {
        let mut doc = AkDesignDocument::default();
        if let Some(segs) = net.filter(|s| !s.is_empty()) {
            let (n, x, y) = (segs.len() as u32, 40_f32.to_bits(), 30_f32.to_bits());
            let mut words = vec![3, n, 1, 0, 0, 0, 0, x, 0, 0, x, y];
            words.extend(segs.iter().flat_map(|&(s, e)| [0, s, 0, 0, e, 0, 0]));
            words.extend([1, 1, n].into_iter().chain(0..n));
            let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            doc = extra_blob_doc(7, &bytes);
        }
        let n = NodeRecord {
            kind: NodeKind::Vector,
            width: 40.0,
            height: 30.0,
            strokes: vec![Stroke {
                align,
                ..Stroke::default()
            }],
            vector: Some(VectorData {
                path_commands: cmd.map(str::to_owned).into_iter().collect(),
                baked_stroke_paths: vec!["M 0 0 L 40 0 L 40 30 Z".to_owned()],
                network_blob_index: net.map(|_| 7),
                ..VectorData::default()
            }),
            ..NodeRecord::default()
        };
        let (dl, shape) = record(&doc, &n);
        let (clip, fills) = outlines(&dl, shape);
        assert_eq!(fills.len(), 1);
        (clip, codes(&dl))
    };
    let clip = |inverted: bool| (Some(inverted), String::new());
    let unclipped = |code: &str| (None, code.to_owned());
    let (chevron, triangle) = ([(0, 1), (1, 2)], [(0, 1), (1, 2), (2, 0)]);
    let nets: [Option<&[(u32, u32)]>; 4] = [None, Some(&[]), Some(&chevron), Some(&triangle)];

    for fill in ["M 0 0 L 40 0 L 40 30 Z", "M 0 0 L 40 0 L 40 30"].map(Some) {
        for net in nets {
            assert_eq!(run(fill, Inside, net), clip(false), "{fill:?} {net:?}");
            assert_eq!(run(fill, Outside, net), clip(true), "{fill:?} {net:?}");
            assert_eq!(run(fill, Center, net), unclipped(""), "{fill:?} {net:?}");
        }
    }
    let (no_clip, no_network) = ("StrokeAlignClipFallback", "StrokeAlignClosureFallback");
    for align in [Inside, Outside] {
        assert_eq!(run(None, align, Some(&chevron)), unclipped(""));
        assert_eq!(run(None, align, Some(&triangle)), unclipped(no_clip));
        assert_eq!(run(None, align, Some(&[])), unclipped(no_network));
    }
    assert_eq!(run(None, Center, Some(&triangle)), unclipped(""));
}

#[test]
fn thin_shapes_stroke_their_own_centreline() {
    let doc = AkDesignDocument::default();
    let mut n = NodeRecord {
        kind: NodeKind::Line,
        width: 40.0,
        strokes: vec![Stroke {
            weight: 4.0,
            join: StrokeJoin::Bevel,
            dash_pattern: vec![6.0, 2.0],
            ..Stroke::default()
        }],
        ..NodeRecord::default()
    };
    let check = |n: &NodeRecord| {
        let (dl, _) = record(&doc, n);
        let (path, spec) = only_stroke(&dl);
        assert!(spec.open_shape && spec.dashed_rrect.is_none());
        assert_eq!(
            (spec.align, spec.weight, spec.join),
            (StrokeAlign::Center, 4.0, StrokeJoin::Bevel)
        );
        assert_eq!(spec.dash_pattern, [6.0, 2.0]);
        assert_eq!(codes(&dl), "");
        path.clone()
    };
    for align in [
        StrokeAlign::Inside,
        StrokeAlign::Center,
        StrokeAlign::Outside,
    ] {
        n.strokes[0].align = align;
        let points = check(&n).points;
        assert_eq!(points, [[0.0, -2.0], [40.0, -2.0]], "{align:?}");
    }

    (n.kind, n.height) = (NodeKind::Ellipse, 30.0);
    n.ellipse_arc = Some(EllipseArc {
        start_angle: 0.0,
        end_angle: std::f32::consts::PI,
        inner_radius: 1.0,
    });
    assert!(!check(&n).verbs.contains(&PathVerb::Close));
    assert!(record(&doc, &n).1.is_none(), "a thin arc has no shape path");

    n.strokes[0].weight = 0.0;
    n.strokes[0].paint = Paint {
        kind: PaintKind::Video {
            video_hash: "v".to_owned(),
            poster_hash: None,
        },
        ..Paint::default()
    };
    let (dl, _) = record(&doc, &n);
    assert!(dl.commands.is_empty());
    assert_eq!(codes(&dl), "UnsupportedPaintDiagnostic");
}

#[test]
fn render_only_dashes_are_drawn_from_their_blobs() {
    use PathFillRule::{EvenOdd, NonZero};
    let triangle = triangle_blob();
    let blobs: [&[u8]; 4] = [&triangle, &[], &triangle, &[0xff]];
    let draw = |n: &NodeRecord| {
        let (dl, shape) = record(&render_only_doc(n, &blobs), n);
        assert_eq!(codes(&dl), "");
        outlines(&dl, shape)
    };
    // One rule per blob goes by blob index; otherwise the empty blob has no rule of its own.
    let cases: [(&[&str], [PathFillRule; 2]); 4] = [
        (&["ODD", "ODD", "NONZERO"], [EvenOdd, NonZero]),
        (&["ODD", "NONZERO"], [EvenOdd, NonZero]),
        (&["ODD"], [EvenOdd, NonZero]),
        (&[], [NonZero, NonZero]),
    ];
    for (rules, want) in cases {
        let n = dashed_rect(vec![0, 1, 2], rules);
        assert_eq!(draw(&n), (Some(true), want.to_vec()), "{rules:?}");
    }
    let mut vector = dashed_rect(vec![0], &["ODD"]);
    vector.kind = NodeKind::Vector;
    assert_eq!(draw(&vector), (None, vec![EvenOdd]));

    for bad in [3, 9] {
        let n = dashed_rect(vec![0, bad], &[]);
        let (dl, _) = record(&render_only_doc(&n, &blobs), &n);
        assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
        assert_eq!(codes(&dl), "StrokeGeometryBlobFallback");
        let diag = &dl.diagnostics[0];
        assert_eq!(diag.node_id.as_deref(), Some("dashed"));
        assert!(diag.message.contains(&format!("blob {bad} ")));
    }
}

#[test]
fn stored_dashes_are_not_drawn_for_an_edited_or_editable_node() {
    let (triangle, stored) = (triangle_blob(), dashed_rect(vec![0], &["NONZERO"]));
    let doc = render_only_doc(&stored, &[&triangle]);
    let recomputed = |doc: &AkDesignDocument, n: &NodeRecord| {
        let (dl, _) = record(doc, n);
        assert_eq!(codes(&dl), "");
        assert!(only_stroke(&dl).1.dashed_rrect.is_some());
    };
    type Edit = fn(&mut NodeRecord);
    let edits: [Edit; 7] = [
        |n| n.strokes[0].weight = 3.0,
        |n| n.strokes[0].align = StrokeAlign::Inside,
        |n| n.strokes[0].dash_pattern = vec![4.0, 5.0],
        |n| n.strokes[0].cap = StrokeCap::Round,
        |n| n.width = 41.0,
        |n| n.corner_radii.top_left = 4.0,
        |n| n.kind = NodeKind::Frame,
    ];
    for edit in edits {
        let mut n = stored.clone();
        edit(&mut n);
        recomputed(&doc, &n);
    }
    recomputed(&extra_blob_doc(0, &triangle), &stored);

    // A change of paint keeps the outline.
    let mut repainted = stored.clone();
    repainted.strokes.push(stored.strokes[0].clone());
    repainted.strokes[0].paint.opacity = 0.5;
    let (dl, _) = record(&doc, &repainted);
    let is_outline = |c: &&PaintCmd| matches!(c, PaintCmd::FillPath { .. });
    assert_eq!(dl.commands.iter().filter(is_outline).count(), 2);
}

#[test]
fn expand_stroke_scales_align_clips_dashed_rrect_and_arrows() {
    use StrokeAlign::{Center, Inside, Outside};
    use StrokeAlignClip as Clip;
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let (r8, sz) = (CornerRadii::uniform(8.0), [40.0, 20.0]);
    let rrect = build_skia_order_rrect([0.0, 0.0, 40.0, 20.0], [8.0; 4], 0.0).unwrap();
    let curved = PathData::from_tiny_skia_path(&rrect);
    let run = |p: &PathData, sp: &StrokeSpec, sc| {
        expand_stroke_path_for_scale(p, sz, sp, sc, &budget)
            .unwrap()
            .unwrap()
    };
    let mut sp = StrokeSpec {
        weight: 2.0,
        align: Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: vec![],
        dash_offset: 0.0,
        dashed_rrect: None,
        open_shape: false,
        svg_hairline_compat: false,
    };
    let (e1, e2) = (run(&curved, &sp, 1.0), run(&curved, &sp, 2.0));
    assert!(e1.align_clip == Clip::None && e1.arrow_caps_path.is_none());
    assert!(e2.stroke_path.verbs.len() >= e1.stroke_path.verbs.len());
    assert!(e2.estimated_bytes() > 0);
    sp.align = Inside;
    assert_eq!(run(&curved, &sp, 1.0).align_clip, Clip::Inside);
    sp.align = Outside;
    assert_eq!(run(&curved, &sp, 1.0).align_clip, Clip::Outside);

    (sp.align, sp.dash_pattern, sp.dashed_rrect) = (Inside, vec![4.0, 2.0], Some((r8, 0.0)));
    let de = run(&curved, &sp, 1.0);
    assert!(de.align_clip == Clip::None && de.arrow_caps_path.is_none());
    assert!(!de.stroke_path.is_empty());

    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(40.0, 0.0);
    let line = PathData::from_tiny_skia_path(&pb.finish().unwrap());
    (sp.dash_pattern, sp.dashed_rrect, sp.open_shape) = (vec![], None, true);
    for cap in [StrokeCap::LineArrow, StrokeCap::TriangleArrow] {
        sp.cap = cap;
        let ae = run(&line, &sp, 1.0);
        assert_eq!(ae.align_clip, Clip::None);
        assert!(!ae.arrow_caps_path.as_ref().unwrap().is_empty());
        assert!(ae.estimated_bytes() > ae.stroke_path.estimated_bytes());
    }
}
