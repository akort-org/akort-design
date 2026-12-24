//! Ordered release of the process-wide GPU state, for programs that are about to exit.

use std::sync::PoisonError;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::thread;
use std::time::Duration;

use super::device::{instance_may_exist, release_instance};
use super::native::{RUNTIME, RuntimeSlot};
use super::readback::wait_for_submission;
use crate::error::{DesignError, DesignResult};

/// Waits for submitted work, then destroys the shared pipelines, pools, device and wgpu instance.
///
/// Meant for the end of `main`: some drivers crash when their exit handlers still find a live device.
/// Rendering again afterwards creates the state anew, and a second call has nothing left to do.
/// It fails while a [`GpuContext`](super::device::GpuContext) of the caller is still alive, and after `limit` it returns an error and leaves the teardown behind on its own thread.
pub fn shutdown_blocking(limit: Duration) -> DesignResult<()> {
    if !instance_may_exist() {
        return Ok(());
    }
    run_within(limit, || {
        let idle = RUNTIME.get().map_or(Ok(()), release_runtime);
        let released = release_instance();
        idle.and(released)
    })
}

/// Drops even a runtime whose wait failed, because only that frees a lost device.
fn release_runtime(slot: &RuntimeSlot) -> DesignResult<()> {
    let runtime = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    runtime.map_or(Ok(()), |runtime| wait_for_submission(&runtime.ctx, None))
}

/// Runs `teardown` on a thread of its own, since a hung driver never returns from it.
fn run_within(
    limit: Duration,
    teardown: impl FnOnce() -> DesignResult<()> + Send + 'static,
) -> DesignResult<()> {
    let (done, finished) = sync_channel(1);
    let worker = thread::Builder::new().spawn(move || {
        // The receiver is gone only after the limit, when nobody reads the result any more.
        let _ = done.send(teardown());
    })?;
    let result = match finished.recv_timeout(limit) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            let message = format!("the GPU was not released within {limit:?}");
            return Err(DesignError::Render(message));
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err(DesignError::Render("releasing the GPU panicked".to_owned()))
        }
    };
    // The thread has to be gone as well, or it could still be inside the driver at exit.
    let _ = worker.join();
    result
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::raster::gpu::native::{CachedGpuRuntime, prewarm_slot};
    use crate::raster::gpu::readback::gpu_or_skip;

    const LIMIT: Duration = Duration::from_secs(60);

    #[test]
    fn a_hung_teardown_ends_at_the_limit_and_a_panic_is_an_error() {
        let (release, hung) = sync_channel::<()>(1);
        let started = Instant::now();
        let error = run_within(Duration::from_millis(50), move || {
            let _ = hung.recv();
            Ok(())
        });
        assert!(started.elapsed() < Duration::from_secs(30));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("not released within 50ms"), "{error}");
        drop(release);

        let error = run_within(LIMIT, || panic!("in the driver")).unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error}");
        run_within(LIMIT, || Ok(())).unwrap();
    }

    #[test]
    fn a_lost_device_is_reported_and_released_all_the_same() {
        let slot = RuntimeSlot::default();
        if gpu_or_skip("a_lost_device_is_reported_and_released").is_none() {
            return;
        }
        prewarm_slot(&slot);
        let lose = |runtime: &CachedGpuRuntime| runtime.ctx.device.destroy();
        slot.lock().unwrap().as_ref().map(lose).unwrap();
        let error = release_runtime(&slot).unwrap_err().to_string();
        assert!(error.contains("device lost"), "{error}");
        assert!(slot.lock().unwrap().is_none());
        release_runtime(&slot).unwrap();
    }
}
