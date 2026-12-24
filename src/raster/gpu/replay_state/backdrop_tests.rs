//! When the shared copy of a frame's samples is renewed, how much of it, and that nothing draws past it.

use super::super::replay_state_tests::{BLACK, MIB, Rig};
use super::boxes::DirtyBoxes;
use super::*;

const FRAME: [u32; 2] = [96, 64];

fn area([x0, y0, x1, y1]: [u32; 4]) -> FrameArea {
    FrameArea {
        min: [x0, y0],
        max: [x1, y1],
    }
}

/// Draws and texels of `work`.
fn charged(
    session: &mut GpuReplaySession<'_>,
    work: impl FnOnce(&mut GpuReplaySession<'_>),
) -> (u64, u64) {
    let now = |s: &GpuReplaySession<'_>| (s.work.draw_calls(), s.work.texel_ops());
    let before = now(session);
    work(session);
    let after = now(session);
    (after.0 - before.0, after.1 - before.1)
}

/// Numbers below a bound that repeat from run to run.
struct Random(u32);

impl Random {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % bound
    }

    fn area(&mut self) -> FrameArea {
        let min = FRAME.map(|side| self.below(side));
        let most = if self.below(4) == 0 { 96 } else { 14 };
        let max = [0, 1].map(|axis: usize| FRAME[axis].min(min[axis] + 1 + self.below(most)));
        FrameArea { min, max }
    }
}

#[test]
fn dirty_boxes_never_lose_a_pixel_and_never_return_more_than_was_asked() {
    let mut random = Random(0x2f6b_31d5);
    let texels = |area: FrameArea| {
        let ([x0, y0], [x1, y1]) = (area.min, area.max);
        (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (y * FRAME[0] + x) as usize))
    };
    for _ in 0..60 {
        let mut dirty = vec![false; (FRAME[0] * FRAME[1]) as usize];
        let mut boxes = DirtyBoxes::default();
        for _ in 0..150 {
            let asked = random.area();
            let found = boxes.within(asked);
            assert!(found.iter().all(|part| asked.contains(*part)));
            let sum: u64 = found.iter().map(|part| msaa_samples(part.size())).sum();
            assert!(sum <= msaa_samples(asked.size()));
            let mut covered = vec![false; dirty.len()];
            let found = found.into_iter().flat_map(texels);
            found.for_each(|at| covered[at] = true);
            let lost = texels(asked).find(|&at| dirty[at] && !covered[at]);
            assert_eq!(lost, None, "{asked:?}");
            let grows = random.below(3) > 0;
            texels(asked).for_each(|at| dirty[at] = grows);
            if grows {
                boxes.add(asked);
            } else {
                boxes.remove(asked);
            }
        }
    }
}

#[test]
fn gpu_backdrops_are_copied_once_per_draw_below_them() {
    let Some(mut rig) = Rig::new("gpu_backdrops_are_copied_once", MIB) else {
        return;
    };
    let mut session = rig.session();
    let blend = |s: &mut GpuReplaySession<'_>, at: FrameArea| {
        s.copy_backdrop_msaa(at).unwrap();
        s.frame_pass(at).unwrap();
    };
    let card = |n: u32| area([20 * n, 8, 20 * n + 16, 24]);
    let samples = msaa_samples([16, 16]);

    // On a cleared frame there is nothing to copy.
    session.push_target_frame(FRAME, [0, 0], BLACK).unwrap();
    let beside = charged(&mut session, |s| (0..4).for_each(|n| blend(s, card(n))));
    assert_eq!(beside, (0, 0));
    session.frame_pass(FrameArea::full(FRAME)).unwrap();
    // Beside each other: each reads what lies below it once.
    let beside = charged(&mut session, |s| (0..4).for_each(|n| blend(s, card(n))));
    assert_eq!(beside, (4, 4 * samples));
    // What was read and not drawn on is still there.
    let lower = area([0, 30, 90, 60]);
    let read = |s: &mut GpuReplaySession<'_>| drop(s.copy_backdrop_msaa(lower).unwrap());
    assert_eq!(charged(&mut session, read), (1, msaa_samples([90, 30])));
    assert_eq!(charged(&mut session, read), (0, 0));
    // Stacked: each reads the one before it.
    let stacked = charged(&mut session, |s| (0..4).for_each(|_| blend(s, card(0))));
    assert_eq!(stacked, (4, 4 * samples));
    // Clip marks leave the colour alone, and another draw makes only its own pixels stale.
    let marked = charged(&mut session, |s| {
        s.colorless_pass(lower).unwrap();
        read(s);
    });
    assert_eq!(marked, (0, 0));
    session.frame_pass(area([80, 50, 96, 64])).unwrap();
    assert_eq!(charged(&mut session, read), (1, msaa_samples([10, 10])));

    // Frames above have backdrops of their own.
    session.push_target_frame(FRAME, [0, 0], BLACK).unwrap();
    session.frame_pass(FrameArea::full(FRAME)).unwrap();
    assert_eq!(charged(&mut session, read), (1, msaa_samples([90, 30])));
    drop(session.pop_target_frame().unwrap());
    assert_eq!(charged(&mut session, read), (0, 0));
    session.flush_and_wait().unwrap();
    ensure_healthy(session.ctx).unwrap();
}

#[test]
fn gpu_the_view_that_effects_get_of_a_frame_cannot_be_drawn_to() {
    let Some(mut rig) = Rig::new("gpu_the_view_that_effects_get", MIB) else {
        return;
    };
    let mut session = rig.session();
    session.push_target_frame(FRAME, [0, 0], BLACK).unwrap();
    let samples = session.current_frame().unwrap().samples().clone();
    let device = &session.ctx.device;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(color_attachment(&samples, wgpu::LoadOp::Load))],
        ..Default::default()
    }));
    encoder.finish();
    let error = futures_executor::block_on(scope.pop());
    assert!(error.is_some(), "a pass past `frame_pass` went through");
    session.flush_and_wait().unwrap();
}

#[test]
fn gpu_only_untouched_transparent_pixels_are_blank() {
    let Some(mut rig) = Rig::new("gpu_only_untouched_transparent_pixels_are_blank", MIB) else {
        return;
    };
    let mut session = rig.session();
    let [left, right] = [area([0, 0, 40, 64]), area([50, 0, 96, 64])];
    let is_blank =
        |s: &mut GpuReplaySession<'_>, at| s.backdrop_unless_blank(at).unwrap().is_none();

    let colour = wgpu::Color::WHITE;
    session.push_target_frame(FRAME, [0, 0], colour).unwrap();
    assert!(!is_blank(&mut session, left), "it has a colour");

    let clear = wgpu::Color::TRANSPARENT;
    session.push_target_frame(FRAME, [0, 0], clear).unwrap();
    assert!(is_blank(&mut session, left));
    session.colorless_pass(left).unwrap();
    assert!(is_blank(&mut session, left));
    session.frame_pass(left).unwrap();
    assert!(is_blank(&mut session, right));
    assert!(!is_blank(&mut session, left));
    session.flush_and_wait().unwrap();
}
