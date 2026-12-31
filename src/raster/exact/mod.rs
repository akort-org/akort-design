mod blend;
pub mod curve;
pub mod glass;
pub mod gradient;
pub mod image_levels;
pub mod lattice;
pub mod noise;
pub mod noise_field;
pub mod paint_space;
pub mod pattern;
pub mod progressive_blur;
mod resolve;
mod row_chunks;
mod sampler;
mod store;
pub mod tent;

pub use crate::ir::backend::FigmaRounding;
pub use blend::{blend, blend_atop, blend_layer};
pub use resolve::{
    PASS_BLEND_STEPS, PASS_COUNT, PASS_SUM_COUNT, PassBlendStep, SAMPLE_OFFSETS_SIXTEENTHS,
    SampleBox, blend_pass, blend_passes, pass_store, pass_store_table, unpremultiply,
    unpremultiply_pixels, unpremultiply_table,
};
pub use sampler::sampled;
pub use store::{
    dithered, fade_seeded, is_shaded, luminance, masked, over, over_row, store, store_dithered,
    tinted, under_light,
};

#[cfg(test)]
mod tests;
