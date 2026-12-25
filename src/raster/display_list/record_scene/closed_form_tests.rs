use super::super::record_boolean::test_support::{command_tags, node, record_root, solid};
use super::super::record_ctx::RecordInputs;
use super::super::{BooleanExpr, DisplayList};
use super::*;
use crate::ir::{
    AkDesignDocument, BooleanOp, ColorRgba, CornerRadii, Effect, EllipseArc, GradientStop, Stroke,
    StrokeAlign, TextData, VectorData,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const SIZE: [f32; 2] = [40.0, 30.0];
const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];
const SPREAD: f32 = 3.0;
/// The one blur that the lattice does not draw exactly, so that every shadow without a closed form is reported.
const SMALL_BLUR: f32 = 3.0;
const GAUSSIAN: &str = "BlurKernelApproximation";

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
    }
}

fn drop_shadow(radius: f32, spread: f32) -> Effect {
    effect(EffectKind::DropShadow {
        color: ColorRgba::default(),
        offset_x: 1.0,
        offset_y: 2.0,
        radius,
        spread,
        show_shadow_behind_node: false,
    })
}

fn inner_shadow(radius: f32, spread: f32) -> Effect {
    effect(EffectKind::InnerShadow {
        color: ColorRgba::default(),
        offset_x: 1.0,
        offset_y: 2.0,
        radius,
        spread,
    })
}

fn shadowed(kind: NodeKind, children: &[&str]) -> NodeRecord {
    let mut root = node("root", kind, BOX, children);
    root.fills = vec![solid(0.25)];
    root.effects = vec![
        drop_shadow(SMALL_BLUR, SPREAD),
        inner_shadow(SMALL_BLUR, SPREAD),
    ];
    root
}

fn child(xywh: [f32; 4]) -> NodeRecord {
    let mut child = node("a", NodeKind::Rectangle, xywh, &[]);
    child.fills = vec![solid(0.5)];
    child
}

fn stroke(align: StrokeAlign) -> Stroke {
    Stroke {
        paint: solid(1.0),
        weight: 2.0,
        align,
        ..Stroke::default()
    }
}

fn record(nodes: Vec<NodeRecord>) -> DisplayList {
    record_root(nodes, &ResolvedView::default(), "root")
}

fn sources(list: &DisplayList) -> Vec<(EffectSource, f32)> {
    let sources = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::DropShadow { source, spread, .. }
        | PaintCmd::InnerShadow { source, spread, .. } => Some((*source, *spread)),
        _ => None,
    });
    sources.collect()
}

/// Rect and radius of every shadow; `None` for those that do not take the closed form.
fn forms(list: &DisplayList) -> Vec<Option<([f32; 4], f32)>> {
    let form = |(source, _)| match source {
        EffectSource::RoundRect { rect, radius, .. } => Some((rect, radius)),
        _ => None,
    };
    sources(list).into_iter().map(form).collect()
}

/// The radii of the isolated layers that are blurred.
fn layer_blurs(list: &DisplayList) -> Vec<f32> {
    let radius = |cmd: &PaintCmd| match cmd {
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius, ..
        } => *layer_blur_radius,
        _ => None,
    };
    list.commands.iter().filter_map(radius).collect()
}

fn gaussians(list: &DisplayList) -> usize {
    let mut found = list.diagnostics.iter().filter(|d| d.code == GAUSSIAN);
    assert!(found.all(|d| d.node_id.as_deref() == Some("root")));
    list.diagnostics
        .iter()
        .filter(|d| d.code == GAUSSIAN)
        .count()
}

/// Both shadows take the closed form with this spread.
#[track_caller]
fn assert_closed(nodes: Vec<NodeRecord>, spread: f32, radius: f32) {
    let list = record(nodes);
    let ([w, h], s) = (SIZE, spread);
    let round = |r: f32| if radius > 0.0 { r } else { 0.0 };
    let want = [
        Some(([-s, -s, w + s, h + s], round(radius + s))),
        Some(([s, s, w - s, h - s], round(radius - s))),
    ];
    assert_eq!(forms(&list), want);
    assert!(sources(&list).iter().all(|(_, given)| *given == spread));
    assert_eq!(gaussians(&list), 0, "{:?}", list.diagnostics);
}

/// Neither shadow does, and each is reported.
#[track_caller]
fn assert_raster(nodes: Vec<NodeRecord>, spread: f32) {
    let list = record(nodes);
    assert_eq!(forms(&list), [None, None]);
    assert!(sources(&list).iter().all(|(_, given)| *given == spread));
    assert_eq!(gaussians(&list), 2, "{:?}", list.diagnostics);
}

fn gradient(stops: usize) -> Paint {
    let stop = GradientStop {
        position: 0.0,
        color: ColorRgba::new(1.0, 0.0, 0.0, 0.5),
        token_ref: None,
    };
    Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![stop; stops],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..solid(0.0)
    }
}

fn image() -> Paint {
    Paint {
        kind: PaintKind::Image {
            asset_hash: "hash".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
        ..solid(0.0)
    }
}

#[test]
fn a_filled_rect_takes_the_closed_form() {
    for kind in [NodeKind::Rectangle, NodeKind::RoundedRectangle] {
        let mut root = shadowed(kind, &[]);
        assert_closed(vec![root.clone()], SPREAD, 0.0);
        root.corner_radii = CornerRadii::uniform(8.0);
        assert_closed(vec![root], SPREAD, 8.0);
    }
}

#[test]
fn a_filled_frame_that_clips_takes_the_closed_form() {
    for kind in [NodeKind::Frame, NodeKind::Instance, NodeKind::Component] {
        let mut root = shadowed(kind, &["a"]);
        root.clips_content = true;
        root.strokes = vec![stroke(StrokeAlign::Inside)];
        let sticking_out = child([-5.0, 0.0, 90.0, 10.0]);
        assert_closed(vec![root.clone(), sticking_out.clone()], SPREAD, 0.0);
        root.corner_radii = CornerRadii::uniform(8.0);
        assert_closed(vec![root, sticking_out], SPREAD, 8.0);
    }
}

#[test]
fn an_unclipped_frame_takes_it_only_plain_and_around_its_children() {
    let root = shadowed(NodeKind::Frame, &["a"]);
    let inside = child([1.0, 2.0, 10.0, 12.0]);
    assert_closed(vec![root.clone(), inside.clone()], 0.0, 0.0);
    assert_closed(vec![root.clone(), child([0.0, 0.0, 40.0, 30.0])], 0.0, 0.0);

    let mut stroked = root.clone();
    stroked.strokes = vec![stroke(StrokeAlign::Inside)];
    assert_raster(vec![stroked.clone(), inside.clone()], 0.0);
    stroked.strokes[0].paint.visible = false;
    assert_closed(vec![stroked, inside], 0.0, 0.0);
    assert_raster(vec![root, child([30.0, 2.0, 11.0, 12.0])], 0.0);
}

#[test]
fn a_node_without_a_visible_fill_does_not() {
    for (kind, spread) in [
        (NodeKind::Rectangle, SPREAD),
        (NodeKind::Frame, 0.0),
        (NodeKind::Group, 0.0),
    ] {
        let mut root = shadowed(kind, &["a"]);
        root.fills[0].opacity = 0.0;
        root.clips_content = kind == NodeKind::Frame;
        let list = record(vec![root, child([1.0, 2.0, 10.0, 12.0])]);
        // The child casts the drop shadow of a group, and closes it.
        let closed = kind == NodeKind::Group;
        assert_eq!(forms(&list)[0].is_some(), closed, "{kind:?}");
        assert_eq!(forms(&list)[1], None);
        assert!(sources(&list).iter().all(|(_, given)| *given == spread));
    }
}

#[test]
fn vectors_uneven_ellipses_and_booleans_do_not() {
    let mut vector = shadowed(NodeKind::Vector, &[]);
    vector.vector = Some(VectorData {
        path_commands: vec!["M0 0L40 0L40 30L0 30Z".to_owned()],
        ..VectorData::default()
    });
    assert_raster(vec![vector], 0.0);
    assert_raster(vec![shadowed(NodeKind::Ellipse, &[])], SPREAD);
    let mut boolean = shadowed(NodeKind::BooleanOperation, &["a"]);
    boolean.boolean_op = Some(BooleanOp::Union);
    assert_raster(vec![boolean, child([0.0, 0.0, 40.0, 30.0])], 0.0);

    let mut text = shadowed(NodeKind::Text, &[]);
    text.text = Some(TextData::default());
    assert!(forms(&record(vec![text])).iter().all(Option::is_none));
}

#[test]
fn an_image_counts_as_a_fill() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.fills = vec![image()];
    assert_closed(vec![root], SPREAD, 0.0);
    let mut root = shadowed(NodeKind::Image, &[]);
    (root.fills, root.image_asset) = (Vec::new(), Some("hash".to_owned()));
    assert_closed(vec![root], SPREAD, 0.0);
}

/// Read from Figma's cells `rotated` and `rotated-s8` of `SH7` and `t-inner`.
#[test]
fn turned_shapes_take_it_and_skewed_ones_do_not() {
    let turns = [
        ([0.6, -0.8, 0.8, 0.6], true),
        ([0.0, -1.0, 1.0, 0.0], true),
        ([0.6, 0.8, 0.8, -0.6], true),
        ([1.0, 0.2, 0.0, 1.0], false),
        ([2.0, 0.0, 0.0, 1.0], false),
    ];
    for ([m00, m01, m10, m11], closed) in turns {
        let mut root = shadowed(NodeKind::Rectangle, &[]);
        root.corner_radii = CornerRadii::uniform(8.0);
        root.transform = Transform2D {
            m00,
            m01,
            m10,
            m11,
            ..root.transform
        };
        let form = closed.then_some(([-3.0, -3.0, 43.0, 33.0], 11.0));
        let hole = closed.then_some(([3.0, 3.0, 37.0, 27.0], 5.0));
        assert_eq!(forms(&record(vec![root])), [form, hole]);
    }
    let mut mirrored = shadowed(NodeKind::Rectangle, &[]);
    (mirrored.transform.m00, mirrored.transform.m01) = (-1.0, 8.7e-8);
    assert_closed(vec![mirrored], SPREAD, 0.0);
}

/// Read from Figma's `SH7` cells `ellipse`, `gradient-alpha` and their twins with a spread.
#[test]
fn a_circle_takes_it_and_a_gradient_that_fades_only_with_a_spread() {
    let mut circle = shadowed(NodeKind::Ellipse, &[]);
    circle.height = 40.0;
    circle.effects = vec![drop_shadow(16.0, SPREAD)];
    let expected = Some(([-3.0, -3.0, 43.0, 43.0], 23.0));
    assert_eq!(forms(&record(vec![circle.clone()])), [expected]);
    circle.effects = vec![inner_shadow(16.0, SPREAD)];
    // As `in-ell` in `SHA`.
    let hole = Some(([3.0, 3.0, 37.0, 37.0], 17.0));
    assert_eq!(forms(&record(vec![circle])), [hole]);

    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.fills = vec![gradient(2)];
    root.effects = vec![drop_shadow(16.0, 0.0)];
    assert_eq!(forms(&record(vec![root.clone()])), [None]);
    root.effects = vec![drop_shadow(16.0, SPREAD)];
    assert!(forms(&record(vec![root]))[0].is_some());
}

#[test]
fn translucent_and_gradient_fills_and_childless_frames_take_it() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.corner_radii = CornerRadii::uniform(8.0);
    root.fills[0].opacity = 0.3;
    assert_closed(vec![root.clone()], SPREAD, 8.0);
    root.fills = vec![gradient(2)];
    assert_closed(vec![root], SPREAD, 8.0);

    let mut frame = shadowed(NodeKind::Frame, &["a"]);
    frame.corner_radii = CornerRadii::uniform(8.0);
    let mut hidden = child([0.0, 0.0, 90.0, 90.0]);
    hidden.visible = false;
    assert_closed(vec![frame.clone(), hidden.clone()], 0.0, 8.0);
    frame.strokes = vec![stroke(StrokeAlign::Inside)];
    let [drop, _] = forms(&record(vec![frame, hidden]))[..] else {
        panic!("expected two shadows");
    };
    assert_eq!(drop, None, "the stroke casts it too");
}

/// Whether the drop shadow of a 40 by 30 frame with this child takes the closed form.
fn drop_is_closed(root: &NodeRecord, child: NodeRecord) -> bool {
    let list = record(vec![root.clone(), child]);
    assert!(sources(&list).iter().all(|(_, spread)| *spread == 0.0));
    forms(&list)[0].is_some()
}

#[test]
fn a_round_unclipped_frame_keeps_its_radius_free_of_children() {
    let mut root = shadowed(NodeKind::Frame, &["a"]);
    root.corner_radii = CornerRadii::uniform(8.0);
    assert!(drop_is_closed(&root, child([8.0, 8.0, 24.0, 14.0])));
    assert!(!drop_is_closed(&root, child([2.0, 8.0, 24.0, 14.0])));
    // It touches one side, far from the corners.
    let at_the_side = child([20.0, 10.0, 20.0, 10.0]);
    assert!(!drop_is_closed(&root, at_the_side.clone()));
    let mut unpainted = at_the_side;
    unpainted.fills.clear();
    assert!(
        !drop_is_closed(&root, unpainted),
        "its box counts all the same"
    );
    root.strokes = vec![stroke(StrokeAlign::Inside)];
    assert!(!drop_is_closed(&root, child([8.0, 8.0, 24.0, 14.0])));
}

/// Read from Figma's `SH7` cells `child-small`, `child-round`, `child-half`, `child-ellipse` and `child-out`.
#[test]
fn a_frame_without_a_fill_takes_it_from_one_rect_or_circle_wherever_it_lies() {
    let mut root = shadowed(NodeKind::Frame, &["a"]);
    root.fills.clear();
    let cover = child([0.0, 0.0, 40.0, 30.0]);
    let form = |child: NodeRecord| forms(&record(vec![root.clone(), child]))[0];
    assert_eq!(form(cover.clone()), Some(([0.0, 0.0, 40.0, 30.0], 0.0)));
    assert!(form(child([-5.0, 3.0, 60.0, 8.0])).is_some());
    let mut round = cover.clone();
    round.corner_radii = CornerRadii::uniform(4.0);
    assert_eq!(form(round.clone()), Some(([0.0, 0.0, 40.0, 30.0], 4.0)));
    round.corner_radii.top_left = 9.0;
    assert_eq!(form(round), None);
    let mut faint = cover.clone();
    faint.fills[0].opacity = 0.5;
    assert!(form(faint.clone()).is_some());
    // A lone fill takes the opacity of its layer, so this is drawn like the one before.
    (faint.fills[0].opacity, faint.opacity) = (1.0, 0.5);
    assert!(form(faint).is_some());
    let ellipse = |h: f32| {
        let mut ellipse = child([1.0, 2.0, 20.0, h]);
        ellipse.kind = NodeKind::Ellipse;
        ellipse
    };
    assert_eq!(form(ellipse(20.0)), Some(([0.0, 0.0, 20.0, 20.0], 10.0)));
    assert_eq!(form(ellipse(18.0)), None);

    let mut vector = node("a", NodeKind::Vector, [0.0, 0.0, 40.0, 30.0], &[]);
    vector.fills = cover.fills.clone();
    vector.vector = Some(VectorData {
        path_commands: vec!["M0 0L40 0L40 30L0 30Z".to_owned()],
        ..VectorData::default()
    });
    assert!(form(vector.clone()).is_some());
    vector.vector.as_mut().unwrap().path_commands = vec!["M0 0L40 0L40 30Z".to_owned()];
    assert_eq!(form(vector.clone()), None);
    let is_layered = |nodes| {
        let marked = |cmd: &PaintCmd| {
            matches!(
                cmd,
                PaintCmd::DropShadow {
                    is_layered: true,
                    ..
                }
            )
        };
        record(nodes).commands.iter().any(marked)
    };
    assert!(!is_layered(vec![root.clone(), vector.clone()]));
    let mut filled = root.clone();
    filled.fills = vec![solid(0.5)];
    assert!(is_layered(vec![filled, vector.clone()]));
    vector.fills = vec![image()];
    assert!(is_layered(vec![root.clone(), vector.clone()]));
    vector.fills = cover.fills.clone();
    let mut round = root.clone();
    (round.clips_content, round.corner_radii) = (true, CornerRadii::uniform(8.0));
    assert!(is_layered(vec![round, vector]));
    let mut twice = cover.clone();
    twice.fills.push(solid(0.1));
    twice.fills[1].blend_mode = BlendMode::Multiply;
    assert_eq!(form(twice), None);
    // Read from Figma's `N10` cells `ck-two-soft`, `ck-stroke-inside` and `ck-stroke-center`.
    let mut soft = cover.clone();
    soft.fills = vec![solid(0.5), solid(0.5)];
    assert!(form(soft.clone()).is_some());
    soft.strokes = vec![stroke(StrokeAlign::Inside)];
    assert!(form(soft.clone()).is_some());
    soft.strokes = vec![stroke(StrokeAlign::Center)];
    assert_eq!(form(soft), None);
    let mut clips = root.clone();
    clips.clips_content = true;
    assert!(!drop_is_closed(&clips, cover));
}

#[test]
fn mixed_corner_radii_do_not() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.corner_radii = CornerRadii {
        top_left: 0.0,
        ..CornerRadii::uniform(8.0)
    };
    assert_raster(vec![root.clone()], SPREAD);
    let spread_paths =
        |(source, _): &(EffectSource, f32)| matches!(source, EffectSource::SpreadPath { .. });
    assert!(sources(&record(vec![root])).iter().all(spread_paths));
}

#[test]
fn smooth_corners_do_not_unless_they_have_no_room() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.corner_radii = CornerRadii::uniform(8.0);
    root.corner_smoothing = 0.6;
    assert_raster(vec![root.clone()], SPREAD);
    root.effects = vec![effect(EffectKind::LayerBlur { radius: 6.0 })];
    let list = record(vec![root.clone()]);
    assert_eq!((forms(&list).len(), gaussians(&list)), (0, 0));
    assert_eq!(layer_blurs(&list), [6.0]);

    // Arcs that fill the short side and square corners are drawn as without smoothing.
    root.effects = shadowed(NodeKind::Rectangle, &[]).effects;
    root.corner_radii = CornerRadii::uniform(15.0);
    assert_closed(vec![root.clone()], SPREAD, 15.0);
    root.corner_radii = CornerRadii::default();
    assert_closed(vec![root], SPREAD, 0.0);
}

#[test]
fn a_stroke_that_leaves_the_fill_takes_it_for_the_drop_shadow_alone() {
    for align in [StrokeAlign::Center, StrokeAlign::Outside] {
        let mut rect = shadowed(NodeKind::Rectangle, &[]);
        rect.strokes = vec![stroke(align)];
        let mut frame = shadowed(NodeKind::Frame, &["a"]);
        (frame.strokes, frame.clips_content) = (rect.strokes.clone(), true);
        for mut root in [rect, frame] {
            let inside = child([1.0, 2.0, 10.0, 12.0]);
            let list = record(vec![root.clone(), inside.clone()]);
            assert!(
                matches!(forms(&list)[..], [Some(_), None]),
                "{:?}",
                forms(&list)
            );
            assert_eq!(gaussians(&list), 1);
            root.strokes[0].paint.visible = false;
            assert_closed(vec![root, inside], SPREAD, 0.0);
        }
    }
}

#[test]
fn unblurred_shadows_keep_an_outline_and_blended_ones_take_it() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.effects = vec![drop_shadow(0.0, SPREAD), inner_shadow(0.0, SPREAD)];
    let list = record(vec![root.clone()]);
    let is_spread =
        |(source, _): &(EffectSource, f32)| matches!(source, EffectSource::SpreadPath { .. });
    assert!(sources(&list).iter().all(is_spread));
    assert_eq!(gaussians(&list), 0);

    root.effects = vec![
        drop_shadow(SMALL_BLUR, SPREAD),
        inner_shadow(SMALL_BLUR, SPREAD),
    ];
    for effect in &mut root.effects {
        effect.blend_mode = BlendMode::Multiply;
    }
    assert_closed(vec![root], SPREAD, 0.0);
}

#[test]
fn the_radius_is_limited_before_the_spread() {
    let mut pill = node("root", NodeKind::Rectangle, [0.0, 0.0, 120.0, 28.0], &[]);
    pill.fills = vec![solid(0.5)];
    pill.corner_radii = CornerRadii::uniform(999.0);
    pill.effects = vec![
        drop_shadow(SMALL_BLUR, 0.0),
        drop_shadow(SMALL_BLUR, 2.0),
        drop_shadow(SMALL_BLUR, -3.0),
        inner_shadow(SMALL_BLUR, 2.0),
        inner_shadow(SMALL_BLUR, -3.0),
        inner_shadow(SMALL_BLUR, 14.0),
    ];
    let forms = forms(&record(vec![pill]));
    let radii: Vec<f32> = forms.iter().flatten().map(|(_, radius)| *radius).collect();
    assert_eq!(radii, [14.0, 16.0, 11.0, 12.0, 17.0, 0.0]);
}

#[test]
fn a_rect_that_its_spread_uses_up_stays_without_area() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.effects = vec![
        drop_shadow(SMALL_BLUR, -15.0),
        drop_shadow(SMALL_BLUR, -50.0),
        inner_shadow(SMALL_BLUR, 16.0),
        inner_shadow(SMALL_BLUR, f32::NAN),
    ];
    let list = record(vec![root]);
    let rects: Vec<[f32; 4]> = forms(&list)
        .iter()
        .flatten()
        .map(|(rect, _)| *rect)
        .collect();
    let want = [
        [15.0, 15.0, 25.0, 15.0],
        [20.0, 15.0, 20.0, 15.0],
        [16.0, 15.0, 24.0, 15.0],
        [0.0, 0.0, 40.0, 30.0],
    ];
    assert_eq!(rects, want);
}

fn blurred() -> NodeRecord {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.corner_radii = CornerRadii::uniform(8.0);
    root.fills[0].opacity = 0.5;
    root.opacity = 0.25;
    root.effects = vec![effect(EffectKind::LayerBlur { radius: 6.0 })];
    root
}

#[test]
fn a_blurred_rect_is_recorded_as_its_shadow() {
    let list = record(vec![blurred()]);
    assert_eq!(
        command_tags(&list),
        ["begin", "iso", "drop", "uniso", "end"]
    );
    assert!(matches!(
        list.commands[1],
        PaintCmd::PushIsolatedLayer {
            opacity: 0.25,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            ..
        }
    ));
    let PaintCmd::DropShadow {
        source,
        color,
        offset,
        radius,
        spread,
        show_behind_node,
        blend_mode,
        is_layered: false,
    } = list.commands[2]
    else {
        panic!("expected a shadow");
    };
    assert!(matches!(
        source,
        EffectSource::RoundRect {
            rect: [0.0, 0.0, 40.0, 30.0],
            radius: 8.0,
            ..
        }
    ));
    assert_eq!(color, ColorRgba::new(0.25, 0.0, 0.0, 0.5));
    assert_eq!((offset, radius, spread), ([0.0; 2], 6.0, 0.0));
    assert!(show_behind_node);
    assert_eq!(blend_mode, BlendMode::Normal);
    assert_eq!(gaussians(&list), 0);
}

#[test]
fn a_blurred_circle_is_recorded_as_a_shadow_but_no_other_ellipse() {
    let mut circle = node("root", NodeKind::Ellipse, [0.0, 0.0, 30.0, 30.0], &[]);
    circle.fills = vec![solid(0.5)];
    circle.effects = vec![effect(EffectKind::LayerBlur { radius: 6.0 })];
    let list = record(vec![circle.clone()]);
    assert_eq!(forms(&list), [Some(([0.0, 0.0, 30.0, 30.0], 15.0))]);
    assert_eq!(gaussians(&list), 0);

    circle.ellipse_arc = Some(EllipseArc {
        start_angle: 0.0,
        end_angle: 3.0,
        inner_radius: 0.0,
    });
    assert_eq!(layer_blurs(&record(vec![circle])), [6.0]);
}

/// Read from Figma's cell `t-layerblur`.
#[test]
fn a_blurred_rect_that_is_turned_is_recorded_as_a_shadow() {
    let mut root = blurred();
    (root.transform.m00, root.transform.m01) = (0.6, -0.8);
    (root.transform.m10, root.transform.m11) = (0.8, 0.6);
    let list = record(vec![root]);
    assert_eq!(forms(&list), [Some(([0.0, 0.0, 40.0, 30.0], 8.0))]);
    assert_eq!(gaussians(&list), 0);
}

#[test]
fn other_layer_blurs_are_drawn_as_pictures_unless_they_blend_with_what_lies_below() {
    let mut two_fills = blurred();
    two_fills.fills.push(solid(0.5));
    let mut image_fill = blurred();
    image_fill.fills = vec![image()];
    let mut gradient_fill = blurred();
    gradient_fill.fills = vec![gradient(2)];
    let mut stroked = blurred();
    stroked.strokes = vec![stroke(StrokeAlign::Inside)];
    let mut ellipse = blurred();
    ellipse.kind = NodeKind::Ellipse;
    let mut with_child = blurred();
    (with_child.kind, with_child.clips_content) = (NodeKind::Frame, true);
    with_child.children = vec![NodeId::new("a")];
    let others = [
        two_fills,
        image_fill,
        gradient_fill,
        stroked,
        ellipse,
        with_child,
    ];
    for root in others {
        let list = record(vec![root, child([1.0, 1.0, 5.0, 5.0])]);
        assert_eq!((layer_blurs(&list), gaussians(&list)), (vec![6.0], 0));
    }

    let mut multiplied = blurred();
    multiplied.fills[0].blend_mode = BlendMode::Multiply;
    let mut group = blurred();
    (group.kind, group.children) = (NodeKind::Group, vec![NodeId::new("a")]);
    let mut blending = child([1.0, 1.0, 5.0, 5.0]);
    blending.blend_mode = BlendMode::Multiply;
    for nodes in [vec![multiplied], vec![group, blending]] {
        let list = record(nodes);
        assert!(matches!(
            list.commands[1],
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius: Some(6.0),
                ..
            }
        ));
        assert_eq!(gaussians(&list), 1);
    }
}

#[test]
fn a_fill_that_blends_with_nothing_below_still_takes_the_closed_form() {
    let mut own_layer = blurred();
    own_layer.blend_mode = BlendMode::Screen;
    own_layer.fills[0].blend_mode = BlendMode::Multiply;
    let mut unset = blurred();
    unset.fills[0].blend_mode = BlendMode::PassThrough;
    for (root, blend_mode) in [(own_layer, BlendMode::Screen), (unset, BlendMode::Normal)] {
        let list = record(vec![root]);
        let PaintCmd::PushIsolatedLayer {
            blend_mode: found, ..
        } = &list.commands[1]
        else {
            panic!("expected a layer, got {:?}", list.commands[1]);
        };
        assert_eq!(*found, blend_mode);
        assert!(forms(&list)[0].is_some());
        assert_eq!(gaussians(&list), 0);
    }
}

#[test]
fn every_gaussian_is_reported_once_per_effect() {
    let mut root = shadowed(NodeKind::Ellipse, &[]);
    root.effects = vec![
        drop_shadow(SMALL_BLUR, 0.0),
        drop_shadow(SMALL_BLUR, 0.0),
        drop_shadow(0.0, 0.0),
        effect(EffectKind::BackgroundBlur { radius: 5.0 }),
        effect(EffectKind::BackgroundBlur { radius: 0.0 }),
        effect(EffectKind::LayerBlur { radius: 5.0 }),
    ];
    root.effects.push(Effect {
        visible: false,
        ..inner_shadow(SMALL_BLUR, 0.0)
    });
    let list = record(vec![root]);
    assert_eq!((gaussians(&list), layer_blurs(&list)), (3, vec![5.0]));

    let mut glass = shadowed(NodeKind::Rectangle, &[]);
    let background = effect(EffectKind::BackgroundBlur { radius: 5.0 });
    glass.effects.push(background);
    let list = record(vec![glass]);
    assert!(forms(&list).iter().all(Option::is_some));
    assert_eq!(gaussians(&list), 1);
}

const SHARP_NOTE: &str = "a blurred layer counts as a sharp one";

/// An unfilled frame whose shadow the node `a` casts, and how often the note on blurred layers is given.
fn cast_by(a: NodeRecord) -> (DisplayList, EffectSource, usize) {
    let mut root = shadowed(NodeKind::Frame, &["a"]);
    root.fills.clear();
    root.effects.truncate(1);
    let list = record(vec![root, a]);
    let source = sources(&list)[0].0;
    let notes = list.diagnostics.iter();
    let notes = notes.filter(|d| d.message.contains(SHARP_NOTE)).count();
    (list, source, notes)
}

fn blurred_child() -> NodeRecord {
    let mut a = child([1.0, 2.0, 10.0, 12.0]);
    a.effects = vec![effect(EffectKind::LayerBlur { radius: 6.0 })];
    a
}

#[test]
fn a_blurred_rect_still_casts_the_shadow_of_its_frame() {
    let (list, source, notes) = cast_by(blurred_child());
    assert_eq!(notes, 1, "{:?}", list.diagnostics);
    let mut two_fills = blurred_child();
    two_fills.fills.push(solid(0.5));
    let (layered, before, noted) = cast_by(two_fills);
    assert_eq!(noted, 1);
    let bounds = |list: &DisplayList, source| {
        let EffectSource::Path {
            path, transform, ..
        } = source
        else {
            panic!("expected a path, got {source:?}");
        };
        (list.path(path).unwrap().bounds, transform)
    };
    assert_eq!(bounds(&list, source), bounds(&layered, before));
    assert_eq!(bounds(&list, source).0, [0.0, 0.0, 10.0, 12.0]);
}

#[test]
fn a_real_shadow_is_not_taken_for_a_blurred_rect() {
    let mut a = child([1.0, 2.0, 10.0, 12.0]);
    a.opacity = 0.5;
    a.effects = vec![effect(EffectKind::DropShadow {
        color: ColorRgba::default(),
        offset_x: 0.0,
        offset_y: 0.0,
        radius: 4.0,
        spread: 0.0,
        show_shadow_behind_node: true,
    })];
    let (list, source, notes) = cast_by(a.clone());
    assert!(forms(&list)[1].is_some());
    assert_eq!(notes, 0);
    assert!(matches!(source, EffectSource::Path { path, .. }
        if list.path(path).unwrap().bounds == [0.0, 0.0, 10.0, 12.0]));
    assert!(list.booleans.is_empty());

    // Its fill draws nothing, so neither the shape nor its shadow may cast anything.
    a.fills = vec![gradient(0)];
    let (list, source, notes) = cast_by(a);
    let tags = command_tags(&list);
    assert!(
        tags.windows(3).any(|t| t == ["pass", "drop", "unpass"]),
        "{tags:?}"
    );
    assert_eq!(notes, 0);
    assert!(matches!(source, EffectSource::Path { path, .. }
        if list.path(path).unwrap().is_empty()));
}

#[test]
fn only_a_shadow_like_a_blurred_layer_counts_as_one() {
    let list = record(vec![blurred()]);
    assert!(blurred_rect_outline(&list.commands, 2).is_some());
    let changes: [fn(&mut PaintCmd); 4] = [
        |cmd| {
            if let PaintCmd::DropShadow { offset, .. } = cmd {
                *offset = [0.0, 1.0];
            }
        },
        |cmd| {
            if let PaintCmd::DropShadow { spread, .. } = cmd {
                *spread = 1.0;
            }
        },
        |cmd| {
            if let PaintCmd::DropShadow {
                show_behind_node, ..
            } = cmd
            {
                *show_behind_node = false;
            }
        },
        |cmd| {
            if let PaintCmd::DropShadow { color, .. } = cmd {
                color.a = 0.0;
            }
        },
    ];
    for change in changes {
        let mut commands = list.commands.clone();
        change(&mut commands[2]);
        assert!(blurred_rect_outline(&commands, 2).is_none());
    }
    let mut commands = list.commands.clone();
    commands.remove(1);
    assert!(blurred_rect_outline(&commands, 1).is_none());
}

#[test]
fn an_overflowing_child_joins_the_silhouette() {
    let root = shadowed(NodeKind::Frame, &["a"]);
    let list = record(vec![root, child([30.0, 2.0, 20.0, 12.0])]);
    assert!(matches!(
        list.booleans.as_slice(),
        [BooleanExpr::Combine { op: BooleanOp::Union, children }] if children.len() == 2
    ));
}

#[test]
fn a_drop_shadow_that_the_lattice_draws_exactly_is_not_reported() {
    let reported = |kind, blur, spread| {
        let mut root = shadowed(kind, &[]);
        root.vector = Some(VectorData {
            path_commands: vec!["M0 0L40 0L20 30Z".to_owned()],
            ..VectorData::default()
        });
        root.effects = vec![drop_shadow(blur, spread)];
        let list = record(vec![root]);
        assert_eq!(forms(&list), [None]);
        gaussians(&list)
    };
    assert_eq!(reported(NodeKind::Vector, 4.0, 0.0), 0);
    assert_eq!(reported(NodeKind::Ellipse, 4.0, SPREAD), 0);
    assert_eq!(reported(NodeKind::Vector, 2.0, 0.0), 0);
    assert_eq!(reported(NodeKind::Vector, 3.0, 0.0), 1);
    // Figma draws no spread of a vector.
    assert_eq!(reported(NodeKind::Vector, 4.0, SPREAD), 0);
}

/// Boxes of the outlines that cast the drop shadow and hide it, in the space of the node.
fn cast_and_own_boxes(list: &DisplayList) -> [[f32; 4]; 2] {
    let (source, _) = sources(list)[0];
    let EffectSource::SpreadPath {
        path, spread_path, ..
    } = source
    else {
        panic!("expected an outline of its own, got {source:?}");
    };
    [spread_path, path].map(|path| list.path(path).unwrap().bounds)
}

#[test]
fn a_skewed_square_grows_by_its_spread_with_square_corners() {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.transform.m01 = 0.2;
    root.effects = vec![drop_shadow(8.0, SPREAD)];
    let list = record(vec![root]);
    let expected = [[-3.0, -3.0, 43.0, 33.0], [0.0, 0.0, 40.0, 30.0]];
    assert_eq!(cast_and_own_boxes(&list), expected);
    let EffectSource::SpreadPath { spread_path, .. } = sources(&list)[0].0 else {
        panic!("checked above");
    };
    let outline = list.path(spread_path).unwrap();
    assert!(outline.points.contains(&[-3.0, -3.0]));
    assert_eq!(gaussians(&list), 0);
}

fn stroked(align: StrokeAlign, is_filled: bool, spread: f32) -> NodeRecord {
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    root.strokes = vec![Stroke {
        weight: 4.0,
        ..stroke(align)
    }];
    root.effects = vec![drop_shadow(16.0, spread)];
    if !is_filled {
        root.fills.clear();
    }
    root
}

/// The boxes measured on Figma's `SH7` cells `stroke-mid` and `stroke-out`, with spread 8 and without.
#[test]
fn strokes_that_leave_the_outline_grow_the_closed_form() {
    for (align, out) in [(StrokeAlign::Center, 2.0), (StrokeAlign::Outside, 4.0)] {
        for spread in [0.0, 8.0] {
            let list = record(vec![stroked(align, true, spread)]);
            let by = out + spread;
            let rect = [-by, -by, 40.0 + by, 30.0 + by];
            assert_eq!(forms(&list), [Some((rect, 0.0))], "{align:?}");
            assert_eq!(gaussians(&list), 0);
        }
    }
    let inside = record(vec![stroked(StrokeAlign::Inside, true, 8.0)]);
    assert!(forms(&inside)[0].is_some());
}

/// Four different corners have no closed form, so outlines of their own cast and hide the shadow.
#[test]
fn strokes_grow_the_outline_that_casts_on_the_raster_path() {
    let mut root = stroked(StrokeAlign::Center, true, 8.0);
    root.corner_radii.top_left = 5.0;
    let list = record(vec![root]);
    let boxes = [10.0, 2.0].map(|by| [-by, -by, 40.0 + by, 30.0 + by]);
    assert_eq!(cast_and_own_boxes(&list), boxes);
    assert_eq!(gaussians(&list), 0);
}

#[test]
fn a_stroke_without_a_fill_casts_a_ring_that_all_within_it_cuts_out() {
    for spread in [0.0, 8.0] {
        let list = record(vec![stroked(StrokeAlign::Outside, false, spread)]);
        assert!(matches!(sources(&list)[0], (EffectSource::Boolean(_), 0.0)));
        let cut = list.commands.windows(2).find_map(|pair| match pair {
            [
                PaintCmd::PushClip { path, inverted, .. },
                PaintCmd::DropShadow {
                    show_behind_node, ..
                },
            ] => Some((*path, *inverted, *show_behind_node)),
            _ => None,
        });
        let (path, inverted, shows_behind) = cut.expect("a clip around the shadow");
        assert!(inverted && shows_behind);
        assert_eq!(list.path(path).unwrap().bounds, [-4.0, -4.0, 44.0, 34.0]);
    }
}

#[test]
fn letters_cast_the_shadow_of_a_text() {
    let mut root = shadowed(NodeKind::Text, &[]);
    let mut text = TextData {
        content: "Ag".to_owned(),
        ..TextData::default()
    };
    text.default_style.font.family = "Inter".to_owned();
    text.default_style.font_size = 20.0;
    root.text = Some(text);
    root.effects = vec![drop_shadow(16.0, SPREAD)];
    let shaper = CosmicTextShaper::new();
    let doc = AkDesignDocument {
        nodes: [(root.id.clone(), root)].into_iter().collect(),
        ..AkDesignDocument::default()
    };
    let resolved = ResolvedView::default();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &LucideIconResolver,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(64 * 1024 * 1024),
    };
    let mut ctx = RecordContext::new(inputs, [0.0, 0.0, 200.0, 200.0], None).unwrap();
    let (occ, id) = (OccurrenceId::new("root"), NodeId::new("root"));
    let identity = Transform2D::identity();
    record_node_subtree(&mut ctx, &occ, &id, identity, None, None).unwrap();
    let list = ctx.finish();
    let (source, spread) = sources(&list)[0];
    let EffectSource::Path {
        path, transform, ..
    } = source
    else {
        panic!("expected the letters as one path, got {source:?}");
    };
    let letters = list.path(path).unwrap();
    assert!(!letters.is_empty(), "{transform:?}");
    let fills = |cmd: &&PaintCmd| matches!(cmd, PaintCmd::FillPath { .. });
    assert_eq!(list.commands.iter().filter(fills).count(), 2);
    assert_eq!((spread, gaussians(&list)), (0.0, 0));
}

#[path = "closed_form_blur_tests.rs"]
mod blurs;
