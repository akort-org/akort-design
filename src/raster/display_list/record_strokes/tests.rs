use tiny_skia::{PathBuilder, Rect, Transform};

use super::*;
use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
use crate::ir::{
    CompactWireStore, CornerRadii, DerivedStrokeOutline, EllipseArc, ExpandedInstance,
    FontFaceData, Paint, PaintKind, RawBlobRef, RenderFacts, ResolvedView, ShapedText,
    SharedPreservedFigData, StrokeCap, StrokeJoin, StrokeWeights, TextData, TextMetrics,
    UnpaintedStrokeStyle,
};
use crate::limits::{DesignLimits, MemoryReservation};
use crate::raster::build_rounded_rect_path;
use crate::raster::display_list::DisplayList;
use crate::raster::display_list::record_ctx::RecordInputs;
use crate::raster::display_list::record_scene::record_children_with_masks;
use crate::traits::{IconResolver, TextShaper};

mod rounded;
mod variable_width;
mod wavering;

const LEAF: WireGuid = guid(2);
const INNER: WireGuid = guid(8);
const OUTER: WireGuid = guid(9);

const fn guid(local_id: u32) -> WireGuid {
    WireGuid {
        session_id: 1,
        local_id,
    }
}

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
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    RecordContext::new(inputs, [0.0, 0.0, 100.0, 100.0], None).unwrap()
}

/// Records the strokes of `n` at its own size, outside any instance; also returns its shape path.
fn record(doc: &AkDesignDocument, n: &NodeRecord) -> (DisplayList, Option<PathId>) {
    let occ_id = OccurrenceId::new(n.id.as_str());
    record_at(
        doc,
        &ResolvedView::default(),
        n,
        &occ_id,
        [n.width, n.height],
    )
}

/// Records the strokes of `n` as `record_scene` does for the occurrence `occ_id`; also returns its shape path.
fn record_at(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    n: &NodeRecord,
    occ_id: &OccurrenceId,
    [w, h]: [f32; 2],
) -> (DisplayList, Option<PathId>) {
    let noop = Noop;
    let mut ctx = make_ctx(doc, resolved, &noop);
    let prep = prepare_node_strokes(&mut ctx, n, occ_id, &n.id, w, h).unwrap();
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
    derived_doc(node, blobs, &[], &[])
}

type StoredOutlines<'a> = (&'a [WireGuid], &'a [DerivedStrokeOutline]);
type StoredSize<'a> = (&'a [WireGuid], [f32; 2]);

/// A render-only import that also holds stroke outlines and sizes stated by instances.
fn derived_doc(
    node: &NodeRecord,
    blobs: &[&[u8]],
    strokes: &[StoredOutlines<'_>],
    sizes: &[StoredSize<'_>],
) -> AkDesignDocument {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut charge = budget.try_reserve(0).unwrap();
    let mut facts = RenderFacts::default();
    for (path, outlines) in strokes {
        let table = &mut facts.derived_strokes;
        table.push(path, outlines, &budget, &mut charge).unwrap();
    }
    for (path, size) in sizes {
        let table = &mut facts.boxes;
        table
            .push(path, Some(*size), None, &budget, &mut charge)
            .unwrap();
    }
    facts.derived_strokes.sort_and_dedup();
    facts.boxes.sort_and_dedup();
    doc_with_facts(node, blobs, facts, charge, &budget)
}

/// A render-only import that holds `node`, `blobs` and `facts`, which `charge` pays for.
fn doc_with_facts(
    node: &NodeRecord,
    blobs: &[&[u8]],
    facts: RenderFacts,
    charge: MemoryReservation,
    budget: &RequestMemoryBudget,
) -> AkDesignDocument {
    let mut builder = RetainedMessageBuilder::new(budget).unwrap();
    for blob in blobs {
        builder.push_blob(blob).unwrap();
    }
    let RetainedMessage {
        mut message,
        blob_slices,
        mut reservation,
    } = builder.finish().unwrap();
    message
        .attach_render_facts(facts, charge, &mut reservation)
        .unwrap();
    let mut doc = doc_of(PreservedFigData {
        wire_store: CompactWireStore {
            render_only: Some(message),
            blob_slices,
            ..CompactWireStore::default()
        },
        ..PreservedFigData::default()
    });
    doc.nodes.insert(node.id.clone(), node.clone());
    doc
}

/// A view that holds `n` within `instances`, outermost first, and the occurrence of `n`, which has a stored box.
fn view_within(n: &NodeRecord, instances: &[WireGuid]) -> (ResolvedView, OccurrenceId) {
    let mut view = ResolvedView::default();
    let instance = |&guid: &WireGuid| NodeRecord {
        kind: NodeKind::Instance,
        wire_guid: Some(guid),
        ..NodeRecord::default()
    };
    let mut parent = None;
    for (depth, record) in instances.iter().map(instance).enumerate() {
        let id = OccurrenceId::new(format!("instance{depth}"));
        insert_occurrence(&mut view, &id, parent.replace(id.clone()), record);
    }
    let leaf = OccurrenceId::new("leaf");
    insert_occurrence(&mut view, &leaf, parent, n.clone());
    view.stored_geometry.insert(leaf.clone());
    (view, leaf)
}

fn insert_occurrence(
    view: &mut ResolvedView,
    id: &OccurrenceId,
    parent: Option<OccurrenceId>,
    record: NodeRecord,
) {
    let expanded = ExpandedInstance {
        occurrence_id: id.clone(),
        source_node_id: record.id.clone(),
        component_id: None,
        parent,
        children: Vec::new(),
        effective_node: record,
    };
    view.instances.insert(id.clone(), expanded);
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
    use PathFillRule::NonZero;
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
    emit(&n, 2.0, Center, vec![2.0, 4.0], [50.0, 30.0]);
    emit(&n, 2.0, Inside, vec![4.0, 2.0], [50.0, 30.0]);

    let dl = ctx.finish();
    assert_eq!((dl.commands.len(), dl.paths.len()), (3, 2));
    let ok = |c: &PaintCmd, a, dr| matches!(c, PaintCmd::StrokePath { stroke: s, .. } if s.align == a && s.ring == dr && !s.open_shape);
    assert!(matches!(
        dl.commands[0],
        PaintCmd::FillPath {
            fill_rule: NonZero,
            ..
        }
    ));
    assert!(ok(&dl.commands[1], Center, None));
    // Dashes follow the outline itself, under a clip.
    assert!(ok(&dl.commands[2], Inside, None));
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
        assert!(spec.open_shape && spec.ring.is_none());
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
fn the_clip_of_a_stored_outline_is_a_cubic_copy_of_the_shape() {
    let triangle = triangle_blob();
    for (align, inverted) in [(StrokeAlign::Inside, false), (StrokeAlign::Outside, true)] {
        let mut n = dashed_rect(vec![0], &[]);
        n.corner_radii = CornerRadii::uniform(6.0);
        n.fills = vec![Paint::default(), Paint::default()];
        n.strokes[0].align = align;
        n.strokes.push(n.strokes[0].clone());
        let (doc, noop) = (render_only_doc(&n, &[&triangle]), Noop);
        let resolved = ResolvedView::default();
        let mut ctx = make_ctx(&doc, &resolved, &noop);
        let roots = [(OccurrenceId::new("dashed"), n.id.clone())];
        record_children_with_masks(&mut ctx, &roots, Transform2D::identity(), None).unwrap();
        let dl = ctx.finish();
        assert_eq!(codes(&dl), "");

        let clips = dl.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::PushClip {
                path, inverted: i, ..
            } => Some((*path, *i)),
            _ => None,
        });
        let clips: Vec<_> = clips.collect();
        let [(fill, under_stroke), (shape, entry)] = *dl.rounded_rects() else {
            panic!("expected two entries, got {:?}", dl.rounded_rects());
        };
        assert_eq!((under_stroke.radii, entry.radii), ([6.0; 4], [6.0; 4]));
        assert!(under_stroke.has_cubic_corners && !entry.has_cubic_corners);
        assert_eq!(dl.path(fill), dl.path(shape));
        let clip = clips[0].0;
        assert_eq!(clips, [(clip, inverted); 2], "both strokes share a copy");
        assert_ne!(clip, shape);
        assert_eq!(dl.path(clip), dl.path(shape));
        assert_eq!(
            dl.paths.len(),
            4,
            "the fill, the shape, its copy and the outline"
        );
    }
}

#[test]
fn stored_dashes_are_not_drawn_for_an_edited_or_editable_node() {
    let (triangle, stored) = (triangle_blob(), dashed_rect(vec![0], &["NONZERO"]));
    let doc = render_only_doc(&stored, &[&triangle]);
    let recomputed = |doc: &AkDesignDocument, n: &NodeRecord| {
        let (dl, _) = record(doc, n);
        assert_eq!(codes(&dl), "");
        assert!(!only_stroke(&dl).1.dash_pattern.is_empty());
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
fn a_layer_without_stroke_paint_keeps_its_outline_for_a_stroke_of_its_geometry() {
    let triangle = triangle_blob();
    let n = dashed_rect(vec![0], &["NONZERO"]);
    let stroke = &n.strokes[0];
    let own = UnpaintedStrokeStyle {
        weight: stroke.weight,
        align: stroke.align,
        cap: stroke.cap,
        join: stroke.join,
        miter_limit: stroke.miter_limit,
        dash_pattern: stroke.dash_pattern.clone(),
    };
    let draw = |strokes: Vec<Stroke>, style: Option<UnpaintedStrokeStyle>| {
        let stored = NodeRecord {
            strokes,
            unpainted_stroke_style: style.map(Box::new),
            ..n.clone()
        };
        let (dl, shape) = record(&render_only_doc(&stored, &[&triangle]), &n);
        assert_eq!(codes(&dl), "");
        (dl, shape)
    };
    let (dl, shape) = draw(vec![], Some(own.clone()));
    let want = (Some(true), vec![PathFillRule::NonZero]);
    assert_eq!(outlines(&dl, shape), want);

    let heavier = UnpaintedStrokeStyle {
        weight: own.weight + 1.0,
        ..own.clone()
    };
    let sparser = UnpaintedStrokeStyle {
        dash_pattern: vec![4.0, 5.0],
        ..own.clone()
    };
    for style in [Some(heavier), Some(sparser), None] {
        let (dl, _) = draw(vec![], style);
        assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
    }

    // A stored stroke counts alone, whatever the unpainted geometry says.
    let mut other = n.strokes[0].clone();
    other.weight += 1.0;
    let (dl, _) = draw(vec![other], Some(own));
    assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
}

const RESIZED: [f32; 2] = [40.0, 60.0];
const MISSING: &str = "DerivedStrokeGeometryMissing";

fn outline(commands_blob: u32, even_odd: bool) -> DerivedStrokeOutline {
    DerivedStrokeOutline {
        commands_blob,
        even_odd,
    }
}

/// The rectangle of [`dashed_rect`] as a layer with a GUID and no outline of its own.
fn dashed_leaf() -> NodeRecord {
    NodeRecord {
        wire_guid: Some(LEAF),
        ..dashed_rect(vec![], &[])
    }
}

#[test]
fn a_resized_dashed_layer_draws_the_outline_its_instance_stores() {
    use PathFillRule::{EvenOdd, NonZero};
    let (n, triangle) = (dashed_leaf(), triangle_blob());
    let blobs: [&[u8]; 3] = [&triangle, &[], &[0xff]];
    let (view, occ) = view_within(&n, &[INNER]);
    let draw = |stored: &[DerivedStrokeOutline]| {
        let doc = derived_doc(&n, &blobs, &[(&[INNER, LEAF], stored)], &[]);
        record_at(&doc, &view, &n, &occ, RESIZED)
    };
    let (dl, shape) = draw(&[outline(0, true), outline(1, true), outline(0, false)]);
    assert_eq!(codes(&dl), "");
    assert_eq!(
        outlines(&dl, shape),
        (Some(true), vec![EvenOdd, NonZero]),
        "the empty blob draws nothing"
    );
    assert!(dl.glyph_runs().is_empty(), "a baked stroke is no text");
    let PaintCmd::FillPath { path, .. } = &dl.commands[1] else {
        panic!("not an outline: {:?}", dl.commands[1]);
    };
    let points = &dl.path(*path).unwrap().points;
    assert_eq!(*points, [[0.0, 0.0], [40.0, 0.0], [40.0, 30.0]]);

    let covering_nothing: [&[DerivedStrokeOutline]; 2] = [&[], &[outline(1, false)]];
    for stored in covering_nothing {
        let (dl, _) = draw(stored);
        assert!(dl.commands.is_empty(), "{:?}", dl.commands);
        assert_eq!(codes(&dl), "");
    }

    for bad in [2, 9] {
        let (dl, _) = draw(&[outline(0, false), outline(bad, false)]);
        assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
        assert_eq!(codes(&dl), "StrokeGeometryBlobFallback");
        let message = &dl.diagnostics[0].message;
        assert!(message.contains(&format!("blob {bad} ")), "{message}");
    }
}

#[test]
fn dashes_of_a_resized_layer_without_a_usable_outline_are_computed_and_reported() {
    let (n, triangle) = (dashed_leaf(), triangle_blob());
    let blobs: [&[u8]; 1] = [&triangle];
    let stored = [outline(0, false)];
    let computed = |doc: &AkDesignDocument, n: &NodeRecord, view: &ResolvedView, occ, size| {
        let (dl, _) = record_at(doc, view, n, occ, size);
        assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
        codes(&dl)
    };
    let (view, occ) = view_within(&n, &[INNER]);
    let none = derived_doc(&n, &blobs, &[], &[]);
    let of_master = derived_doc(&n, &blobs, &[(&[LEAF], &stored)], &[]);
    let own_size = [n.width, n.height];
    assert_eq!(computed(&none, &n, &view, &occ, RESIZED), MISSING);
    assert_eq!(computed(&of_master, &n, &view, &occ, RESIZED), MISSING);
    assert_eq!(computed(&none, &n, &view, &occ, own_size), "");
    let (outside, alone) = view_within(&n, &[]);
    assert_eq!(computed(&none, &n, &outside, &alone, RESIZED), "");

    let mut vector = n.clone();
    vector.kind = NodeKind::Vector;
    let shape = vector.vector.as_mut().unwrap();
    shape.path_commands = vec!["M 0 0 L 40 0 L 40 30 Z".to_owned()];
    assert_eq!(computed(&none, &vector, &view, &occ, RESIZED), "");

    // Without a stored box the layer may have any size by now, so no stored outline counts.
    let doc = derived_doc(&n, &blobs, &[(&[INNER, LEAF], &stored)], &[]);
    let mut edited = view.clone();
    edited.stored_geometry.clear();
    assert_eq!(computed(&doc, &n, &edited, &occ, RESIZED), "");
}

#[test]
fn an_outline_stored_for_another_size_than_the_outer_instance_states_is_stale() {
    let (n, triangle) = (dashed_leaf(), triangle_blob());
    let (view, occ) = view_within(&n, &[OUTER, INNER]);
    let stored = [outline(0, false)];
    let (inner, outer) = ([INNER, LEAF], [OUTER, INNER, LEAF]);
    let draw = |sizes: &[StoredSize<'_>]| {
        let doc = derived_doc(&n, &[&triangle], &[(&inner, &stored)], sizes);
        record_at(&doc, &view, &n, &occ, RESIZED)
    };
    let current: [&[StoredSize<'_>]; 3] = [
        &[],
        &[(&inner, RESIZED)],
        &[(&inner, RESIZED), (&outer, RESIZED)],
    ];
    for sizes in current {
        let (dl, shape) = draw(sizes);
        assert_eq!(codes(&dl), "", "{sizes:?}");
        assert_eq!(outlines(&dl, shape).1.len(), 1, "{sizes:?}");
    }
    let (dl, _) = draw(&[(&inner, [40.0, 45.0]), (&outer, RESIZED)]);
    assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
    assert_eq!(codes(&dl), MISSING);

    // No path states a size here, but the outer instance shows the layer twice as large.
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut charge = budget.try_reserve(0).unwrap();
    let mut facts = RenderFacts::default();
    let (strokes, boxes) = (&mut facts.derived_strokes, &mut facts.boxes);
    strokes.push(&inner, &stored, &budget, &mut charge).unwrap();
    boxes.push_scale(OUTER, 2.0, &budget, &mut charge).unwrap();
    let doc = doc_with_facts(&n, &[&triangle], facts, charge, &budget);
    let (dl, _) = record_at(&doc, &view, &n, &occ, [80.0, 60.0]);
    assert_eq!(only_stroke(&dl).1.dash_pattern, [4.0, 4.0]);
    assert_eq!(codes(&dl), MISSING);
}

#[test]
fn expand_stroke_scales_align_clips_ring_and_arrows() {
    use StrokeAlign::{Center, Inside, Outside};
    use StrokeAlignClip as Clip;
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let (r8, sz) = (CornerRadii::uniform(8.0), [40.0, 20.0]);
    let rrect = build_rounded_rect_path(40.0, 20.0, r8, 0.0).unwrap();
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
        ring: None,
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

    (sp.align, sp.dash_pattern, sp.ring) = (Inside, vec![4.0, 2.0], None);
    let de = run(&curved, &sp, 1.0);
    assert!(de.align_clip == Clip::Inside && de.arrow_caps_path.is_none());
    assert!(!de.stroke_path.is_empty());

    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(40.0, 0.0);
    let line = PathData::from_tiny_skia_path(&pb.finish().unwrap());
    (sp.dash_pattern, sp.ring, sp.open_shape) = (vec![], None, true);
    for cap in [StrokeCap::LineArrow, StrokeCap::TriangleArrow] {
        sp.cap = cap;
        let ae = run(&line, &sp, 1.0);
        assert_eq!(ae.align_clip, Clip::None);
        assert!(ae.arrow_caps_path.is_none());
        // The caps are wider than the line, and nothing cancels where they meet it.
        assert!(
            ae.stroke_path.bounds[3] > 2.0,
            "{:?}",
            ae.stroke_path.bounds
        );
        let path = ae.stroke_path.to_tiny_skia_path().unwrap();
        let mut mask = tiny_skia::Mask::new(40, 1).unwrap();
        mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
        assert!(mask.data()[4..36].iter().all(|v| *v == 255), "{cap:?}");
        sp.align = Outside;
        sp.open_shape = false;
        let cut = run(&line, &sp, 1.0);
        assert!(!cut.arrow_caps_path.as_ref().unwrap().is_empty());
        assert!(cut.estimated_bytes() > cut.stroke_path.estimated_bytes());
        (sp.align, sp.open_shape) = (Center, true);
    }
}
