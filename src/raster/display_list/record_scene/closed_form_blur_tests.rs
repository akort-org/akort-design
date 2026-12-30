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
fn spread_shadow_on_unequal_radii_transparent_image_emits_approximation_diagnostic() {
    use crate::raster::coverage::Passes;
    use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
    use crate::traits::AssetLookup;
    use tiny_skia::{Pixmap, Transform};

    struct MemAssets {
        half: Vec<u8>,
        opaque: Vec<u8>,
    }
    impl AssetLookup for MemAssets {
        fn get_asset(&self, hash: &str) -> Option<&[u8]> {
            match hash {
                "half" => Some(&self.half),
                "opaque" => Some(&self.opaque),
                _ => None,
            }
        }
    }
    let encode_png = |alpha_left: u8| {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 8, 8);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        let mut data = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..8 {
            for x in 0..8 {
                let a = if x < 4 { alpha_left } else { 255 };
                data.extend_from_slice(&[200, 40, 40, a]);
            }
        }
        w.write_image_data(&data).unwrap();
        drop(w);
        out
    };
    let assets = MemAssets {
        half: encode_png(0),
        opaque: encode_png(255),
    };

    let run = |hash: &str| {
        let mut rect = shadowed(NodeKind::RoundedRectangle, &[]);
        rect.corner_radii = CornerRadii {
            top_left: 4.0,
            top_right: 12.0,
            bottom_right: 4.0,
            bottom_left: 12.0,
        };
        rect.fills = vec![Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: hash.to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                rotation: 0.0,
                filters: None,
            },
        }];
        rect.effects = vec![drop_shadow(8.0, 4.0)];
        let list = record(vec![rect]);
        assert!(
            matches!(sources(&list)[0].0, EffectSource::SpreadPath { .. }),
            "unequal radii with spread 4 must record SpreadPath"
        );
        let mut target = Pixmap::new(80, 80).unwrap();
        let mut diags = Vec::new();
        let params = CpuReplayParams {
            viewport_ts: Transform::identity(),
            eff_scale: 1.0,
            passes: Passes::Mean,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::default())
            .replay_into_pixmap(&list, &mut target, params, &mut diags)
            .unwrap();
        diags
    };

    let half_diags = run("half");
    assert!(
        half_diags
            .iter()
            .any(|d| d.code == "ShadowContentApproximated"),
        "spread shadow on transparent image must emit ShadowContentApproximated, got: {half_diags:?}"
    );
    let opaque_diags = run("opaque");
    assert!(
        !opaque_diags
            .iter()
            .any(|d| d.code == "ShadowContentApproximated"),
        "opaque image must not emit ShadowContentApproximated"
    );
}

#[test]
fn parent_only_chip_closed_form_omits_unfilled_square_child_cutout_clip() {
    let mut parent = node(
        "root",
        NodeKind::Frame,
        [10.0, 20.0, 67.0, 32.0],
        &["hidden", "clip_box"],
    );
    parent.fills = vec![solid(1.0)];
    parent.corner_radii = CornerRadii::uniform(12.0);
    parent.clips_content = false;
    parent.effects = vec![drop_shadow(4.0, 0.0)];

    let mut hidden = node("hidden", NodeKind::Rectangle, [-2.0, -2.0, 71.0, 36.0], &[]);
    hidden.visible = false;
    hidden.fills = vec![solid(1.0)];

    let mut clip_box = node(
        "clip_box",
        NodeKind::Frame,
        [0.0, 0.0, 67.0, 32.0],
        &["kid"],
    );
    clip_box.fills.clear();
    clip_box.clips_content = true;

    let mut kid = node("kid", NodeKind::Rectangle, [20.0, 10.0, 10.0, 10.0], &[]);
    kid.fills = vec![solid(1.0)];

    let list = record(vec![parent, hidden, clip_box, kid]);
    assert!(
        matches!(
            sources(&list)[0].0,
            EffectSource::RoundRect { radius, .. } if (radius - 12.0).abs() < 1e-3
        ),
        "parent must take closed-form rounded rect r=12"
    );
    let shadow_idx = list
        .commands
        .iter()
        .position(|cmd| matches!(cmd, PaintCmd::DropShadow { .. }))
        .expect("drop shadow command");
    let inverted_clips_before = list.commands[..shadow_idx]
        .iter()
        .filter(|cmd| matches!(cmd, PaintCmd::PushClip { inverted: true, .. }))
        .count();
    assert_eq!(
        inverted_clips_before, 0,
        "parent-only closed form must not be wrapped by square child inverted clip"
    );

    // Mixed blurred + unblurred drop shadows: only the unblurred shadow keeps the child cutout.
    let mut mixed_parent = node(
        "root",
        NodeKind::Frame,
        [10.0, 20.0, 67.0, 32.0],
        &["hidden", "clip_box"],
    );
    mixed_parent.fills = vec![solid(1.0)];
    mixed_parent.corner_radii = CornerRadii::uniform(12.0);
    mixed_parent.clips_content = false;
    mixed_parent.effects = vec![drop_shadow(4.0, 0.0), drop_shadow(0.0, 0.0)];
    let mut hidden = node("hidden", NodeKind::Rectangle, [-2.0, -2.0, 71.0, 36.0], &[]);
    hidden.visible = false;
    hidden.fills = vec![solid(1.0)];
    let mut clip_box = node(
        "clip_box",
        NodeKind::Frame,
        [0.0, 0.0, 67.0, 32.0],
        &["kid"],
    );
    clip_box.fills.clear();
    clip_box.clips_content = true;
    let mut kid = node("kid", NodeKind::Rectangle, [20.0, 10.0, 10.0, 10.0], &[]);
    kid.fills = vec![solid(1.0)];
    let mixed = record(vec![mixed_parent, hidden, clip_box, kid]);
    let shadows_at: Vec<_> = mixed
        .commands
        .iter()
        .enumerate()
        .filter_map(|(i, cmd)| matches!(cmd, PaintCmd::DropShadow { .. }).then_some(i))
        .collect();
    assert_eq!(shadows_at.len(), 2);
    assert!(
        !mixed.commands[..shadows_at[0]]
            .iter()
            .any(|cmd| matches!(cmd, PaintCmd::PushClip { inverted: true, .. })),
        "blurred closed-form shadow must not have child cutout"
    );
    assert!(
        mixed.commands[shadows_at[0]..shadows_at[1]]
            .iter()
            .any(|cmd| matches!(cmd, PaintCmd::PushClip { inverted: true, .. })),
        "unblurred raster shadow must still keep child cutout"
    );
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
        color_token: None,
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
