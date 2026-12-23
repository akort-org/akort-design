use super::*;
use crate::ir::{
    CapabilityDiagnostic, FontFaceData, RawBlobRef, ResolvedView, ShapedText,
    SharedPreservedFigData, TextData, TextMetrics, VectorData,
};
use crate::limits::DesignLimits;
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
fn baked_vector_strokes_clip_only_when_closed() {
    use StrokeAlign::{Center, Inside, Outside};
    use base64::Engine as _;
    // `net` holds the network segments; an empty slice means the blob index does not resolve.
    let run = |cmd: &str, align, net: Option<&[(u32, u32)]>| {
        let mut doc = AkDesignDocument::default();
        if let Some(segs) = net.filter(|s| !s.is_empty()) {
            let (n, x, y) = (segs.len() as u32, 40_f32.to_bits(), 30_f32.to_bits());
            let mut words = vec![3, n, 1, 0, 0, 0, 0, x, 0, 0, x, y];
            words.extend(segs.iter().flat_map(|&(s, e)| [0, s, 0, 0, e, 0, 0]));
            words.extend([1, 1, n].into_iter().chain(0..n));
            let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            let blob = RawBlobRef {
                index: 7,
                sha256: String::new(),
                bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            };
            let mut preserved = PreservedFigData::default();
            preserved.extra_blobs.insert(7, blob);
            doc.preserved = Some(SharedPreservedFigData::new(preserved));
        }
        let (resolved, noop, mut n) = (ResolvedView::default(), Noop, NodeRecord::default());
        let mut ctx = make_ctx(&doc, &resolved, &noop);
        (n.kind, n.width, n.height) = (NodeKind::Vector, 40.0, 30.0);
        n.strokes.push(Stroke::default());
        n.strokes[0].align = align;
        n.vector = Some(VectorData {
            path_commands: vec![cmd.to_owned()],
            baked_stroke_paths: vec![cmd.to_owned()],
            network_blob_index: net.map(|_| 7),
            ..VectorData::default()
        });
        let prep = prepare_node_strokes(&mut ctx, &n, &n.id, 40.0, 30.0).unwrap();
        let path = ctx.build_node_path_for_ctx(&n, 40.0, 30.0).unwrap();
        let pid = ctx.push_skia_path(&path.unwrap()).unwrap();
        let (ts, shape) = (Transform2D::identity(), Some((pid, PathFillRule::NonZero)));
        emit_node_strokes(&mut ctx, &n, ts, 40.0, 30.0, shape, prep).unwrap();
        let (dl, diags) = ctx.finish_with_diagnostics();
        use PaintCmd::{FillPath, PopClip, PushClip};
        let clip = match dl.commands.as_slice() {
            [FillPath { .. }] => None,
            [PushClip { path, inverted, .. }, FillPath { .. }, PopClip] if *path == pid => {
                Some(*inverted)
            }
            other => panic!("unexpected commands: {other:?}"),
        };
        let fell_back = |d: &CapabilityDiagnostic| d.code == "StrokeAlignClosureFallback";
        (clip, diags.iter().any(fell_back))
    };
    let (closed, open) = ("M 0 0 L 40 0 L 40 30 Z", "M 0 0 L 40 0 L 40 30");
    assert_eq!(run(closed, Inside, None), (Some(false), false));
    assert_eq!(run(closed, Outside, None), (Some(true), false));
    assert_eq!(run(closed, Center, None), (None, false));
    assert_eq!(run(open, Inside, None), (None, false));
    assert_eq!(run(open, Outside, None), (None, false));
    let (chevron, triangle) = ([(0, 1), (1, 2)], [(0, 1), (1, 2), (2, 0)]);
    assert_eq!(run(closed, Inside, Some(&chevron)), (None, false));
    assert_eq!(run(closed, Outside, Some(&triangle)), (Some(true), false));
    assert_eq!(run(closed, Inside, Some(&[])), (Some(false), true));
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
