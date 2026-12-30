//! Faded and shadow tokens on the GPU: the hand-worked pixels, cached and `--direct`, against the CPU.

use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::{Cpu, Gpu};

use crate::token_alpha_fixtures::*;
use crate::{assert_same_bytes, require_gpu_or_skip};

fn check(test: &str, source: String, assert: impl Fn(&str, &akort_design::ir::RgbaImage, usize)) {
    if !require_gpu_or_skip(test) {
        return;
    }
    let dir = workspace(&[("s.akd", &source)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    for (index, mode) in MODES.iter().enumerate() {
        let shoot = |backend, direct| {
            let req = request(mode, backend);
            render(&engine, "s.akd", Some("root"), &req, direct)
                .output
                .image
        };
        let cpu = shoot(Cpu, false);
        for direct in [false, true] {
            let gpu = shoot(Gpu, direct);
            let label = format!("{mode} gpu direct={direct}");
            assert(&label, &gpu, index);
            assert_same_bytes(&label, &gpu, &cpu);
        }
    }
}

#[test]
fn faded_and_shadow_tokens_have_exact_pixels_on_the_gpu() {
    check(
        "faded_and_shadow_tokens_have_exact_pixels_on_the_gpu",
        paints(),
        assert_paints,
    );
}

#[test]
fn faded_gradients_on_the_gpu_match_the_cpu() {
    check(
        "faded_gradients_on_the_gpu_match_the_cpu",
        gradients(),
        assert_linear,
    );
}
