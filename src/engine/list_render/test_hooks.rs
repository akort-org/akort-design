//! Counters and hooks of the tests.

use std::cell::{Cell, RefCell};

thread_local! {
    static COUNTS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
    static BEFORE_HIT: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
    static BEFORE_STORE: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Counters {
    pub(super) cold_loads: usize,
    pub(super) layout_and_records: usize,
    pub(super) hit_replays: usize,
}

fn bump(idx: usize) {
    COUNTS.with(|c| {
        let mut v = c.get();
        v[idx] += 1;
        c.set(v);
    });
}

pub(super) fn reset_counters() {
    COUNTS.with(|c| c.set([0; 3]));
}
pub(super) fn counters() -> Counters {
    let [cold_loads, layout_and_records, hit_replays] = COUNTS.with(Cell::get);
    Counters {
        cold_loads,
        layout_and_records,
        hit_replays,
    }
}
pub(super) fn count_cold_load() {
    bump(0);
}
pub(super) fn count_layout_and_record() {
    bump(1);
}
pub(super) fn count_hit_replay() {
    bump(2);
}
pub(super) fn run_before_hit_replay() {
    BEFORE_HIT.with(|s| {
        if let Some(h) = s.borrow_mut().as_mut() {
            h();
        }
    });
}
pub(super) fn run_before_store() {
    BEFORE_STORE.with(|s| {
        if let Some(h) = s.borrow_mut().as_mut() {
            h();
        }
    });
}

pub(super) struct HookGuard(bool);
impl Drop for HookGuard {
    fn drop(&mut self) {
        let slot = if self.0 { &BEFORE_HIT } else { &BEFORE_STORE };
        slot.with(|s| *s.borrow_mut() = None);
    }
}
pub(super) fn on_before_hit_replay(f: impl FnMut() + 'static) -> HookGuard {
    BEFORE_HIT.with(|s| *s.borrow_mut() = Some(Box::new(f)));
    HookGuard(true)
}
pub(super) fn on_before_store(f: impl FnMut() + 'static) -> HookGuard {
    BEFORE_STORE.with(|s| *s.borrow_mut() = Some(Box::new(f)));
    HookGuard(false)
}
