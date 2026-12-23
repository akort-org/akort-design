//! RGBA texture readback through budgeted, 256-byte-aligned staging buffers.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use tiny_skia::PremultipliedColorU8;

use super::device::{GpuContext, GpuVramBudget, VramReservation};
use super::pack::aligned_bytes_per_row;
use crate::error::{DesignError, DesignResult};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

const RGBA_BYTES: u32 = 4;
#[cfg(not(target_arch = "wasm32"))]
const GPU_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// On wasm32 wgpu mirrors every mapped view in the wasm heap, next to the staging buffer itself.
const HOST_COPIES_PER_STAGING_BYTE: usize = if cfg!(target_arch = "wasm32") { 2 } else { 1 };

type MapResult = Result<(), wgpu::BufferAsyncError>;

/// Sizes of an RGBA8 image in a copy buffer whose rows are padded to 256 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RowLayout {
    pub(super) row_bytes: usize,
    pub(super) padded_bpr: u32,
    pub(super) staging_bytes: u64,
    pub(super) tight_bytes: usize,
}

impl RowLayout {
    pub(super) fn new(width: u32, height: u32) -> DesignResult<Self> {
        if width == 0 || height == 0 {
            return Err(DesignError::InvalidParams(format!(
                "GPU copy dimensions must be non-zero, got {width}x{height}"
            )));
        }
        let padded_bpr = aligned_bytes_per_row(width, RGBA_BYTES)?;
        let staging_bytes = u64::from(padded_bpr) * u64::from(height);
        // The tight row is no larger than the padded row, so it cannot overflow either.
        let row_bytes = to_usize(u64::from(width * RGBA_BYTES))?;
        let tight_bytes = to_usize(u64::from(width * RGBA_BYTES) * u64::from(height))?;
        Ok(Self {
            row_bytes,
            padded_bpr,
            staging_bytes,
            tight_bytes,
        })
    }

    pub(super) fn copy_layout(&self, height: u32) -> wgpu::TexelCopyBufferLayout {
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(self.padded_bpr),
            rows_per_image: Some(height),
        }
    }
}

fn to_usize(bytes: u64) -> DesignResult<usize> {
    usize::try_from(bytes).map_err(|_| DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: bytes,
        max: usize::MAX as u64,
    })
}

/// Host and VRAM charges of one staging buffer; must outlive the buffer and its GPU submission.
#[derive(Debug)]
pub(super) struct StagingCharge {
    _host: MemoryReservation,
    _vram: VramReservation,
}

impl StagingCharge {
    pub(super) fn reserve_host(
        budget: &RequestMemoryBudget,
        layout: &RowLayout,
    ) -> DesignResult<MemoryReservation> {
        let staging = to_usize(layout.staging_bytes)?;
        budget.try_reserve(staging.saturating_mul(HOST_COPIES_PER_STAGING_BYTE))
    }

    pub(super) fn new(host: MemoryReservation, vram: VramReservation) -> Self {
        Self {
            _host: host,
            _vram: vram,
        }
    }
}

pub(super) fn ensure_buffer_size(ctx: &GpuContext, layout: &RowLayout) -> DesignResult<()> {
    if layout.staging_bytes > ctx.limits.max_buffer_size {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_GPU_BUFFER_BYTES",
            actual: layout.staging_bytes,
            max: ctx.limits.max_buffer_size,
        });
    }
    Ok(())
}

pub(super) fn ensure_healthy(ctx: &GpuContext) -> DesignResult<()> {
    if let Some(reason) = ctx.device_lost_reason() {
        return Err(DesignError::Render(format!("GPU device lost: {reason}")));
    }
    match ctx.first_uncaptured_error() {
        Some(error) => Err(DesignError::Render(error)),
        None => Ok(()),
    }
}

/// Blocks until `submission` (or the latest one) retires and its callbacks have run.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn wait_for_submission(
    ctx: &GpuContext,
    submission: Option<wgpu::SubmissionIndex>,
) -> DesignResult<()> {
    // wgpu can panic when it polls a lost device; dropping the context releases what is in flight.
    if ctx.device_lost_reason().is_some() {
        return ensure_healthy(ctx);
    }
    let waited = ctx.device.poll(wgpu::PollType::Wait {
        submission_index: submission,
        timeout: Some(GPU_WAIT_TIMEOUT),
    });
    ensure_healthy(ctx)?;
    waited
        .map(|_| ())
        .map_err(|error| DesignError::Render(format!("waiting for the GPU failed: {error}")))
}

/// Awaits retirement of every submission queued so far and its `on_submitted_work_done` callbacks.
#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn wait_for_submitted_work_async(ctx: &GpuContext) -> DesignResult<()> {
    wait_for_submission(ctx, None)
}

/// Awaits retirement of every submission queued so far so pools and upload charges can be reclaimed.
#[cfg(target_arch = "wasm32")]
pub(super) async fn wait_for_submitted_work_async(ctx: &GpuContext) -> DesignResult<()> {
    ensure_healthy(ctx)?;
    let target_epoch = ctx.submissions().submitted();
    let signal = MapSignal::default();
    let done = signal.clone();
    let submissions = ctx.submissions().clone();
    ctx.queue.on_submitted_work_done(move || {
        submissions.retire(target_epoch);
        done.complete(Ok(()));
    });
    let _ = signal.await;
    ensure_healthy(ctx)
}

#[derive(Debug, Default)]
struct MapState {
    result: Option<MapResult>,
    waker: Option<Waker>,
}

/// Resolves once the matching `map_async` callback has called [`MapSignal::complete`].
#[derive(Debug, Clone, Default)]
struct MapSignal(Arc<Mutex<MapState>>);

impl MapSignal {
    fn state(&self) -> MutexGuard<'_, MapState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn complete(&self, result: MapResult) {
        let waker = {
            let mut state = self.state();
            state.result = Some(result);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Future for MapSignal {
    type Output = MapResult;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.state();
        match state.result.take() {
            Some(result) => Poll::Ready(result),
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Removes the row padding and keeps the pixels premultiplied.
pub fn strip_row_pitch_premul(
    padded: &[u8],
    width: u32,
    height: u32,
    padded_bpr: u32,
) -> DesignResult<Vec<u8>> {
    let layout = RowLayout::new(width, height)?;
    let pitch = to_usize(u64::from(padded_bpr))?;
    let rows = to_usize(u64::from(height))?;
    let needed = pitch.checked_mul(rows);
    if pitch < layout.row_bytes || needed.is_none_or(|needed| padded.len() < needed) {
        return Err(DesignError::Internal(format!(
            "{} staging bytes with row pitch {padded_bpr} cannot hold {width}x{height} RGBA",
            padded.len()
        )));
    }
    let mut tight = Vec::with_capacity(layout.tight_bytes);
    for row in padded.chunks_exact(pitch).take(rows) {
        tight.extend_from_slice(&row[..layout.row_bytes]);
    }
    Ok(tight)
}

/// Removes the row padding and converts to straight alpha exactly like `tiny_skia`.
pub fn strip_row_pitch_and_demultiply(
    padded: &[u8],
    width: u32,
    height: u32,
    padded_bpr: u32,
) -> DesignResult<Vec<u8>> {
    let mut pixels = strip_row_pitch_premul(padded, width, height, padded_bpr)?;
    for px in pixels.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *px;
        // Blending can round a channel just above alpha, which `from_rgba` rejects.
        let color = PremultipliedColorU8::from_rgba(r.min(a), g.min(a), b.min(a), a)
            .ok_or_else(|| DesignError::Internal("clamped channel exceeds alpha".to_owned()))?
            .demultiply();
        *px = [color.red(), color.green(), color.blue(), color.alpha()];
    }
    Ok(pixels)
}

// Rejects invalid copies here because wgpu would report them as a sticky uncaptured error.
fn validate_source(texture: &wgpu::Texture, width: u32, height: u32) -> DesignResult<()> {
    let copyable = texture.format() == wgpu::TextureFormat::Rgba8Unorm
        && texture.sample_count() == 1
        && texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
        && width <= texture.width()
        && height <= texture.height();
    if copyable {
        return Ok(());
    }
    Err(DesignError::InvalidParams(format!(
        "cannot read {width}x{height} RGBA from a {}x{} {:?} texture (x{}, {:?})",
        texture.width(),
        texture.height(),
        texture.format(),
        texture.sample_count(),
        texture.usage()
    )))
}

/// Reads the top-left `width`x`height` pixels; the reservation covers the returned bytes.
pub async fn readback_texture_rgba_async(
    ctx: &GpuContext,
    vram: &GpuVramBudget,
    budget: &RequestMemoryBudget,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    demultiply: bool,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    ensure_healthy(ctx)?;
    let layout = RowLayout::new(width, height)?;
    validate_source(texture, width, height)?;
    ensure_buffer_size(ctx, &layout)?;
    let output_res = budget.try_reserve(layout.tight_bytes)?;
    let charge = Arc::new(StagingCharge::new(
        StagingCharge::reserve_host(budget, &layout)?,
        vram.try_reserve(layout.staging_bytes)?,
    ));
    let staging = ctx.memory().create_buffer(&wgpu::BufferDescriptor {
        label: Some("akort-readback-staging"),
        size: layout.staging_bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("akort-readback"),
        });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: layout.copy_layout(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let submission = ctx.submit([encoder.finish()]);
    // Keeps the charge alive when a timeout or a dropped future abandons the copy in flight.
    let in_flight = Arc::clone(&charge);
    ctx.queue.on_submitted_work_done(move || drop(in_flight));

    let signal = MapSignal::default();
    let callback = signal.clone();
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| callback.complete(result));
    #[cfg(not(target_arch = "wasm32"))]
    wait_for_submission(ctx, submission)?;
    #[cfg(target_arch = "wasm32")]
    drop(submission);
    let mapped = signal.await;
    ensure_healthy(ctx)?;
    mapped.map_err(|error| DesignError::Render(format!("GPU readback map failed: {error}")))?;

    let view = staging
        .slice(..)
        .get_mapped_range()
        .map_err(|error| DesignError::Render(format!("GPU readback range failed: {error}")))?;
    let pixels = if demultiply {
        strip_row_pitch_and_demultiply(&view, width, height, layout.padded_bpr)
    } else {
        strip_row_pitch_premul(&view, width, height, layout.padded_bpr)
    };
    drop(view);
    staging.unmap();
    drop(staging);
    drop(charge);
    Ok((pixels?, output_res))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn readback_texture_rgba_blocking(
    ctx: &GpuContext,
    vram: &GpuVramBudget,
    budget: &RequestMemoryBudget,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    demultiply: bool,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    futures_executor::block_on(readback_texture_rgba_async(
        ctx, vram, budget, texture, width, height, demultiply,
    ))
}

/// Returns `None` after a visible notice when this machine has no GPU adapter.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn gpu_or_skip(test: &str) -> Option<GpuContext> {
    match GpuContext::new_headless_blocking() {
        Ok(ctx) => Some(ctx),
        Err(DesignError::UnsupportedFeature(reason)) => {
            let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
            assert!(!required, "AKORT_REQUIRE_GPU=1 but {reason}");
            let skip = format!("SKIP {test}: {reason}\n");
            std::io::Write::write_all(&mut std::io::stderr(), skip.as_bytes()).unwrap();
            None
        }
        Err(error) => panic!("GPU adapter found but initialization failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 37;
    const HEIGHT: u32 = 6;
    const PITCH: usize = 256;
    const ALPHAS: [u8; 6] = [0, 1, 64, 128, 254, 255];

    // One alpha per row, with channels spanning 0..=alpha.
    fn premul_pixels() -> Vec<[u8; 4]> {
        ALPHAS
            .iter()
            .flat_map(|&a| {
                (0..WIDTH).map(move |x| {
                    let r = u8::try_from(u32::from(a) * x / (WIDTH - 1)).unwrap();
                    [r, a - r, a / 2, a]
                })
            })
            .collect()
    }

    fn padded(pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut out = Vec::new();
        for row in pixels.chunks(WIDTH as usize) {
            out.extend(row.iter().flatten());
            // Garbage padding proves that no padding byte leaks into the output.
            out.resize(out.len().next_multiple_of(PITCH), 0xAB);
        }
        out
    }

    fn demultiplied(pixels: &[[u8; 4]]) -> Vec<u8> {
        pixels
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let c = PremultipliedColorU8::from_rgba(r, g, b, a)
                    .unwrap()
                    .demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect()
    }

    #[test]
    fn padded_width_37_strips_and_demultiplies_like_tiny_skia() {
        let layout = RowLayout::new(WIDTH, HEIGHT).unwrap();
        assert_eq!((layout.row_bytes, layout.padded_bpr), (148, 256));
        assert_eq!((layout.staging_bytes, layout.tight_bytes), (1536, 888));

        let pixels = premul_pixels();
        let staging = padded(&pixels);
        assert_eq!(staging.len(), 1536);
        assert_eq!(
            strip_row_pitch_premul(&staging, WIDTH, HEIGHT, 256).unwrap(),
            pixels.as_flattened()
        );
        assert_eq!(
            strip_row_pitch_and_demultiply(&staging, WIDTH, HEIGHT, 256).unwrap(),
            demultiplied(&pixels)
        );
    }

    #[test]
    fn channels_above_alpha_are_clamped_before_demultiplying() {
        let out = strip_row_pitch_and_demultiply(&[65, 64, 0, 64, 9, 9, 9, 0], 2, 1, 8).unwrap();
        assert_eq!(out, [255, 255, 0, 64, 0, 0, 0, 0]);
    }

    #[test]
    fn malformed_staging_layouts_are_rejected() {
        for (len, width, height, pitch) in [(1535, 37, 6, 256), (1536, 37, 6, 147), (0, 1, 1, 4)] {
            let bytes = vec![0; len];
            assert!(matches!(
                strip_row_pitch_premul(&bytes, width, height, pitch),
                Err(DesignError::Internal(_))
            ));
        }
        assert!(matches!(
            RowLayout::new(0, 4),
            Err(DesignError::InvalidParams(_))
        ));
        assert!(matches!(
            RowLayout::new(u32::MAX, 1),
            Err(DesignError::LimitExceeded { .. })
        ));
    }

    #[test]
    fn staging_charge_fails_cleanly_and_releases_on_drop() {
        let layout = RowLayout::new(WIDTH, HEIGHT).unwrap();
        let host_bytes = 1536 * HOST_COPIES_PER_STAGING_BYTE;
        let small = RequestMemoryBudget::new(host_bytes - 1);
        assert!(matches!(
            StagingCharge::reserve_host(&small, &layout),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert_eq!(small.current_bytes(), 0);

        let budget = RequestMemoryBudget::new(host_bytes);
        let vram = GpuVramBudget::new(1536);
        let charge = StagingCharge::new(
            StagingCharge::reserve_host(&budget, &layout).unwrap(),
            vram.try_reserve(layout.staging_bytes).unwrap(),
        );
        assert_eq!(
            (budget.current_bytes(), vram.current_bytes()),
            (host_bytes, 1536)
        );
        drop(charge);
        assert_eq!((budget.current_bytes(), vram.current_bytes()), (0, 0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn map_signal_wakes_a_waiting_task() {
        let signal = MapSignal::default();
        let callback = signal.clone();
        let worker = std::thread::spawn(move || callback.complete(Ok(())));
        assert!(futures_executor::block_on(signal).is_ok());
        worker.join().unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gpu_readback_is_exact_and_releases_every_charge() {
        let Some(ctx) = gpu_or_skip("gpu_readback_is_exact") else {
            return;
        };
        let size = wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
            depth_or_array_layers: 1,
        };
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let pixels = premul_pixels();
        let layout = RowLayout::new(WIDTH, HEIGHT).unwrap();
        ctx.queue.write_texture(
            texture.as_image_copy(),
            &padded(&pixels),
            layout.copy_layout(HEIGHT),
            size,
        );
        let vram = ctx.vram_budget();
        let tiny = RequestMemoryBudget::new(888 + 1535);
        let read = |budget: &RequestMemoryBudget, demultiply| {
            readback_texture_rgba_blocking(&ctx, vram, budget, &texture, WIDTH, HEIGHT, demultiply)
        };
        assert!(matches!(
            read(&tiny, true),
            Err(DesignError::LimitExceeded { .. })
        ));
        assert_eq!((tiny.current_bytes(), vram.current_bytes()), (0, 0));

        let budget = RequestMemoryBudget::new(888 + 1536);
        for (demultiply, expected) in [
            (false, pixels.as_flattened().to_vec()),
            (true, demultiplied(&pixels)),
        ] {
            let (bytes, reservation) = read(&budget, demultiply).unwrap();
            assert_eq!(bytes, expected);
            assert_eq!(reservation.bytes(), 888);
            assert_eq!((budget.current_bytes(), vram.current_bytes()), (888, 0));
            drop(reservation);
            assert_eq!(budget.current_bytes(), 0);
        }
    }
}
