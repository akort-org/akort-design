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
fn a_shadow_without_a_spread_knows_the_gradients_that_cast_it() {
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
    assert_eq!(found.paints.len(), 1);
    assert!(matches!(
        found.paints[0].0,
        ResolvedPaint::LinearGradient { .. }
    ));
    assert_eq!((found.node_size, found.paints[0].1, notes), (SIZE, 0.5, 0));

    // Without a blur the outline casts; multiple fading fills are kept together.
    root.effects = vec![drop_shadow(0.0, 0.0)];
    assert_eq!(fading(&root), (None, 0));
    root.effects = vec![drop_shadow(16.0, 0.0)];
    root.fills.push(fill);
    let (both, notes) = fading(&root);
    assert_eq!(both.unwrap().paints.len(), 2);
    assert_eq!(notes, 0);
}

#[test]
fn fading_gradients_keep_opaque_strokes_children_and_text_transform() {
    let mut fill = gradient(2);
    if let PaintKind::GradientLinear { stops, .. } = &mut fill.kind {
        stops[1].color.a = 0.0;
    }
    for align in [StrokeAlign::Inside, StrokeAlign::Outside] {
        let mut node = shadowed(NodeKind::Rectangle, &[]);
        node.fills = vec![fill.clone()];
        node.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 4.0,
            align,
            ..Stroke::default()
        }];
        node.effects = vec![drop_shadow(16.0, 0.0)];
        let list = record(vec![node]);
        let notes = list
            .diagnostics
            .iter()
            .filter(|d| d.code == "ShadowContentApproximated")
            .count();
        assert_eq!(notes, 0, "{align:?}");
        let EffectSource::Boolean(id) = sources(&list)[0].0 else {
            panic!("{align:?}: expected combined fill + stroke silhouette");
        };
        let BooleanExpr::Combine {
            op: BooleanOp::Union,
            children,
        } = list.boolean(id).unwrap()
        else {
            panic!("{align:?}: expected union of fading fill and stroke");
        };
        assert_eq!(children.len(), 2, "{align:?}");
        let fill_path = children
            .iter()
            .find_map(|child| match *child {
                BooleanExpr::Leaf { path, .. } => Some(path),
                _ => None,
            })
            .expect("expected fill leaf");
        let stroke_kids = children
            .iter()
            .find_map(|child| match child {
                BooleanExpr::Combine { children, .. } => Some(children),
                _ => None,
            })
            .expect("expected align-clipped stroke");
        assert!(list.fading_fill(fill_path).is_some(), "{align:?}");
        // Stroke clip base must NOT carry the fading fill.
        let BooleanExpr::Leaf {
            path: base_path, ..
        } = stroke_kids[1]
        else {
            panic!("{align:?}: expected stroke base leaf");
        };
        assert_ne!(fill_path, base_path, "{align:?}");
        assert!(list.fading_fill(base_path).is_none(), "{align:?}");
    }

    // Unclipped frame with fading fill + opaque child (both inside and non-overlapping outside).
    for kid_box in [[5.0, 4.0, 20.0, 10.0], [150.0, 4.0, 20.0, 10.0]] {
        let mut frame = shadowed(NodeKind::Frame, &[]);
        frame.fills = vec![fill.clone()];
        frame.effects = vec![drop_shadow(16.0, 0.0)];
        frame.children = vec![NodeId::new("a")];
        let kid = child(kid_box);
        let list = record(vec![frame, kid]);
        let notes = list
            .diagnostics
            .iter()
            .filter(|d| d.code == "ShadowContentApproximated")
            .count();
        assert_eq!(notes, 0, "{kid_box:?}");
        let EffectSource::Boolean(id) = sources(&list)[0].0 else {
            panic!("{kid_box:?}: expected union of fading frame and child");
        };
        let BooleanExpr::Combine { children, .. } = list.boolean(id).unwrap() else {
            panic!("{kid_box:?}: expected union");
        };
        let fading_leaves = children
            .iter()
            .filter(|c| matches!(c, BooleanExpr::Leaf { path, .. } if list.fading_fill(*path).is_some()))
            .count();
        assert_eq!(fading_leaves, 1, "{kid_box:?}");
    }
}

#[test]
fn image_filled_shape_and_lone_frame_child_record_fading_fill_for_drop_shadows() {
    let img_fill = Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: "half_png".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            rotation: 0.0,
            filters: None,
        },
    };
    // Direct image-filled rectangle keeps RoundRect source and attaches FadingFill on its path.
    let mut rect = shadowed(NodeKind::Rectangle, &[]);
    rect.fills = vec![img_fill.clone()];
    rect.effects = vec![drop_shadow(16.0, 0.0)];
    let list = record(vec![rect]);
    let EffectSource::RoundRect { path, .. } = sources(&list)[0].0 else {
        panic!("expected RoundRect closed-form source for image rect");
    };
    let fill = list
        .fading_fill(path)
        .expect("image rect must record FadingFill");
    assert_eq!(fill.paints.len(), 1);
    assert!(matches!(fill.paints[0].0, ResolvedPaint::Image { .. }));

    // Unfilled frame with one image-filled child attaches FadingFill on the lone child's path.
    let mut frame = shadowed(NodeKind::Frame, &[]);
    frame.fills.clear();
    frame.effects = vec![drop_shadow(16.0, 0.0)];
    frame.children = vec![NodeId::new("a")];
    let mut kid = child([0.0, 0.0, 80.0, 80.0]);
    kid.fills = vec![img_fill];
    let list = record(vec![frame, kid]);
    let EffectSource::RoundRect { path, .. } = sources(&list)[0].0 else {
        panic!("expected RoundRect lone-child source for image frame");
    };
    let fill = list
        .fading_fill(path)
        .expect("lone image child must record FadingFill");
    assert_eq!(fill.paints.len(), 1);
    assert!(matches!(fill.paints[0].0, ResolvedPaint::Image { .. }));
}

#[test]
fn fully_clear_gradient_above_fading_gradient_does_not_suppress_fading_shadow() {
    let mut clear_grad = gradient(2);
    if let PaintKind::GradientLinear { stops, .. } = &mut clear_grad.kind {
        stops[0].color.a = 0.0;
        stops[1].color.a = 0.0;
    }
    let mut fading_grad = gradient(2);
    if let PaintKind::GradientLinear { stops, .. } = &mut fading_grad.kind {
        stops[1].color.a = 0.0;
    }
    for fills in [
        vec![fading_grad.clone(), clear_grad.clone()],
        vec![clear_grad, fading_grad],
    ] {
        let mut root = shadowed(NodeKind::Rectangle, &[]);
        root.fills = fills;
        root.effects = vec![drop_shadow(16.0, 0.0)];
        let list = record(vec![root]);
        let EffectSource::Path { path, .. } = sources(&list)[0].0 else {
            panic!("expected outline source");
        };
        let found = list
            .fading_fill(path)
            .expect("fading gradient must still cast when paired with a fully clear gradient");
        assert_eq!(found.paints.len(), 1);
        assert!(matches!(
            found.paints[0].0,
            ResolvedPaint::LinearGradient { .. }
        ));
    }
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
