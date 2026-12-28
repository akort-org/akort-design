//! Shadows of filled unclipped frames with at least two children whose shown ones all clip within the frame's box.

use super::*;

/// A chip like Figma's `D4-chips`, `C6-chips`, and material3 `59573:1188`.
fn chip(kind: NodeKind, children: &[&str]) -> NodeRecord {
    let mut root = node("root", kind, [0.0, 0.0, 67.0, 32.0], children);
    root.fills = vec![solid(1.0)];
    root.corner_radii = CornerRadii::uniform(12.0);
    root.clips_content = false;
    root.effects = vec![drop_shadow(3.0, 1.0), drop_shadow(2.0, 0.0)];
    root
}

fn inner_frame(id: &str, xywh: [f32; 4], clips: bool, radius: f32) -> NodeRecord {
    let mut inner = node(id, NodeKind::Frame, xywh, &[]);
    inner.fills = vec![solid(0.1)];
    inner.clips_content = clips;
    inner.corner_radii = CornerRadii::uniform(radius);
    inner
}

fn hidden_ring() -> NodeRecord {
    let mut ring = node("ring", NodeKind::Frame, [-2.0, -2.0, 71.0, 36.0], &[]);
    ring.visible = false;
    ring.clips_content = false;
    ring.strokes = vec![Stroke {
        weight: 3.0,
        ..stroke(StrokeAlign::Outside)
    }];
    ring
}

/// Read from Figma's `D4-chips`: `dc-3`, `dc-4`, `dc-6`, `dc-4c` take closed form; `dc-1`, `dc-2`, `dc-5` stay raster.
#[test]
fn a_filled_frame_with_clipping_child_and_hidden_sibling_takes_the_closed_form() {
    let want = [
        Some(([0.0, 0.0, 67.0, 32.0], 12.0)),
        Some(([0.0, 0.0, 67.0, 32.0], 12.0)),
    ];
    let inner = |clips, r| inner_frame("inner", [0.0, 0.0, 67.0, 32.0], clips, r);
    // dc-1: one clipping child, no second child -> raster.
    let dc1 = record(vec![chip(NodeKind::Frame, &["inner"]), inner(true, 12.0)]);
    assert_eq!(forms(&dc1), [None, None]);

    // dc-3 / dc-4: clipping child with r=12 and hidden sibling -> closed form.
    let dc3 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner(true, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc3), want);
    assert!(sources(&dc3).iter().all(|(_, spread)| *spread == 0.0));
    assert_eq!(gaussians(&dc3), 0);

    // dc-5: inner frame does not clip -> raster.
    let dc5 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner(false, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc5), [None, None]);

    // dc-6: square clipping inner frame (r=0) -> still closed form of the outer r=12 outline.
    let dc6 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner(true, 0.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc6), want);
    assert_eq!(gaussians(&dc6), 0);

    // dc-4c: component behaves like frame.
    let dc4c = record(vec![
        chip(NodeKind::Component, &["inner", "ring"]),
        inner(true, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc4c), want);
}

/// Read from Figma's `C6-chips`: opacity-0 sibling, two visible clipping children, child order, oversized child, and inner shadow.
#[test]
fn c6_deciding_cells_match_figma_closed_form_trigger() {
    let want = [
        Some(([0.0, 0.0, 67.0, 32.0], 12.0)),
        Some(([0.0, 0.0, 67.0, 32.0], 12.0)),
    ];
    let inner = inner_frame("inner", [0.0, 0.0, 67.0, 32.0], true, 12.0);

    // dc6-op0: visible sibling with opacity=0 counts as a second child -> closed form.
    let mut op0_ring = hidden_ring();
    (op0_ring.visible, op0_ring.opacity) = (true, 0.0);
    let dc6_op0 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner.clone(),
        op0_ring,
    ]);
    assert_eq!(forms(&dc6_op0), want);
    assert_eq!(gaussians(&dc6_op0), 0);

    // dc6-two-clip: two visible clipping children inside parent box, no hidden child -> closed form.
    let dc6_two_clip = record(vec![
        chip(NodeKind::Frame, &["inner1", "inner2"]),
        inner_frame("inner1", [4.0, 4.0, 28.0, 24.0], true, 6.0),
        inner_frame("inner2", [35.0, 4.0, 28.0, 24.0], true, 6.0),
    ]);
    assert_eq!(forms(&dc6_two_clip), want);
    assert_eq!(gaussians(&dc6_two_clip), 0);

    // dc6-hid-in / dc6-hid-before / dc6-ring-before: hidden inside or ordered first -> closed form.
    let mut hid_in = node("hid", NodeKind::Frame, [10.0, 10.0, 10.0, 10.0], &[]);
    hid_in.visible = false;
    let dc6_hid_before = record(vec![
        chip(NodeKind::Frame, &["hid", "inner"]),
        hid_in,
        inner.clone(),
    ]);
    assert_eq!(forms(&dc6_hid_before), want);

    // dc6-big-clip: clipping child extending beyond parent box -> raster.
    let big = inner_frame("inner", [-2.0, 0.0, 71.0, 32.0], true, 12.0);
    let dc6_big = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        big,
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc6_big), [None, None]);

    // dc6-inner-sh: inner shadow on the same frame also takes closed form.
    let mut inner_sh = chip(NodeKind::Frame, &["inner", "ring"]);
    inner_sh.effects = vec![inner_shadow(6.0, 0.0)];
    let dc6_inner = record(vec![inner_sh, inner.clone(), hidden_ring()]);
    assert_eq!(forms(&dc6_inner), [Some(([0.0, 0.0, 67.0, 32.0], 12.0))]);
    assert_eq!(gaussians(&dc6_inner), 0);

    // A visible stroke on the outer frame still keeps both shadows on the raster path.
    let mut stroked = chip(NodeKind::Frame, &["inner", "ring"]);
    stroked.strokes = vec![stroke(StrokeAlign::Inside)];
    let list = record(vec![stroked, inner, hidden_ring()]);
    assert_eq!(forms(&list), [None, None]);
}
