//! The dither tile of `exact::noise` as a texture; `noise_at` in exact.wgsl is the only reader.

use crate::error::{DesignError, DesignResult};
use crate::raster::exact::noise::{NOISE_TILE_SIZE, NoiseTile};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const TEXEL_BYTES: usize = 8;

/// One per device. Shaders wrap at the size of the texture, so any power of two works.
#[derive(Debug)]
pub struct NoiseTexture {
    view: wgpu::TextureView,
    /// One texel that changes nothing.
    flat: wgpu::TextureView,
}

impl NoiseTexture {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> DesignResult<Self> {
        let upload = |dithers: bool, side: usize| {
            let tile = NoiseTile::of(dithers);
            let tile = tile.map_err(|error| DesignError::Render(error.to_string()))?;
            Ok::<_, DesignError>(upload_tile(device, queue, tile, side))
        };
        Ok(Self {
            view: upload(true, NOISE_TILE_SIZE)?,
            flat: upload(false, 1)?,
        })
    }

    /// The tile, or if it is not to dither, one that changes nothing.
    pub fn binding(&self, dithers: bool) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::TextureView(if dithers { &self.view } else { &self.flat })
    }
}

/// The first `side` rows and columns of a tile that repeats with them.
fn upload_tile(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tile: &NoiseTile,
    side: usize,
) -> wgpu::TextureView {
    let mut bytes = Vec::with_capacity(side * side * TEXEL_BYTES);
    for (offset, units) in tile.offsets().iter().zip(tile.units()).take(side * side) {
        bytes.extend_from_slice(&offset.to_bits().to_le_bytes());
        bytes.extend_from_slice(&units.to_le_bytes());
    }
    let side = side as u32;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("noise-tile"),
        size: wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let rows = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(side * TEXEL_BYTES as u32),
        rows_per_image: None,
    };
    {
        let _span = crate::perf::span(crate::perf::Stage::GpuUpload);
        crate::perf::count(crate::perf::Counter::TexturesUploaded, 1);
        crate::perf::count(crate::perf::Counter::TextureUploadBytes, bytes.len() as u64);
        queue.write_texture(texture.as_image_copy(), &bytes, rows, texture.size());
    }
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}
