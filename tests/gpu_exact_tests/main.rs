#![forbid(unsafe_code)]
//! The GPU against a literal four-pass reference, byte for byte; choose the adapter with `VK_ICD_FILENAMES`.

#[cfg(feature = "gpu")]
mod adapter;
#[cfg(feature = "gpu")]
mod backdrops;
#[cfg(feature = "gpu")]
mod blends;
#[cfg(feature = "gpu")]
mod blur_backdrop;
#[cfg(feature = "gpu")]
mod constants;
#[cfg(feature = "gpu")]
mod curve_reference;
#[cfg(feature = "gpu")]
mod curves;
#[cfg(feature = "gpu")]
mod effect_sources;
#[cfg(feature = "gpu")]
mod glyph_runs;
#[cfg(feature = "gpu")]
mod gradients;
#[cfg(feature = "gpu")]
mod harness;
#[cfg(feature = "gpu")]
mod image_texels;
#[cfg(feature = "gpu")]
mod isolation;
#[cfg(feature = "gpu")]
mod layers;
#[cfg(feature = "gpu")]
mod opaque_edges;
#[cfg(feature = "gpu")]
mod raster_shadows;
#[cfg(feature = "gpu")]
mod sliced_glass;
#[cfg(feature = "gpu")]
mod slices;
#[cfg(feature = "gpu")]
mod tent_reference;
#[cfg(feature = "gpu")]
mod tent_shadows;
#[cfg(feature = "gpu")]
mod translucent;
#[cfg(feature = "gpu")]
mod untouched_edges;

#[cfg(not(feature = "gpu"))]
#[test]
fn gpu_exact_needs_the_gpu_feature() {
    let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
    assert!(!required, "AKORT_REQUIRE_GPU=1 but built without `gpu`");
}
