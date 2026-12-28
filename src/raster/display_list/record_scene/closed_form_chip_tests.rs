//! Drop shadows of filled unclipped frames whose shown children clip alongside a hidden sibling.

use super::*;

/// A chip like Figma's `D4-chips` (`dc-1` to `dc-6` and `dc-4c`) and material3 `59573:1188`.
fn chip(kind: NodeKind, children: &[&str]) -> NodeRecord {
    let mut root = node("root", kind, [0.0, 0.0, 67.0, 32.0], children);
    root.fills = vec![solid(1.0)];
    root.corner_radii = CornerRadii::uniform(12.0);
    root.clips_content = false;
    root.effects = vec![drop_shadow(3.0, 1.0), drop_shadow(2.0, 0.0)];
    root
}

fn inner_frame(clips: bool, radius: f32) -> NodeRecord {
    let mut inner = node("inner", NodeKind::Frame, [0.0, 0.0, 67.0, 32.0], &[]);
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
    // dc-1: one clipping child, no hidden sibling -> raster.
    let dc1 = record(vec![
        chip(NodeKind::Frame, &["inner"]),
        inner_frame(true, 12.0),
    ]);
    assert_eq!(forms(&dc1), [None, None]);

    // dc-3 / dc-4: clipping child with r=12 and hidden sibling -> closed form.
    let dc3 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner_frame(true, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc3), want);
    assert!(sources(&dc3).iter().all(|(_, spread)| *spread == 0.0));
    assert_eq!(gaussians(&dc3), 0);

    // dc-5: inner frame does not clip -> raster.
    let dc5 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner_frame(false, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc5), [None, None]);

    // dc-6: square clipping inner frame (r=0) -> still closed form of the outer r=12 outline.
    let dc6 = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        inner_frame(true, 0.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc6), want);
    assert_eq!(gaussians(&dc6), 0);

    // dc-4c: component behaves like frame.
    let dc4c = record(vec![
        chip(NodeKind::Component, &["inner", "ring"]),
        inner_frame(true, 12.0),
        hidden_ring(),
    ]);
    assert_eq!(forms(&dc4c), want);
}

#[test]
fn closed_form_chip_trigger_respects_strokes_bounds_and_inner_shadows() {
    // A visible stroke on the outer frame keeps it on the raster path.
    let mut stroked = chip(NodeKind::Frame, &["inner", "ring"]);
    stroked.strokes = vec![stroke(StrokeAlign::Inside)];
    let list = record(vec![stroked, inner_frame(true, 12.0), hidden_ring()]);
    assert_eq!(forms(&list), [None, None]);

    // A clipping child that sticks out of the parent's box stays raster.
    let mut wider = inner_frame(true, 12.0);
    wider.width = 70.0;
    let list = record(vec![
        chip(NodeKind::Frame, &["inner", "ring"]),
        wider,
        hidden_ring(),
    ]);
    assert_eq!(forms(&list), [None, None]);

    // Inner shadows on a round unclipped frame stay raster even when drop shadows take closed form.
    let mut mixed = chip(NodeKind::Frame, &["inner", "ring"]);
    mixed.effects = vec![drop_shadow(3.0, 1.0), inner_shadow(3.0, 0.0)];
    let list = record(vec![mixed, inner_frame(true, 12.0), hidden_ring()]);
    assert_eq!(forms(&list), [Some(([0.0, 0.0, 67.0, 32.0], 12.0)), None]);
}
