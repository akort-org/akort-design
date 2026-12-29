use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

/// Every render may use a whole request budget, so this also bounds their memory together.
pub const MAX_PARALLEL_RENDERS: usize = 8;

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
    let work = || {
        let _perf = perf_handle.enter();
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
}
