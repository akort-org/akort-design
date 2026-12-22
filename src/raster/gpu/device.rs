use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

#[cfg(not(target_arch = "wasm32"))]
use super::NATIVE_VRAM_BUDGET_BYTES;
#[cfg(target_arch = "wasm32")]
use super::WASM_VRAM_BUDGET_BYTES;
use crate::error::{DesignError, DesignResult};
use crate::ir::CapabilityDiagnostic;

const VRAM_LIMIT: &str = "MAX_GPU_VRAM_BYTES";
const BUFFER_LIMIT: &str = "MAX_GPU_BUFFER_BYTES";
const TEXTURE_DIMENSION_LIMIT: &str = "MAX_GPU_TEXTURE_DIMENSION";

type MessageSlot = Arc<Mutex<Option<String>>>;

fn lock_recovering<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn record_first(slot: &Mutex<Option<String>>, message: String) {
    let mut guard = lock_recovering(slot);
    if guard.is_none() {
        *guard = Some(message);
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

/// Never dropped, because the Vulkan loader can crash while threads create and destroy instances.
#[cfg(not(target_arch = "wasm32"))]
static INSTANCE: std::sync::OnceLock<wgpu::Instance> = std::sync::OnceLock::new();

/// Held while a native context is set up, because drivers can crash when threads enumerate adapters at once.
#[cfg(not(target_arch = "wasm32"))]
static CONTEXT_SETUP: Mutex<()> = Mutex::new(());

/// Returns the wgpu instance, shared by the whole process on native targets, and rejects builds without a backend instead of letting wgpu panic.
pub fn create_instance() -> DesignResult<wgpu::Instance> {
    if wgpu::Instance::enabled_backend_features().is_empty() {
        return Err(DesignError::UnsupportedFeature(
            "no wgpu backend is compiled in for this target platform".to_owned(),
        ));
    }
    let create = || wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    #[cfg(not(target_arch = "wasm32"))]
    let instance = INSTANCE.get_or_init(create).clone();
    #[cfg(target_arch = "wasm32")]
    let instance = create();
    Ok(instance)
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
    uncaptured_error: MessageSlot,
    vram_budget: GpuVramBudget,
}

impl GpuContext {
    /// Concurrent native callers must use [`Self::new_headless_blocking`], which serializes the setup.
    pub async fn new_headless_async() -> DesignResult<Self> {
        Self::init(create_instance()?, None).await
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_headless_blocking() -> DesignResult<Self> {
        let _setup = lock_recovering(&CONTEXT_SETUP);
        futures_executor::block_on(Self::new_headless_async())
    }

    /// `surface` must come from this same `instance`; use [`create_instance`] to build it.
    #[cfg(target_arch = "wasm32")]
    pub async fn new_for_surface_async(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
    ) -> DesignResult<Self> {
        Self::init(instance, Some(surface)).await
    }

    async fn init(
        instance: wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'_>>,
    ) -> DesignResult<Self> {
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
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits::default(),
                ..Default::default()
            })
            .await
            .map_err(|error| {
                DesignError::Render(format!(
                    "GPU device request failed on adapter `{}`: {error}",
                    adapter_info.name
                ))
            })?;

        let uncaptured_error = MessageSlot::default();
        let error_slot = Arc::clone(&uncaptured_error);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            record_first(&error_slot, describe_gpu_error(&error));
        }));

        let device_lost = MessageSlot::default();
        let lost_slot = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |reason, message| {
            record_first(&lost_slot, format!("{reason:?}: {message}"));
        });

        let limits = device.limits();
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            adapter_info,
            limits,
            device_lost,
            uncaptured_error,
            vram_budget: GpuVramBudget::for_platform(),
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
        lock_recovering(&self.uncaptured_error).clone()
    }

    pub fn vram_budget(&self) -> &GpuVramBudget {
        &self.vram_budget
    }

    /// Creates a buffer whose bytes are reserved against the VRAM budget before allocation.
    pub fn create_buffer(&self, desc: &wgpu::BufferDescriptor<'_>) -> DesignResult<BudgetedBuffer> {
        let reservation =
            reserve_buffer(&self.vram_budget, desc.size, self.limits.max_buffer_size)?;
        Ok(BudgetedBuffer {
            buffer: self.device.create_buffer(desc),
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
                    return Ok(VramReservation {
                        counters: Arc::clone(counters),
                        bytes,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn exceeded(&self, actual: u64) -> DesignError {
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

/// The only texture formats the GPU renderer may allocate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PoolTextureFormat {
    Rgba8Unorm,
    R8Unorm,
    R16Float,
    Rg16Float,
    Rgba16Sint,
    Depth24PlusStencil8,
}

impl PoolTextureFormat {
    pub fn to_wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
            Self::R8Unorm => wgpu::TextureFormat::R8Unorm,
            Self::R16Float => wgpu::TextureFormat::R16Float,
            Self::Rg16Float => wgpu::TextureFormat::Rg16Float,
            Self::Rgba16Sint => wgpu::TextureFormat::Rgba16Sint,
            Self::Depth24PlusStencil8 => wgpu::TextureFormat::Depth24PlusStencil8,
        }
    }

    /// Budgeted bytes per sample; depth-stencil counts as 8 because drivers back it with D32S8.
    pub fn bytes_per_sample(self) -> u64 {
        match self {
            Self::R8Unorm => 1,
            Self::R16Float => 2,
            Self::Rgba8Unorm | Self::Rg16Float => 4,
            Self::Rgba16Sint | Self::Depth24PlusStencil8 => 8,
        }
    }
}

/// Identity of a pooled texture; only an exact match is ever reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureKey {
    pub width: u32,
    pub height: u32,
    pub format: PoolTextureFormat,
    pub sample_count: u32,
    pub usage: wgpu::TextureUsages,
}

impl TextureKey {
    /// Budgeted size in bytes, or `None` when it does not fit in a `u64`.
    pub fn byte_size(&self) -> Option<u64> {
        u64::from(self.width)
            .checked_mul(u64::from(self.height))?
            .checked_mul(self.format.bytes_per_sample())?
            .checked_mul(u64::from(self.sample_count))
    }

    /// Applies the WebGPU texture creation rules so no invalid descriptor reaches the device.
    pub fn validate(&self, max_dimension: u32) -> DesignResult<()> {
        if self.width == 0 || self.height == 0 {
            return Err(DesignError::InvalidParams(format!(
                "GPU texture dimensions must be non-zero, got {}x{}",
                self.width, self.height
            )));
        }
        let largest = self.width.max(self.height);
        if largest > max_dimension {
            return Err(DesignError::LimitExceeded {
                limit: TEXTURE_DIMENSION_LIMIT,
                actual: u64::from(largest),
                max: u64::from(max_dimension),
            });
        }
        let features = self
            .format
            .to_wgpu()
            .guaranteed_format_features(wgpu::Features::empty());
        if !matches!(self.sample_count, 1 | 4)
            || !features.flags.sample_count_supported(self.sample_count)
        {
            return Err(DesignError::UnsupportedFeature(format!(
                "GPU texture format {:?} does not support sample count {}",
                self.format, self.sample_count
            )));
        }
        if self.usage.is_empty() || !features.allowed_usages.contains(self.usage) {
            return Err(self.unsupported_usage("is not allowed for this format"));
        }
        let transient = wgpu::TextureUsages::TRANSIENT_ATTACHMENT;
        if self.usage.contains(transient)
            && self.usage != transient | wgpu::TextureUsages::RENDER_ATTACHMENT
        {
            return Err(self.unsupported_usage("must pair transient with render attachment only"));
        }
        if self.sample_count > 1
            && (!self.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
                || self.usage.contains(wgpu::TextureUsages::STORAGE_BINDING))
        {
            return Err(self.unsupported_usage(
                "must include render attachment and exclude storage when multisampled",
            ));
        }
        Ok(())
    }

    fn unsupported_usage(&self, rule: &str) -> DesignError {
        DesignError::UnsupportedFeature(format!(
            "GPU texture usage {:?} for {:?} x{} {rule}",
            self.usage, self.format, self.sample_count
        ))
    }
}

#[derive(Debug)]
struct IdleEntry<T> {
    key: TextureKey,
    resource: T,
    reservation: VramReservation,
}

type IdleList<T> = Mutex<VecDeque<IdleEntry<T>>>;

/// GPU-independent pool accounting; the idle list is ordered oldest first.
#[derive(Debug)]
struct PoolCore<T> {
    idle: Arc<IdleList<T>>,
    budget: GpuVramBudget,
}

impl<T: Clone> PoolCore<T> {
    fn new(budget: GpuVramBudget) -> Self {
        Self {
            idle: Arc::new(Mutex::new(VecDeque::new())),
            budget,
        }
    }

    fn acquire(&self, key: TextureKey, create: impl FnOnce() -> T) -> DesignResult<PoolLease<T>> {
        let (resource, reservation) = match self.take_idle(&key) {
            Some(entry) => (entry.resource, entry.reservation),
            None => {
                let bytes = key
                    .byte_size()
                    .ok_or_else(|| self.budget.exceeded(u64::MAX))?;
                let reservation = self.reserve_evicting(bytes)?;
                (create(), reservation)
            }
        };
        Ok(PoolLease {
            key,
            resource,
            reservation: Some(reservation),
            home: Arc::downgrade(&self.idle),
        })
    }

    fn take_idle(&self, key: &TextureKey) -> Option<IdleEntry<T>> {
        let mut idle = lock_recovering(&self.idle);
        let index = idle.iter().rposition(|entry| entry.key == *key)?;
        idle.remove(index)
    }

    fn pop_oldest(&self) -> Option<IdleEntry<T>> {
        lock_recovering(&self.idle).pop_front()
    }

    fn reserve_evicting(&self, bytes: u64) -> DesignResult<VramReservation> {
        let original = match self.budget.try_reserve(bytes) {
            Ok(reservation) => return Ok(reservation),
            Err(error) => error,
        };
        while let Some(evicted) = self.pop_oldest() {
            drop(evicted);
            if let Ok(reservation) = self.budget.try_reserve(bytes) {
                return Ok(reservation);
            }
        }
        Err(original)
    }

    fn trim(&self) {
        let drained = std::mem::take(&mut *lock_recovering(&self.idle));
        drop(drained);
    }

    fn idle_count(&self) -> usize {
        lock_recovering(&self.idle).len()
    }
}

#[derive(Debug)]
struct PoolLease<T: Clone> {
    key: TextureKey,
    resource: T,
    reservation: Option<VramReservation>,
    home: Weak<IdleList<T>>,
}

impl<T: Clone> Drop for PoolLease<T> {
    fn drop(&mut self) {
        if let (Some(reservation), Some(idle)) = (self.reservation.take(), self.home.upgrade()) {
            lock_recovering(&idle).push_back(IdleEntry {
                key: self.key,
                resource: self.resource.clone(),
                reservation,
            });
        }
    }
}

/// Recycles textures by exact [`TextureKey`]; idle textures stay charged until evicted or trimmed.
#[derive(Debug)]
pub struct TexturePool {
    core: PoolCore<wgpu::Texture>,
    device: wgpu::Device,
    max_dimension: u32,
}

impl TexturePool {
    pub fn new(context: &GpuContext) -> Self {
        Self {
            core: PoolCore::new(context.vram_budget.clone()),
            device: context.device.clone(),
            max_dimension: context.limits.max_texture_dimension_2d,
        }
    }

    /// Reused textures hold stale contents, so the first pass on them must use `LoadOp::Clear`.
    pub fn acquire(&self, key: TextureKey) -> DesignResult<PooledTexture> {
        key.validate(self.max_dimension)?;
        let lease = self.core.acquire(key, || {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("akort-pooled-texture"),
                size: wgpu::Extent3d {
                    width: key.width,
                    height: key.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: key.sample_count,
                dimension: wgpu::TextureDimension::D2,
                format: key.format.to_wgpu(),
                usage: key.usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        })?;
        Ok(PooledTexture { lease })
    }

    /// Drops every idle texture and releases its VRAM charge.
    pub fn trim(&self) {
        self.core.trim();
    }

    pub fn idle_count(&self) -> usize {
        self.core.idle_count()
    }
}

/// A leased texture that returns to its pool, still charged, when dropped.
#[derive(Debug)]
pub struct PooledTexture {
    lease: PoolLease<wgpu::Texture>,
}

impl PooledTexture {
    pub fn texture(&self) -> &wgpu::Texture {
        &self.lease.resource
    }

    pub fn key(&self) -> TextureKey {
        self.lease.key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATTACHMENT: wgpu::TextureUsages = wgpu::TextureUsages::RENDER_ATTACHMENT;
    const FORMATS: [(PoolTextureFormat, u64); 6] = [
        (PoolTextureFormat::Rgba8Unorm, 4),
        (PoolTextureFormat::R8Unorm, 1),
        (PoolTextureFormat::R16Float, 2),
        (PoolTextureFormat::Rg16Float, 4),
        (PoolTextureFormat::Rgba16Sint, 8),
        (PoolTextureFormat::Depth24PlusStencil8, 8),
    ];

    fn key(width: u32, height: u32) -> TextureKey {
        TextureKey {
            width,
            height,
            format: PoolTextureFormat::R8Unorm,
            sample_count: 1,
            usage: ATTACHMENT,
        }
    }

    fn assert_limit<T: std::fmt::Debug>(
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

    #[test]
    fn texture_byte_size_is_checked_for_every_format() {
        for (format, bytes_per_sample) in FORMATS {
            for sample_count in [1, 4] {
                let texture = TextureKey {
                    format,
                    sample_count,
                    ..key(300, 200)
                };
                let expected = 60_000 * bytes_per_sample * u64::from(sample_count);
                assert_eq!(texture.byte_size(), Some(expected), "{texture:?}");
                texture.validate(300).unwrap();
            }
        }
        let huge = TextureKey {
            format: PoolTextureFormat::Rgba16Sint,
            sample_count: 4,
            ..key(u32::MAX, u32::MAX)
        };
        assert_eq!(huge.byte_size(), None);
        let pool = PoolCore::new(GpuVramBudget::new(100));
        let result = pool.acquire(huge, || panic!("must not create on overflow"));
        assert_limit::<PoolLease<u32>>(result, VRAM_LIMIT, u64::MAX, 100);
    }

    #[test]
    fn invalid_texture_keys_are_rejected() {
        for zero in [key(0, 4), key(4, 0)] {
            assert!(matches!(
                zero.validate(64),
                Err(DesignError::InvalidParams(_))
            ));
        }
        key(64, 64).validate(64).unwrap();
        assert_limit(key(65, 1).validate(64), TEXTURE_DIMENSION_LIMIT, 65, 64);
        assert_limit(key(1, 65).validate(64), TEXTURE_DIMENSION_LIMIT, 65, 64);

        let with = |sample_count, usage| TextureKey {
            sample_count,
            usage,
            ..key(4, 4)
        };
        let rgba = |sample_count, usage| TextureKey {
            format: PoolTextureFormat::Rgba8Unorm,
            ..with(sample_count, usage)
        };
        let storage = wgpu::TextureUsages::STORAGE_BINDING;
        rgba(1, storage).validate(64).unwrap();
        for invalid in [
            with(0, ATTACHMENT),
            with(2, ATTACHMENT),
            with(8, ATTACHMENT),
            with(1, wgpu::TextureUsages::empty()),
            with(1, storage),
            with(4, wgpu::TextureUsages::TEXTURE_BINDING),
            with(1, wgpu::TextureUsages::TRANSIENT_ATTACHMENT),
            rgba(4, ATTACHMENT | storage),
        ] {
            assert!(
                matches!(
                    invalid.validate(64),
                    Err(DesignError::UnsupportedFeature(_))
                ),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn pool_reuses_only_exact_keys_and_keeps_idle_entries_charged() {
        let budget = GpuVramBudget::new(100);
        let pool = PoolCore::new(budget.clone());
        drop(pool.acquire(key(10, 1), || 1_u32).unwrap());
        assert_eq!((pool.idle_count(), budget.current_bytes()), (1, 10));

        let other = pool.acquire(key(1, 10), || 2).unwrap();
        assert_eq!((other.resource, budget.current_bytes()), (2, 20));
        let reused = pool
            .acquire(key(10, 1), || panic!("must reuse the idle entry"))
            .unwrap();
        assert_eq!((reused.resource, pool.idle_count()), (1, 0));
        assert_eq!(budget.current_bytes(), 20);

        drop((other, reused));
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 0));
    }

    #[test]
    fn pool_evicts_oldest_idle_entries_until_the_request_fits() {
        let budget = GpuVramBudget::new(100);
        let pool = PoolCore::new(budget.clone());
        let leases = [30, 31, 32].map(|w| pool.acquire(key(w, 1), || w).unwrap());
        for lease in leases {
            drop(lease);
        }
        let large = pool.acquire(key(60, 1), || 60).unwrap();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (1, 92));
        let survivor = pool
            .acquire(key(32, 1), || panic!("newest idle entry must survive"))
            .unwrap();
        assert_eq!(survivor.resource, 32);
        drop((large, survivor));
    }

    #[test]
    fn failed_acquire_returns_the_original_error_after_evicting_everything() {
        let budget = GpuVramBudget::new(100);
        let pool = PoolCore::new(budget.clone());
        let held = pool.acquire(key(50, 1), || 1_u32).unwrap();
        drop(pool.acquire(key(20, 1), || 2).unwrap());
        let result = pool.acquire(key(60, 1), || panic!("must not create without a charge"));
        assert_limit(result, VRAM_LIMIT, 130, 100);
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 50));
        drop(held);
    }

    #[test]
    fn lease_outliving_its_pool_frees_the_resource_and_the_charge() {
        let budget = GpuVramBudget::new(100);
        let resource = Arc::new(());
        let pool = PoolCore::new(budget.clone());
        let lease = pool.acquire(key(10, 1), || Arc::clone(&resource)).unwrap();
        drop(pool);
        assert_eq!(budget.current_bytes(), 10);
        drop(lease);
        assert_eq!(budget.current_bytes(), 0);
        assert_eq!(Arc::strong_count(&resource), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn adapter_acquires_drops_and_reuses_without_gpu_errors() {
        let context = match GpuContext::new_headless_blocking() {
            Ok(context) => context,
            Err(DesignError::UnsupportedFeature(reason)) => {
                let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
                assert!(!required, "AKORT_REQUIRE_GPU=1 but {reason}");
                let skip = format!("SKIP adapter_acquires_drops_and_reuses: {reason}\n");
                // libtest hides `eprintln!` output of passing tests, so write to stderr directly.
                std::io::Write::write_all(&mut std::io::stderr(), skip.as_bytes()).unwrap();
                return;
            }
            Err(error) => panic!("GPU adapter found but initialization failed: {error}"),
        };
        eprintln!("GPU adapter under test: {:?}", context.adapter_info);
        assert_eq!(
            context.is_software_adapter(),
            context.software_adapter_diagnostic().is_some()
        );

        let budget = context.vram_budget().clone();
        let pool = TexturePool::new(&context);
        for (format, _) in FORMATS {
            for sample_count in [1, 4] {
                let texture_key = TextureKey {
                    format,
                    sample_count,
                    ..key(64, 32)
                };
                let lease = pool.acquire(texture_key).unwrap();
                assert_eq!(lease.key(), texture_key);
                let first = lease.texture().clone();
                let charged = budget.current_bytes();
                drop(lease);
                assert_eq!((pool.idle_count(), budget.current_bytes()), (1, charged));
                let reused = pool.acquire(texture_key).unwrap();
                assert_eq!(reused.texture(), &first);
                assert_eq!((pool.idle_count(), budget.current_bytes()), (0, charged));
                drop(reused);
                pool.trim();
                assert_eq!(budget.current_bytes(), 0);
            }
        }

        let buffer = context
            .create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
            .unwrap();
        assert_eq!(
            (buffer.buffer().size(), buffer.reserved_bytes()),
            (256, 256)
        );
        assert_eq!(budget.current_bytes(), 256);
        context
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .unwrap();
        assert_eq!(context.first_uncaptured_error(), None);
        assert_eq!(context.device_lost_reason(), None);
    }
}
