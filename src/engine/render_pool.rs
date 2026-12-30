use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// Every render may use a whole request budget, so this also bounds their memory together.
pub const MAX_PARALLEL_RENDERS: usize = 8;

/// Chunks of rows per thread, since some rows take less time than others.
const CHUNKS_PER_WORKER: usize = 4;

thread_local! {
    /// Threads of all pools around this one that run side by side.
    static SIBLINGS: Cell<usize> = const { Cell::new(1) };
}

/// Threads that the current one may start: the cores, shared with the other workers of the pools that it runs in; 1 where there are no threads, as on wasm32.
fn free_cores() -> usize {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    (cores / SIBLINGS.get()).max(1)
}

/// Workers worth starting for `jobs` independent renders.
pub fn render_workers(jobs: usize) -> usize {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    cores.min(MAX_PARALLEL_RENDERS).min(jobs).max(1)
}

/// Runs `job` on up to `workers` threads and returns the results in item order.
///
/// The results end with the first one, in item order, that `stop` accepts, as in a sequential loop.
pub fn run_ordered<T, R>(
    items: &[T],
    workers: usize,
    job: impl Fn(usize, &T) -> R + Sync,
    stop: impl Fn(&R) -> bool + Sync,
) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let perf_handle = crate::perf::handle();
    let siblings = SIBLINGS.get().saturating_mul(workers.max(1));
    let work = || {
        let _perf = perf_handle.enter();
        let outside = SIBLINGS.replace(siblings);
        let mut done = Vec::new();
        while !stopped.load(Ordering::Acquire) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let result = job(index, item);
            let last = stop(&result);
            if last {
                stopped.store(true, Ordering::Release);
            }
            done.push((index, last, result));
        }
        SIBLINGS.set(outside);
        done
    };
    let mut done = if workers <= 1 {
        work()
    } else {
        thread::scope(|scope| {
            let threads: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
            threads
                .into_iter()
                .flat_map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        })
    };
    // Items are handed out in order, so everything before the first stop has run.
    done.sort_unstable_by_key(|(index, _, _)| *index);
    let len = done
        .iter()
        .position(|(_, last, _)| *last)
        .map_or(done.len(), |first| first + 1);
    done.truncate(len);
    done.into_iter().map(|(_, _, result)| result).collect()
}

/// Calls `job` with chunks of the rows of `out` on up to `workers` threads; each row is written by one thread, so their number changes nothing.
///
/// Without threads of its own, as on wasm32 or in a pool that has all cores, it calls `job` once for all rows.
pub fn for_row_chunks<T: Send>(
    out: &mut [T],
    width: usize,
    workers: usize,
    job: impl Fn(usize, &mut [T]) + Sync,
) {
    if width == 0 || out.is_empty() {
        return;
    }
    let height = out.len().div_ceil(width);
    let workers = workers.min(free_cores()).min(height).max(1);
    if workers == 1 {
        job(0, out);
        return;
    }
    let rows = height.div_ceil(workers * CHUNKS_PER_WORKER);
    let chunks: Vec<Mutex<&mut [T]>> = out.chunks_mut(rows * width).map(Mutex::new).collect();
    run_ordered(
        &chunks,
        workers,
        |index, chunk| {
            let mut chunk = chunk.lock().unwrap_or_else(|held| held.into_inner());
            job(index * rows, &mut chunk);
        },
        |()| false,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn results_keep_item_order_and_end_at_the_first_stop() {
        let items: Vec<usize> = (0..40).collect();
        for workers in [1, 8] {
            let slow_start = |_: usize, item: &usize| {
                thread::sleep(Duration::from_millis(if item.is_multiple_of(4) {
                    3
                } else {
                    0
                }));
                *item
            };
            assert_eq!(run_ordered(&items, workers, slow_start, |_| false), items);
            let stopped = run_ordered(&items, workers, slow_start, |item| *item >= 12);
            assert_eq!(stopped, items[..=12]);
        }
        assert!(run_ordered(&[] as &[u8], 1, |_, item| *item, |_| false).is_empty());
    }

    #[test]
    fn workers_never_exceed_the_jobs_or_the_cap() {
        assert_eq!(render_workers(0), 1);
        assert_eq!(render_workers(1), 1);
        assert!(render_workers(1_000) <= MAX_PARALLEL_RENDERS);
    }

    #[test]
    fn pools_within_a_pool_share_its_cores() {
        let cores = free_cores();
        let shared = run_ordered(&[(); 4], 4, |_, ()| free_cores(), |_| false);
        assert_eq!(shared, [(cores / 4).max(1); 4]);
        let nested = |_: usize, (): &()| run_ordered(&[()], 2, |_, ()| free_cores(), |_| false);
        assert_eq!(
            run_ordered(&[()], 4, nested, |_| false),
            [[(cores / 8).max(1)]]
        );
        assert_eq!(
            run_ordered(&[()], 1, |_, ()| free_cores(), |_| false),
            [cores]
        );
        assert_eq!(free_cores(), cores);
    }

    #[test]
    fn every_row_is_written_once_whatever_the_workers() {
        for workers in [1, 2, 7, 64] {
            let mut out = vec![0_usize; 5 * 23];
            for_row_chunks(&mut out, 5, workers, |first, rows| {
                for (at, value) in rows.iter_mut().enumerate() {
                    *value += first * 5 + at + 1;
                }
            });
            assert!(out.iter().copied().eq(1..=out.len()), "{workers}");
        }
        for_row_chunks(&mut [] as &mut [u8], 4, 3, |_, _| unreachable!());
    }
}
