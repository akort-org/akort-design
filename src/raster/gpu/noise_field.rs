//! Shared GPU storage buffer for `exact::noise_field::NoiseGradientSource` (whole-number reads only).

use crate::raster::exact::noise_field::NoiseGradientSource;

/// One per GPU device; holds pre-normalized `(gx, gy)` lattice gradients uploaded verbatim from the CPU.
#[derive(Debug)]
pub struct NoiseFieldBuffer {
    buffer: wgpu::Buffer,
    byte_len: u64,
}

impl NoiseFieldBuffer {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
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
        Self { buffer, byte_len }
    }

    pub fn binding(&self) -> wgpu::BindingResource<'_> {
        self.buffer.as_entire_binding()
    }

    pub fn byte_len(&self) -> u64 {
        self.byte_len
    }
}
