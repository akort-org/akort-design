//! `angle=` on the GPU: the same bytes as its transform and as the CPU, cached and `--direct`.

use akort_design::raster::RenderBackend::{Cpu, Gpu};
use akort_design::raster::gpu::device::GpuContext;

use crate::angled::*;
use crate::skip::notice;
use crate::{assert_same_bytes, require_gpu_or_skip};

fn ready(test: &str) -> bool {
    if !require_gpu_or_skip(test) {
        return false;
    }
    let info = GpuContext::new_headless_blocking()
        .expect("GPU")
        .adapter_info;
    notice(&format!("{test}: `{}` ({})", info.name, info.driver));
    true
}

#[test]
fn angle_180_on_the_gpu_matches_its_transform_and_the_cpu() {
    if !ready("angle_180_on_the_gpu_matches_its_transform_and_the_cpu") {
        return;
    }
    for paint in [fill, stroke] {
        for size in [SQUARE, WIDE] {
            let [angle, matrix] = LINEAR_180.map(|turn| board(size, &paint("linear", turn)));
            let cpu = shoot(&matrix, Cpu, true);
            for direct in [false, true] {
                let [angle, matrix] = [&angle, &matrix].map(|source| shoot(source, Gpu, direct));
                assert_eq!(angle.png_bytes, matrix.png_bytes, "direct={direct}");
                assert_same_bytes("angle 180", &angle.image, &cpu.image);
            }
        }
    }
}

#[test]
fn turned_gradients_on_the_gpu_are_oriented_and_match_the_cpu() {
    if !ready("turned_gradients_on_the_gpu_are_oriented_and_match_the_cpu") {
        return;
    }
    let along = [0.05, 0.3, 0.5, 0.7, 0.95];
    for size in [SQUARE, WIDE] {
        for degrees in [0, 90, 180, 270, 45, 135] {
            let source = board(size, &fill("linear", &format!("angle={degrees}deg")));
            let gpu = shoot(&source, Gpu, true);
            assert_same_bytes(&source, &gpu.image, &shoot(&source, Cpu, true).image);
            if degrees % 90 == 0 {
                assert_quarter(degrees, &gpu.image, &along);
            } else {
                assert_diagonal(degrees, &gpu.image);
            }
        }
        for kind in ["angular", "diamond"] {
            for paint in [fill, stroke] {
                let source = board(size, &paint(kind, "angle=33.3deg"));
                let gpu = shoot(&source, Gpu, true);
                assert_same_bytes(&source, &gpu.image, &shoot(&source, Cpu, true).image);
            }
        }
    }
}
