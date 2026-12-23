//! Embedded WGSL shader sources for the wgpu 31.0.1 renderer.

pub const STENCIL_WGSL: &str = include_str!("stencil.wgsl");
pub const PAINT_WGSL: &str = include_str!("paint.wgsl");
pub const BLEND_WGSL: &str = include_str!("blend.wgsl");
pub const BLUR_WGSL: &str = include_str!("blur.wgsl");
pub const MORPH_WGSL: &str = include_str!("morph.wgsl");
pub const COMPOSITE_WGSL: &str = include_str!("composite.wgsl");
pub const RESOLVE_WGSL: &str = include_str!("resolve.wgsl");

#[cfg(test)]
mod source_tests {
    use super::{BLEND_WGSL, PAINT_WGSL, STENCIL_WGSL};

    fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
        let (_, tail) = source.split_once(start).expect(start);
        tail.split_once(end).expect(end).0
    }

    #[test]
    fn shared_wgsl_sections_are_byte_identical() {
        let paint = |source| {
            section(
                source,
                "// ---- Shared paint",
                "// ---- End of shared paint",
            )
        };
        assert!(paint(PAINT_WGSL).contains("fn eval_paint"));
        assert_eq!(paint(PAINT_WGSL), paint(BLEND_WGSL));

        let to_clip = |source| section(source, "fn target_to_clip", "\n}\n");
        let uniform = |source| section(source, "struct PaintUniform {", "\n}\n");
        for source in [STENCIL_WGSL, BLEND_WGSL] {
            assert_eq!(to_clip(source), to_clip(PAINT_WGSL));
            assert_eq!(uniform(source), uniform(PAINT_WGSL));
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod gpu_tests;
