//! Layer blurs of frames that show nothing but one child.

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
