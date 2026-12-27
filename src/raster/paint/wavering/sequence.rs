//! Sequence `u(k)` in `[-1, 1]` for wavering strokes (`dynamicStrokeSettings`).

use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    static TEST_SEQUENCE: RefCell<Option<Rc<[f64]>>> = const { RefCell::new(None) };
}

/// Displacement factor `u_k` in `[-1, 1]` at 1-based vertex index `k >= 1`.
///
/// Returns `None` in production until the sequence generator is read from oracle5.
pub(crate) fn u(k: usize) -> Option<f64> {
    if k == 0 {
        return None;
    }
    if let Some(val) = TEST_SEQUENCE.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|seq| seq.get(k - 1).copied())
    }) {
        return Some(val);
    }
    None
}

/// What a wavering line does past the end of `u(k)` once a sequence exists.
///
/// Returning `None` stops displacing (straight continuation with a diagnostic).
pub(super) fn past_end(_k: usize) -> Option<f64> {
    None
}

/// Whether `u(k)` currently provides at least `u(1)`.
pub(crate) fn has_sequence() -> bool {
    u(1).is_some()
}

struct ResetGuard(Option<Rc<[f64]>>);

impl Drop for ResetGuard {
    fn drop(&mut self) {
        TEST_SEQUENCE.with(|slot| {
            *slot.borrow_mut() = self.0.take();
        });
    }
}

/// For tests only: runs `f` with a thread-local sequence supplying `u(1..=values.len())`.
#[doc(hidden)]
pub fn with_test_wavering_sequence<R>(values: &[f64], f: impl FnOnce() -> R) -> R {
    let prev = TEST_SEQUENCE.with(|slot| slot.borrow_mut().replace(Rc::from(values)));
    let _guard = ResetGuard(prev);
    f()
}
