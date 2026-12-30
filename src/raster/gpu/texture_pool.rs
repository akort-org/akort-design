//! Texture keys and the budgeted pool that recycles their textures.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::device::{
    DeviceMemory, GpuContext, GpuVramBudget, SubmissionTracker, VramReservation, lock_recovering,
};
use crate::error::{DesignError, DesignResult};

const TEXTURE_DIMENSION_LIMIT: &str = "MAX_GPU_TEXTURE_DIMENSION";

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

/// Last GPU work that may use an idle texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastUse {
    /// Commands of the open recording, which have no epoch yet.
    Recorded,
    Submitted(u64),
}

#[derive(Debug)]
struct IdleEntry<T> {
    key: TextureKey,
    resource: T,
    reservation: VramReservation,
    last_use: LastUse,
}

/// `entries` is ordered oldest first.
#[derive(Debug)]
struct IdleState<T> {
    entries: VecDeque<IdleEntry<T>>,
    recording: bool,
}

impl<T> IdleState<T> {
    /// Uploads submit while commands are being recorded, so those get their epoch only here.
    fn resolve_recorded(&mut self, epoch: u64) {
        for entry in &mut self.entries {
            if entry.last_use == LastUse::Recorded {
                entry.last_use = LastUse::Submitted(epoch);
            }
        }
    }
}

#[derive(Debug)]
struct PoolShared<T> {
    idle: Mutex<IdleState<T>>,
    /// Bytes of all textures of the pool, idle or not.
    bytes: AtomicU64,
    /// Count of all live textures in the pool, idle or leased.
    live: AtomicU64,
    submissions: SubmissionTracker,
}

impl<T> PoolShared<T> {
    fn is_retired(&self, entry: &IdleEntry<T>) -> bool {
        matches!(entry.last_use, LastUse::Submitted(epoch) if epoch <= self.submissions.retired())
    }
}

impl<T> Drop for PoolShared<T> {
    /// The GPU may still use the textures of a pool that is gone, so their charges outlive it.
    fn drop(&mut self) {
        let next_epoch = self.submissions.submitted().saturating_add(1);
        for entry in std::mem::take(&mut lock_recovering(&self.idle).entries) {
            let epoch = match entry.last_use {
                LastUse::Recorded => next_epoch,
                LastUse::Submitted(epoch) => epoch,
            };
            self.submissions.release_after(epoch, entry.reservation);
        }
    }
}

/// GPU-independent pool accounting; memory the GPU may still use is never evicted.
#[derive(Debug)]
struct PoolCore<T> {
    shared: Arc<PoolShared<T>>,
    budget: GpuVramBudget,
}

impl<T: Clone> PoolCore<T> {
    fn new(budget: GpuVramBudget, submissions: SubmissionTracker) -> Self {
        let idle = Mutex::new(IdleState {
            entries: VecDeque::new(),
            recording: false,
        });
        Self {
            shared: Arc::new(PoolShared {
                idle,
                bytes: AtomicU64::new(0),
                live: AtomicU64::new(0),
                submissions,
            }),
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
                self.shared.bytes.fetch_add(bytes, Ordering::AcqRel);
                self.shared.live.fetch_add(1, Ordering::AcqRel);
                (create(), reservation)
            }
        };
        Ok(PoolLease {
            key,
            resource,
            reservation: Some(reservation),
            home: Arc::downgrade(&self.shared),
            submissions: self.shared.submissions.clone(),
        })
    }

    /// Safe even for a texture still in use, because the queue runs its next use after that one.
    fn take_idle(&self, key: &TextureKey) -> Option<IdleEntry<T>> {
        let mut idle = lock_recovering(&self.shared.idle);
        let index = idle.entries.iter().rposition(|entry| entry.key == *key)?;
        idle.entries.remove(index)
    }

    fn take_oldest_retired(&self) -> Option<IdleEntry<T>> {
        let mut idle = lock_recovering(&self.shared.idle);
        let is_retired = |entry: &IdleEntry<T>| self.shared.is_retired(entry);
        let index = idle.entries.iter().position(is_retired)?;
        let entry = idle.entries.remove(index)?;
        let bytes = entry.reservation.bytes();
        self.shared.bytes.fetch_sub(bytes, Ordering::AcqRel);
        self.shared.live.fetch_sub(1, Ordering::AcqRel);
        Some(entry)
    }

    fn reserve_evicting(&self, bytes: u64) -> DesignResult<VramReservation> {
        let original = match self.budget.try_reserve(bytes) {
            Ok(reservation) => return Ok(reservation),
            Err(error) => error,
        };
        while let Some(evicted) = self.take_oldest_retired() {
            drop(evicted);
            if let Ok(reservation) = self.budget.try_reserve(bytes) {
                return Ok(reservation);
            }
        }
        Err(original)
    }

    fn trim(&self) {
        while let Some(evicted) = self.take_oldest_retired() {
            drop(evicted);
        }
    }

    /// Evicts idle textures until a new one of `key` keeps the pool within `limit` and the budget within its cap; `false` when some that must go are still in use.
    fn make_room(&self, key: &TextureKey, limit: u64) -> bool {
        let is_idle = || {
            let idle = lock_recovering(&self.shared.idle);
            idle.entries.iter().any(|entry| entry.key == *key)
        };
        if is_idle() {
            return true;
        }
        let needed = key.byte_size().unwrap_or(u64::MAX);
        let fits = || {
            let pooled = self.shared.bytes.load(Ordering::Acquire);
            pooled.saturating_add(needed) <= limit
                && self.budget.current_bytes().saturating_add(needed) <= self.budget.limit_bytes()
        };
        while !fits() {
            if self.take_oldest_retired().is_none() {
                return self.idle_count() == 0;
            }
        }
        true
    }

    fn idle_count(&self) -> usize {
        lock_recovering(&self.shared.idle).entries.len()
    }

    fn live_count(&self) -> u64 {
        self.shared.live.load(Ordering::Acquire)
    }

    fn begin_recording(&self) {
        lock_recovering(&self.shared.idle).recording = true;
    }

    fn recording_submitted(&self) {
        let epoch = self.shared.submissions.submitted();
        lock_recovering(&self.shared.idle).resolve_recorded(epoch);
    }

    fn end_recording(&self) {
        let epoch = self.shared.submissions.submitted();
        let mut idle = lock_recovering(&self.shared.idle);
        idle.resolve_recorded(epoch);
        idle.recording = false;
    }
}

#[derive(Debug)]
struct PoolLease<T: Clone> {
    key: TextureKey,
    resource: T,
    reservation: Option<VramReservation>,
    home: Weak<PoolShared<T>>,
    submissions: SubmissionTracker,
}

impl<T: Clone> Drop for PoolLease<T> {
    fn drop(&mut self) {
        let Some(reservation) = self.reservation.take() else {
            return;
        };
        let submitted = self.submissions.submitted();
        let Some(home) = self.home.upgrade() else {
            self.submissions.release_after(submitted, reservation);
            return;
        };
        let mut idle = lock_recovering(&home.idle);
        let last_use = if idle.recording {
            LastUse::Recorded
        } else {
            LastUse::Submitted(submitted)
        };
        idle.entries.push_back(IdleEntry {
            key: self.key,
            resource: self.resource.clone(),
            reservation,
            last_use,
        });
    }
}

/// Recycles textures by exact [`TextureKey`]; idle ones stay charged until evicted or trimmed, which has to wait for the GPU to be done with them.
#[derive(Debug)]
pub struct TexturePool {
    core: PoolCore<wgpu::Texture>,
    memory: DeviceMemory,
    max_dimension: u32,
}

impl TexturePool {
    pub fn new(context: &GpuContext) -> Self {
        Self {
            core: PoolCore::new(context.vram_budget().clone(), context.submissions().clone()),
            memory: context.memory().clone(),
            max_dimension: context.limits.max_texture_dimension_2d,
        }
    }

    /// Reused textures hold stale contents, so the first pass on them must use `LoadOp::Clear`.
    pub fn acquire(&self, key: TextureKey) -> DesignResult<PooledTexture> {
        key.validate(self.max_dimension)?;
        let lease = self.core.acquire(key, || {
            self.memory.create_texture("akort-pooled-texture", key)
        })?;
        crate::perf::count(crate::perf::Counter::PeakSurfaces, self.core.live_count());
        Ok(PooledTexture {
            lease: Arc::new(lease),
        })
    }

    /// Drops the idle textures the GPU is done with and releases their VRAM charge.
    pub fn trim(&self) {
        self.core.trim();
    }

    /// Evicts idle textures, unless one of them is a `key`, until a new one keeps the pool within `limit` bytes; `false` when the GPU still has to finish with some of them.
    pub(super) fn make_room(&self, key: &TextureKey, limit: u64) -> bool {
        self.core.make_room(key, limit)
    }

    /// From here on, returned textures count as used by commands that are not submitted yet.
    pub(super) fn begin_recording(&self) {
        self.core.begin_recording();
    }

    /// Call it right after submitting what was recorded; the recording goes on.
    pub(super) fn recording_submitted(&self) {
        self.core.recording_submitted();
    }

    /// Commands that are still not submitted must never be.
    pub(super) fn end_recording(&self) {
        self.core.end_recording();
    }

    pub fn idle_count(&self) -> usize {
        self.core.idle_count()
    }

    pub fn live_count(&self) -> u64 {
        self.core.live_count()
    }
}

/// A leased texture that returns to its pool, still charged, when its last clone is dropped.
#[derive(Debug, Clone)]
pub struct PooledTexture {
    lease: Arc<PoolLease<wgpu::Texture>>,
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
    use super::super::WASM_VRAM_BUDGET_BYTES;
    use super::super::device::VRAM_LIMIT;
    use super::super::device::tests::assert_limit;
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

    /// A pool on a queue that never got any work.
    fn untracked_pool<T: Clone>(budget: &GpuVramBudget) -> PoolCore<T> {
        PoolCore::new(budget.clone(), SubmissionTracker::default())
    }

    /// The textures of one replay frame.
    fn frame_keys(width: u32, height: u32) -> [TextureKey; 3] {
        use wgpu::TextureUsages as Usage;
        let sampled = ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC;
        [
            (PoolTextureFormat::Rgba8Unorm, 4, sampled),
            (PoolTextureFormat::Rgba8Unorm, 1, sampled | Usage::COPY_DST),
            (PoolTextureFormat::Depth24PlusStencil8, 4, ATTACHMENT),
        ]
        .map(|(format, sample_count, usage)| TextureKey {
            width,
            height,
            format,
            sample_count,
            usage,
        })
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
        let pool = untracked_pool(&GpuVramBudget::new(100));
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
        let pool = untracked_pool(&budget);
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
        let pool = untracked_pool(&budget);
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
        let pool = untracked_pool(&budget);
        let held = pool.acquire(key(50, 1), || 1_u32).unwrap();
        drop(pool.acquire(key(20, 1), || 2).unwrap());
        let result = pool.acquire(key(60, 1), || panic!("must not create without a charge"));
        assert_limit(result, VRAM_LIMIT, 130, 100);
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 50));
        drop(held);
    }

    #[test]
    fn textures_the_gpu_may_still_use_are_never_evicted_to_make_room() {
        const CAP: u64 = WASM_VRAM_BUDGET_BYTES;
        const FRAME: u64 = 1600 * 1600 * (16 + 4 + 32);
        let (budget, submissions) = (GpuVramBudget::new(CAP), SubmissionTracker::default());
        let pool = PoolCore::new(budget.clone(), submissions.clone());
        pool.begin_recording();
        let frame = |[width, height]: [u32; 2]| {
            let keys = frame_keys(width, height);
            keys.map(|key| pool.acquire(key, || key).unwrap())
        };
        let root = frame([1600, 1600]);
        drop(frame([1600, 1600]));
        assert_eq!((pool.idle_count(), budget.current_bytes()), (3, 2 * FRAME));

        // The next isolated layer differs in size, so it cannot reuse the textures of the last one.
        let [color, ..] = frame_keys(1600, 1599);
        let needed = 2 * FRAME + color.byte_size().unwrap();
        assert_eq!(needed, 307_174_400);
        let assert_blocked = |state: &str| {
            pool.trim();
            let blocked = pool.acquire(color, || panic!("{state}: must not create"));
            assert_limit(blocked, VRAM_LIMIT, needed, CAP);
            assert_eq!(pool.idle_count(), 3, "{state}");
            assert_eq!(budget.current_bytes(), 2 * FRAME, "{state}");
        };
        assert_blocked("recorded");
        // An image upload has its own submission, which says nothing about the open commands.
        submissions.retire(submissions.close_epoch());
        assert_blocked("recorded, with an upload retired");
        let epoch = submissions.close_epoch();
        pool.recording_submitted();
        assert_blocked("submitted");
        drop(frame([1600, 1600]));
        pool.recording_submitted();
        assert_blocked("reused by exact key");

        submissions.retire(epoch);
        let layer = frame([1600, 1599]);
        assert_eq!(layer[0].key, color);
        assert!(budget.peak_bytes() <= CAP);
        drop((root, layer));
    }

    #[test]
    fn eviction_and_trim_skip_unretired_entries_but_take_retired_ones_behind_them() {
        let (budget, submissions) = (GpuVramBudget::new(100), SubmissionTracker::default());
        let pool = PoolCore::new(budget.clone(), submissions.clone());
        let leases = [20, 30, 40].map(|w| pool.acquire(key(w, 1), || w).unwrap());
        let [never_used, first, second] = leases;
        drop(never_used);
        let epoch = submissions.close_epoch();
        drop(first);
        submissions.close_epoch();
        drop(second);

        let made_room = pool.acquire(key(25, 1), || 25).unwrap();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (2, 95));
        submissions.retire(epoch);
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (1, 65));
        let survivor = pool.acquire(key(40, 1), || panic!("must still be idle"));
        assert_eq!(survivor.unwrap().resource, 40);

        submissions.retire(submissions.submitted());
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 25));
        drop([10, 11].map(|w| pool.acquire(key(w, 1), || w).unwrap()));
        lock_recovering(&pool.shared.idle).entries[0].last_use = LastUse::Recorded;
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (1, 35));
        drop(made_room);
    }

    #[test]
    fn idle_textures_leave_only_for_new_ones_that_take_the_pool_over_its_limit() {
        let (budget, submissions) = (GpuVramBudget::new(100), SubmissionTracker::default());
        let _elsewhere = budget.try_reserve(20).unwrap();
        let pool = PoolCore::new(budget.clone(), submissions.clone());
        let _held = pool.acquire(key(10, 1), || 10).unwrap();
        for width in [20, 25] {
            drop(pool.acquire(key(width, 1), || width).unwrap());
        }
        let epoch = submissions.close_epoch();
        let last = pool.acquire(key(5, 1), || 5).unwrap();
        submissions.close_epoch();
        drop(last);
        assert_eq!((pool.idle_count(), budget.current_bytes()), (3, 80));
        // What the budget holds elsewhere does not count, and an idle texture of the same key needs no room.
        assert!(pool.make_room(&key(15, 1), 75));
        assert!(pool.make_room(&key(20, 1), 0));
        assert_eq!(pool.idle_count(), 3);
        submissions.retire(epoch);
        assert!(pool.make_room(&key(15, 1), 55));
        assert_eq!((pool.idle_count(), budget.current_bytes()), (2, 60));
        assert!(!pool.make_room(&key(15, 1), 20));
        assert_eq!(pool.idle_count(), 1, "still in use");
        submissions.retire(submissions.submitted());
        assert!(pool.make_room(&key(70, 1), 1000));
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 30));
        assert!(pool.make_room(&key(500, 1), 20), "nothing is left to evict");
    }

    #[test]
    fn an_aborted_recording_and_leases_that_outlive_it_need_no_further_submission() {
        let (budget, submissions) = (GpuVramBudget::new(100), SubmissionTracker::default());
        let pool = PoolCore::new(budget.clone(), submissions.clone());
        pool.begin_recording();
        let [inside, outside] = [10, 20].map(|w| pool.acquire(key(w, 1), || w).unwrap());
        drop(inside);
        let epoch = submissions.close_epoch();
        pool.end_recording();
        drop(outside);
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (2, 30));
        submissions.retire(epoch);
        pool.trim();
        assert_eq!((pool.idle_count(), budget.current_bytes()), (0, 0));
    }

    #[test]
    fn charges_of_textures_in_flight_outlive_their_pool() {
        let (budget, submissions) = (GpuVramBudget::new(100), SubmissionTracker::default());
        let pool = PoolCore::new(budget.clone(), submissions.clone());
        let [idle, leased] = [10, 20].map(|w| pool.acquire(key(w, 1), || w).unwrap());
        let epoch = submissions.close_epoch();
        drop(idle);
        drop(pool);
        assert_eq!(budget.current_bytes(), 30);
        drop(leased);
        assert_eq!(budget.current_bytes(), 30);
        submissions.retire(epoch);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn lease_outliving_its_pool_frees_the_resource_and_the_charge() {
        let budget = GpuVramBudget::new(100);
        let resource = Arc::new(());
        let pool = untracked_pool(&budget);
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
