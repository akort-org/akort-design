//! Boxes that clip marks are cut down to, and what the depth holds as clips come and go.

use super::super::flatten::{FrameFlattenTracker, flatten_path};
use super::super::replay_state_tests::{BLACK, MIB, Rig};
use super::clips::{clip_sync_cost, filled_core};
use super::*;
use crate::ir::CornerRadii;
use crate::raster::geometry::build_rounded_rect_path;

const FRAME: [u32; 2] = [800, 600];

fn area([x0, y0, x1, y1]: [u32; 4]) -> FrameArea {
    FrameArea {
        min: [x0, y0],
        max: [x1, y1],
    }
}

/// A rounded rectangle at `[x, y]`, turned by `angle` radians.
fn rounded([x, y, w, h]: [f32; 4], radius: f32, angle: f32) -> Arc<FlattenedPath> {
    let path = build_rounded_rect_path(w, h, CornerRadii::uniform(radius), 0.0).unwrap();
    let path = PathData::from_tiny_skia_path(&path);
    let (sin, cos) = angle.sin_cos();
    let ts = Transform2D {
        m00: cos,
        m01: -sin,
        m02: x,
        m10: sin,
        m11: cos,
        m12: y,
    };
    let (budget, mut frame) = (
        RequestMemoryBudget::new(MIB),
        FrameFlattenTracker::default(),
    );
    let rule = PathFillRule::NonZero;
    Arc::new(flatten_path(&path, rule, &ts.into(), FRAME, &budget, &mut frame).unwrap())
}

#[test]
fn the_filled_core_ends_where_the_outline_turns() {
    let card = rounded([10.0, 20.0, 700.0, 500.0], 16.0, 0.0);
    let bounds = area([10, 20, 710, 520]);
    let rows = filled_core(&card, bounds, 1, 0);
    assert_eq!(rows, Some(area([10, 36, 710, 504])));
    let columns = filled_core(&card, bounds, 0, 0);
    assert_eq!(columns, Some(area([26, 20, 694, 520])));
    // Only the lower right corner lies in this part.
    let part = area([300, 100, 710, 520]);
    assert_eq!(
        filled_core(&card, part, 1, 0),
        Some(area([300, 100, 710, 504]))
    );

    // Edges between pixels leave no full column, unless those pixels are left out.
    let between = rounded([10.5, 20.5, 700.0, 500.0], 16.0, 0.0);
    let bounds = area([10, 20, 711, 521]);
    assert_eq!(filled_core(&between, bounds, 1, 0), None);
    let inner = filled_core(&between, bounds, 1, 1).unwrap();
    assert!(fills_area(&between, inner));
    assert_eq!([inner.min[0], inner.max[0]], [11, 710]);

    let turned = rounded([200.0, 20.0, 400.0, 300.0], 16.0, 0.3);
    let [x0, y0, x1, y1] = turned.cover_bbox.map(|v| v as u32);
    assert_eq!(filled_core(&turned, area([x0, y0, x1, y1]), 1, 0), None);
}

#[test]
fn gpu_rounded_clips_mark_corners_and_outlive_the_clips_above_them() {
    let Some(mut rig) = Rig::new("gpu_rounded_clips_mark_corners", MIB) else {
        return;
    };
    let mut session = rig.session();
    session.push_target_frame(FRAME, [0, 0], BLACK).unwrap();
    let card = rounded([10.0, 20.0, 700.0, 500.0], 16.0, 0.0);
    let bounds = area([10, 20, 710, 520]);
    let texels = |session: &GpuReplaySession<'_>| session.work.texel_ops();
    let whole = clip_sync_cost(&[], [(&*card, &[bounds][..])], FRAME).texels;

    session.push_clip(card, false).unwrap();
    let before = texels(&session);
    assert!(session.sync_clips(bounds).unwrap());
    let marked = texels(&session) - before;
    // Marking only the corner boxes must cost far less than marking the whole card with the same fan.
    assert!((1..whole / 4).contains(&marked), "{marked}");

    // A clip that cuts nothing where the marks hold leaves them alone when it goes.
    let outer = rounded([0.0, 0.0, 790.0, 590.0], 4.0, 0.0);
    session.push_clip(outer, false).unwrap();
    session.pop_clip().unwrap();
    let before = texels(&session);
    assert!(session.sync_clips(bounds).unwrap());
    assert_eq!(texels(&session), before, "still marked");

    // One that was marked is wiped, but only where it left something behind.
    let chip = rounded([300.0, 200.0, 80.0, 40.0], 8.0, 0.0);
    session.push_clip(chip, false).unwrap();
    assert!(session.sync_clips(area([300, 200, 380, 240])).unwrap());
    session.pop_clip().unwrap();
    assert!(session.current_frame().unwrap().marks.area.is_none());
    let before = texels(&session);
    assert!(session.sync_clips(bounds).unwrap());
    let again = texels(&session) - before;
    assert!((marked..2 * marked).contains(&again), "{marked} {again}");
    session.flush_and_wait().unwrap();
}

#[test]
fn fifty_thousand_curved_shapes_fit_the_cap_on_draws() {
    let glyph = rounded([10.0, 20.0, 9.0, 12.0], 3.0, 0.0);
    // Its fan, its rows and the cover.
    let draws = fan_cost(&glyph, FRAME).draws + 1;
    assert_eq!(draws, 3);
    let mut work = GpuWorkTracker::default();
    work.charge_draw_calls(50_000 * draws).unwrap();
}
