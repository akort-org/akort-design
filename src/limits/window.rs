//! The highest use of a request budget between two points.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{RequestMemoryBudget, RequestMemoryBudgetInner};

/// The windows that are open on one budget; with none open, a reservation pays one atomic load.
#[derive(Debug, Default)]
pub(super) struct OpenWindows {
    count: AtomicUsize,
    peaks: Mutex<Vec<Arc<AtomicUsize>>>,
}

impl OpenWindows {
    fn lock(&self) -> MutexGuard<'_, Vec<Arc<AtomicUsize>>> {
        // A push or a removal is all that happens under the lock, so a panic leaves nothing half done.
        self.peaks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Call it after `current_bytes` rose to `bytes`.
    pub(super) fn note(&self, bytes: usize) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        for peak in self.lock().iter() {
            peak.fetch_max(bytes, Ordering::AcqRel);
        }
    }
}

/// Measures from [`RequestMemoryBudget::open_window`] until it is dropped; windows may nest and overlap.
#[derive(Debug)]
pub struct MemoryWindow {
    inner: Arc<RequestMemoryBudgetInner>,
    peak: Arc<AtomicUsize>,
    start_bytes: usize,
}

impl RequestMemoryBudget {
    /// Starts a measure of its own, which neither sees nor changes [`Self::peak_bytes`].
    pub fn open_window(&self) -> MemoryWindow {
        let inner = Arc::clone(&self.inner);
        let peak = Arc::new(AtomicUsize::new(0));
        {
            let mut peaks = inner.windows.lock();
            peaks.push(Arc::clone(&peak));
            inner.windows.count.store(peaks.len(), Ordering::Release);
        }
        // A read-modify-write, so that every later reservation on another thread sees the count above.
        let start_bytes = inner.current_bytes.fetch_add(0, Ordering::AcqRel);
        peak.fetch_max(start_bytes, Ordering::AcqRel);
        MemoryWindow {
            inner,
            peak,
            start_bytes,
        }
    }
}

impl MemoryWindow {
    /// The most bytes that were reserved at one time since the window opened, those from before included.
    pub fn peak_bytes(&self) -> usize {
        self.peak.load(Ordering::Acquire)
    }

    /// How far the use rose above what was reserved when the window opened.
    pub fn growth_bytes(&self) -> usize {
        self.peak_bytes().saturating_sub(self.start_bytes)
    }
}

impl Drop for MemoryWindow {
    fn drop(&mut self) {
        let windows = &self.inner.windows;
        let mut peaks = windows.lock();
        peaks.retain(|peak| !Arc::ptr_eq(peak, &self.peak));
        windows.count.store(peaks.len(), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_ignores_what_the_request_used_before() {
        let budget = RequestMemoryBudget::new(1000);
        budget.try_reserve(900).unwrap().release();
        let held = budget.try_reserve(100).unwrap();
        let window = budget.open_window();
        assert_eq!((window.peak_bytes(), window.growth_bytes()), (100, 0));

        let outer = budget.try_reserve(50).unwrap();
        let mut inner = budget.with_effective_cap(500).try_reserve(20).unwrap();
        inner.resize(200).unwrap();
        inner.resize(10).unwrap();
        drop((outer, inner));
        drop(budget.try_reserve(30).unwrap());
        assert_eq!((window.peak_bytes(), window.growth_bytes()), (350, 250));
        assert_eq!((budget.peak_bytes(), budget.current_bytes()), (900, 100));
        drop(held);
        assert_eq!(window.growth_bytes(), 250);
    }

    #[test]
    fn windows_nest_and_overlap_and_a_refused_reservation_does_not_count() {
        let budget = RequestMemoryBudget::new(100);
        let first = budget.open_window();
        let a = budget.try_reserve(40).unwrap();
        let second = budget.open_window();
        assert!(budget.try_reserve(61).is_err());
        let b = budget.try_reserve(30).unwrap();
        assert_eq!((first.growth_bytes(), second.growth_bytes()), (70, 30));
        drop(first);
        drop(a);
        let third = budget.open_window();
        let c = budget.try_reserve(60).unwrap();
        assert_eq!((second.peak_bytes(), third.growth_bytes()), (90, 60));
        drop((b, c, second, third));
        assert!(budget.inner.windows.lock().is_empty());
        assert_eq!(budget.inner.windows.count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn reservations_of_other_threads_count_while_the_window_is_open() {
        let budget = RequestMemoryBudget::new(1000);
        for _ in 0..200 {
            let window = budget.open_window();
            let held: Vec<_> = std::thread::scope(|scope| {
                let threads: Vec<_> = (0..4)
                    .map(|_| scope.spawn(|| budget.try_reserve(25).unwrap()))
                    .collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(window.growth_bytes(), 100);
            drop(held);
        }
    }
}
