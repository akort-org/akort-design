//! Undashed strokes of round boxes: the ring that equals Figma's outline, and the stored one around smooth corners.
use super::*;

const APPROXIMATE: &str = "RoundedStrokeApproximation";

fn round_box(
    [width, height]: [f32; 2],
    radius: f32,
    weight: f32,
    align: StrokeAlign,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new("round"),
        kind: NodeKind::RoundedRectangle,
        width,
        height,
        corner_radii: CornerRadii::uniform(radius),
        strokes: vec![Stroke {
            weight,
            align,
            ..Stroke::default()
        }],
        ..NodeRecord::default()
    }
}

fn expanded(dl: &DisplayList, size: [f32; 2]) -> ExpandedStroke {
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let (path, spec) = only_stroke(dl);
    let expanded = expand_stroke_path_for_scale(path, size, spec, 1.0, &budget);
    expanded.unwrap().unwrap()
}

/// Every cubic of `path` with its start, in path order.
fn cubics(path: &PathData) -> Vec<[[f32; 2]; 4]> {
    let mut points = path.points.iter().copied();
    let mut next = || points.next().unwrap();
    let (mut out, mut from) = (Vec::new(), [0.0; 2]);
    for verb in &path.verbs {
        match verb {
            PathVerb::MoveTo | PathVerb::LineTo => from = next(),
            PathVerb::CubicTo => {
                let [a, b, to] = [next(), next(), next()];
                out.push([from, a, b, to]);
                from = to;
            }
            PathVerb::QuadTo => panic!("a ring has no quads"),
            PathVerb::Close => {}
        }
    }
    out
}

/// Around the top left corner: both edges of the stroke, from the left side to the top.
struct StoredRing {
    align: StrokeAlign,
    size: [f32; 2],
    radius: f32,
    weight: f32,
    edges: [[[f32; 2]; 4]; 2],
}

/// As Figma stores them, except that the inner edge of an outside stroke is that of the box, which clips it.
const STORED: [StoredRing; 4] = [
    // sds 9762:855.
    StoredRing {
        align: StrokeAlign::Center,
        size: [239.0, 38.0],
        radius: 8.0,
        weight: 1.0,
        edges: [
            [[-0.5, 8.0], [-0.5, 3.30558], [3.30558, -0.5], [8.0, -0.5]],
            [[0.5, 8.0], [0.5, 3.85786], [3.85786, 0.5], [8.0, 0.5]],
        ],
    },
    // sds 565:14989, 120 x 40, as the instance 175:5195 resizes it.
    StoredRing {
        align: StrokeAlign::Center,
        size: [272.0, 40.0],
        radius: 8.0,
        weight: 1.0,
        edges: [
            [[-0.5, 8.0], [-0.5, 3.30558], [3.30558, -0.5], [8.0, -0.5]],
            [[0.5, 8.0], [0.5, 3.85786], [3.85786, 0.5], [8.0, 0.5]],
        ],
    },
    // material3 50770:11451.
    StoredRing {
        align: StrokeAlign::Outside,
        size: [412.0, 892.0],
        radius: 18.0,
        weight: 8.0,
        edges: [
            [[-8.0, 18.0], [-8.0, 3.64062], [3.64059, -8.0], [18.0, -8.0]],
            [[0.0, 18.0], [0.0, 8.05887], [8.05887, 0.0], [18.0, 0.0]],
        ],
    },
    // material3 58718:36765, 100 x 84, as the instance 52949:27951 resizes it.
    StoredRing {
        align: StrokeAlign::Outside,
        size: [120.0, 84.0],
        radius: 10.0,
        weight: 3.0,
        edges: [
            [[-3.0, 10.0], [-3.0, 2.8203], [2.8203, -3.0], [10.0, -3.0]],
            [[0.0, 10.0], [0.0, 4.47715], [4.47715, 0.0], [10.0, 0.0]],
        ],
    },
];

fn assert_stored_ring(dl: &DisplayList, stored: &StoredRing, case: &str) {
    assert_eq!(codes(dl), "", "{case}");
    let ring = expanded(dl, stored.size);
    let form = (ring.fill_rule, ring.align_clip);
    assert_eq!(
        form,
        (PathFillRule::EvenOdd, StrokeAlignClip::None),
        "{case}"
    );
    let cubics = cubics(&ring.stroke_path);
    assert_eq!(cubics.len(), 8, "{case}");
    let [w, h] = stored.size;
    for edge in stored.edges {
        let turned = edge.map(|[x, y]| [w - x, h - y]);
        for want in [edge, turned] {
            let is_want = |got: &&[[f32; 2]; 4]| {
                let mut pairs = got.iter().flatten().zip(want.iter().flatten());
                pairs.all(|(g, w)| (g - w).abs() <= 1e-4)
            };
            assert_eq!(cubics.iter().filter(is_want).count(), 1, "{case}: {want:?}");
        }
    }
}

#[test]
fn centred_and_outside_strokes_draw_the_ring_that_figma_stores() {
    let authored = AkDesignDocument::default();
    for stored in &STORED {
        let case = format!("{:?} {:?}", stored.align, stored.size);
        let own = round_box(stored.size, stored.radius, stored.weight, stored.align);
        let (dl, _) = record(&authored, &own);
        assert_stored_ring(&dl, stored, &format!("{case} authored"));

        // The import drops this outline, which would draw a triangle.
        let mut imported = own.clone();
        imported.wire_guid = Some(LEAF);
        imported.vector = dashed_rect(vec![0], &["NONZERO"]).vector;
        let triangle = triangle_blob();
        let (dl, _) = record(&render_only_doc(&imported, &[&triangle]), &imported);
        assert_stored_ring(&dl, stored, &format!("{case} own size"));

        let master = NodeRecord {
            width: 70.0,
            height: 50.0,
            ..imported
        };
        let (view, occ) = view_within(&master, &[INNER]);
        let outlines = [outline(0, false)];
        let rows: [&[StoredOutlines<'_>]; 2] = [&[(&[INNER, LEAF], &outlines)], &[]];
        for (rows, name) in rows.into_iter().zip(["instance size", "resized"]) {
            let doc = derived_doc(&master, &[&triangle], rows, &[]);
            let (dl, _) = record_at(&doc, &view, &master, &occ, stored.size);
            assert_stored_ring(&dl, stored, &format!("{case} {name}"));
        }
    }
}

/// A box with smooth corners, and the triangle as its stored stroke outline.
fn smooth_leaf(align: StrokeAlign) -> NodeRecord {
    NodeRecord {
        wire_guid: Some(LEAF),
        corner_smoothing: 0.6,
        vector: dashed_rect(vec![0], &["NONZERO"]).vector,
        ..round_box([40.0, 30.0], 8.0, 2.0, align)
    }
}

#[test]
fn a_stroke_around_smooth_corners_draws_its_stored_outline() {
    use PathFillRule::NonZero;
    let triangle = triangle_blob();
    for (align, clip) in [
        (StrokeAlign::Inside, Some(false)),
        (StrokeAlign::Center, None),
        (StrokeAlign::Outside, Some(true)),
    ] {
        let n = smooth_leaf(align);
        let (dl, shape) = record(&render_only_doc(&n, &[&triangle]), &n);
        assert_eq!(codes(&dl), "", "{align:?}");
        assert_eq!(outlines(&dl, shape), (clip, vec![NonZero]), "{align:?}");

        let (view, occ) = view_within(&n, &[INNER]);
        let stored = [outline(0, false)];
        let doc = derived_doc(&n, &[&triangle], &[(&[INNER, LEAF], &stored)], &[]);
        let (dl, shape) = record_at(&doc, &view, &n, &occ, RESIZED);
        assert_eq!(codes(&dl), "", "{align:?}");
        assert_eq!(outlines(&dl, shape), (clip, vec![NonZero]), "{align:?}");
    }
}

#[test]
fn a_stroke_around_smooth_corners_without_a_usable_outline_is_reported() {
    let triangle = triangle_blob();
    let reported = |dl: &DisplayList, want: &str| {
        assert!(only_stroke(dl).1.ring.is_some());
        assert_eq!(codes(dl), want);
        assert_eq!(dl.diagnostics[0].node_id.as_deref(), Some("round"));
    };
    let n = smooth_leaf(StrokeAlign::Inside);
    let (view, occ) = view_within(&n, &[INNER]);
    let doc = render_only_doc(&n, &[&triangle]);
    reported(&record_at(&doc, &view, &n, &occ, RESIZED).0, APPROXIMATE);
    reported(&record(&AkDesignDocument::default(), &n).0, APPROXIMATE);

    let mut edited = n.clone();
    edited.corner_smoothing = 0.8;
    reported(&record(&doc, &edited).0, APPROXIMATE);

    let mut dropped = n.clone();
    dropped.vector = None;
    reported(
        &record(&render_only_doc(&dropped, &[&triangle]), &dropped).0,
        APPROXIMATE,
    );
    let pruned = render_only_doc(&n, &[]);
    let both = format!("StrokeGeometryBlobFallback,{APPROXIMATE}");
    reported(&record(&pruned, &n).0, &both);

    // Sides of their own weight taper along corners of different radii, which is no exact offset either.
    let mut sides = n;
    sides.stroke_weights = Some(StrokeWeights {
        top: 1.0,
        right: 2.0,
        bottom: 2.0,
        left: 2.0,
    });
    let (dl, _) = record(&AkDesignDocument::default(), &sides);
    assert!(matches!(dl.commands[..], [PaintCmd::FillPath { .. }]));
    assert!(dl.glyph_runs().is_empty());
    assert_eq!(codes(&dl), "", "equal radii cut the straight sides");
    sides.corner_radii.top_right += 1.0;
    let (dl, _) = record(&AkDesignDocument::default(), &sides);
    assert_eq!(codes(&dl), APPROXIMATE);
}

#[test]
fn an_undashed_stroke_expands_to_a_ring_where_that_is_exact() {
    use PathFillRule::{EvenOdd, NonZero};
    use StrokeAlign::{Center, Inside, Outside};
    use StrokeAlignClip as Clip;
    let doc = AkDesignDocument::default();
    let left = CornerRadii {
        top_right: 0.0,
        bottom_right: 0.0,
        ..CornerRadii::uniform(100.0)
    };
    let round = CornerRadii::uniform(6.0);
    let sharp = CornerRadii::uniform(0.0);
    let ring = (EvenOdd, Clip::None);
    for (align, corner_radii, corner_smoothing, marked, want) in [
        (Inside, left, 0.0, true, ring),
        (Center, left, 0.0, true, ring),
        (Outside, left, 0.0, true, ring),
        // Half the short side leaves no room for smoothing.
        (Inside, left, 0.6, true, ring),
        (Center, left, 0.6, true, ring),
        (Inside, round, 0.6, true, (NonZero, Clip::Inside)),
        (Center, round, 0.6, true, (NonZero, Clip::None)),
        (Outside, round, 0.6, true, (NonZero, Clip::Outside)),
        (Inside, sharp, 0.0, false, (NonZero, Clip::Inside)),
        (Center, sharp, 0.6, false, (NonZero, Clip::None)),
        (Outside, sharp, 0.0, false, (NonZero, Clip::Outside)),
    ] {
        let n = NodeRecord {
            corner_radii,
            corner_smoothing,
            ..round_box([108.0, 40.0], 0.0, 1.0, align)
        };
        let case = format!("{align:?} {corner_radii:?} {corner_smoothing}");
        let (dl, _) = record(&doc, &n);
        assert_eq!(only_stroke(&dl).1.ring.is_some(), marked, "{case}");
        let expanded = expanded(&dl, [108.0, 40.0]);
        assert_eq!((expanded.fill_rule, expanded.align_clip), want, "{case}");
        assert!(expanded.arrow_caps_path.is_none(), "{case}");
        let is_approximate = marked && want != ring;
        let want = if is_approximate { APPROXIMATE } else { "" };
        assert_eq!(codes(&dl), want, "{case}");
    }
}

#[test]
fn centred_sides_of_their_own_weight_are_bars_on_rectangles_only() {
    let doc = AkDesignDocument::default();
    let rectangle = NodeRecord {
        stroke_weights: Some(StrokeWeights {
            top: 8.0,
            right: 2.0,
            bottom: 4.0,
            left: 0.0,
        }),
        ..round_box([88.0, 84.0], 24.0, 1.0, StrokeAlign::Center)
    };
    assert_eq!(codes(&record(&doc, &rectangle).0), "");
    let frame = NodeRecord {
        kind: NodeKind::Frame,
        ..rectangle.clone()
    };
    assert_eq!(codes(&record(&doc, &frame).0), APPROXIMATE);
    let mut dashed = rectangle;
    dashed.strokes[0].dash_pattern = vec![4.0, 4.0];
    assert_eq!(codes(&record(&doc, &dashed).0), APPROXIMATE);
}
