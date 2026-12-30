//! A boolean in a resized instance on the GPU, against one authored at that size.

use akort_design::raster::RenderBackend::Gpu;

use crate::boolean_cases::{cases, shoot, workspace};
use crate::{assert_same_bytes, require_gpu_or_skip};

#[test]
fn scaled_booleans_on_the_gpu_match_authored_ones() {
    if !require_gpu_or_skip("scaled_booleans_on_the_gpu_match_authored_ones") {
        return;
    }
    for case in cases() {
        let (_authored, authored) = workspace(&case.authored);
        let (_scaled, scaled) = workspace(&case.scaled);
        let want = shoot(&authored, Gpu, false).output.image;
        for direct in [false, true] {
            let got = shoot(&scaled, Gpu, direct);
            assert_eq!(got.backend_used().to_string().to_lowercase(), "gpu");
            let label = format!("{} direct={direct}", case.name);
            assert_same_bytes(&label, &got.output.image, &want);
        }
    }
}
