//! The highest use of a request budget between two points.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{RequestMemoryBudget, RequestMemoryBudgetInner};

/// The windows that are open on one budget; with none open, a reservation or a release pays one atomic load.
#[derive(Debug, Default)]
pub(super) struct OpenWindows {
    count: AtomicUsize,
    /// How many were ever opened, which tells a reservation from before a window from a later one.
    opened: AtomicUsize,
    open: Mutex<Vec<Arc<WindowState>>>,
}

#[derive(Debug)]
struct WindowState {
    /// Reservations born before this number are older than the window.
    number: usize,
    /// What older reservations gave back meanwhile, which would hide what newer ones took.
    released_before: AtomicUsize,
    /// The highest use, with `released_before` added at that time.
    peak: AtomicUsize,
}

impl OpenWindows {
    fn lock(&self) -> MutexGuard<'_, Vec<Arc<WindowState>>> {
        // A push or a removal is all that happens under the lock, so a panic leaves nothing half done.
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a new reservation keeps as its birth.
    pub(super) fn now(&self) -> usize {
        self.opened.load(Ordering::Acquire)
    }

    /// Call it after `current_bytes` rose to `bytes`.
    pub(super) fn note(&self, bytes: usize) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        for window in self.lock().iter() {
            let hidden = window.released_before.load(Ordering::Acquire);
            let bytes = bytes.saturating_add(hidden);
            window.peak.fetch_max(bytes, Ordering::AcqRel);
        }
    }

    /// Call it before `current_bytes` falls by `bytes` of a reservation born at `born`.
    pub(super) fn note_release(&self, born: usize, bytes: usize) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        for window in self.lock().iter().filter(|window| born < window.number) {
            window.released_before.fetch_add(bytes, Ordering::AcqRel);
        }
    }
}

/// Measures from [`RequestMemoryBudget::open_window`] until it is dropped; windows may nest and overlap.
#[derive(Debug)]
pub struct MemoryWindow {
    inner: Arc<RequestMemoryBudgetInner>,
    state: Arc<WindowState>,
    start_bytes: usize,
}

impl RequestMemoryBudget {
    /// Starts a measure of its own, which neither sees nor changes [`Self::peak_bytes`].
    pub fn open_window(&self) -> MemoryWindow {
        let inner = Arc::clone(&self.inner);
        let state = {
            let mut open = inner.windows.lock();
            let state = Arc::new(WindowState {
                number: inner.windows.opened.fetch_add(1, Ordering::AcqRel) + 1,
                released_before: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
            });
            open.push(Arc::clone(&state));
            inner.windows.count.store(open.len(), Ordering::Release);
            state
        };
        // A read-modify-write, so that every later reservation on another thread sees the count above.
        let start_bytes = inner.current_bytes.fetch_add(0, Ordering::AcqRel);
        MemoryWindow {
            inner,
            state,
            start_bytes,
        }
    }
}

impl MemoryWindow {
    /// The most bytes that reservations made since the window opened held at one time. Never too low; it is too high only
    /// where an older reservation grows, or another thread reserves, meanwhile.
    pub fn growth_bytes(&self) -> usize {
        let peak = self.state.peak.load(Ordering::Acquire);
        peak.saturating_sub(self.start_bytes)
    }
}

impl Drop for MemoryWindow {
    fn drop(&mut self) {
        let windows = &self.inner.windows;
        let mut open = windows.lock();
        open.retain(|state| !Arc::ptr_eq(state, &self.state));
        windows.count.store(open.len(), Ordering::Release);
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
        assert_eq!(window.growth_bytes(), 0);

        let outer = budget.try_reserve(50).unwrap();
        let mut inner = budget.with_effective_cap(500).try_reserve(20).unwrap();
        inner.resize(200).unwrap();
        inner.resize(10).unwrap();
        drop((outer, inner));
        drop(budget.try_reserve(30).unwrap());
        assert_eq!(window.growth_bytes(), 250);
        assert_eq!((budget.peak_bytes(), budget.current_bytes()), (900, 100));
        drop(held);
        assert_eq!(window.growth_bytes(), 250);
    }

    #[test]
    fn a_release_from_before_hides_nothing() {
        let budget = RequestMemoryBudget::new(100);
        let (whole, mut part) = (
            budget.try_reserve(24).unwrap(),
            budget.try_reserve(20).unwrap(),
        );
        let window = budget.open_window();
        drop(whole);
        part.resize(4).unwrap();
        assert_eq!(window.growth_bytes(), 0);
        let decode = budget.try_reserve(12).unwrap();
        assert_eq!(window.growth_bytes(), 12);
        // Its own releases do not add up.
        drop(decode);
        drop(budget.try_reserve(12).unwrap());
        assert_eq!(window.growth_bytes(), 12);
        // Merged with an older one, a reservation counts as old.
        let mut merged = budget.try_reserve(6).unwrap();
        merged.absorb(part);
        drop(merged);
        let _last = budget.try_reserve(12).unwrap();
        assert!(window.growth_bytes() >= 12);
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
        assert_eq!((second.growth_bytes(), third.growth_bytes()), (90, 60));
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
