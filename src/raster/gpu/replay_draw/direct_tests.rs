//! Which paints may leave blending to the fixed-function unit.

use super::tests::{Gpu, MIB};
use super::*;
use crate::raster::exact::store;
use crate::raster::gpu::pack::{
    PAINT_FLAG_MINIFIED, PAINT_KIND_ANGULAR, PAINT_KIND_DIAMOND, PAINT_KIND_LINEAR,
    PAINT_KIND_RADIAL, PAINT_KIND_SOLID,
};

fn ready(paint_kind: u32, alpha: f32, opacity: f32) -> ReadyPaint {
    ReadyPaint {
        uniform: PaintUniform {
            color: [1.0, 1.0, 1.0, alpha],
            opacity,
            paint_kind,
            ..white_uniform([1; 2])
        },
        canvas_ts: Transform2D::identity().into(),
        gradient: None,
        image: None,
        fit_area: None,
    }
}

#[test]
fn solids_are_direct_at_stored_alpha_0_and_255() {
    let is_direct = |alpha, opacity| ready(PAINT_KIND_SOLID, alpha, opacity).is_direct();
    // `store` reaches 255 at 4088 of 4096, and leaves 0 at 9.
    let (opaque, visible) = (4088.0_f32 / 4096.0, 9.0_f32 / 4096.0);
    assert_eq!([opaque, visible].map(store), [255, 1]);
    for (alpha, opacity, expected) in [
        (1.0, 1.0, true),
        (opaque, 1.0, true),
        (1.0, opaque, true),
        (opaque.next_down(), 1.0, false),
        (1.0, opaque.next_down(), false),
        (opaque, opaque, false),
        (0.5, 1.0, false),
        (visible, 1.0, false),
        (visible.next_down(), 1.0, true),
        (0.0, 1.0, true),
    ] {
        assert_eq!(is_direct(alpha, opacity), expected, "{alpha} * {opacity}");
    }
}

#[test]
fn gradients_always_read_the_backdrop() {
    for kind in [
        PAINT_KIND_LINEAR,
        PAINT_KIND_RADIAL,
        PAINT_KIND_ANGULAR,
        PAINT_KIND_DIAMOND,
    ] {
        assert!(!ready(kind, 1.0, 1.0).is_direct(), "{kind}");
    }
}

#[test]
fn images_are_direct_when_no_fragment_can_be_translucent() {
    let Some(mut gpu) = Gpu::open("images_are_direct_when_no_fragment_can_be_translucent") else {
        return;
    };
    let budget = RequestMemoryBudget::new(MIB);
    for (alphas, [nearest, averaged]) in [
        ([255, 255], [true, true]),
        ([255, 0], [true, false]),
        ([255, 254], [false, false]),
    ] {
        let texels = alphas.iter().flat_map(|&alpha| [0, 0, 0, alpha]);
        let source = InlineImage::new(2, 1, texels.collect()).unwrap();
        let image = gpu.images.inline_image(&gpu.ctx, &budget, &source).unwrap();
        let is_direct = |flags, opacity| {
            let mut paint = ready(PAINT_KIND_IMAGE, 1.0, opacity);
            paint.uniform.flags = flags;
            paint.image = Some(Arc::clone(&image));
            paint.is_direct()
        };
        assert_eq!(is_direct(PAINT_FLAG_NEAREST, 1.0), nearest, "{alphas:?}");
        // Four texels, or a bilinear footprint.
        for flags in [PAINT_FLAG_MINIFIED, 0] {
            assert_eq!(is_direct(flags, 1.0), averaged, "{alphas:?}");
        }
        assert!(!is_direct(PAINT_FLAG_NEAREST, 0.999), "{alphas:?}");
    }
}
