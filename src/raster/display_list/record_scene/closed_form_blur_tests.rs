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
