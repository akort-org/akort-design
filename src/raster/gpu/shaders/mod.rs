//! Embedded WGSL shader sources for the wgpu 31.0.1 renderer.

pub const STENCIL_WGSL: &str = include_str!("stencil.wgsl");
pub const PAINT_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("adjust.wgsl"),
    include_str!("paint_eval.wgsl"),
    include_str!("paint.wgsl"),
);
pub const BLEND_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("blend_modes.wgsl"),
    include_str!("adjust.wgsl"),
    include_str!("paint_eval.wgsl"),
    include_str!("blend.wgsl"),
);
pub const MORPH_WGSL: &str = include_str!("morph.wgsl");
pub const COMPOSITE_WGSL: &str =
    concat!(include_str!("exact.wgsl"), include_str!("composite.wgsl"));
pub const RESOLVE_WGSL: &str = include_str!("resolve.wgsl");
pub const CANVAS_WGSL: &str = concat!(include_str!("exact.wgsl"), include_str!("canvas.wgsl"));
pub const BOOLEAN_WGSL: &str = include_str!("boolean.wgsl");
pub const LAYER_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("blend_modes.wgsl"),
    include_str!("layer.wgsl")
);
pub const LATTICE_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("blend_modes.wgsl"),
    include_str!("lattice.wgsl")
);
pub const PICTURE_WGSL: &str = concat!(include_str!("exact.wgsl"), include_str!("picture.wgsl"));
pub const GLASS_WGSL: &str = concat!(include_str!("exact.wgsl"), include_str!("glass.wgsl"));
pub const TURNED_GLASS_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("turned_glass.wgsl")
);
pub const REFRACT_WGSL: &str = concat!(include_str!("exact.wgsl"), include_str!("refract.wgsl"));
pub const PROGRESSIVE_BLUR_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("progressive_blur.wgsl")
);
pub const TENT_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("blend_modes.wgsl"),
    include_str!("tent.wgsl")
);
pub const NOISE_FIELD_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("blend_modes.wgsl"),
    include_str!("noise_core.wgsl"),
    include_str!("noise_field.wgsl")
);
pub const TEXTURE_FIELD_WGSL: &str = concat!(
    include_str!("exact.wgsl"),
    include_str!("noise_core.wgsl"),
    include_str!("texture_field.wgsl")
);

#[cfg(all(test, not(target_arch = "wasm32")))]
const MODULES: [(&str, &str); 18] = [
    ("stencil.wgsl", STENCIL_WGSL),
    ("paint.wgsl", PAINT_WGSL),
    ("blend.wgsl", BLEND_WGSL),
    ("morph.wgsl", MORPH_WGSL),
    ("composite.wgsl", COMPOSITE_WGSL),
    ("resolve.wgsl", RESOLVE_WGSL),
    ("tent.wgsl", TENT_WGSL),
    ("canvas.wgsl", CANVAS_WGSL),
    ("layer.wgsl", LAYER_WGSL),
    ("boolean.wgsl", BOOLEAN_WGSL),
    ("lattice.wgsl", LATTICE_WGSL),
    ("glass.wgsl", GLASS_WGSL),
    ("turned_glass.wgsl", TURNED_GLASS_WGSL),
    ("refract.wgsl", REFRACT_WGSL),
    ("picture.wgsl", PICTURE_WGSL),
    ("progressive_blur.wgsl", PROGRESSIVE_BLUR_WGSL),
    ("noise_field.wgsl", NOISE_FIELD_WGSL),
    ("texture_field.wgsl", TEXTURE_FIELD_WGSL),
];

#[cfg(test)]
mod source_tests {
    use super::{PAINT_WGSL, STENCIL_WGSL};

    fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
        let (_, tail) = source.split_once(start).expect(start);
        tail.split_once(end).expect(end).0
    }

    #[test]
    fn stencil_and_paint_place_vertices_with_the_same_code() {
        for start in ["fn target_to_clip", "struct PaintUniform {"] {
            let [stencil, paint] =
                [STENCIL_WGSL, PAINT_WGSL].map(|source| section(source, start, "\n}\n"));
            assert_eq!(stencil, paint);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod gpu_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod portability_tests;
