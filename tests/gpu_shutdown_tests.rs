//! The process-wide GPU state is released and created again; alone in its binary, because every other GPU test uses that state.
#![forbid(unsafe_code)]
#![cfg(feature = "gpu")]

use std::time::{Duration, Instant};

use akort_design::assets::WorkspaceAssetStore;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{BlurLook, FigmaRounding, Transform2D};
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::display_list::DisplayListBuilder;
use akort_design::raster::gpu::device::GpuContext;
use akort_design::raster::gpu::replay::GpuReplayTarget;
use akort_design::raster::gpu::{render_display_list_blocking, shutdown_blocking};

const LIMIT: Duration = Duration::from_secs(60);
const SIZE: u32 = 8;

fn render() -> DesignResult<Vec<u8>> {
    let budget = RequestMemoryBudget::default();
    let bounds = [0.0, 0.0, SIZE as f32, SIZE as f32];
    let list = DisplayListBuilder::new(bounds, None, budget.clone())?.finish();
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: [SIZE; 2],
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let (assets, mut found) = (WorkspaceAssetStore::default(), Vec::new());
    render_display_list_blocking(&list, target, &assets, &budget, &mut found)
        .map(|(pixels, _)| pixels)
}

/// Threads of this process, the driver's included; `None` where the system does not list them.
fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task")
        .ok()
        .map(Iterator::count)
}

/// A joined thread can stay listed for a moment.
fn assert_threads(expected: Option<usize>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while thread_count() != expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(thread_count(), expected, "the driver left threads behind");
}

#[test]
fn a_shutdown_ends_the_drivers_threads_and_rendering_goes_on_after_it() {
    let before = thread_count();
    shutdown_blocking(LIMIT).unwrap();
    let first = match render() {
        Ok(first) => first,
        Err(DesignError::UnsupportedFeature(reason)) => {
            let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
            assert!(!required, "AKORT_REQUIRE_GPU=1 but {reason}");
            eprintln!("SKIP gpu_shutdown_tests: {reason}");
            return;
        }
        Err(error) => panic!("GPU render failed: {error}"),
    };
    for _ in 0..2 {
        shutdown_blocking(LIMIT).unwrap();
        assert_threads(before);
    }
    assert_eq!(render().unwrap(), first);

    let other = GpuContext::new_headless_blocking().unwrap();
    let error = shutdown_blocking(LIMIT).unwrap_err().to_string();
    assert!(error.contains("1 GPU context"), "{error}");
    drop(other);
    shutdown_blocking(LIMIT).unwrap();
    assert_threads(before);
}
