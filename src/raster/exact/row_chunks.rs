//! `for_row_chunks` for the blurs; in tests it also notes which threads it ran on.

#[cfg(not(test))]
pub(super) use crate::engine::render_pool::for_row_chunks;

#[cfg(test)]
pub(super) use noted::{for_row_chunks, most_threads_of};

#[cfg(test)]
mod noted {
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::sync::Mutex;
    use std::thread;

    use crate::engine::render_pool;

    thread_local! {
        /// The most threads beside this one that shared the rows of one call from here.
        static THREADS: Cell<usize> = const { Cell::new(0) };
    }

    /// The production function, with a note of the threads that called `job`.
    pub(in crate::raster::exact) fn for_row_chunks<T: Send>(
        out: &mut [T],
        width: usize,
        workers: usize,
        job: impl Fn(usize, &mut [T]) + Sync,
    ) {
        let seen = Mutex::new(HashSet::new());
        render_pool::for_row_chunks(out, width, workers, |first, rows| {
            seen.lock().unwrap().insert(thread::current().id());
            job(first, rows);
        });
        let mut seen = seen.into_inner().unwrap();
        seen.remove(&thread::current().id());
        THREADS.set(THREADS.get().max(seen.len()));
    }

    /// Runs `job` and returns the most threads that shared the rows of one call in it; 0 if all ran on this one.
    pub(in crate::raster::exact) fn most_threads_of(job: impl FnOnce()) -> usize {
        THREADS.set(0);
        job();
        THREADS.get()
    }
}
