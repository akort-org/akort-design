mod blend;
pub mod curve;
pub mod gradient;
pub mod image_levels;
pub mod lattice;
pub mod noise;
pub mod paint_space;
pub mod pattern;
mod resolve;
mod sampler;
mod store;
pub mod tent;

pub use crate::ir::backend::FigmaRounding;
pub use blend::{blend, blend_layer};
pub use resolve::{
    PASS_BLEND_STEPS, PASS_COUNT, PASS_SUM_COUNT, PassBlendStep, SAMPLE_OFFSETS_SIXTEENTHS,
    SampleBox, blend_pass, blend_passes, pass_store, pass_store_table, unpremultiply,
    unpremultiply_pixels, unpremultiply_table,
};
pub use sampler::sampled;
pub use store::{
    dithered, dithered_rest, fade, fade_seeded, luminance, masked, over, store, tinted, under_light,
};

#[cfg(test)]
mod tests;
