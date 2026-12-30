//! Budgeted uploads, submission and memory reclaim of a [`GpuReplaySession`].

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::Arc;

use super::device::{BudgetedBuffer, GpuContext};
use super::images::{GpuImage, GpuImageCache};
use super::pack::{ByteWriter, PaintUniform, PosVertex};
use super::pipelines::paint_uniform_stride;
use super::readback::ensure_healthy;
#[cfg(not(target_arch = "wasm32"))]
use super::readback::wait_for_submission;
use super::replay_state::{GpuReplaySession, RecordedLoad, StrokeCache, internal};
use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;
use crate::limits::MemoryReservation;
use crate::raster::display_list::PackedGradientStop;
use crate::raster::exact::gradient::{GradientShape, GradientTable};
use crate::raster::push_diagnostic_dedup_into;

/// Smallest GPU buffer allocated for uploads; larger uploads get a buffer of their own.
pub const UPLOAD_CHUNK_BYTES: u64 = 256 * 1024;

/// Upload arena, which fixes buffer usage and default offset alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadKind {
    Vertex,
    Uniform,
    Storage,
}

/// Uploaded bytes; keep it alive for as long as a bind group made from it is still being recorded.
#[derive(Debug, Clone)]
pub struct UploadSlice {
    pub buffer: Arc<BudgetedBuffer>,
    pub offset: u64,
    pub size: u64,
}

impl UploadSlice {
    pub fn buffer_slice(&self) -> wgpu::BufferSlice<'_> {
        let end = self.offset + self.size;
        self.buffer.buffer().slice(self.offset..end)
    }

    /// Binds exactly these bytes, for layouts without a dynamic offset.
    pub fn binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: self.buffer.buffer(),
            offset: self.offset,
            size: NonZeroU64::new(self.size),
        })
    }

    pub fn dynamic_offset(&self) -> DesignResult<u32> {
        self.first_element(1)
    }

    /// Index of the first `stride`-byte element when the whole chunk is bound.
    pub fn first_element(&self, stride: usize) -> DesignResult<u32> {
        self.offset
            .checked_div(stride as u64)
            .and_then(|index| u32::try_from(index).ok())
            .ok_or_else(|| {
                internal(format!(
                    "upload offset {} has no u32 index with stride {stride}",
                    self.offset
                ))
            })
    }
}

#[derive(Debug)]
struct ArenaChunk {
    buffer: Arc<BudgetedBuffer>,
    used: u64,
}

/// Open chunk of each [`UploadKind`]; ranges are never handed out twice.
#[derive(Debug, Default)]
pub(super) struct UploadArenas {
    vertex: Option<ArenaChunk>,
    uniform: Option<ArenaChunk>,
    storage: Option<ArenaChunk>,
}

impl UploadArenas {
    fn chunk(&mut self, kind: UploadKind) -> &mut Option<ArenaChunk> {
        match kind {
            UploadKind::Vertex => &mut self.vertex,
            UploadKind::Uniform => &mut self.uniform,
            UploadKind::Storage => &mut self.storage,
        }
    }

    fn take(&mut self, kind: UploadKind, size: u64, align: u64) -> Option<UploadSlice> {
        let chunk = self.chunk(kind).as_mut()?;
        let offset = chunk.used.checked_next_multiple_of(align)?;
        let end = offset.checked_add(size)?;
        if end > chunk.buffer.buffer().size() {
            return None;
        }
        chunk.used = end;
        Some(UploadSlice {
            buffer: Arc::clone(&chunk.buffer),
            offset,
            size,
        })
    }
}

/// Uploaded [`GradientTable`]s of one session by [`GradientTable::key`].
pub(super) type GradientTables = HashMap<[u8; 32], UploadSlice>;

/// Everything a submission used or wrote, kept charged until the GPU retires it.
#[derive(Debug)]
struct RetiredBatch {
    _buffers: Vec<Arc<BudgetedBuffer>>,
    _host_res: Vec<MemoryReservation>,
    _images: Vec<Arc<GpuImage>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn hold_until_retired(ctx: &GpuContext, batch: RetiredBatch) {
    ctx.queue.on_submitted_work_done(move || drop(batch));
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static IN_FLIGHT: std::cell::RefCell<(u64, std::collections::HashMap<u64, RetiredBatch>)> =
        std::cell::RefCell::default();
}

// Browser GPU handles are not `Send`, so only the batch id enters the callback, which runs on this thread.
#[cfg(target_arch = "wasm32")]
fn hold_until_retired(ctx: &GpuContext, batch: RetiredBatch) {
    let id = IN_FLIGHT.with_borrow_mut(|(next_id, batches)| {
        *next_id += 1;
        batches.insert(*next_id, batch);
        *next_id
    });
    ctx.queue.on_submitted_work_done(move || {
        drop(IN_FLIGHT.with_borrow_mut(|(_, batches)| batches.remove(&id)));
    });
}

/// Takes the retained resources but keeps those a caller still holds and may record again.
fn split_retained<T>(retained: &mut Vec<Arc<T>>) -> Vec<Arc<T>> {
    let used = std::mem::take(retained);
    let shared = used.iter().filter(|item| Arc::strong_count(item) > 1);
    retained.extend(shared.cloned());
    used
}

/// Early submissions the GPU may still run, oldest first; together they hold less than one full submission, or there is only one.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(super) struct InFlight<I = wgpu::SubmissionIndex> {
    submissions: VecDeque<(I, RecordedLoad)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<I> Default for InFlight<I> {
    fn default() -> Self {
        let submissions = VecDeque::new();
        Self { submissions }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<I> InFlight<I> {
    /// Adds the latest submission; the caller must wait for the returned one, which ends all before it too.
    pub(super) fn push(&mut self, submission: Option<I>, load: RecordedLoad) -> Option<I> {
        self.submissions.push_back((submission?, load));
        let mut wait_for = None;
        while self.submissions.len() > 1 && self.load().is_full() {
            wait_for = self.submissions.pop_front().map(|(earlier, _)| earlier);
        }
        wait_for
    }

    fn load(&self) -> RecordedLoad {
        let loads = self.submissions.iter().map(|(_, load)| *load);
        loads.fold(RecordedLoad::default(), RecordedLoad::plus)
    }
}

fn is_reclaimable(error: &DesignError) -> bool {
    matches!(
        error,
        DesignError::LimitExceeded {
            limit: "MAX_GPU_VRAM_BYTES" | "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    )
}

pub(super) fn new_encoder(ctx: &GpuContext) -> wgpu::CommandEncoder {
    ctx.device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("akort-replay"),
        })
}

impl GpuReplaySession<'_> {
    /// Offsets are multiples of [`PosVertex::SIZE`], so `first_element` works as a first vertex.
    pub fn upload_vertices(&mut self, vertices: &[PosVertex]) -> DesignResult<UploadSlice> {
        let bytes = vertices.len().saturating_mul(PosVertex::SIZE);
        let align = self.default_alignment(UploadKind::Vertex);
        self.upload_records(UploadKind::Vertex, align, bytes, |writer| {
            vertices.iter().try_for_each(|vertex| vertex.write(writer))
        })
    }

    /// Bind with `paint_uniform_binding(slice.buffer.buffer())` and pass `dynamic_offset`.
    pub fn upload_paint_uniform(&mut self, uniform: &PaintUniform) -> DesignResult<UploadSlice> {
        let stride = paint_uniform_stride(&self.ctx.limits);
        self.upload_records(
            UploadKind::Uniform,
            u64::from(stride),
            stride as usize,
            |writer| {
                uniform.write(writer)?;
                writer.pad_to(stride as usize)
            },
        )
    }

    /// The colour table of `stops`, built and uploaded once per session; `None` without stops.
    pub(super) fn gradient_table(
        &mut self,
        shape: GradientShape,
        stops: &[PackedGradientStop],
    ) -> DesignResult<Option<UploadSlice>> {
        let colors = || stops.iter().map(|stop| (stop.position, stop.color));
        let key = GradientTable::key(shape, colors());
        if let Some(table) = self.gradient_tables.get(&key) {
            return Ok(Some(table.clone()));
        }
        let bytes = GradientTable::build_bytes(stops.len());
        let charge = self.with_reclaim(|s| s.budget.try_reserve(bytes))?;
        let Some(table) = GradientTable::new(shape, colors()) else {
            return Ok(None);
        };
        let align = self.default_alignment(UploadKind::Storage);
        let words = table.to_storage_bytes();
        drop((table, charge));
        let slice = self.upload_records(UploadKind::Storage, align, words.len(), |writer| {
            let mut words = words.as_chunks::<4>().0.iter();
            words.try_for_each(|word| writer.write_u32(u32::from_le_bytes(*word)))
        })?;
        self.gradient_tables.insert(key, slice.clone());
        Ok(Some(slice))
    }

    pub(super) fn default_alignment(&self, kind: UploadKind) -> u64 {
        let limits = &self.ctx.limits;
        match kind {
            UploadKind::Vertex => PosVertex::SIZE as u64,
            UploadKind::Uniform => u64::from(limits.min_uniform_buffer_offset_alignment),
            UploadKind::Storage => u64::from(limits.min_storage_buffer_offset_alignment),
        }
    }

    pub(super) fn upload_records(
        &mut self,
        kind: UploadKind,
        align: u64,
        bytes: usize,
        write: impl Fn(&mut ByteWriter) -> DesignResult<()>,
    ) -> DesignResult<UploadSlice> {
        let writer = self.with_reclaim(|s| {
            let mut writer = ByteWriter::with_capacity(s.budget, bytes)?;
            write(&mut writer).map(|()| writer)
        })?;
        self.upload_aligned(writer, kind, align)
    }

    fn upload_aligned(
        &mut self,
        writer: ByteWriter,
        kind: UploadKind,
        align: u64,
    ) -> DesignResult<UploadSlice> {
        let size = writer.len() as u64;
        if size == 0 || !size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT) {
            return Err(DesignError::InvalidParams(format!(
                "GPU upload size must be a non-zero multiple of 4, got {size}"
            )));
        }
        if writer.sanitized_count() > 0 {
            let diagnostic = CapabilityDiagnostic {
                code: "GpuNonFiniteUniform".to_owned(),
                node_id: None,
                message: format!(
                    "{} non-finite values in a GPU {kind:?} upload were replaced by 0.0",
                    writer.sanitized_count()
                ),
            };
            push_diagnostic_dedup_into(self.diagnostics, diagnostic);
        }
        // wgpu copies the bytes while the writer is alive, so for now there are two of them.
        let staging = self.with_reclaim(|s| s.budget.try_reserve(writer.len()))?;
        let slice = self.allocate(kind, size, align)?;
        let target = slice.buffer.buffer();
        {
            let _span = crate::perf::span(crate::perf::Stage::GpuUpload);
            crate::perf::count(crate::perf::Counter::BufferUploadBytes, size);
            self.ctx
                .queue
                .write_buffer(target, slice.offset, writer.as_slice());
        }
        let (bytes, host_res) = writer.into_parts();
        drop((bytes, staging));
        // Only wgpu's copy is left, and it lives until the submission that runs this write retires.
        self.retained_host_res.push(host_res);
        Ok(slice)
    }

    fn allocate(&mut self, kind: UploadKind, size: u64, align: u64) -> DesignResult<UploadSlice> {
        let limits = &self.ctx.limits;
        let (label, usage, max) = match kind {
            UploadKind::Vertex => (
                "akort-vertices",
                wgpu::BufferUsages::VERTEX,
                limits.max_buffer_size,
            ),
            UploadKind::Uniform => (
                "akort-uniforms",
                wgpu::BufferUsages::UNIFORM,
                limits.max_uniform_buffer_binding_size,
            ),
            UploadKind::Storage => (
                "akort-storage",
                wgpu::BufferUsages::STORAGE,
                limits.max_storage_buffer_binding_size,
            ),
        };
        if size > max {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_GPU_UPLOAD_BINDING_BYTES",
                actual: size,
                max,
            });
        }
        if let Some(slice) = self.arenas.take(kind, size, align) {
            return Ok(slice);
        }
        let desc = wgpu::BufferDescriptor {
            label: Some(label),
            size: size.max(UPLOAD_CHUNK_BYTES),
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        };
        let buffer = Arc::new(self.with_reclaim(|s| s.ctx.create_buffer(&desc))?);
        self.retained_buffers.push(Arc::clone(&buffer));
        // A full-chunk upload leaves no room, so the partly filled chunk stays open instead.
        if size < UPLOAD_CHUNK_BYTES {
            *self.arenas.chunk(kind) = Some(ArenaChunk {
                buffer: Arc::clone(&buffer),
                used: size,
            });
        }
        Ok(UploadSlice {
            buffer,
            offset: 0,
            size,
        })
    }

    /// Keeps `image` charged until the submission that draws it retires.
    pub fn retain_image(&mut self, image: Arc<GpuImage>) {
        let known = |held: &Arc<GpuImage>| Arc::ptr_eq(held, &image);
        if !self.retained_images.iter().any(known) {
            self.retained_images.push(image);
        }
    }

    /// Submits everything recorded so far; frames, clips and held slices stay usable.
    pub fn flush(&mut self) -> DesignResult<()> {
        self.submit().map(|_| ())
    }

    /// Submits a recording that keeps the GPU busy while the next one is made; [`InFlight`] bounds what native targets have under way.
    pub(super) fn submit_full(&mut self) -> DesignResult<()> {
        if !self.encoder.is_worth_submitting() {
            return Ok(());
        }
        self.submit_bounded()
    }

    /// Submits what is already recorded if adding `incoming_texels` would exceed the per-submission cap.
    pub(super) fn submit_before(&mut self, incoming_texels: u64) -> DesignResult<()> {
        if !self.encoder.would_overflow(incoming_texels) {
            return Ok(());
        }
        self.submit_bounded()
    }

    fn submit_bounded(&mut self) -> DesignResult<()> {
        let (submission, load) = self.submit()?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(earlier) = self.in_flight.push(submission, load) {
            wait_for_submission(self.ctx, Some(earlier))?;
        }
        #[cfg(target_arch = "wasm32")]
        drop((submission, load));
        Ok(())
    }

    fn submit(&mut self) -> DesignResult<(Option<wgpu::SubmissionIndex>, RecordedLoad)> {
        ensure_healthy(self.ctx)?;
        let (recorded, load) = self.encoder.replaced(new_encoder(self.ctx));
        self.ctx.submissions().record_texels(load.texels);
        let submission = self.ctx.submit([recorded.finish()]);
        super::pass_timer::commit_submitted();
        self.pool.recording_submitted();
        self.hold_retained();
        ensure_healthy(self.ctx)?;
        Ok((submission, load))
    }

    /// Hands what this session retains to the latest submission, which must include its writes.
    fn hold_retained(&mut self) {
        self.arenas = UploadArenas::default();
        let batch = RetiredBatch {
            _buffers: split_retained(&mut self.retained_buffers),
            _host_res: std::mem::take(&mut self.retained_host_res),
            _images: split_retained(&mut self.retained_images),
        };
        hold_until_retired(self.ctx, batch);
    }

    /// Every queue write retains its host charge until it is submitted.
    fn has_unsubmitted_writes(&self) -> bool {
        !self.retained_host_res.is_empty()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn flush_and_wait(&mut self) -> DesignResult<()> {
        let (submission, _) = self.submit()?;
        self.in_flight = InFlight::default();
        wait_for_submission(self.ctx, submission)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn settle(&mut self) -> DesignResult<()> {
        self.flush_and_wait()
    }

    // Browsers cannot block, so only work that has already retired is released.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn settle(&mut self) -> DesignResult<()> {
        self.flush()?;
        self.images.retire_uploads(self.ctx).map(|_| ())
    }

    /// Submits the rest; the session can only end this way once every frame is popped.
    pub fn finish(mut self) -> DesignResult<()> {
        match self.target_stack.len() {
            0 => self.flush(),
            open => Err(internal(format!(
                "unbalanced display list: {open} target frames are still open"
            ))),
        }
    }

    /// Retries `op` after a VRAM or host limit error, first releasing idle memory, then the caches.
    pub fn with_reclaim<T>(
        &mut self,
        mut op: impl FnMut(&mut Self) -> DesignResult<T>,
    ) -> DesignResult<T> {
        let original = match op(self) {
            Err(error) if is_reclaimable(&error) => error,
            result => return result,
        };
        // Submitting comes first because the open encoder may still use idle textures.
        self.settle()?;
        self.pool.trim();
        match op(self) {
            Err(error) if is_reclaimable(&error) => {}
            result => return result,
        }
        if self.images.is_empty()
            && self.stroke_cache.entries.is_empty()
            && self.gradient_tables.is_empty()
        {
            return Err(original);
        }
        self.stroke_cache = StrokeCache::default();
        self.gradient_tables = GradientTables::default();
        *self.images = GpuImageCache::new(self.ctx);
        self.settle()?;
        self.pool.trim();
        match op(self) {
            Err(error) if is_reclaimable(&error) => Err(original),
            result => result,
        }
    }
}

impl Drop for GpuReplaySession<'_> {
    /// Submits the writes an aborted replay left in the queue, but never the commands it recorded.
    fn drop(&mut self) {
        self.target_stack.clear();
        // Comes before the submission below, which none of the returned textures wait for.
        self.pool.end_recording();
        super::pass_timer::discard_pending();
        // A lost device runs nothing any more, so dropping the charges is all that is left.
        if !self.has_unsubmitted_writes() || self.ctx.device_lost_reason().is_some() {
            return;
        }
        self.ctx.submit([]);
        // Any later submission or wait collects this; polling here could panic on a lost device.
        self.hold_retained();
    }
}
