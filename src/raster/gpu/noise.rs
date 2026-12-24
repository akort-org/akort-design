//! The dither tile of `exact::noise` as a texture; `noise_at` in exact.wgsl is the only reader.

use crate::error::{DesignError, DesignResult};
use crate::raster::exact::noise::{NOISE_TILE_SIZE, NoiseTile};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const TEXEL_BYTES: usize = 8;

/// One per device. Shaders wrap at the size of the texture, so any power of two works.
#[derive(Debug)]
pub struct NoiseTexture {
    view: wgpu::TextureView,
}

impl NoiseTexture {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> DesignResult<Self> {
        let tile = NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?;
        let texels = tile.offsets().iter().zip(tile.units());
        let mut bytes = Vec::with_capacity(NOISE_TILE_SIZE * NOISE_TILE_SIZE * TEXEL_BYTES);
        for (offset, units) in texels {
            bytes.extend_from_slice(&offset.to_bits().to_le_bytes());
            bytes.extend_from_slice(&units.to_le_bytes());
        }
        let side = NOISE_TILE_SIZE as u32;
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
        queue.write_texture(texture.as_image_copy(), &bytes, rows, texture.size());
        Ok(Self {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
        })
    }

    pub fn binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::TextureView(&self.view)
    }
}
