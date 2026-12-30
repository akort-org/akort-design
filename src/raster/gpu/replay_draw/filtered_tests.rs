//! Photos that are drawn straight on the canvas and filtered, one draw for each texel of an output pixel.

use std::io::Cursor;

use tiny_skia::{PathBuilder, Rect};

use super::cover_read_cost;
use super::encode::white_uniform;
use super::tests::Gpu;
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlendMode, BlurLook, CapabilityDiagnostic, FigmaRounding, ImageScaleMode, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
};
use crate::raster::exact::image_levels::CubicKernel;
use crate::raster::gpu::pack::{PAINT_FLAG_CUBIC, PAINT_FLAG_TEXELS, PAINT_KIND_IMAGE};
use crate::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_texture,
};
use crate::traits::AssetLookup;

/// Texels of the photo; the rows alone decide how many of them the filter reads.
const PHOTO: [u32; 2] = [4000, 3000];
/// Output pixels of one photo.
const CARD: [f32; 2] = [400.0, 300.0];

struct Photo(Vec<u8>);

impl Photo {
    fn new() -> Self {
        let mut out = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(PHOTO[0], PHOTO[1], image::Rgb([90, 140, 200]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        Self(out.into_inner())
    }
}

impl AssetLookup for Photo {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        (hash == "photo").then_some(self.0.as_slice())
    }
}

/// Photos with their corners at `places`, on a frame that ends with the last of them.
fn photos(places: impl IntoIterator<Item = [f32; 2]>) -> (DisplayList, [u32; 2]) {
    let budget = RequestMemoryBudget::default();
    let mut b = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    let [width, height] = CARD;
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, width, height).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    let mut size = [0; 2];
    for [x, y] in places {
        let photo = PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: x,
                m12: y,
                ..Transform2D::identity()
            },
            node_size: CARD,
            paint: ResolvedPaint::Image {
                asset_hash: "photo".to_owned(),
                node_id: "photo".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                turns: Default::default(),
                filters: None,
                is_video_poster: false,
                is_direct: true,
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        b.push_cmd(photo).unwrap();
        size = [
            size[0].max((x + width) as u32),
            size[1].max((y + height) as u32),
        ];
    }
    let mut dl = b.finish();
    dl.is_bicubic = true;
    (dl, size)
}

/// `count` photos beside and below each other.
fn gallery(count: u32, columns: u32) -> (DisplayList, [u32; 2]) {
    let place = |index| [(index % columns) as f32, (index / columns) as f32];
    photos((0..count).map(|index| [0, 1].map(|axis: usize| place(index)[axis] * CARD[axis])))
}

fn render(
    gpu: &mut Gpu,
    (dl, size): &(DisplayList, [u32; 2]),
    scale: f32,
) -> DesignResult<Vec<CapabilityDiagnostic>> {
    let budget = RequestMemoryBudget::default();
    let resources = GpuReplayResources {
        ctx: &gpu.ctx,
        pipes: &mut gpu.pipes,
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &Photo::new(),
        budget: &budget,
    };
    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: scale,
            m11: scale,
            ..Transform2D::identity()
        },
        eff_scale: scale,
        target_size: size.map(|side| (side as f32 * scale) as u32),
        background: None,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
    };
    let mut found = Vec::new();
    render_display_list_to_texture(resources, dl, target, &mut found)?;
    Ok(found)
}

#[test]
fn the_draws_of_a_filtered_photo_are_charged_what_they_read_together() {
    let kernel = CubicKernel::new(2, 3000, 600.0).unwrap();
    let mut uniform = white_uniform([64, 48]);
    uniform.paint_kind = PAINT_KIND_IMAGE;
    uniform.flags = PAINT_FLAG_TEXELS | PAINT_FLAG_CUBIC;
    uniform.cubic = Some(kernel);
    let reads = |cubic_texel: i32| {
        let mut uniform = uniform;
        uniform.cubic_texel = cubic_texel;
        cover_read_cost(&uniform, [64, 48], false, false).texels
    };
    // 22 x 22 texels for each of the four samples of a canvas texel.
    assert_eq!(reads(0), 64 * 48 * 4 * 484);
    assert_eq!((1..=4).map(reads).sum::<u64>(), reads(0));
}

#[test]
fn galleries_of_filtered_photos_stay_at_2x() {
    let Some(mut gpu) = Gpu::open("galleries_of_filtered_photos_stay_at_2x") else {
        return;
    };
    // The last one has too few rows of tiles for its slices.
    for (count, columns, scale) in [(9, 3, 1.0), (40, 5, 1.0), (40, 5, 2.0), (30, 15, 1.0)] {
        let found = render(&mut gpu, &gallery(count, columns), scale).unwrap();
        let codes: Vec<_> = found.iter().map(|found| found.code.as_str()).collect();
        assert_eq!(codes, ["GpuSliceRetry"], "{count} at {scale}: {found:?}");
    }
}

#[test]
fn photos_too_many_for_any_slice_fall_to_1x_and_then_fail() {
    let Some(mut gpu) = Gpu::open("photos_too_many_for_any_slice") else {
        return;
    };
    // They share all of their tiles, which no cut divides.
    let stack = |count: u32| photos((0..count).map(|_| [0.0; 2]));
    let found = render(&mut gpu, &stack(20), 1.0).unwrap();
    let codes: Vec<_> = found.iter().map(|found| found.code.as_str()).collect();
    assert_eq!(codes, ["GpuSupersampleFallback"], "{found:?}");
    assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
    let failed = render(&mut gpu, &stack(40), 1.0);
    let Err(DesignError::LimitExceeded { limit, .. }) = failed else {
        panic!("forty photos did not hit a limit: {failed:?}");
    };
    assert_eq!(limit, "MAX_GPU_TEXEL_OPS");
}
