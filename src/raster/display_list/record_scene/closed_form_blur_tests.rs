//! Layer blurs, and the shadows of fills that fade.

use super::*;

/// Read from Figma's frames `A4` to `A100` in `C-blur`.
#[test]
fn a_blurred_frame_with_one_plain_child_is_recorded_as_the_shadow_of_that() {
    let mut frame = blurred();
    (frame.kind, frame.fills) = (NodeKind::Frame, Vec::new());
    frame.children = vec![NodeId::new("a")];
    let shape = child([5.0, 4.0, 20.0, 10.0]);
    let list = record(vec![frame.clone(), shape.clone()]);
    assert_eq!(forms(&list), [Some(([0.0, 0.0, 20.0, 10.0], 0.0))]);
    assert_eq!(layer_blurs(&list), [0.0; 0]);

    let mut faded = shape.clone();
    faded.opacity = 0.5;
    let mut clipped = frame.clone();
    clipped.clips_content = true;
    let mut filled = frame.clone();
    filled.fills = vec![solid(0.5)];
    for nodes in [
        vec![frame, faded],
        vec![clipped, shape.clone()],
        vec![filled, shape],
    ] {
        assert_eq!(layer_blurs(&record(nodes)), [6.0]);
    }
}

#[test]
fn a_fill_that_blends_with_nothing_below_still_takes_the_closed_form() {
    let mut own_layer = blurred();
    own_layer.blend_mode = BlendMode::Screen;
    own_layer.fills[0].blend_mode = BlendMode::Multiply;
    let mut unset = blurred();
    unset.fills[0].blend_mode = BlendMode::PassThrough;
    let mut normal = blurred();
    normal.blend_mode = BlendMode::Normal;
    for (root, blend_mode) in [
        (own_layer, Some(BlendMode::Screen)),
        (normal, Some(BlendMode::Normal)),
        (unset, None),
    ] {
        let list = record(vec![root]);
        let found = match &list.commands[1] {
            PaintCmd::PushIsolatedLayer { blend_mode, .. } => Some(*blend_mode),
            PaintCmd::PushPassThroughLayer { .. } => None,
            other => panic!("expected a layer, got {other:?}"),
        };
        assert_eq!(found, blend_mode);
        assert!(forms(&list)[0].is_some());
        assert_eq!(gaussians(&list), 0);
    }
}

#[test]
fn a_shadow_without_a_spread_knows_the_one_gradient_that_casts_it() {
    let fading = |root: &NodeRecord| {
        let list = record(vec![root.clone()]);
        let EffectSource::Path { path, .. } = sources(&list)[0].0 else {
            panic!("expected an outline");
        };
        let notes = list.diagnostics.iter();
        let notes = notes.filter(|d| d.code == "ShadowContentApproximated");
        (list.fading_fill(path).cloned(), notes.count())
    };
    let mut root = shadowed(NodeKind::Rectangle, &[]);
    let mut fill = gradient(2);
    if let PaintKind::GradientLinear { stops, .. } = &mut fill.kind {
        stops[1].color.a = 0.0;
    }
    fill.opacity = 0.5;
    root.fills = vec![fill.clone()];
    root.effects = vec![drop_shadow(16.0, 0.0)];
    let (found, notes) = fading(&root);
    let found = found.unwrap();
    assert!(matches!(
        found.gradient,
        ResolvedPaint::LinearGradient { .. }
    ));
    assert_eq!((found.node_size, found.opacity, notes), (SIZE, 0.5, 0));

    // Without a blur the outline casts, and several fills are not known.
    root.effects = vec![drop_shadow(0.0, 0.0)];
    assert_eq!(fading(&root), (None, 0));
    root.effects = vec![drop_shadow(16.0, 0.0)];
    root.fills.push(fill);
    assert_eq!(fading(&root), (None, 1));
}

#[test]
fn blurred_inner_shadow_spread_in_strokes_shrinks_the_ring_without_approximation() {
    let inner = |radius, spread| Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.6,
            },
            offset_x: 3.0,
            offset_y: 4.0,
            radius,
            spread,
        },
    };
    let make = |kind, align, spread| {
        let mut node = shadowed(kind, &[]);
        node.fills.clear();
        node.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 12.0,
            align,
            ..Stroke::default()
        }];
        node.effects = vec![inner(8.0, spread)];
        record(vec![node])
    };
    for kind in [NodeKind::RoundedRectangle, NodeKind::Ellipse] {
        for align in [StrokeAlign::Inside, StrokeAlign::Center] {
            let base = make(kind, align, 0.0);
            for spread in [3.0, -3.0, 6.0] {
                let list = make(kind, align, spread);
                let approx = list
                    .diagnostics
                    .iter()
                    .filter(|d| d.code == "ShadowSpreadApproximated")
                    .count();
                assert_eq!(approx, 0, "{kind:?} {align:?} spread={spread}");
                assert_ne!(
                    sources(&list)[0].0,
                    sources(&base)[0].0,
                    "{kind:?} {align:?} spread={spread} must change cast outline"
                );
            }
        }
    }
}
