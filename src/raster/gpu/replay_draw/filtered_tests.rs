//! Photos that are drawn straight on the canvas and filtered, one draw for each texel of an output pixel.

use std::io::Cursor;

use tiny_skia::{PathBuilder, Rect};

use super::cover_read_cost;
use super::encode::white_uniform;
use super::tests::Gpu;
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

/// `count` photos in rows of `columns`, and the size of their frame.
fn gallery(count: u32, columns: u32) -> (DisplayList, [u32; 2]) {
    let budget = RequestMemoryBudget::default();
    let mut b = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    let [width, height] = CARD;
    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, width, height).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();
    for index in 0..count {
        let photo = PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D {
                m02: (index % columns) as f32 * width,
                m12: (index / columns) as f32 * height,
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
    }
    let mut dl = b.finish();
    dl.is_bicubic = true;
    let size = [
        columns * width as u32,
        count.div_ceil(columns) * height as u32,
    ];
    (dl, size)
}

fn diagnostics_of(
    gpu: &mut Gpu,
    dl: &DisplayList,
    size: [u32; 2],
    scale: f32,
) -> Vec<CapabilityDiagnostic> {
    let budget = RequestMemoryBudget::default();
    let resources = GpuReplayResources {
        ctx: &gpu.ctx,
        pipes: &gpu.pipes,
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
    render_display_list_to_texture(resources, dl, target, &mut found).unwrap();
    found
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
fn nine_filtered_photos_of_three_thousand_rows_stay_at_2x() {
    let Some(mut gpu) = Gpu::open("nine_filtered_photos_of_three_thousand_rows") else {
        return;
    };
    let (dl, size) = gallery(9, 3);
    let found = diagnostics_of(&mut gpu, &dl, size, 1.0);
    let codes: Vec<_> = found.iter().map(|found| found.code.as_str()).collect();
    assert!(!codes.contains(&"GpuSupersampleFallback"), "{found:?}");
}
