//! Shared GPU storage buffer for `exact::noise_field::NoiseGradientSource` (whole-number reads only).

use std::sync::OnceLock;

use crate::raster::exact::noise_field::NoiseGradientSource;

/// One per GPU device; uploads pre-normalized `(gx, gy)` lattice gradients lazily on first `NOISE`/`TEXTURE` draw.
#[derive(Debug, Default)]
pub struct NoiseFieldBuffer {
    uploaded: OnceLock<(wgpu::Buffer, u64)>,
}

impl NoiseFieldBuffer {
    pub(super) fn new() -> Self {
        Self {
            uploaded: OnceLock::new(),
        }
    }

    pub fn binding(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::BindingResource<'_> {
        let (buffer, _) = self.uploaded.get_or_init(|| {
            let source = NoiseGradientSource::global();
            let bytes = source.to_storage_bytes();
            let byte_len = bytes.len() as u64;
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("noise-field-gradients"),
                size: byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buffer, 0, &bytes);
            (buffer, byte_len)
        });
        buffer.as_entire_binding()
    }

    pub fn byte_len(&self) -> u64 {
        self.uploaded.get().map_or(0, |(_, len)| *len)
    }
}
