use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
use super::NATIVE_VRAM_BUDGET_BYTES;
#[cfg(target_arch = "wasm32")]
use super::WASM_VRAM_BUDGET_BYTES;
use super::noise::NoiseTexture;
use super::pass_timer::{
    NOTE_TIMESTAMPS_UNAVAILABLE, TimestampDecision, decide_timestamps, unavailable_note_message,
};
use super::slices::ForcedSlices;
pub use super::texture_pool::{PoolTextureFormat, PooledTexture, TextureKey, TexturePool};
use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;
#[cfg(not(target_arch = "wasm32"))]
use crate::limits::{MAX_IMAGE_EDGE, MAX_RENDER_EDGE};

pub(super) const VRAM_LIMIT: &str = "MAX_GPU_VRAM_BYTES";
const BUFFER_LIMIT: &str = "MAX_GPU_BUFFER_BYTES";

type MessageSlot = Arc<Mutex<Option<String>>>;
type ErrorSlot = Arc<Mutex<Option<UncapturedError>>>;

#[derive(Debug)]
struct UncapturedError {
    message: String,
    out_of_memory: bool,
}

impl From<wgpu::Error> for UncapturedError {
    fn from(error: wgpu::Error) -> Self {
        Self {
            message: describe_gpu_error(&error),
            out_of_memory: matches!(error, wgpu::Error::OutOfMemory { .. }),
        }
    }
}

/// Creates every texture and buffer of a context; one the adapter refuses comes back invalid, and the refusal becomes the context's uncaptured error.
#[derive(Debug, Clone)]
pub(super) struct DeviceMemory {
    device: wgpu::Device,
    #[cfg(test)]
    pub(super) simulated: SimulatedMemory,
}

impl DeviceMemory {
    pub(super) fn create_buffer(&self, desc: &wgpu::BufferDescriptor<'_>) -> wgpu::Buffer {
        #[cfg(test)]
        if self.simulated.refuses(desc.size) {
            let usage = wgpu::BufferUsages::empty();
            let invalid = wgpu::BufferDescriptor {
                usage,
                ..desc.clone()
            };
            return self.device.create_buffer(&invalid);
        }
        self.device.create_buffer(desc)
    }

    pub(super) fn create_texture(&self, label: &str, key: TextureKey) -> wgpu::Texture {
        let usage = key.usage;
        #[cfg(test)]
        let usage = if self.simulated.refuses(key.byte_size().unwrap()) {
            wgpu::TextureUsages::empty()
        } else {
            usage
        };
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: key.width,
                height: key.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: key.sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: key.format.to_wgpu(),
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }
}

/// Reports what wgpu reports for a full adapter, without filling the real one; clones share one setting.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(super) struct SimulatedMemory {
    largest: Arc<AtomicU64>,
    errors: ErrorSlot,
}

#[cfg(test)]
impl SimulatedMemory {
    fn new(errors: ErrorSlot) -> Self {
        let largest = Arc::new(AtomicU64::new(u64::MAX));
        Self { largest, errors }
    }

    /// Every later allocation of more than `bytes` fails.
    pub(super) fn refuse_above(&self, bytes: u64) {
        self.largest.store(bytes, Ordering::Release);
    }

    fn refuses(&self, bytes: u64) -> bool {
        let refused = bytes > self.largest.load(Ordering::Acquire);
        if refused {
            let source = "simulated".into();
            record_first(&self.errors, wgpu::Error::OutOfMemory { source }.into());
        }
        refused
    }
}

pub(super) fn lock_recovering<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn record_first<T>(slot: &Mutex<Option<T>>, value: T) {
    let mut guard = lock_recovering(slot);
    if guard.is_none() {
        *guard = Some(value);
    }
}

fn describe_gpu_error(error: &wgpu::Error) -> String {
    match error {
        wgpu::Error::OutOfMemory { source } => format!("GPU out of memory: {source}"),
        wgpu::Error::Validation { description, .. } => {
            format!("GPU validation error: {description}")
        }
        wgpu::Error::Internal { description, .. } => format!("GPU internal error: {description}"),
    }
}

fn software_adapter_diag(info: &wgpu::AdapterInfo) -> Option<CapabilityDiagnostic> {
    (info.device_type == wgpu::DeviceType::Cpu).then(|| CapabilityDiagnostic {
        code: "GpuSoftwareAdapter".to_owned(),
        node_id: None,
        message: format!(
            "GPU backend is running on the software adapter `{}` ({:?}); expect CPU-class performance",
            info.name, info.backend
        ),
    })
}

/// WebGPU's defaults, with textures as long as the largest frame or image; a smaller adapter gets its own limit, over which textures are `MAX_GPU_TEXTURE_DIMENSION` errors.
#[cfg(not(target_arch = "wasm32"))]
fn required_limits(adapter: &wgpu::Limits) -> wgpu::Limits {
    let wanted = MAX_RENDER_EDGE.max(MAX_IMAGE_EDGE);
    wgpu::Limits {
        max_texture_dimension_2d: adapter.max_texture_dimension_2d.min(wanted),
        ..wgpu::Limits::default()
    }
}

#[cfg(target_arch = "wasm32")]
fn required_limits(_adapter: &wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits::default()
}

/// Dropped only by [`release_instance`], because the Vulkan loader can crash while threads create and destroy instances.
#[cfg(not(target_arch = "wasm32"))]
static INSTANCE: Mutex<Option<SharedInstance>> = Mutex::new(None);

#[derive(Clone)]
struct SharedInstance {
    instance: wgpu::Instance,
    /// Cloned into every [`GpuContext`], so that its count tells how many of them are left.
    in_use: Arc<()>,
}

impl From<wgpu::Instance> for SharedInstance {
    fn from(instance: wgpu::Instance) -> Self {
        let in_use = Arc::default();
        Self { instance, in_use }
    }
}

/// Held while a native context is set up, because drivers can crash when threads enumerate adapters at once.
#[cfg(not(target_arch = "wasm32"))]
static CONTEXT_SETUP: Mutex<()> = Mutex::new(());

/// Returns the wgpu instance, shared by the whole process on native targets, and rejects builds without a backend instead of letting wgpu panic.
///
/// The caller drops its clone before the process releases the instance; only those of a [`GpuContext`] are counted.
pub fn create_instance() -> DesignResult<wgpu::Instance> {
    Ok(shared_instance()?.instance)
}

fn shared_instance() -> DesignResult<SharedInstance> {
    if wgpu::Instance::enabled_backend_features().is_empty() {
        return Err(DesignError::UnsupportedFeature(
            "no wgpu backend is compiled in for this target platform".to_owned(),
        ));
    }
    let create = || {
        let _span = crate::perf::span(crate::perf::Stage::GpuAdapterInit);
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle()).into()
    };
    #[cfg(not(target_arch = "wasm32"))]
    let instance = lock_recovering(&INSTANCE)
        .get_or_insert_with(create)
        .clone();
    #[cfg(target_arch = "wasm32")]
    let instance = create();
    Ok(instance)
}

/// Never blocks: a taken lock means that an instance is being created or destroyed.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn instance_may_exist() -> bool {
    INSTANCE.try_lock().map_or(true, |shared| shared.is_some())
}

/// Destroys the shared instance, or fails and keeps it while a context still uses it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn release_instance() -> DesignResult<()> {
    let _setup = lock_recovering(&CONTEXT_SETUP);
    let mut shared = lock_recovering(&INSTANCE);
    let contexts = shared
        .as_ref()
        .map_or(0, |shared| Arc::strong_count(&shared.in_use) - 1);
    if contexts > 0 {
        return Err(DesignError::Render(format!(
            "{contexts} GPU context(s) are still in use, so the GPU instance stays"
        )));
    }
    *shared = None;
    Ok(())
}

/// Owns the wgpu device, its error state and the VRAM budget shared by all GPU allocations.
#[derive(Debug)]
pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub adapter_info: wgpu::AdapterInfo,
    pub limits: wgpu::Limits,
    device_lost: MessageSlot,
    uncaptured_error: ErrorSlot,
    memory: DeviceMemory,
    vram_budget: GpuVramBudget,
    submissions: SubmissionTracker,
    /// 2 MiB outside the budget, like the pipelines and their stand-ins.
    pub noise: NoiseTexture,
    /// For tests and measurements only; see [`ForcedSlices`].
    pub forced_slices: Option<ForcedSlices>,
    /// TEST HOOK, not a setting: renews a backdrop before every read, also where it is not stale.
    pub always_copy_backdrops: bool,
    /// TEST HOOK, not a setting: one texel per output pixel at once, as for a frame that is too large for two.
    pub single_texel: bool,
    /// Set once requesting `TIMESTAMP_QUERY` failed for this runtime so later frames do not retry rebuilding it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) timestamp_retry_blocked: Option<String>,
    /// The last field, because fields drop in order and it stands for all of them.
    _instance_use: Arc<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimestampRequestMode {
    Auto,
    #[cfg(not(target_arch = "wasm32"))]
    RequireForUpgrade,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    static FAIL_TIMESTAMP_DEVICE_REQUEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Forces `request_device` calls that ask for `TIMESTAMP_QUERY` to fail for the duration of `f`.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn with_fail_timestamp_device_request_for_test<T>(
    fail: bool,
    f: impl FnOnce() -> T,
) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            let _ = FAIL_TIMESTAMP_DEVICE_REQUEST.try_with(|cell| cell.set(self.0));
        }
    }
    let prev = FAIL_TIMESTAMP_DEVICE_REQUEST.with(|cell| cell.replace(fail));
    let _reset = Reset(prev);
    f()
}

fn should_inject_timestamp_device_failure(required_features: wgpu::Features) -> bool {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    {
        required_features.contains(wgpu::Features::TIMESTAMP_QUERY)
            && FAIL_TIMESTAMP_DEVICE_REQUEST
                .try_with(|cell| cell.get())
                .unwrap_or(false)
    }
    #[cfg(not(all(test, not(target_arch = "wasm32"))))]
    {
        let _ = required_features;
        false
    }
}

async fn request_adapter_timed(
    instance: &wgpu::Instance,
    compatible_surface: Option<&wgpu::Surface<'_>>,
) -> DesignResult<(wgpu::Adapter, wgpu::AdapterInfo)> {
    let _span = crate::perf::span(crate::perf::Stage::GpuAdapterInit);
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface,
            force_fallback_adapter: false,
            ..Default::default()
        })
        .await
        .map_err(|error| {
            DesignError::UnsupportedFeature(format!("no usable GPU adapter: {error}"))
        })?;
    let adapter_info = adapter.get_info();
    Ok((adapter, adapter_info))
}

async fn request_device_timed(
    adapter: &wgpu::Adapter,
    adapter_info: &wgpu::AdapterInfo,
    required_features: wgpu::Features,
) -> DesignResult<(wgpu::Device, wgpu::Queue)> {
    let _span = crate::perf::span(crate::perf::Stage::GpuDeviceInit);
    if should_inject_timestamp_device_failure(required_features) {
        return Err(DesignError::Render(format!(
            "GPU device request failed on adapter `{}`: injected TIMESTAMP_QUERY failure",
            adapter_info.name
        )));
    }
    adapter
        .request_device(&wgpu::DeviceDescriptor {
            required_features,
            required_limits: required_limits(&adapter.limits()),
            // The default's 256 MiB blocks outgrow the VRAM of integrated GPUs, where the kernel then takes tens of milliseconds to create one.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        })
        .await
        .map_err(|error| {
            DesignError::Render(format!(
                "GPU device request failed on adapter `{}`: {error}",
                adapter_info.name
            ))
        })
}

impl GpuContext {
    /// Concurrent native callers must use [`Self::new_headless_blocking`], which serializes the setup.
    pub async fn new_headless_async() -> DesignResult<Self> {
        Self::init(shared_instance()?, None, TimestampRequestMode::Auto).await
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_headless_blocking() -> DesignResult<Self> {
        let _setup = lock_recovering(&CONTEXT_SETUP);
        futures_executor::block_on(Self::new_headless_async())
    }

    /// Creates a replacement context requiring `TIMESTAMP_QUERY`; fails without retrying when unavailable.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn new_headless_with_timestamps_blocking() -> DesignResult<Self> {
        let _setup = lock_recovering(&CONTEXT_SETUP);
        futures_executor::block_on(async {
            Self::init(
                shared_instance()?,
                None,
                TimestampRequestMode::RequireForUpgrade,
            )
            .await
        })
    }

    /// `surface` must come from this same `instance`; use [`create_instance`] to build it.
    #[cfg(target_arch = "wasm32")]
    pub async fn new_for_surface_async(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
    ) -> DesignResult<Self> {
        Self::init(instance.into(), Some(surface), TimestampRequestMode::Auto).await
    }

    async fn init(
        shared: SharedInstance,
        compatible_surface: Option<&wgpu::Surface<'_>>,
        timestamp_mode: TimestampRequestMode,
    ) -> DesignResult<Self> {
        let SharedInstance { instance, in_use } = shared;
        let (mut adapter, mut adapter_info) =
            request_adapter_timed(&instance, compatible_surface).await?;
        #[cfg(not(target_arch = "wasm32"))]
        let mut timestamp_retry_blocked = None;
        let (device, queue) = match timestamp_mode {
            #[cfg(not(target_arch = "wasm32"))]
            TimestampRequestMode::RequireForUpgrade => {
                if !adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
                    return Err(DesignError::UnsupportedFeature(unavailable_note_message(
                        &adapter_info.name,
                        adapter_info.backend,
                    )));
                }
                request_device_timed(&adapter, &adapter_info, wgpu::Features::TIMESTAMP_QUERY)
                    .await?
            }
            TimestampRequestMode::Auto => {
                match decide_timestamps(crate::perf::is_active(), adapter.features()) {
                    TimestampDecision::Enable => {
                        match request_device_timed(
                            &adapter,
                            &adapter_info,
                            wgpu::Features::TIMESTAMP_QUERY,
                        )
                        .await
                        {
                            Ok(pair) => pair,
                            Err(error) => {
                                let reason = format!(
                                    "GPU device request with TIMESTAMP_QUERY failed on adapter `{}` ({:?}): {error}; running without GPU pass timestamps",
                                    adapter_info.name, adapter_info.backend
                                );
                                crate::perf::note(NOTE_TIMESTAMPS_UNAVAILABLE, || reason.clone());
                                #[cfg(not(target_arch = "wasm32"))]
                                {
                                    timestamp_retry_blocked = Some(reason);
                                }
                                #[cfg(target_arch = "wasm32")]
                                let _ = reason;
                                // Re-request adapter because some backends allow only one request_device per adapter.
                                (adapter, adapter_info) =
                                    request_adapter_timed(&instance, compatible_surface).await?;
                                request_device_timed(
                                    &adapter,
                                    &adapter_info,
                                    wgpu::Features::empty(),
                                )
                                .await?
                            }
                        }
                    }
                    TimestampDecision::Unavailable => {
                        crate::perf::note(NOTE_TIMESTAMPS_UNAVAILABLE, || {
                            unavailable_note_message(&adapter_info.name, adapter_info.backend)
                        });
                        request_device_timed(&adapter, &adapter_info, wgpu::Features::empty())
                            .await?
                    }
                    TimestampDecision::Inactive => {
                        request_device_timed(&adapter, &adapter_info, wgpu::Features::empty())
                            .await?
                    }
                }
            }
        };

        let uncaptured_error = ErrorSlot::default();
        let error_slot = Arc::clone(&uncaptured_error);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            record_first(&error_slot, error.into());
        }));

        let device_lost = MessageSlot::default();
        let lost_slot = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |reason, message| {
            record_first(&lost_slot, format!("{reason:?}: {message}"));
        });

        let limits = device.limits();
        let noise = NoiseTexture::new(&device, &queue)?;
        let memory = DeviceMemory {
            device: device.clone(),
            #[cfg(test)]
            simulated: SimulatedMemory::new(Arc::clone(&uncaptured_error)),
        };
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            adapter_info,
            limits,
            device_lost,
            uncaptured_error,
            memory,
            vram_budget: GpuVramBudget::for_platform(),
            submissions: SubmissionTracker::default(),
            noise,
            forced_slices: ForcedSlices::from_environment()?,
            always_copy_backdrops: false,
            single_texel: false,
            #[cfg(not(target_arch = "wasm32"))]
            timestamp_retry_blocked,
            _instance_use: in_use,
        })
    }

    pub fn is_software_adapter(&self) -> bool {
        self.adapter_info.device_type == wgpu::DeviceType::Cpu
    }

    /// Diagnostic callers must surface when rendering runs on a software adapter.
    pub fn software_adapter_diagnostic(&self) -> Option<CapabilityDiagnostic> {
        software_adapter_diag(&self.adapter_info)
    }

    /// First reported device loss; the context is unusable once this is `Some`.
    pub fn device_lost_reason(&self) -> Option<String> {
        lock_recovering(&self.device_lost).clone()
    }

    /// First error no error scope captured; this is a bug or OOM report, not a device loss.
    pub fn first_uncaptured_error(&self) -> Option<String> {
        let first = lock_recovering(&self.uncaptured_error);
        first.as_ref().map(|error| error.message.clone())
    }

    /// Forgets a refused allocation, which leaves the device usable, and returns its message; the caller must drop every texture and buffer created since.
    pub(super) fn take_out_of_memory(&self) -> Option<String> {
        if self.device_lost_reason().is_some() {
            return None;
        }
        let mut first = lock_recovering(&self.uncaptured_error);
        first
            .take_if(|error| error.out_of_memory)
            .map(|error| error.message)
    }

    pub(super) fn memory(&self) -> &DeviceMemory {
        &self.memory
    }

    pub fn vram_budget(&self) -> &GpuVramBudget {
        &self.vram_budget
    }

    pub fn submissions(&self) -> &SubmissionTracker {
        &self.submissions
    }

    /// Every production submission goes through here, so that [`Self::submissions`] sees it retire.
    pub fn submit(
        &self,
        commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
    ) -> Option<wgpu::SubmissionIndex> {
        crate::perf::count(crate::perf::Counter::GpuSubmissions, 1);
        let submission = self.queue.submit(commands);
        let epoch = self.submissions.close_epoch();
        let submissions = self.submissions.clone();
        self.queue
            .on_submitted_work_done(move || submissions.retire(epoch));
        submission
    }

    /// Creates a buffer whose bytes are reserved against the VRAM budget before allocation.
    pub fn create_buffer(&self, desc: &wgpu::BufferDescriptor<'_>) -> DesignResult<BudgetedBuffer> {
        let reservation =
            reserve_buffer(&self.vram_budget, desc.size, self.limits.max_buffer_size)?;
        Ok(BudgetedBuffer {
            buffer: self.memory.create_buffer(desc),
            reservation,
        })
    }
}

fn reserve_buffer(
    budget: &GpuVramBudget,
    size: u64,
    max_buffer_size: u64,
) -> DesignResult<VramReservation> {
    if size > max_buffer_size {
        return Err(DesignError::LimitExceeded {
            limit: BUFFER_LIMIT,
            actual: size,
            max: max_buffer_size,
        });
    }
    budget.try_reserve(size)
}

/// A buffer that keeps its VRAM charge until dropped.
#[derive(Debug)]
pub struct BudgetedBuffer {
    buffer: wgpu::Buffer,
    reservation: VramReservation,
}

impl BudgetedBuffer {
    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    pub fn reserved_bytes(&self) -> u64 {
        self.reservation.bytes()
    }
}

#[derive(Debug)]
struct VramCounters {
    current: AtomicU64,
    peak: AtomicU64,
    cap: u64,
}

/// Shared VRAM accounting; clones observe and charge the same counters.
#[derive(Debug, Clone)]
pub struct GpuVramBudget {
    counters: Arc<VramCounters>,
}

impl GpuVramBudget {
    pub fn new(cap: u64) -> Self {
        Self {
            counters: Arc::new(VramCounters {
                current: AtomicU64::new(0),
                peak: AtomicU64::new(0),
                cap,
            }),
        }
    }

    pub fn for_platform() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let cap = NATIVE_VRAM_BUDGET_BYTES;
        #[cfg(target_arch = "wasm32")]
        let cap = WASM_VRAM_BUDGET_BYTES;
        Self::new(cap)
    }

    pub fn current_bytes(&self) -> u64 {
        self.counters.current.load(Ordering::Acquire)
    }

    pub fn peak_bytes(&self) -> u64 {
        self.counters.peak.load(Ordering::Acquire)
    }

    pub fn limit_bytes(&self) -> u64 {
        self.counters.cap
    }

    /// Reserves `bytes` before the GPU allocation; the returned guard releases them on drop.
    pub fn try_reserve(&self, bytes: u64) -> DesignResult<VramReservation> {
        let counters = &self.counters;
        let mut current = counters.current.load(Ordering::Acquire);
        loop {
            let next = match current.checked_add(bytes) {
                Some(next) if next <= counters.cap => next,
                attempted => return Err(self.exceeded(attempted.unwrap_or(u64::MAX))),
            };
            match counters.current.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    counters.peak.fetch_max(next, Ordering::AcqRel);
                    crate::perf::count(crate::perf::Counter::PeakVramBytes, next);
                    return Ok(VramReservation {
                        counters: Arc::clone(counters),
                        bytes,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    pub(super) fn exceeded(&self, actual: u64) -> DesignError {
        DesignError::LimitExceeded {
            limit: VRAM_LIMIT,
            actual,
            max: self.counters.cap,
        }
    }
}

/// RAII charge against a [`GpuVramBudget`].
#[derive(Debug)]
pub struct VramReservation {
    counters: Arc<VramCounters>,
    bytes: u64,
}

impl VramReservation {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for VramReservation {
    fn drop(&mut self) {
        self.counters
            .current
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug)]
struct SubmissionState {
    open: AtomicU64,
    retired: AtomicU64,
    /// Peak weighted texel ops seen in a single submission since the last reset.
    max_texels: AtomicU64,
    /// Charges whose owner is gone while the GPU may still use the memory.
    orphans: Mutex<Vec<(u64, VramReservation)>>,
}

/// Numbers queue submissions, so that memory is released only once the GPU is done with it; clones share one count.
#[derive(Debug, Clone)]
pub struct SubmissionTracker {
    state: Arc<SubmissionState>,
}

impl Default for SubmissionTracker {
    fn default() -> Self {
        Self {
            state: Arc::new(SubmissionState {
                open: AtomicU64::new(1),
                retired: AtomicU64::new(0),
                max_texels: AtomicU64::new(0),
                orphans: Mutex::default(),
            }),
        }
    }
}

impl SubmissionTracker {
    /// Epoch of the latest submission, or 0 before the first one.
    pub fn submitted(&self) -> u64 {
        self.state.open.load(Ordering::Acquire).saturating_sub(1)
    }

    /// Every submission up to this epoch has left the GPU.
    pub fn retired(&self) -> u64 {
        self.state.retired.load(Ordering::Acquire)
    }

    pub(super) fn record_texels(&self, texels: u64) {
        self.state.max_texels.fetch_max(texels, Ordering::AcqRel);
    }

    /// Peak weighted texel ops submitted in one batch since the previous call.
    pub fn take_max_texels(&self) -> u64 {
        self.state.max_texels.swap(0, Ordering::AcqRel)
    }

    /// Call it only after the queue took the commands, or an earlier callback could retire them.
    pub(super) fn close_epoch(&self) -> u64 {
        self.state.open.fetch_add(1, Ordering::AcqRel)
    }

    pub(super) fn retire(&self, epoch: u64) {
        self.state.retired.fetch_max(epoch, Ordering::AcqRel);
        let retired = self.retired();
        lock_recovering(&self.state.orphans).retain(|(last_use, _)| *last_use > retired);
    }

    /// Releases `charge` once `epoch` has retired, which may be at once.
    pub(super) fn release_after(&self, epoch: u64, charge: VramReservation) {
        // Read under the lock, so that a concurrent retirement cannot miss the new entry.
        let mut orphans = lock_recovering(&self.state.orphans);
        if epoch > self.retired() {
            orphans.push((epoch, charge));
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::raster::gpu) fn assert_limit<T: std::fmt::Debug>(
        result: DesignResult<T>,
        name: &str,
        attempted: u64,
        cap: u64,
    ) {
        match result {
            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                assert_eq!((limit, actual, max), (name, attempted, cap));
            }
            other => panic!("expected LimitExceeded for {name}, got {other:?}"),
        }
    }

    #[test]
    fn budget_accepts_the_cap_rejects_one_more_and_releases_on_drop() {
        let budget = GpuVramBudget::new(100);
        let shared = budget.clone();
        let first = budget.try_reserve(60).unwrap();
        let second = shared.try_reserve(40).unwrap();
        assert_eq!((first.bytes(), second.bytes()), (60, 40));
        assert_eq!(budget.current_bytes(), 100);
        assert_limit(budget.try_reserve(1), VRAM_LIMIT, 101, 100);
        assert_limit(budget.try_reserve(u64::MAX), VRAM_LIMIT, u64::MAX, 100);
        assert_eq!(budget.current_bytes(), 100);
        drop(first);
        assert_eq!(shared.current_bytes(), 40);
        drop(second);
        assert_eq!((budget.current_bytes(), budget.peak_bytes()), (0, 100));
        assert_eq!(budget.limit_bytes(), 100);
    }

    #[test]
    fn concurrent_reservations_never_exceed_the_cap() {
        const THREADS: usize = 8;
        let budget = GpuVramBudget::new(50);
        let barrier = std::sync::Barrier::new(THREADS);
        let held: Vec<VramReservation> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        (0..20)
                            .filter_map(|_| budget.try_reserve(1).ok())
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect()
        });
        assert_eq!(held.len(), 50);
        assert_eq!((budget.current_bytes(), budget.peak_bytes()), (50, 50));
        drop(held);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn buffer_reservation_enforces_device_and_budget_limits() {
        let budget = GpuVramBudget::new(100);
        assert_limit(reserve_buffer(&budget, 65, 64), BUFFER_LIMIT, 65, 64);
        assert_eq!(budget.peak_bytes(), 0);
        let held = reserve_buffer(&budget, 64, 64).unwrap();
        assert_limit(reserve_buffer(&budget, 37, 64), VRAM_LIMIT, 101, 100);
        drop(held);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn orphaned_charges_last_until_their_epoch_retires() {
        let (budget, submissions) = (GpuVramBudget::new(100), SubmissionTracker::default());
        assert_eq!((submissions.submitted(), submissions.retired()), (0, 0));
        submissions.release_after(0, budget.try_reserve(10).unwrap());
        assert_eq!(budget.current_bytes(), 0, "never submitted");

        let [first, second] = [(); 2].map(|()| submissions.close_epoch());
        assert_eq!((first, second, submissions.submitted()), (1, 2, 2));
        submissions.release_after(first, budget.try_reserve(20).unwrap());
        submissions.release_after(second, budget.try_reserve(30).unwrap());
        assert_eq!(budget.current_bytes(), 50);
        submissions.retire(first);
        assert_eq!(budget.current_bytes(), 30);
        submissions.retire(second);
        submissions.retire(first);
        assert_eq!((budget.current_bytes(), submissions.retired()), (0, 2));
    }

    #[test]
    fn message_slot_keeps_the_first_message_and_survives_poisoning() {
        let slot = MessageSlot::default();
        let poisoner = Arc::clone(&slot);
        std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison the slot");
        })
        .join()
        .unwrap_err();
        assert!(slot.is_poisoned());
        record_first(&slot, "first".to_owned());
        record_first(&slot, "second".to_owned());
        assert_eq!(lock_recovering(&slot).as_deref(), Some("first"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn devices_get_the_adapters_texture_edge_up_to_the_largest_frame() {
        let of = |max_texture_dimension_2d| wgpu::Limits {
            max_texture_dimension_2d,
            ..wgpu::Limits::default()
        };
        for (adapter, expected) in [
            (4096, 4096),
            (8192, 8192),
            (16_384, 16_384),
            (32_768, 16_384),
        ] {
            assert_eq!(required_limits(&of(adapter)), of(expected));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn asking_for_the_instance_never_waits_for_a_hung_release() {
        let _hung = lock_recovering(&INSTANCE);
        assert!(instance_may_exist());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_lost_device_is_reported_without_polling_it() {
        use super::super::readback::{gpu_or_skip, wait_for_submission};

        let Some(ctx) = gpu_or_skip("a_lost_device_is_reported_without_polling_it") else {
            return;
        };
        ctx.submit([]);
        record_first(&ctx.device_lost, "gone".to_owned());
        record_first(&ctx.uncaptured_error, out_of_memory());
        let error = wait_for_submission(&ctx, None).unwrap_err().to_string();
        assert!(error.contains("GPU device lost: gone"), "{error}");
        // Callbacks run only inside wgpu calls, so a poll would have retired the submission.
        assert_eq!(ctx.submissions().retired(), 0);
        assert_eq!(ctx.take_out_of_memory(), None, "a lost device cannot retry");
    }

    fn out_of_memory() -> UncapturedError {
        let source = "full".into();
        wgpu::Error::OutOfMemory { source }.into()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn only_a_first_error_about_memory_is_forgotten() {
        let Some(ctx) = super::super::readback::gpu_or_skip("only_a_first_error_about_memory")
        else {
            return;
        };
        let invalid = || UncapturedError {
            message: "invalid".to_owned(),
            out_of_memory: false,
        };
        record_first(&ctx.uncaptured_error, out_of_memory());
        record_first(&ctx.uncaptured_error, invalid());
        let reason = Some("GPU out of memory: full".to_owned());
        assert_eq!(ctx.take_out_of_memory(), reason);
        assert_eq!(ctx.first_uncaptured_error(), None);
        record_first(&ctx.uncaptured_error, invalid());
        record_first(&ctx.uncaptured_error, out_of_memory());
        assert_eq!(ctx.take_out_of_memory(), None);
        assert_eq!(ctx.first_uncaptured_error().as_deref(), Some("invalid"));
    }

    #[test]
    fn only_a_cpu_adapter_yields_the_software_diagnostic() {
        let mut info = wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan);
        info.name = "llvmpipe".to_owned();
        let diagnostic = software_adapter_diag(&info).unwrap();
        assert_eq!(diagnostic.code, "GpuSoftwareAdapter");
        assert!(diagnostic.message.contains("llvmpipe"));
        info.device_type = wgpu::DeviceType::DiscreteGpu;
        assert_eq!(software_adapter_diag(&info), None);
    }
}
