//! Memory of aborted or unfinished replays stays charged until the GPU is done with it.

use super::GpuWorkTracker;
use super::pack::PosVertex;
use super::readback::{ensure_healthy, wait_for_submission};
use super::replay_state_tests::{BLACK, MIB, Rig, SIZE, paint};
use crate::error::DesignError;

const VERTICES: [PosVertex; 3] = [PosVertex { pos: [1.0, 2.0] }; 3];
const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#;

#[test]
fn gpu_aborted_replays_keep_their_upload_charges_until_the_queue_retires_them() {
    let Some(mut rig) = Rig::new("gpu_aborted_replays_keep_their_upload_charges", MIB) else {
        return;
    };
    let (budget, vram) = (rig.budget.clone(), rig.ctx.vram_budget().clone());
    let submissions = rig.ctx.submissions().clone();
    let charged = || (budget.current_bytes(), vram.current_bytes());
    let mut baseline = None;
    // The later rounds pile up aborts without waiting for any of them.
    for round in 0..40 {
        let (before, waits) = (submissions.submitted(), round < 20);
        let mut session = rig.session();
        session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
        if waits {
            let frame_only = charged();
            assert_eq!(frame_only.0, 0);
            assert_eq!(*baseline.get_or_insert(frame_only), frame_only);
        }
        session.upload_vertices(&VERTICES).unwrap();
        session.upload_paint_uniform(&paint(1.0)).unwrap();
        session.work = GpuWorkTracker::with_caps(0, 0);
        assert!(matches!(
            session.charge_post_pass(1, 1, 1),
            Err(DesignError::LimitExceeded { .. })
        ));
        let uploaded = charged();
        drop(session);
        assert_eq!(
            submissions.submitted(),
            before + 1,
            "writes must be flushed"
        );
        if waits {
            // Callbacks run only inside wgpu calls, so nothing retires between these reads.
            let retired = submissions.retired() == submissions.submitted();
            let expected = if retired { baseline.unwrap() } else { uploaded };
            assert_eq!(charged(), expected);
            wait_for_submission(&rig.ctx, None).unwrap();
            assert_eq!(charged(), baseline.unwrap(), "round {round}");
        }
    }
    wait_for_submission(&rig.ctx, None).unwrap();
    assert_eq!(charged(), baseline.unwrap());
    rig.pool.trim();
    assert_eq!(charged(), (0, 0));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_only_sessions_with_unsubmitted_writes_submit_on_drop() {
    let Some(mut rig) = Rig::new("gpu_only_sessions_with_unsubmitted_writes", MIB) else {
        return;
    };
    let submissions = rig.ctx.submissions().clone();
    drop(rig.session());
    assert_eq!(submissions.submitted(), 0);

    let mut session = rig.session();
    let held = session.upload_vertices(&VERTICES).unwrap();
    session.finish().unwrap();
    assert_eq!(submissions.submitted(), 1);
    drop(held);

    let mut session = rig.session();
    session.upload_vertices(&VERTICES).unwrap();
    session.flush().unwrap();
    drop(session);
    assert_eq!(submissions.submitted(), 2);
    wait_for_submission(&rig.ctx, None).unwrap();
    assert_eq!(submissions.retired(), 2);
    assert_eq!(rig.charged(), (0, 0));
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_uploads_rejected_by_an_unhealthy_context_are_still_flushed_and_released() {
    let Some(mut rig) = Rig::new("gpu_uploads_rejected_by_an_unhealthy_context", MIB) else {
        return;
    };
    let (budget, submissions) = (rig.budget.clone(), rig.ctx.submissions().clone());
    let mut session = rig.session();
    session.upload_vertices(&VERTICES).unwrap();
    drop(session.ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("invalid-usage"),
        size: 4,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::MAP_WRITE,
        mapped_at_creation: false,
    }));
    assert!(session.flush().is_err());
    assert_eq!(submissions.submitted(), 0);
    assert!(budget.current_bytes() > 0);
    drop(session);
    assert_eq!(submissions.submitted(), 1);
    assert!(wait_for_submission(&rig.ctx, None).is_err());
    assert_eq!(rig.charged(), (0, 0));
}

#[test]
fn gpu_an_image_upload_does_not_retire_textures_of_the_open_commands() {
    let Some(mut rig) = Rig::new("gpu_an_image_upload_does_not_retire", MIB) else {
        return;
    };
    let mut session = rig.session();
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    drop(session.pop_target_frame().unwrap());
    let image = session.images.svg_icon(
        session.ctx,
        session.budget,
        ICON,
        [8.0, 8.0],
        (8, 8),
        session.diagnostics,
    );
    drop(image.unwrap());
    wait_for_submission(session.ctx, None).unwrap();
    let submissions = session.ctx.submissions();
    assert_eq!((submissions.submitted(), submissions.retired()), (1, 1));
    session.pool.trim();
    assert_eq!(session.pool.idle_count(), 3);
    session.flush_and_wait().unwrap();
    session.pool.trim();
    assert_eq!(session.pool.idle_count(), 0);
    session.finish().unwrap();
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn gpu_textures_returned_after_the_last_submission_need_only_a_wait() {
    let Some(mut rig) = Rig::new("gpu_textures_returned_after_the_last_submission", MIB) else {
        return;
    };
    let mut session = rig.session();
    session.push_target_frame(SIZE, [0, 0], BLACK).unwrap();
    let frame = session.pop_target_frame().unwrap();
    session.finish().unwrap();
    drop(frame);
    assert_eq!(rig.pool.idle_count(), 3);
    wait_for_submission(&rig.ctx, None).unwrap();
    rig.pool.trim();
    assert_eq!((rig.pool.idle_count(), rig.charged()), (0, (0, 0)));
    ensure_healthy(&rig.ctx).unwrap();
}
