use super::*;
use crate::ir::{ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{DisplayListBuilder, PathFillRule, ResolvedPaint};
use crate::raster::gpu::replay::replay_commands;
use crate::raster::gpu::replay_state_tests::{BLACK, MIB, Rig};

fn meet(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..2).all(|axis| a[axis] <= b[axis + 2] && b[axis] <= a[axis + 2])
}

#[test]
fn boxes_of_one_layer_never_meet_and_words_take_few_layers() {
    // Three lines of letters of which neighbours overlap, as in italics.
    let line = |y: f32| (0..200).map(move |n| [n as f32 * 9.0, y, n as f32 * 9.0 + 10.0, y + 14.0]);
    let mut boxes: Vec<_> = [0.0, 20.0, 40.0].into_iter().flat_map(line).collect();
    assert_eq!(stack(&boxes).into_iter().max(), Some(1));
    boxes.extend(line(12.0));
    boxes.extend([[0.0, 0.0, 1800.0, 60.0]; 2]);
    let layers = stack(&boxes);
    for (i, a) in boxes.iter().enumerate() {
        for (j, b) in boxes.iter().enumerate().skip(i + 1) {
            assert!(layers[i] != layers[j] || !meet(*a, *b), "{a:?} {b:?}");
        }
    }
    assert!(layers.iter().max() < Some(&8));
    assert!(stack(&[]).is_empty());
}

#[test]
fn boxes_that_touch_share_no_layer() {
    let beside = |x: f32| stack(&[[0.0, 0.0, 4.0, 4.0], [x, 0.0, 9.0, 4.0]]);
    assert_eq!(beside(4.0), [0, 1]);
    assert_eq!(beside(4.1), [0, 1]);
    assert_eq!(beside(4.2), [0, 0]);
}

/// Bars on a filled ground, as many steps of 2 units apart as asked.
fn bars(count: usize, step: f32, is_run: bool) -> DisplayList {
    let budget = RequestMemoryBudget::new(MIB);
    let mut b = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for n in 0..=count {
        let left = if n == 0 { 0.0 } else { n as f32 * step };
        let width = if n == 0 { 60.0 } else { 2.0 };
        let rect = tiny_skia::Rect::from_xywh(left, 0.0, width, 20.0).unwrap();
        let path = tiny_skia::PathBuilder::from_rect(rect);
        let path = b.push_tiny_skia_path(&path).unwrap();
        let alpha = if n == 0 { 1.0 } else { 0.5 };
        b.push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [1.0; 2],
            paint: ResolvedPaint::Solid(ColorRgba::new(0.5, 0.5, 0.5, alpha)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
        if is_run && n > 0 {
            b.mark_glyph(1).unwrap();
        }
    }
    b.finish()
}

#[test]
fn gpu_a_run_takes_one_copy_of_the_backdrop() {
    let Some(mut rig) = Rig::new("gpu_a_run_takes_one_copy_of_the_backdrop", MIB) else {
        return;
    };
    let mut draws = |dl: DisplayList| {
        let mut session = rig.session();
        session.push_target_frame([128, 64], [0; 2], BLACK).unwrap();
        let before = session.work.draw_calls();
        replay_commands(&mut session, &dl).unwrap();
        let count = session.work.draw_calls() - before;
        session.flush_and_wait().unwrap();
        count
    };
    let ground = draws(bars(0, 3.0, false));
    // Each letter takes a copy, a fan and a cover.
    assert_eq!(draws(bars(12, 3.0, false)) - ground, 3 * 12);
    assert_eq!(draws(bars(12, 3.0, true)) - ground, 3);
    // Neighbours overlap: two fans with a commit between them.
    assert_eq!(draws(bars(12, 1.5, true)) - ground, 5);
}
