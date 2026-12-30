//! Ambient per-frame hardware render-pass timestamp collector using `TIMESTAMP_QUERY`.

use std::borrow::Cow;
#[cfg(all(test, not(target_arch = "wasm32")))]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use super::device::{GpuContext, lock_recovering};
#[cfg(not(target_arch = "wasm32"))]
use crate::perf::GpuPass;

pub(super) const NOTE_TIMESTAMPS_UNAVAILABLE: &str = "GpuTimestampsUnavailable";
#[cfg(not(target_arch = "wasm32"))]
pub(super) const NOTE_TIMESTAMPS_FAILED: &str = "GpuTimestampsFailed";
#[cfg(not(target_arch = "wasm32"))]
pub(super) const NOTE_TIMESTAMPS_RETRY_ABANDONED: &str = "GpuPassesOmittedOnRetry";
#[cfg(not(target_arch = "wasm32"))]
pub(super) const NOTE_RUNTIME_REBUILT: &str = "GpuRuntimeRebuiltForTimestamps";

#[cfg(not(target_arch = "wasm32"))]
const TIMESTAMP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a device creation should request `TIMESTAMP_QUERY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimestampDecision {
    Inactive,
    Enable,
    Unavailable,
}

/// Pure decision for requesting `TIMESTAMP_QUERY` at device creation.
pub(super) fn decide_timestamps(
    profiling_active: bool,
    adapter_features: wgpu::Features,
) -> TimestampDecision {
    if !profiling_active {
        return TimestampDecision::Inactive;
    }
    if adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY) {
        TimestampDecision::Enable
    } else {
        TimestampDecision::Unavailable
    }
}

/// True when a cached runtime lacks `TIMESTAMP_QUERY` while profiling is active, the adapter supports it, and an earlier upgrade did not already fail.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(super) fn should_rebuild_for_timestamps(
    profiling_active: bool,
    device_features: wgpu::Features,
    adapter_features: wgpu::Features,
    retry_blocked: bool,
) -> bool {
    profiling_active
        && !retry_blocked
        && !device_features.contains(wgpu::Features::TIMESTAMP_QUERY)
        && adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY)
}

pub(super) fn unavailable_note_message(adapter_name: &str, backend: wgpu::Backend) -> String {
    format!(
        "GPU adapter `{adapter_name}` ({backend:?}) does not support TIMESTAMP_QUERY; GPU pass timings unavailable"
    )
}

/// Raw begin/end hardware ticks recorded for one submitted render pass.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawPassTimestamp {
    pub(super) label: String,
    pub(super) begin: u64,
    pub(super) end: u64,
}

/// Converts raw hardware timestamp ticks into relative microseconds using `period_ns`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn convert_timestamps(
    raw: &[RawPassTimestamp],
    period_ns: f32,
) -> Result<Vec<GpuPass>, String> {
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return Err(format!(
            "invalid GPU timestamp period ({period_ns} ns/tick)"
        ));
    }
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if raw.iter().all(|pass| pass.begin == 0 && pass.end == 0) {
        return Err("all GPU timestamp queries returned zero".to_owned());
    }
    let origin = raw.iter().map(|pass| pass.begin).min().unwrap_or(0);
    let ns_per_tick = f64::from(period_ns);
    let mut out = Vec::with_capacity(raw.len());
    for pass in raw {
        let Some(ticks) = pass.end.checked_sub(pass.begin) else {
            return Err(format!(
                "GPU pass `{}` reported end timestamp ({}) before begin ({})",
                pass.label, pass.end, pass.begin
            ));
        };
        let start_us = ((pass.begin - origin) as f64) * ns_per_tick / 1_000.0;
        let duration_us = (ticks as f64) * ns_per_tick / 1_000.0;
        if !start_us.is_finite() || !duration_us.is_finite() {
            return Err(format!(
                "GPU pass `{}` produced non-finite timestamp values",
                pass.label
            ));
        }
        out.push(GpuPass {
            label: pass.label.clone(),
            start_us,
            duration_us,
        });
    }
    Ok(out)
}

/// Borrowable handle passed to `RenderPassDescriptor::timestamp_writes`.
#[derive(Debug)]
pub(super) struct PassTimestamp {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Option<(wgpu::QuerySet, u32, u32)>,
}

impl PassTimestamp {
    fn empty() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            inner: None,
        }
    }

    pub(super) fn writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (query_set, begin, end) = self.inner.as_ref()?;
            Some(wgpu::RenderPassTimestampWrites {
                query_set,
                beginning_of_pass_write_index: Some(*begin),
                end_of_pass_write_index: Some(*end),
            })
        }
    }
}

/// Allocates begin/end timestamp queries for one render pass when a frame timer is active.
pub(super) fn next(label: impl Into<Cow<'static, str>>) -> PassTimestamp {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = label;
        PassTimestamp::empty()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::perf::is_active() {
            return PassTimestamp::empty();
        }
        ACTIVE_TIMER
            .try_with(|cell| {
                let mut guard = cell.borrow_mut();
                let state = guard.as_mut()?;
                state.allocate(label.into())
            })
            .ok()
            .flatten()
            .unwrap_or_else(PassTimestamp::empty)
    }
}

/// Marks passes recorded on the open encoder as submitted so they will be resolved.
pub(super) fn commit_submitted() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::perf::is_active() {
            return;
        }
        let _ = ACTIVE_TIMER.try_with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.submitted.append(&mut state.pending);
            }
        });
    }
}

/// Drops passes recorded on an encoder that was aborted before submission.
pub(super) fn discard_pending() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::perf::is_active() {
            return;
        }
        let _ = ACTIVE_TIMER.try_with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.pending.clear();
            }
        });
    }
}

/// Clears recorded chunks and passes before a retry, noting omitted submitted passes and keeping any earlier failure reason.
pub(super) fn reset() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::perf::is_active() {
            return;
        }
        let _ = ACTIVE_TIMER.try_with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.abandoned_passes =
                    state.abandoned_passes.saturating_add(state.submitted.len());
                state.pending.clear();
                state.submitted.clear();
                state.chunks.clear();
                state.started = Instant::now();
            }
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn fail_timer_for_test(reason: &str) {
    let _ = ACTIVE_TIMER.try_with(|cell| {
        if let Some(state) = cell.borrow_mut().as_mut() {
            state.failed = Some(reason.to_owned());
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PassSlot {
    pub(super) label: Cow<'static, str>,
    pub(super) chunk: usize,
    pub(super) begin_query: u32,
    pub(super) end_query: u32,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolveRange {
    pub(super) chunk: usize,
    pub(super) query_range: Range<u32>,
    pub(super) dst_offset: u64,
}

/// Packs only submitted pass slots into 256-byte-aligned resolve ranges, skipping unwritten gaps.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn pack_resolve_ranges(slots: &[PassSlot]) -> (Vec<ResolveRange>, Vec<(u64, u64)>, u64) {
    let query_bytes = u64::from(wgpu::QUERY_SIZE);
    let align = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;
    let mut ranges: Vec<ResolveRange> = Vec::new();
    let mut offsets = Vec::with_capacity(slots.len());
    let mut cursor = 0_u64;

    for slot in slots {
        let contiguous = ranges.last().is_some_and(|last| {
            last.chunk == slot.chunk && last.query_range.end == slot.begin_query
        });
        if contiguous {
            if let Some(last) = ranges.last_mut() {
                let begin_off = last.dst_offset
                    + u64::from(slot.begin_query - last.query_range.start) * query_bytes;
                let end_off = last.dst_offset
                    + u64::from(slot.end_query - last.query_range.start) * query_bytes;
                last.query_range.end = slot.end_query + 1;
                cursor = end_off + query_bytes;
                offsets.push((begin_off, end_off));
            }
        } else {
            let dst_offset = cursor.next_multiple_of(align);
            let begin_off = dst_offset;
            let end_off = dst_offset + u64::from(slot.end_query - slot.begin_query) * query_bytes;
            ranges.push(ResolveRange {
                chunk: slot.chunk,
                query_range: slot.begin_query..(slot.end_query + 1),
                dst_offset,
            });
            cursor = end_off + query_bytes;
            offsets.push((begin_off, end_off));
        }
    }

    let total_bytes = cursor.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
    (ranges, offsets, total_bytes)
}

#[cfg(not(target_arch = "wasm32"))]
struct QueryChunk {
    query_set: wgpu::QuerySet,
    capacity: u32,
    next_query: u32,
}

#[cfg(not(target_arch = "wasm32"))]
struct PassTimerState {
    // Dropped before `device` so query sets never outlive their owning device.
    chunks: Vec<QueryChunk>,
    pending: Vec<PassSlot>,
    submitted: Vec<PassSlot>,
    abandoned_passes: usize,
    failed: Option<String>,
    chunk_capacity: u32,
    device: wgpu::Device,
    started: Instant,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PassTimerState {
    fn drop(&mut self) {
        note_abandoned_passes(&mut self.abandoned_passes);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn note_abandoned_passes(abandoned: &mut usize) {
    let count = std::mem::take(abandoned);
    if count > 0 {
        crate::perf::note(NOTE_TIMESTAMPS_RETRY_ABANDONED, || {
            format!(
                "{count} GPU pass(es) from abandoned retry attempt(s) were omitted from gpu_passes; CPU stages still include the abandoned attempt"
            )
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct ErrorScopes {
    validation: wgpu::ErrorScopeGuard,
    out_of_memory: wgpu::ErrorScopeGuard,
    internal: wgpu::ErrorScopeGuard,
}

#[cfg(not(target_arch = "wasm32"))]
fn poll_ready<F: std::future::Future>(future: F) -> Option<F::Output> {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(out) => Some(out),
        std::task::Poll::Pending => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ErrorScopes {
    fn push(device: &wgpu::Device) -> Self {
        Self {
            validation: device.push_error_scope(wgpu::ErrorFilter::Validation),
            out_of_memory: device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            internal: device.push_error_scope(wgpu::ErrorFilter::Internal),
        }
    }

    fn pop_first(self) -> Option<wgpu::Error> {
        let internal = poll_ready(self.internal.pop()).flatten();
        let out_of_memory = poll_ready(self.out_of_memory.pop()).flatten();
        let validation = poll_ready(self.validation.pop()).flatten();
        internal.or(out_of_memory).or(validation)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PassTimerState {
    fn allocate(&mut self, label: Cow<'static, str>) -> Option<PassTimestamp> {
        if self.failed.is_some() {
            return None;
        }
        let needs_chunk = self
            .chunks
            .last()
            .is_none_or(|chunk| chunk.next_query.saturating_add(2) > chunk.capacity);
        if needs_chunk {
            let scopes = ErrorScopes::push(&self.device);
            let query_set = self.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("akort-pass-timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: self.chunk_capacity,
            });
            if let Some(error) = scopes.pop_first() {
                drop(query_set);
                self.failed = Some(format!("failed to create GPU timestamp query set: {error}"));
                return None;
            }
            self.chunks.push(QueryChunk {
                query_set,
                capacity: self.chunk_capacity,
                next_query: 0,
            });
        }
        let chunk_idx = self.chunks.len() - 1;
        let chunk = &mut self.chunks[chunk_idx];
        let begin_query = chunk.next_query;
        let end_query = begin_query + 1;
        chunk.next_query += 2;
        let query_set = chunk.query_set.clone();
        self.pending.push(PassSlot {
            label,
            chunk: chunk_idx,
            begin_query,
            end_query,
        });
        Some(PassTimestamp {
            inner: Some((query_set, begin_query, end_query)),
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static ACTIVE_TIMER: RefCell<Option<PassTimerState>> = const { RefCell::new(None) };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    static TEST_CHUNK_QUERIES: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Overrides the per-chunk query capacity for the duration of `f` in tests.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn with_chunk_queries_for_test<T>(max_queries: u32, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let _ = TEST_CHUNK_QUERIES.try_with(|cell| cell.set(self.0));
        }
    }
    let prev = TEST_CHUNK_QUERIES.with(|cell| cell.replace(Some(max_queries)));
    let _reset = Reset(prev);
    f()
}

/// RAII guard installing a per-frame pass timer on the drawing thread; drops before the device.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct PassTimerGuard {
    installed: bool,
    prev: Option<PassTimerState>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PassTimerGuard {
    fn inert() -> Self {
        Self {
            installed: false,
            prev: None,
        }
    }

    /// Resolves submitted pass timestamps and records them into the active profiling session.
    pub(super) fn finish_and_record(mut self, ctx: &GpuContext) {
        if !self.installed {
            return;
        }
        self.installed = false;
        let state = uninstall_timer(self.prev.take());
        if let Some(state) = state {
            resolve_and_record(state, ctx);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PassTimerGuard {
    fn drop(&mut self) {
        if self.installed {
            self.installed = false;
            drop(uninstall_timer(self.prev.take()));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn uninstall_timer(prev: Option<PassTimerState>) -> Option<PassTimerState> {
    ACTIVE_TIMER
        .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), prev))
        .ok()
        .flatten()
}

/// Installs an ambient frame timer when profiling is active and the device supports timestamps.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn install_for_frame(ctx: &GpuContext) -> PassTimerGuard {
    #[cfg(test)]
    let max_queries = TEST_CHUNK_QUERIES
        .try_with(|cell| cell.get())
        .ok()
        .flatten()
        .unwrap_or(wgpu::QUERY_SET_MAX_QUERIES);
    #[cfg(not(test))]
    let max_queries = wgpu::QUERY_SET_MAX_QUERIES;
    install_with_chunk_queries(ctx, max_queries)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn install_with_chunk_queries(
    ctx: &GpuContext,
    max_queries_per_chunk: u32,
) -> PassTimerGuard {
    if !crate::perf::is_active() {
        return PassTimerGuard::inert();
    }
    if !ctx
        .device
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY)
    {
        crate::perf::note(NOTE_TIMESTAMPS_UNAVAILABLE, || {
            ctx.timestamp_retry_blocked.clone().unwrap_or_else(|| {
                unavailable_note_message(&ctx.adapter_info.name, ctx.adapter_info.backend)
            })
        });
        return PassTimerGuard::inert();
    }
    let chunk_capacity = max_queries_per_chunk.clamp(2, wgpu::QUERY_SET_MAX_QUERIES) & !1;
    let state = PassTimerState {
        chunks: Vec::new(),
        pending: Vec::new(),
        submitted: Vec::new(),
        abandoned_passes: 0,
        failed: None,
        chunk_capacity,
        device: ctx.device.clone(),
        started: Instant::now(),
    };
    let prev = ACTIVE_TIMER
        .try_with(|cell| cell.borrow_mut().replace(state))
        .ok()
        .flatten();
    PassTimerGuard {
        installed: true,
        prev,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_u64_le(bytes: &[u8], offset: u64) -> Option<u64> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(8)?;
    let slice = bytes.get(start..end)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_and_record(mut state: PassTimerState, ctx: &GpuContext) {
    note_abandoned_passes(&mut state.abandoned_passes);
    if let Some(reason) = state.failed.take() {
        crate::perf::note(NOTE_TIMESTAMPS_FAILED, || reason);
        return;
    }
    if state.submitted.is_empty() {
        return;
    }
    if let Some(reason) = ctx.device_lost_reason() {
        crate::perf::note(NOTE_TIMESTAMPS_FAILED, || {
            format!("cannot resolve GPU timestamps on lost device: {reason}")
        });
        return;
    }
    let (ranges, offsets, total_bytes) = pack_resolve_ranges(&state.submitted);
    if total_bytes == 0 || ranges.is_empty() {
        return;
    }

    let started = state.started;
    let result = resolve_gpu_ticks(&state, ctx, &ranges, &offsets, total_bytes);
    drop(state);
    match result {
        Ok(raw) => match convert_timestamps(&raw, ctx.queue.get_timestamp_period()) {
            Ok(passes) => crate::perf::record_gpu_passes(started, passes),
            Err(reason) => crate::perf::note(NOTE_TIMESTAMPS_FAILED, || reason),
        },
        Err(reason) => crate::perf::note(NOTE_TIMESTAMPS_FAILED, || reason),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_gpu_ticks(
    state: &PassTimerState,
    ctx: &GpuContext,
    ranges: &[ResolveRange],
    offsets: &[(u64, u64)],
    total_bytes: u64,
) -> Result<Vec<RawPassTimestamp>, String> {
    let scopes = ErrorScopes::push(&ctx.device);
    let resolve_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("akort-pass-timestamps-resolve"),
        size: total_bytes,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("akort-pass-timestamps-staging"),
        size: total_bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("akort-pass-timestamps-resolve"),
        });
    for range in ranges {
        encoder.resolve_query_set(
            &state.chunks[range.chunk].query_set,
            range.query_range.clone(),
            &resolve_buf,
            range.dst_offset,
        );
    }
    encoder.copy_buffer_to_buffer(&resolve_buf, 0, &staging_buf, 0, total_bytes);
    let submission = ctx.queue.submit([encoder.finish()]);

    let map_result: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>> = Arc::default();
    let callback_slot = Arc::clone(&map_result);
    staging_buf
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |res| {
            *lock_recovering(&callback_slot) = Some(res);
        });
    let poll_result = ctx.device.poll(wgpu::PollType::Wait {
        submission_index: submission,
        timeout: Some(TIMESTAMP_WAIT_TIMEOUT),
    });
    let scope_err = scopes.pop_first();
    if let Some(error) = scope_err {
        return Err(format!("GPU timestamp resolve error: {error}"));
    }
    if let Err(error) = poll_result {
        return Err(format!("GPU timestamp resolve poll failed: {error}"));
    }
    match lock_recovering(&map_result).take() {
        Some(Ok(())) => {}
        Some(Err(error)) => return Err(format!("GPU timestamp staging map failed: {error}")),
        None => return Err("GPU timestamp staging map callback did not fire".to_owned()),
    }

    let view = staging_buf
        .slice(..)
        .get_mapped_range()
        .map_err(|error| format!("GPU timestamp mapped range failed: {error}"))?;
    let mut raw = Vec::with_capacity(state.submitted.len());
    for (slot, &(begin_off, end_off)) in state.submitted.iter().zip(offsets) {
        let Some(begin) = read_u64_le(&view, begin_off) else {
            return Err("GPU timestamp resolve buffer truncated at begin".to_owned());
        };
        let Some(end) = read_u64_le(&view, end_off) else {
            return Err("GPU timestamp resolve buffer truncated at end".to_owned());
        };
        raw.push(RawPassTimestamp {
            label: slot.label.clone().into_owned(),
            begin,
            end,
        });
    }
    drop(view);
    staging_buf.unmap();
    drop(staging_buf);
    drop(resolve_buf);
    Ok(raw)
}
