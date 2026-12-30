//! RGBA texture readback through budgeted, 256-byte-aligned staging buffers.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use super::device::{GpuContext, GpuVramBudget, VramReservation};
use super::pack::aligned_bytes_per_row;
use crate::error::{DesignError, DesignResult};
use crate::ir::FigmaRounding;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::exact::unpremultiply_pixels;

const RGBA_BYTES: u32 = 4;
#[cfg(not(target_arch = "wasm32"))]
const GPU_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// On wasm32 wgpu mirrors every mapped view in the wasm heap, next to the staging buffer itself.
const HOST_COPIES_PER_STAGING_BYTE: usize = if cfg!(target_arch = "wasm32") { 2 } else { 1 };

type MapResult = Result<(), wgpu::BufferAsyncError>;

/// Bytes that are copied from the GPU at a time, because a whole picture may take half of the request budget.
const READBACK_STRIP_BYTES: u32 = 64 * 1024 * 1024;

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
    let waited = {
        let _span = crate::perf::span(crate::perf::Stage::GpuSubmitWait);
        ctx.device.poll(wgpu::PollType::Wait {
            submission_index: submission,
            timeout: Some(GPU_WAIT_TIMEOUT),
        })
    };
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

/// The pixels of `padded` without the padding of its rows.
#[cfg(test)]
pub(super) fn tight_rows(
    padded: &[u8],
    width: u32,
    height: u32,
    padded_bpr: u32,
) -> DesignResult<Vec<u8>> {
    let mut tight = vec![0; RowLayout::new(width, height)?.tight_bytes];
    copy_rows(padded, [width, height], padded_bpr, None, &mut tight).map(|_| tight)
}

/// Bytes worth a thread of their own; a smaller share costs more to hand out than to copy.
const COPY_BYTES_PER_THREAD: usize = 1024 * 1024;
const MAX_COPY_THREADS: usize = 4;

fn copy_threads(bytes: usize) -> usize {
    if cfg!(target_arch = "wasm32") {
        return 1;
    }
    (bytes / COPY_BYTES_PER_THREAD).clamp(1, MAX_COPY_THREADS)
}

fn spawn<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    work: &'scope (impl Fn() + Sync),
) -> std::io::Result<()> {
    #[cfg(test)]
    if tests::REFUSE_THREADS.get() {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    let builder = std::thread::Builder::new().name("readback-copy".to_owned());
    builder.spawn_scoped(scope, work).map(drop)
}

/// Code of the diagnostic for a frame copied by fewer threads than planned.
pub(super) const READBACK_THREAD_REFUSED: &str = "ReadbackThreadRefused";

/// Fills `tight` with the pixels of `padded` without the padding of its rows, converted if `straight` says how; tells why a thread was refused, if one was.
fn copy_rows(
    padded: &[u8],
    [width, height]: [u32; 2],
    padded_bpr: u32,
    straight: Option<FigmaRounding>,
    tight: &mut [u8],
) -> DesignResult<Option<String>> {
    let layout = RowLayout::new(width, height)?;
    let pitch = to_usize(u64::from(padded_bpr))?;
    let rows = to_usize(u64::from(height))?;
    let needed = pitch.checked_mul(rows);
    if pitch < layout.row_bytes
        || needed.is_none_or(|needed| padded.len() < needed)
        || tight.len() != layout.tight_bytes
    {
        return Err(DesignError::Internal(format!(
            "{} staging bytes with row pitch {padded_bpr} cannot fill {} bytes with {width}x{height} RGBA",
            padded.len(),
            tight.len()
        )));
    }
    let copy = &|padded: &[u8], tight: &mut [u8]| {
        let sources = padded.chunks(pitch);
        for (source, row) in sources.zip(tight.chunks_exact_mut(layout.row_bytes)) {
            row.copy_from_slice(&source[..layout.row_bytes]);
            if let Some(rounding) = straight {
                // S5, colour above alpha included, while the row is in the cache.
                unpremultiply_pixels(row, rounding);
            }
        }
    };
    let share = rows.div_ceil(copy_threads(layout.tight_bytes));
    let sources = padded.chunks(pitch.saturating_mul(share));
    let shares = Mutex::new(sources.zip(tight.chunks_mut(layout.row_bytes * share)));
    let work = &|| {
        let next = || shares.lock().unwrap_or_else(PoisonError::into_inner).next();
        while let Some((padded, tight)) = next() {
            copy(padded, tight);
        }
    };
    let mut refused = None;
    std::thread::scope(|scope| {
        for _ in 1..copy_threads(layout.tight_bytes) {
            // This thread copies whatever no other one takes, so a refused thread costs only time.
            if let Err(error) = spawn(scope, work) {
                refused = Some(format!("fewer threads copied the frame: {error}"));
                break;
            }
        }
        work();
    });
    Ok(refused)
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

/// Reads the top-left `width`x`height` pixels, premultiplied unless `straight` says how to convert them.
///
/// The reservation covers the returned bytes.
pub async fn readback_texture_rgba_async(
    ctx: &GpuContext,
    vram: &GpuVramBudget,
    budget: &RequestMemoryBudget,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    straight: Option<FigmaRounding>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let (size, budgets) = ([width, height], (vram, budget));
    readback_reported(ctx, budgets, texture, size, straight, &mut None).await
}

/// [`readback_texture_rgba_async`] that tells in `refused` why fewer threads than planned copied the rows.
pub(super) async fn readback_reported(
    ctx: &GpuContext,
    budgets: (&GpuVramBudget, &RequestMemoryBudget),
    texture: &wgpu::Texture,
    size: [u32; 2],
    straight: Option<FigmaRounding>,
    refused: &mut Option<String>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let padded_bpr = RowLayout::new(size[0], size[1])?.padded_bpr;
    let strip = (READBACK_STRIP_BYTES / padded_bpr).max(1);
    read_in_strips(ctx, budgets, texture, size, straight, strip, refused).await
}

/// [`readback_reported`] that copies so many rows at a time.
async fn read_in_strips(
    ctx: &GpuContext,
    (vram, budget): (&GpuVramBudget, &RequestMemoryBudget),
    texture: &wgpu::Texture,
    [width, height]: [u32; 2],
    straight: Option<FigmaRounding>,
    strip: u32,
    refused: &mut Option<String>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let _span = crate::perf::span(crate::perf::Stage::GpuReadback);
    ensure_healthy(ctx)?;
    validate_source(texture, width, height)?;
    let tight_bytes = RowLayout::new(width, height)?.tight_bytes;
    let output_res = budget.try_reserve(tight_bytes)?;
    // Untouched zero pages, so the threads that copy the rows also fault them in.
    let mut pixels = vec![0; tight_bytes];
    let strip_bytes = tight_bytes / height as usize * strip as usize;
    for (first, pixels) in (0..height)
        .step_by(strip as usize)
        .zip(pixels.chunks_mut(strip_bytes))
    {
        let rows = (first, strip.min(height - first));
        let strip = read_strip(ctx, (vram, budget), texture, width, rows, straight, pixels).await?;
        *refused = refused.take().or(strip);
    }
    Ok((pixels, output_res))
}

/// Reads `height` rows from `first` on into `pixels`, premultiplied unless `straight` says how to convert them.
async fn read_strip(
    ctx: &GpuContext,
    (vram, budget): (&GpuVramBudget, &RequestMemoryBudget),
    texture: &wgpu::Texture,
    width: u32,
    (first, height): (u32, u32),
    straight: Option<FigmaRounding>,
    pixels: &mut [u8],
) -> DesignResult<Option<String>> {
    let layout = RowLayout::new(width, height)?;
    ensure_buffer_size(ctx, &layout)?;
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
        wgpu::TexelCopyTextureInfo {
            origin: wgpu::Origin3d {
                x: 0,
                y: first,
                z: 0,
            },
            ..texture.as_image_copy()
        },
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
    let copied = copy_rows(&view, [width, height], layout.padded_bpr, straight, pixels);
    drop(view);
    staging.unmap();
    drop(staging);
    drop(charge);
    copied
}

#[cfg(not(target_arch = "wasm32"))]
pub fn readback_texture_rgba_blocking(
    ctx: &GpuContext,
    vram: &GpuVramBudget,
    budget: &RequestMemoryBudget,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    straight: Option<FigmaRounding>,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    futures_executor::block_on(readback_texture_rgba_async(
        ctx, vram, budget, texture, width, height, straight,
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

    /// Premultiplied pixels and their straight colour per mode, printed by the Python reference.
    const PAIRS: [([u8; 4], [u8; 3], [u8; 3]); 14] = [
        ([0, 0, 0, 0], [0, 0, 0], [0, 0, 0]),
        ([1, 0, 1, 1], [255, 0, 255], [255, 0, 255]),
        ([1, 2, 3, 3], [85, 170, 255], [85, 170, 255]),
        ([2, 3, 5, 40], [13, 19, 32], [13, 19, 32]),
        ([31, 8, 50, 51], [155, 40, 250], [155, 40, 250]),
        ([32, 32, 64, 64], [127, 127, 255], [127, 127, 255]),
        ([5, 59, 40, 64], [20, 235, 159], [20, 235, 159]),
        ([127, 1, 64, 128], [253, 2, 127], [253, 2, 127]),
        ([60, 117, 19, 177], [86, 168, 27], [86, 169, 27]),
        ([105, 224, 3, 224], [120, 255, 3], [119, 255, 3]),
        ([113, 0, 241, 241], [119, 0, 255], [120, 0, 255]),
        ([7, 247, 127, 254], [7, 248, 127], [7, 248, 127]),
        ([253, 11, 200, 254], [254, 11, 201], [254, 11, 201]),
        ([9, 200, 0, 255], [9, 200, 0], [9, 200, 0]),
    ];

    fn pairs() -> impl Iterator<Item = ([u8; 4], [u8; 3], [u8; 3])> {
        PAIRS.into_iter().cycle().take((WIDTH * HEIGHT) as usize)
    }

    fn premul_pixels() -> Vec<[u8; 4]> {
        pairs().map(|(pixel, ..)| pixel).collect()
    }

    fn straight(rounding: FigmaRounding) -> Vec<u8> {
        pairs()
            .flat_map(|(pixel, export, plugin)| {
                let [r, g, b] = match rounding {
                    FigmaRounding::Export => export,
                    FigmaRounding::Plugin => plugin,
                };
                [r, g, b, pixel[3]]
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

    #[test]
    fn padded_width_37_strips_and_unpremultiplies_like_figma() {
        let layout = RowLayout::new(WIDTH, HEIGHT).unwrap();
        assert_eq!((layout.row_bytes, layout.padded_bpr), (148, 256));
        assert_eq!((layout.staging_bytes, layout.tight_bytes), (1536, 888));

        let pixels = premul_pixels();
        let staging = padded(&pixels);
        assert_eq!(staging.len(), 1536);
        assert_eq!(
            tight_rows(&staging, WIDTH, HEIGHT, 256).unwrap(),
            pixels.as_flattened()
        );
        for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
            let mut pixels = pixels.as_flattened().to_vec();
            unpremultiply_pixels(&mut pixels, rounding);
            assert_eq!(pixels, straight(rounding));
        }
    }

    thread_local! {
        pub(super) static REFUSE_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn refused_threads_leave_all_rows_to_the_caller_and_are_reported() {
        let layout = RowLayout::new(700, 1500).unwrap();
        let bytes = 0..layout.staging_bytes;
        let staging: Vec<u8> = bytes.map(|at| (at * at / 7 % 256) as u8).collect();
        let copied = |refuse: bool| {
            REFUSE_THREADS.set(refuse);
            let mut tight = vec![0; layout.tight_bytes];
            let told = copy_rows(&staging, [700, 1500], layout.padded_bpr, None, &mut tight);
            REFUSE_THREADS.set(false);
            assert_eq!(told.unwrap().is_some(), refuse);
            tight
        };
        assert!(copied(true) == copied(false));
    }

    /// Rows shared among threads, a last share that is shorter, and staging that is longer than needed.
    #[test]
    fn shared_rows_equal_the_rows_of_one_thread() {
        for (width, height) in [(700, 1500), (3000, 1021), (9000, 65)] {
            let layout = RowLayout::new(width, height).unwrap();
            assert!(copy_threads(layout.tight_bytes) > 1);
            let bytes = 0..layout.staging_bytes + 77;
            let staging: Vec<u8> = bytes.map(|at| (at * at / 7 % 256) as u8).collect();
            let rows = staging.chunks(layout.padded_bpr as usize);
            let rows = rows.take(height as usize);
            let plain: Vec<u8> = rows
                .flat_map(|row| &row[..layout.row_bytes])
                .copied()
                .collect();
            for mode in [
                None,
                Some(FigmaRounding::Export),
                Some(FigmaRounding::Plugin),
            ] {
                let mut expected = plain.clone();
                if let Some(rounding) = mode {
                    unpremultiply_pixels(&mut expected, rounding);
                }
                let mut tight = vec![0xCD; layout.tight_bytes];
                let size = [width, height];
                copy_rows(&staging, size, layout.padded_bpr, mode, &mut tight).unwrap();
                assert!(tight == expected, "{width}x{height} {mode:?}");
            }
        }
    }

    #[test]
    fn colour_above_alpha_becomes_255_even_without_alpha() {
        for rounding in [FigmaRounding::Export, FigmaRounding::Plugin] {
            let mut out = [65, 64, 0, 64, 1, 0, 9, 0];
            unpremultiply_pixels(&mut out, rounding);
            assert_eq!(out, [255, 255, 0, 64, 255, 0, 255, 0], "{rounding}");
        }
    }

    #[test]
    fn malformed_staging_layouts_are_rejected() {
        for (len, width, height, pitch) in [(1535, 37, 6, 256), (1536, 37, 6, 147), (0, 1, 1, 4)] {
            let bytes = vec![0; len];
            assert!(matches!(
                tight_rows(&bytes, width, height, pitch),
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
        let read = |budget: &RequestMemoryBudget, mode| {
            readback_texture_rgba_blocking(&ctx, vram, budget, &texture, WIDTH, HEIGHT, mode)
        };
        assert!(matches!(
            read(&tiny, Some(FigmaRounding::DEFAULT)),
            Err(DesignError::LimitExceeded { .. })
        ));
        assert_eq!((tiny.current_bytes(), vram.current_bytes()), (0, 0));

        let budget = RequestMemoryBudget::new(888 + 1536);
        let modes = [FigmaRounding::Export, FigmaRounding::Plugin];
        let converted = modes.map(|rounding| (Some(rounding), straight(rounding)));
        let copied = (None, pixels.as_flattened().to_vec());
        for (mode, expected) in converted.into_iter().chain([copied]) {
            let (bytes, reservation) = read(&budget, mode).unwrap();
            assert_eq!(bytes, expected);
            assert_eq!(reservation.bytes(), 888);
            assert_eq!((budget.current_bytes(), vram.current_bytes()), (888, 0));
            drop(reservation);
            assert_eq!(budget.current_bytes(), 0);
        }

        // Strips of one, four and all rows; the staging of the first two needs less memory.
        for (strip, staging) in [(1, 256), (4, 4 * 256), (6, 1536), (9, 1536)] {
            let budget = RequestMemoryBudget::new(888 + staging);
            let read = |budget| {
                let (size, refused) = ([WIDTH, HEIGHT], &mut None);
                let read =
                    read_in_strips(&ctx, (vram, budget), &texture, size, None, strip, refused);
                futures_executor::block_on(read)
            };
            let (bytes, reservation) = read(&budget).unwrap();
            assert_eq!(bytes, pixels.as_flattened(), "{strip}");
            drop(reservation);
            assert_eq!((budget.current_bytes(), vram.current_bytes()), (0, 0));
            assert!(read(&RequestMemoryBudget::new(888 + staging - 1)).is_err());
            assert_eq!(vram.current_bytes(), 0);
        }
    }
}
