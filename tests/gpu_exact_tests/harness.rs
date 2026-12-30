use std::io::Cursor;
use std::sync::OnceLock;

use akort_design::error::DesignError;
use akort_design::ir::{
    BlendMode, BlurLook, CapabilityDiagnostic, ColorRgba, FigmaRounding, Transform2D,
};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, PathId, ResolvedPaint,
};
use akort_design::raster::exact::image_levels::Premultiply;
use akort_design::raster::exact::{
    PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, blend_passes, pass_store, unpremultiply,
};
use akort_design::raster::gpu::ForcedSlices;
use akort_design::raster::gpu::device::{GpuContext, TexturePool};
use akort_design::raster::gpu::images::GpuImageCache;
use akort_design::raster::gpu::pipelines::GpuPipelines;
use akort_design::raster::gpu::readback::readback_texture_rgba_blocking;
use akort_design::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
    render_display_list_to_texture,
};
use akort_design::traits::AssetLookup;
use tiny_skia::{PathBuilder, Rect};

use super::adapter;

pub const MODES: [FigmaRounding; 2] = [FigmaRounding::Export, FigmaRounding::Plugin];

/// The asset hash of an opaque image of 61 x 43 texels.
pub const PHOTO: &str = "photo";

/// Side of every [`Sprite`] in texels.
pub const SPRITE_SIDE: u32 = 8;

/// Small images by the alpha of their texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sprite {
    Opaque,
    /// Alpha 0 and 255 next to each other.
    Binary,
    Partial,
}

impl Sprite {
    pub const ALL: [Self; 3] = [Self::Opaque, Self::Binary, Self::Partial];

    /// Its asset hash.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opaque => "opaque",
            Self::Binary => "binary",
            Self::Partial => "partial",
        }
    }

    fn straight(self, [x, y]: [u32; 2]) -> [u8; 4] {
        let alpha = match self {
            Self::Opaque => 255,
            Self::Binary => ((x * 5 + y * 3) % 4 / 2 * 255) as u8,
            Self::Partial => ((y * SPRITE_SIDE + x) * 4 + 1) as u8,
        };
        [(x * 36) as u8, (y * 33) as u8, 90, alpha]
    }

    /// The bytes of a texel as they are uploaded for the Export button.
    pub fn premultiplied(self, at: [u32; 2]) -> [u8; 4] {
        let [r, g, b, a] = self.straight(at);
        Premultiply::Stored(FigmaRounding::Export).texel([r, g, b, a])
    }
}

/// Images with every alpha, whose neighbouring texels differ in every channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    /// Without a reduced level.
    Small,
    /// With three of them.
    Large,
}

impl Picture {
    pub const ALL: [Self; 2] = [Self::Small, Self::Large];

    /// Its asset hash.
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Large => "large",
        }
    }

    pub fn size(self) -> [u32; 2] {
        match self {
            Self::Small => [160, 90],
            Self::Large => [2501, 2303],
        }
    }

    pub fn straight(self, [x, y]: [u32; 2]) -> [u8; 4] {
        let channel = |a: u32, b: u32| ((x * a + y * b + x * y / 7) % 256) as u8;
        // A third is opaque and some is clear, with a colour that must never show.
        let alpha = match (x / 5 + y / 3) % 6 {
            0 | 1 => 255,
            2 => 0,
            _ => channel(53, 97),
        };
        [channel(83, 131), channel(151, 59), channel(37, 197), alpha]
    }
}

fn png(width: u32, height: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(texel(x, y)))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

struct Assets {
    photo: Vec<u8>,
    sprites: [Vec<u8>; 3],
    /// Made when first asked for, because one of them is large.
    pictures: [OnceLock<Vec<u8>>; 2],
}

impl Assets {
    /// Neighbouring texels differ in every channel.
    fn new() -> Self {
        let photo = png(61, 43, |x, y| {
            let channel = |a: u32, b: u32| ((x * a + y * b) % 256) as u8;
            [channel(83, 131), channel(151, 59), channel(37, 197), 255]
        });
        let sprites =
            Sprite::ALL.map(|sprite| png(SPRITE_SIDE, SPRITE_SIDE, |x, y| sprite.straight([x, y])));
        Self {
            photo,
            sprites,
            pictures: Default::default(),
        }
    }
}

impl AssetLookup for Assets {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        if hash == PHOTO {
            return Some(&self.photo);
        }
        let mut pictures = Picture::ALL.into_iter().zip(&self.pictures);
        if let Some((picture, png_bytes)) = pictures.find(|(picture, _)| picture.name() == hash) {
            let [width, height] = picture.size();
            return Some(
                png_bytes.get_or_init(|| png(width, height, |x, y| picture.straight([x, y]))),
            );
        }
        let mut sprites = Sprite::ALL.iter().zip(&self.sprites);
        let (_, png) = sprites.find(|(sprite, _)| sprite.name() == hash)?;
        Some(png)
    }
}

/// Texels per output pixel along one axis of the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Canvas {
    /// Every export that fits.
    Double,
    /// What replaces it where it is too large.
    Single,
}

#[derive(Debug, Clone, Copy)]
pub struct View {
    pub size: [u32; 2],
    pub canvas: Canvas,
    pub background: Option<ColorRgba>,
    pub rounding: FigmaRounding,
}

impl View {
    fn target(self) -> GpuReplayTarget {
        GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: match self.canvas {
                Canvas::Double => 1.0,
                Canvas::Single => 3.0,
            },
            target_size: self.size,
            background: self.background,
            rounding: self.rounding,
            look: BlurLook::DEFAULT,
        }
    }
}

/// The renderer on the chosen adapter.
pub struct Gpu {
    images: GpuImageCache,
    pool: TexturePool,
    pipes: GpuPipelines,
    budget: RequestMemoryBudget,
    assets: Assets,
    ctx: GpuContext,
}

impl Gpu {
    /// `None` after a visible notice without an adapter; panics when the chosen one is missing or fails to start.
    pub fn open(test: &str) -> Option<Self> {
        let ctx = match GpuContext::new_headless_blocking() {
            Ok(ctx) => Some(ctx),
            Err(DesignError::UnsupportedFeature(_)) => None,
            Err(error) => panic!("{test}: GPU adapter found but initialization failed: {error}"),
        };
        if !adapter::check(test, ctx.as_ref().map(|ctx| &ctx.adapter_info)) {
            return None;
        }
        let ctx = ctx?;
        Some(Self {
            images: GpuImageCache::new(&ctx),
            pool: TexturePool::new(&ctx),
            pipes: GpuPipelines::new(&ctx.device),
            budget: RequestMemoryBudget::default(),
            assets: Assets::new(),
            ctx,
        })
    }

    pub fn is_software(&self) -> bool {
        self.ctx.is_software_adapter()
    }

    /// Submissions to the queue so far.
    pub fn submitted(&self) -> u64 {
        self.ctx.submissions().submitted()
    }

    /// Cuts every 2x frame from now on.
    pub fn force_slices(&mut self, slices: ForcedSlices) {
        self.ctx.forced_slices = Some(slices);
    }

    /// Whether every read of a backdrop copies it anew, needed or not.
    pub fn always_copy_backdrops(&mut self, always: bool) {
        self.ctx.always_copy_backdrops = always;
    }

    fn resources(&mut self) -> GpuReplayResources<'_> {
        GpuReplayResources {
            ctx: &self.ctx,
            pipes: &mut self.pipes,
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &self.assets,
            budget: &self.budget,
        }
    }

    /// Premultiplied output pixels; any diagnostic is a failure.
    pub fn premultiplied(&mut self, dl: &DisplayList, view: View) -> Vec<[u8; 4]> {
        let (pixels, found) = self.premultiplied_with_diagnostics(dl, view);
        assert!(found.is_empty(), "{found:?}");
        pixels
    }

    pub fn premultiplied_with_diagnostics(
        &mut self,
        dl: &DisplayList,
        view: View,
    ) -> (Vec<[u8; 4]>, Vec<CapabilityDiagnostic>) {
        let mut found: Vec<CapabilityDiagnostic> = Vec::new();
        self.ctx.single_texel = view.canvas == Canvas::Single;
        let output =
            render_display_list_to_texture(self.resources(), dl, view.target(), &mut found)
                .unwrap();
        // Idle textures of the frames before stay charged and could leave no room for the staging buffer.
        self.pool.trim();
        let ([width, height], vram) = (view.size, self.ctx.vram_budget());
        let (ctx, texture) = (&self.ctx, output.texture());
        let (pixels, _reservation) =
            readback_texture_rgba_blocking(ctx, vram, &self.budget, texture, width, height, None)
                .unwrap();
        (pixels.as_chunks::<4>().0.to_vec(), found)
    }

    /// Pixels as written to the PNG; any diagnostic is a failure.
    pub fn straight(&mut self, dl: &DisplayList, view: View) -> Vec<[u8; 4]> {
        let mut found: Vec<CapabilityDiagnostic> = Vec::new();
        self.ctx.single_texel = view.canvas == Canvas::Single;
        let (pixels, _reservation) =
            render_display_list_to_rgba_blocking(self.resources(), dl, view.target(), &mut found)
                .unwrap();
        assert!(found.is_empty(), "{found:?}");
        pixels.as_chunks::<4>().0.to_vec()
    }
}

pub fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    build(&mut builder);
    builder.finish()
}

/// Premultiplied output of four passes with one sample per texel.
///
/// `paint` gets the position of a sample in 1/32 output pixels and returns its stored bytes.
pub fn four_passes(view: View, paint: impl Fn([u32; 2]) -> [u8; 4]) -> Vec<[u8; 4]> {
    let [width, height] = view.size;
    let (texels, unit) = match view.canvas {
        Canvas::Double => (2, 1),
        Canvas::Single => (1, 2),
    };
    let pixel = |[px, py]: [u32; 2]| {
        let passes: [[u8; 4]; PASS_COUNT] = SAMPLE_OFFSETS_SIXTEENTHS.map(|[dx, dy]| {
            let texel = |x: u32, y: u32| {
                // The one texel of a pixel at scale 1 stands in for all four.
                let at = [px * texels + x % texels, py * texels + y % texels];
                paint([
                    (at[0] * 16 + u32::from(dx)) * unit,
                    (at[1] * 16 + u32::from(dy)) * unit,
                ])
            };
            let quad = [texel(0, 0), texel(1, 0), texel(0, 1), texel(1, 1)];
            std::array::from_fn(|c| pass_store(quad.map(|bytes| bytes[c]), view.rounding))
        });
        std::array::from_fn(|c| blend_passes(passes.map(|bytes| bytes[c])))
    };
    (0..height)
        .flat_map(|y| (0..width).map(move |x| [x, y]))
        .map(pixel)
        .collect()
}

pub fn unit(bytes: [u8; 4]) -> ColorRgba {
    let [r, g, b, a] = bytes.map(|byte| f32::from(byte) / 255.0);
    ColorRgba::new(r, g, b, a)
}

/// Adds the rectangle from `[left, top]` to `[right, bottom]`.
pub fn rect_path(b: &mut DisplayListBuilder, [left, top, right, bottom]: [f32; 4]) -> PathId {
    let rect = Rect::from_ltrb(left, top, right, bottom).unwrap();
    b.push_tiny_skia_path(&PathBuilder::from_rect(rect))
        .unwrap()
}

/// Fills `path` with a straight 8-bit colour.
pub fn fill(path: PathId, ink: [u8; 4]) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint: ResolvedPaint::Solid(unit(ink)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

/// [`assert_exact`] for PNG pixels; `expected` is premultiplied.
pub fn assert_exact_straight(what: &str, view: View, actual: &[[u8; 4]], expected: &[[u8; 4]]) {
    let expected: Vec<_> = expected
        .iter()
        .map(|&pixel| unpremultiply(pixel, view.rounding))
        .collect();
    assert_exact(&format!("{what}, straight"), view, actual, &expected);
}

pub fn assert_exact(what: &str, view: View, actual: &[[u8; 4]], expected: &[[u8; 4]]) {
    assert_eq!(actual.len(), expected.len(), "{what}");
    let wrong: Vec<_> = (0..)
        .zip(actual.iter().zip(expected))
        .filter(|(_, (actual, expected))| actual != expected)
        .map(|(index, pair): (u32, _)| ([index % view.size[0], index / view.size[0]], pair))
        .collect();
    let first = wrong.first();
    assert!(
        wrong.is_empty(),
        "{what}: {} of {} pixels differ, (gpu, reference) at {first:?}",
        wrong.len(),
        expected.len()
    );
}
