use super::super::origin_tests::record_export;
use super::super::record_boolean::test_support::{node, record_root, record_with, solid};
use super::*;
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, Effect, EffectKind, EllipseArc, ExpandedInstance,
    ExportPreset, ExportValue, ImageScaleMode, LayoutBox, MaskKind, NodeId, NodeKind, OccurrenceId,
    Paint, PaintKind, ResolvedView, Stroke, StrokeAlign, Transform2D, VectorData,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{BooleanExpr, EffectSource, PaintCmd};
use crate::raster::geometry::build_rounded_rect_path;

const SIZE: [f32; 2] = [40.0, 30.0];
const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];
const WHOLE: [f32; 4] = [0.0, 0.0, 40.0, 30.0];

fn corners([top_left, top_right, bottom_right, bottom_left]: [f32; 4]) -> CornerRadii {
    CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    }
}

fn round(id: &str, kind: NodeKind, xywh: [f32; 4], radii: [f32; 4]) -> NodeRecord {
    NodeRecord {
        corner_radii: corners(radii),
        fills: vec![solid(0.5)],
        ..node(id, kind, xywh, &[])
    }
}

fn card(radii: [f32; 4]) -> NodeRecord {
    round("root", NodeKind::RoundedRectangle, BOX, radii)
}

fn stroke(weight: f32, align: StrokeAlign) -> Stroke {
    Stroke {
        paint: solid(1.0),
        weight,
        align,
        ..Stroke::default()
    }
}

fn record(nodes: Vec<NodeRecord>) -> DisplayList {
    record_root(nodes, &ResolvedView::default(), "root")
}

fn outlines(list: &DisplayList) -> Vec<RoundedOutline> {
    list.rounded_rects().iter().map(|entry| entry.1).collect()
}

fn outline(radii: [f32; 4]) -> RoundedOutline {
    RoundedOutline {
        rect: WHOLE,
        radii,
        radii_down: radii,
        has_cubic_corners: false,
        is_stroked: false,
    }
}

fn fills_and_clips(list: &DisplayList) -> Vec<PathId> {
    let paths = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::FillPath { path, .. } | PaintCmd::PushClip { path, .. } => Some(*path),
        _ => None,
    });
    paths.collect()
}

#[test]
fn a_fill_a_clip_and_shadows_share_one_entry() {
    let mut root = round("root", NodeKind::Frame, BOX, [8.0; 4]);
    root.children = vec![NodeId::new("a")];
    root.clips_content = true;
    let color = ColorRgba::default();
    let kind = EffectKind::DropShadow {
        color,
        offset_x: 0.0,
        offset_y: 2.0,
        radius: 4.0,
        spread: 3.0,
        show_shadow_behind_node: false,
    };
    root.effects = vec![Effect {
        visible: true,
        blend_mode: crate::ir::BlendMode::Normal,
        kind,
    }];
    let child = round("a", NodeKind::Rectangle, BOX, [0.0; 4]);
    let list = record(vec![root, child]);

    let [(path, entry)] = *list.rounded_rects() else {
        panic!("expected one entry, got {:?}", list.rounded_rects());
    };
    assert_eq!(entry, outline([8.0; 4]));
    let [own, clip, square] = fills_and_clips(&list)[..] else {
        panic!("expected two fills and a clip: {:?}", list.commands);
    };
    assert_eq!((own, clip), (path, path));
    assert_eq!(list.rounded_rect(square), None);
    let sources = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::DropShadow { source, .. } => Some(*source),
        _ => None,
    });
    let [
        EffectSource::RoundRect {
            path: cast_by,
            rect,
            radius,
            ..
        },
    ] = sources.collect::<Vec<_>>()[..]
    else {
        panic!("expected one shadow of a rounded rect");
    };
    assert_eq!(cast_by, path);
    assert_eq!((rect, radius), ([-3.0, -3.0, 43.0, 33.0], 11.0));
}

#[test]
fn radii_are_kept_as_they_are_drawn() {
    for (given, drawn) in [
        ([8.0; 4], [8.0; 4]),
        ([8.0, 4.0, 2.0, 1.0], [8.0, 4.0, 2.0, 1.0]),
        ([8.0, 8.0, 0.0, 0.0], [8.0, 8.0, 0.0, 0.0]),
        ([999.0; 4], [15.0; 4]),
        (
            [20.0, 40.0, 5.0, 0.0],
            [40.0 / 3.0, 80.0 / 3.0, 10.0 / 3.0, 0.0],
        ),
        ([1e-5, 6.0, 6.0, 6.0], [0.0, 6.0, 6.0, 6.0]),
        ([-3.0, 6.0, 6.0, 6.0], [0.0, 6.0, 6.0, 6.0]),
    ] {
        let list = record(vec![card(given)]);
        let [entry] = outlines(&list)[..] else {
            panic!("{given:?}: {:?}", list.rounded_rects());
        };
        assert_eq!(
            (entry.rect, entry.has_cubic_corners),
            (WHOLE, false),
            "{given:?}"
        );
        for (got, want) in entry.radii.iter().zip(drawn) {
            assert!((got - want).abs() <= 1e-5, "{given:?}: {:?}", entry.radii);
        }
    }
    for square in [[0.0; 4], [1e-5; 4], [-2.0; 4]] {
        assert!(outlines(&record(vec![card(square)])).is_empty());
    }
}

#[test]
fn smoothing_counts_only_where_it_leaves_plain_corners() {
    let smooth = |radii| {
        let mut root = card(radii);
        root.corner_smoothing = 0.6;
        outlines(&record(vec![root]))
    };
    let pill = RoundedOutline {
        has_cubic_corners: true,
        is_stroked: false,
        ..outline([15.0; 4])
    };
    assert_eq!(smooth([999.0; 4]), [pill]);
    assert!(smooth([8.0; 4]).is_empty(), "all corners stay smooth");
    assert!(
        smooth([15.0, 15.0, 4.0, 15.0]).is_empty(),
        "one stays smooth"
    );
}

#[test]
fn the_fill_of_a_stroked_shape_has_cubic_corners_but_its_clip_and_a_frame_stay_round() {
    let mut root = card([8.0; 4]);
    root.clips_content = true;
    root.children = vec![NodeId::new("child")];
    let child = node("child", NodeKind::Rectangle, [30.0, 20.0, 40.0, 30.0], &[]);
    let stroke = |opacity, align| Stroke {
        paint: Paint {
            opacity,
            ..solid(1.0)
        },
        ..stroke(0.6, align)
    };
    let kinds = [NodeKind::RoundedRectangle, NodeKind::Frame];
    let cases = [
        (vec![], false),
        (vec![stroke(0.0, StrokeAlign::Inside)], false),
        (vec![stroke(0.1, StrokeAlign::Inside)], true),
        (vec![stroke(0.1, StrokeAlign::Outside)], true),
        (vec![stroke(1.0, StrokeAlign::Center)], true),
    ];
    for ((strokes, is_cubic), kind) in cases
        .iter()
        .flat_map(|case| kinds.map(|kind| (case.clone(), kind)))
    {
        let list = record(vec![
            NodeRecord {
                kind,
                strokes,
                ..root.clone()
            },
            child.clone(),
        ]);
        let corners = |path| list.rounded_rect(path).map(|r| r.has_cubic_corners);
        let fill = list.commands.iter().find_map(|cmd| match cmd {
            PaintCmd::FillPath { path, .. } => Some(*path),
            _ => None,
        });
        let clip = list.commands.iter().find_map(|cmd| match cmd {
            PaintCmd::PushClip { path, .. } => Some(*path),
            _ => None,
        });
        let is_shape = kind != NodeKind::Frame;
        assert_eq!(corners(fill.unwrap()), Some(is_cubic && is_shape));
        assert_eq!(corners(clip.unwrap()), Some(false));
    }
}

#[test]
fn only_rects_frames_and_whole_ellipses_have_entries() {
    for kind in [
        NodeKind::Frame,
        NodeKind::Section,
        NodeKind::Rectangle,
        NodeKind::RoundedRectangle,
        NodeKind::Component,
        NodeKind::ComponentSet,
        NodeKind::Instance,
        NodeKind::Image,
    ] {
        let list = record(vec![round("root", kind, BOX, [8.0; 4])]);
        assert_eq!(outlines(&list), [outline([8.0; 4])], "{kind:?}");
    }
    for kind in [
        NodeKind::Polygon,
        NodeKind::Star,
        NodeKind::Line,
        NodeKind::Vector,
        NodeKind::Group,
    ] {
        let mut root = round("root", kind, BOX, [8.0; 4]);
        root.clips_content = true;
        root.vector = (kind == NodeKind::Vector).then(|| VectorData {
            path_commands: vec!["M0 0L40 0L40 30Z".to_owned()],
            ..VectorData::default()
        });
        assert!(outlines(&record(vec![root])).is_empty(), "{kind:?}");
    }
}

/// An ellipse with an inside stroke that may have dashes.
fn ellipse(size: [f32; 2], arc: Option<[f32; 3]>, dashes: &[f32]) -> DisplayList {
    let [w, h] = size;
    let mut root = round("root", NodeKind::Ellipse, [10.0, 20.0, w, h], [0.0; 4]);
    root.ellipse_arc = arc.map(|[start_angle, end_angle, inner_radius]| EllipseArc {
        start_angle,
        end_angle,
        inner_radius,
    });
    root.strokes = vec![Stroke {
        dash_pattern: dashes.to_vec(),
        ..stroke(1.0, StrokeAlign::Inside)
    }];
    record(vec![root])
}

#[test]
fn whole_ellipses_have_entries_and_circles_the_ring_of_a_rounded_rect() {
    let ring = |list: &DisplayList| {
        let mut strokes = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::StrokePath { stroke, .. } => Some(stroke.ring),
            _ => None,
        });
        strokes.next().expect("one stroke")
    };
    let circle = RoundedOutline {
        rect: [0.0, 0.0, 30.0, 30.0],
        radii: [15.0; 4],
        radii_down: [15.0; 4],
        has_cubic_corners: false,
        is_stroked: true,
    };
    let whole = [0.0, std::f32::consts::TAU, 0.0];
    for arc in [None, Some(whole)] {
        let list = ellipse([30.0; 2], arc, &[]);
        assert_eq!(outlines(&list), [circle]);
        assert_eq!(ring(&list), Some((CornerRadii::uniform(15.0), 0.0)));
    }
    // Dashes follow the outline itself.
    let dashed = ellipse([30.0; 2], None, &[4.0, 2.0]);
    assert_eq!((outlines(&dashed), ring(&dashed)), (vec![circle], None));
    let uneven = ellipse([30.0, 20.0], None, &[]);
    let expected = RoundedOutline {
        rect: [0.0, 0.0, 30.0, 20.0],
        radii_down: [10.0; 4],
        ..circle
    };
    assert_eq!((outlines(&uneven), ring(&uneven)), (vec![expected], None));
    for (size, arc) in [
        ([30.0, 20.0], Some([0.0, 2.0, 0.0])),
        ([30.0; 2], Some([0.0, 2.0, 0.0])),
        ([30.0; 2], Some([0.0, whole[1], 0.4])),
    ] {
        let list = ellipse(size, arc, &[]);
        assert_eq!(
            (outlines(&list), ring(&list)),
            (vec![], None),
            "{size:?} {arc:?}"
        );
    }
}

#[test]
fn the_operands_of_a_boolean_have_no_entries() {
    let mut root = node("root", NodeKind::BooleanOperation, BOX, &["a", "b"]);
    root.boolean_op = Some(BooleanOp::Subtract);
    root.fills = vec![solid(0.5)];
    let operand = |id| round(id, NodeKind::RoundedRectangle, BOX, [8.0; 4]);
    let list = record(vec![root, operand("a"), operand("b")]);
    assert_eq!(list.paths.len(), 2);
    assert!(matches!(list.booleans[..], [BooleanExpr::Combine { .. }]));
    assert!(list.rounded_rects().is_empty());
}

#[test]
fn strokes_add_no_entry_and_a_ring_has_none() {
    use StrokeAlign::{Center, Inside, Outside};
    for align in [Inside, Center, Outside] {
        let mut root = card([8.0; 4]);
        root.fills[0].opacity = 0.0;
        root.strokes = vec![stroke(4.0, align)];
        let list = record(vec![root.clone()]);
        let stroked = RoundedOutline {
            is_stroked: true,
            ..outline([8.0; 4])
        };
        assert_eq!(outlines(&list), [stroked], "{align:?}");

        // Sides of different weights record the ring itself as a path.
        root.stroke_weights = Some(crate::ir::StrokeWeights {
            top: 4.0,
            right: 1.0,
            bottom: 1.0,
            left: 1.0,
        });
        let list = record(vec![root]);
        let [ring] = fills_and_clips(&list)[..] else {
            panic!("{align:?}: expected the ring alone: {:?}", list.commands);
        };
        assert_eq!(list.rounded_rect(ring), None, "{align:?}");
    }
}

#[test]
fn a_fill_inset_under_a_stroke_has_the_whole_outline() {
    for (weight, inset) in [(4.0, 0.5), (0.6, 0.3)] {
        for radii in [[8.0; 4], [8.0, 0.0, 0.2, 99.0]] {
            let mut root = card(radii);
            root.strokes = vec![stroke(weight, StrokeAlign::Inside)];
            let list = record(vec![root]);
            let [fill] = fills_and_clips(&list)[..] else {
                panic!("expected one fill: {:?}", list.commands);
            };
            let whole = RoundedOutline::new(SIZE, corners(radii), 0.0);
            let whole = whole.map(|whole| RoundedOutline {
                is_stroked: true,
                ..whole
            });
            let whole = whole.map(|whole| whole.of_fill(true));
            assert_eq!(list.rounded_rect(fill), whole, "{radii:?}");
            let [x0, y0, x1, y1] = list.path(fill).unwrap().bounds;
            let gaps = [x0, y0, 40.0 - x1, 30.0 - y1];
            assert!(
                gaps.iter().all(|gap| (gap - inset).abs() < 1e-4),
                "{gaps:?}"
            );
        }
    }
}

#[test]
fn masks_have_entries() {
    for (kind, clips) in [(MaskKind::Vector, false), (MaskKind::Alpha, true)] {
        let mut root = node("root", NodeKind::Frame, BOX, &["mask", "a"]);
        root.clips_content = clips;
        let mut mask = round("mask", NodeKind::RoundedRectangle, BOX, [8.0; 4]);
        (mask.is_mask, mask.mask_kind) = (true, Some(kind));
        let masked = round("a", NodeKind::Rectangle, BOX, [0.0; 4]);
        let list = record(vec![root, mask, masked]);
        assert_eq!(outlines(&list), [outline([8.0; 4])], "{kind:?}");
        let vector_mask = list.commands.iter().find_map(|cmd| match cmd {
            PaintCmd::PushMaskGroup { vector_mask, .. } => *vector_mask,
            _ => None,
        });
        assert_eq!(vector_mask.is_some(), kind == MaskKind::Vector);
        if let Some((path, ..)) = vector_mask {
            assert_eq!(list.rounded_rect(path), Some(outline([8.0; 4])));
        }
    }
}

#[test]
fn a_layer_resized_in_an_instance_has_the_size_it_shows() {
    let id = OccurrenceId::new("root");
    let mut view = ResolvedView::default();
    // The component stores 40 x 30 with a radius that fits; the instance shows 40 x 10.
    let expanded = ExpandedInstance {
        occurrence_id: id.clone(),
        source_node_id: NodeId::new("root"),
        component_id: None,
        parent: None,
        children: Vec::new(),
        effective_node: card([12.0, 12.0, 12.0, 0.0]),
    };
    view.instances.insert(id.clone(), expanded);
    let [x, y, width, _] = BOX;
    let height = 10.0;
    let layout = LayoutBox {
        x,
        y,
        width,
        height,
        render_x: x,
        render_y: y,
        render_width: width,
        render_height: height,
    };
    view.layout.insert(id, layout);
    let list = record_root(vec![card([12.0; 4])], &view, "root");
    let [entry] = outlines(&list)[..] else {
        panic!("expected one entry: {:?}", list.rounded_rects());
    };
    assert_eq!(entry.rect, [0.0, 0.0, 40.0, 10.0]);
    // Only the right side is too short for its two corners, and the left one still fits 10 of 12.
    let want = corners([12.0, 12.0, 12.0, 0.0]);
    let want = radii_arr(clamp_corner_radii(40.0, 10.0, want));
    assert_eq!(entry.radii, want);
    assert_eq!(want, [10.0, 5.0, 5.0, 0.0]);
}

#[test]
fn a_transform_and_the_place_on_the_page_do_not_change_an_entry() {
    let upright = record(vec![card([8.0, 4.0, 2.0, 1.0])]);
    let mut turned = card([8.0, 4.0, 2.0, 1.0]);
    turned.transform = Transform2D {
        m00: 0.0,
        m01: -3.0,
        m02: 90.0,
        m10: 0.5,
        m11: 0.0,
        m12: 7.0,
    };
    let list = record(vec![turned]);
    assert_eq!(list.rounded_rects(), upright.rounded_rects());
    let mut transforms = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::FillPath { transform, .. } => Some((transform.m01, transform.m10)),
        _ => None,
    });
    assert_eq!(transforms.next(), Some((-3.0, 0.5)));

    let mut far = card([8.0, 4.0, 2.0, 1.0]);
    (far.transform.m02, far.transform.m12) = (18220.25, -9000.5);
    let list = record_export(vec![far], &ResolvedView::default());
    assert_eq!(list.rounded_rects(), upright.rounded_rects());
}

#[test]
fn a_glyph_with_the_same_outline_has_no_entry() {
    let rounded = RoundedOutline::new(SIZE, CornerRadii::uniform(8.0), 0.0).unwrap();
    let data = PathData::from_tiny_skia_path(&rounded.path().unwrap());
    let list = record_with(Vec::new(), &ResolvedView::default(), |ctx| {
        let before = ctx.dedup_or_push_glyph_path(data.clone())?;
        let shape = ctx.builder.push_rounded_path(data.clone(), Some(rounded))?;
        let after = ctx.dedup_or_push_glyph_path(data.clone())?;
        assert_eq!((before, shape, after), (PathId(0), PathId(1), PathId(0)));
        Ok(())
    });
    assert_eq!(list.rounded_rects(), [(PathId(1), rounded)]);
}

#[test]
fn an_entry_of_another_path_is_found() {
    let rounded = RoundedOutline::new(SIZE, CornerRadii::uniform(8.0), 0.0).unwrap();
    let data = |outline: RoundedOutline| PathData::from_tiny_skia_path(&outline.path().unwrap());
    let shrunk = |by: f32| {
        let mut path = data(rounded);
        path.points
            .iter_mut()
            .for_each(|[x, _]| *x = x.min(40.0 - by));
        path.bounds = PathData::compute_bounds(&path.points);
        path
    };
    let other_radius = RoundedOutline::new(SIZE, CornerRadii::uniform(7.0), 0.0).unwrap();
    // The same outline a little smaller, which is no inset fill either.
    let almost = RoundedOutline::new([39.996, 29.996], CornerRadii::uniform(8.0), 0.0).unwrap();
    let other_size = RoundedOutline::new([38.0, 28.0], CornerRadii::uniform(8.0), 0.0).unwrap();
    for (path, fits) in [
        (data(rounded), true),
        (data(other_radius), false),
        (data(other_size), false),
        (data(almost), false),
        (shrunk(0.4), false),
        (PathData::empty(), false),
    ] {
        let budget = RequestMemoryBudget::new(64 * 1024);
        let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
        builder
            .push_rounded_path(path.clone(), Some(rounded))
            .unwrap();
        assert_eq!(builder.rounded_rects_fit(), fits, "{:?}", path.bounds);
    }

    let budget = RequestMemoryBudget::new(64 * 1024);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for _ in 0..2 {
        let path = data(rounded);
        builder.push_rounded_path(path, Some(rounded)).unwrap();
    }
    builder.rounded_rects.swap(0, 1);
    assert!(!builder.rounded_rects_fit(), "out of order");
}

#[test]
fn an_entry_without_room_in_the_budget_records_nothing() {
    let rounded = RoundedOutline::new(SIZE, CornerRadii::uniform(8.0), 0.0).unwrap();
    let path = PathData::from_tiny_skia_path(&rounded.path().unwrap());
    let budget = RequestMemoryBudget::new(size_of::<RoundedOutline>());
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
    let result = builder.push_rounded_path(path, Some(rounded));
    assert!(matches!(
        result,
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    assert!(builder.paths.is_empty() && builder.rounded_rects.is_empty());
    assert_eq!(budget.current_bytes(), 0);
}

/// xorshift64*
struct Random(u64);

impl Random {
    fn below(&mut self, count: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as usize % count
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * (self.below(1 << 20) as f32 / (1 << 20) as f32)
    }
}

#[test]
fn every_entry_gives_the_path_it_belongs_to() {
    const NODES: usize = 40;
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut entries, mut smoothed) = (0, 0);
    for _ in 0..400 {
        let mut nodes = vec![node("root", NodeKind::Frame, BOX, &[])];
        for index in 0..NODES {
            let longest = [2.0, 60.0, 1500.0, 90_000.0][random.below(4)];
            let [w, h] = [0; 2].map(|_| random.within(0.01, longest));
            let half = w.min(h) / 2.0;
            let mut radius = || [0.0, 999.0, half, random.within(0.0, w)][random.below(4)];
            let radii = match radius() {
                equal if index % 2 == 0 => [equal; 4],
                first => [first, radius(), radius(), radius()],
            };
            let kinds = [
                NodeKind::RoundedRectangle,
                NodeKind::Frame,
                NodeKind::Ellipse,
            ];
            let id = format!("n{index}");
            let mut n = round(&id, kinds[random.below(3)], [1.0, 2.0, w, h], radii);
            n.corner_smoothing = [0.0, 0.6, 1.0][random.below(3)];
            nodes[0].children.push(NodeId::new(id));
            nodes.push(n);
        }
        let list = record(nodes.clone());
        assert_eq!(list.paths.len(), NODES);
        for (at, n) in nodes[1..].iter().enumerate() {
            let id = PathId(at as u32);
            let drawn = list.path(id).unwrap();
            let size = [n.width, n.height];
            let entry = list.rounded_rect(id);
            if n.kind == NodeKind::Ellipse {
                let own = entry.and_then(|entry| entry.ellipse_path()).unwrap();
                assert_eq!(PathData::from_tiny_skia_path(&own), *drawn, "{n:?}");
                continue;
            }
            let is_round = radii_arr(n.corner_radii).iter().any(|r| *r > MIN_RADIUS)
                && !stays_smooth(size, n.corner_radii, n.corner_smoothing);
            assert_eq!(entry.is_some(), is_round, "{n:?}");
            let Some(entry) = entry else {
                continue;
            };
            let own = PathData::from_tiny_skia_path(&entry.path().unwrap());
            assert_eq!(own, *drawn, "{n:?}");
            let [w, h] = size;
            let node_path = build_rounded_rect_path(w, h, n.corner_radii, n.corner_smoothing);
            assert_eq!(own, PathData::from_tiny_skia_path(&node_path.unwrap()));
            entries += 1;
            smoothed += usize::from(entry.has_cubic_corners);
        }
    }
    assert!(entries > 4_000 && smoothed > 500, "{entries}, {smoothed}");
}

fn with_image(mut n: NodeRecord) -> NodeRecord {
    n.fills[0].kind = PaintKind::Image {
        asset_hash: "photo".to_owned(),
        scale_mode: ImageScaleMode::Fill,
        image_transform: None,
        scaling_factor: 1.0,
        filters: None,
        rotation: 0.0,
    };
    n
}

#[test]
fn a_picture_fills_round_corners_as_cubics_but_not_those_of_a_frame() {
    for (kind, is_round) in [(NodeKind::RoundedRectangle, false), (NodeKind::Frame, true)] {
        let mut solid = round("root", kind, BOX, [8.0; 4]);
        let picture = with_image(solid.clone()).fills;
        solid.fills.extend(picture);
        let list = record(vec![solid]);
        let fills = fills_and_clips(&list);
        let found: Vec<_> = (fills.iter().take(2))
            .map(|fill| !list.rounded_rect(*fill).unwrap().has_cubic_corners)
            .collect();
        assert_eq!(found, [true, is_round], "{kind:?}");
    }
}

/// Whether each image of a list is drawn straight on the canvas.
fn direct_images(nodes: Vec<NodeRecord>) -> Vec<bool> {
    let list = record_export(nodes, &ResolvedView::default());
    let is_direct = |cmd: &PaintCmd| match cmd {
        PaintCmd::FillPath {
            paint: ResolvedPaint::Image { is_direct, .. },
            ..
        } => Some(*is_direct),
        _ => None,
    };
    list.commands.iter().filter_map(is_direct).collect()
}

#[test]
fn an_image_is_direct_where_no_layer_blend_mode_or_clip_comes_between() {
    let image = |xywh| with_image(round("a", NodeKind::Rectangle, xywh, [0.0; 4]));
    let within = [5.0, 5.0, 20.0, 20.0];
    let frame = |radii| NodeRecord {
        children: vec![NodeId::new("a")],
        clips_content: true,
        ..round("root", NodeKind::Frame, BOX, radii)
    };
    let square = frame([0.0; 4]);
    assert_eq!(
        direct_images(vec![square.clone(), image(within)]),
        [true],
        "a clip that cuts nothing"
    );
    assert_eq!(
        direct_images(vec![square.clone(), image(WHOLE)]),
        [true],
        "and one of the same size"
    );
    let cut = image([5.0, 5.0, 60.0, 20.0]);
    assert_eq!(direct_images(vec![square.clone(), cut]), [false]);
    assert_eq!(
        direct_images(vec![frame([8.0; 4]), image(within)]),
        [false],
        "Figma draws round clips through a layer"
    );
    let mut blending = image(within);
    blending.fills[0].blend_mode = BlendMode::Multiply;
    assert_eq!(direct_images(vec![square.clone(), blending]), [false]);
    let mut faded = square;
    faded.opacity = 0.5;
    assert_eq!(direct_images(vec![faded, image(within)]), [false]);
}

#[test]
fn the_first_png_preset_of_the_root_decides_about_the_filter() {
    let is_bicubic = |presets: Vec<ExportPreset>| {
        let mut root = card([0.0; 4]);
        root.export_presets = presets;
        record_export(vec![root], &ResolvedView::default()).is_bicubic
    };
    let preset = |format: &str, bicubic: bool| {
        let mut preset = ExportPreset::new(format);
        let value = ExportValue::Bool(bicubic);
        preset.options.insert("useBicubicSampler".to_owned(), value);
        preset
    };
    assert!(is_bicubic(Vec::new()), "as in Figma");
    assert!(is_bicubic(vec![ExportPreset::new("PNG")]));
    assert!(!is_bicubic(vec![preset("PNG", false), preset("PNG", true)]));
    assert!(is_bicubic(vec![preset("SVG", false), preset("PNG", true)]));
}
