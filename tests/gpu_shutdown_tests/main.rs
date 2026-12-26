//! The process-wide GPU state is released and created again; alone in its binary, because every other GPU test uses that state.
#![forbid(unsafe_code)]

#[cfg(feature = "gpu")]
mod shutdown;
#[path = "../support/skip.rs"]
mod skip;

#[cfg(not(feature = "gpu"))]
#[test]
fn gpu_shutdown_needs_the_gpu_feature() {
    skip::without_gpu(
        "gpu_shutdown_tests",
        "built without the `gpu` crate feature",
    );
}
