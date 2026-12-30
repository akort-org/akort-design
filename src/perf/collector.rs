//! Thread-safe per-session profiling collector and report builder.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, ThreadId};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use super::types::{
    CacheOutcome, Counter, GpuPass, OpStat, PaintOp, ProfileCounters, ProfileEvent,
    ProfileEventKind, ProfileNote, ProfileReport, Stage, StageStat, ThreadInfo,
};
#[cfg(target_arch = "wasm32")]
use super::types::{ProfileCounters, ProfileNote, ProfileReport};

/// Maximum number of trace events retained per session before dropping excess events.
pub const MAX_EVENTS: usize = 65_536;

/// Note code emitted when a session exceeds [`MAX_EVENTS`].
pub const NOTE_EVENTS_CAPPED: &str = "EventsCapped";

/// Note code emitted when a span guard is dropped on a different thread than the one that created it.
pub const NOTE_SPAN_MOVED_THREAD: &str = "SpanMovedThread";

/// Note code emitted on `wasm32` targets where `Instant::now` is unavailable.
pub const NOTE_WASM_UNAVAILABLE: &str = "ProfilingUnavailableOnWasm";

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, Default)]
struct StageAccum {
    count: u64,
    first_start_ns: Option<u64>,
    total_ns: u64,
    self_ns: u64,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, Default)]
struct OpAccum {
    count: u64,
    first_start_ns: Option<u64>,
    total_ns: u64,
    self_ns: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct CollectorState {
    stages: [StageAccum; Stage::COUNT],
    ops: [OpAccum; PaintOp::COUNT],
    gpu_passes: Vec<GpuPass>,
    counters: ProfileCounters,
    cache: Option<CacheOutcome>,
    notes: Vec<ProfileNote>,
    events: Vec<ProfileEvent>,
    dropped_events: u64,
    threads: Vec<(ThreadId, ThreadInfo)>,
    main_thread_stage_self_ns: u64,
    max_end_ns: u64,
    finished: bool,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Collector {
    session_id: u64,
    label: String,
    started_at: Instant,
    state: Mutex<CollectorState>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Collector {
    pub(super) fn new(session_id: u64, label: String) -> (Arc<Self>, u32) {
        let current = thread::current();
        let name = current
            .name()
            .filter(|n| !n.is_empty())
            .map_or_else(|| "main".to_owned(), str::to_owned);
        let state = CollectorState {
            stages: [StageAccum::default(); Stage::COUNT],
            ops: [OpAccum::default(); PaintOp::COUNT],
            gpu_passes: Vec::new(),
            counters: ProfileCounters::default(),
            cache: None,
            notes: Vec::new(),
            events: Vec::new(),
            dropped_events: 0,
            threads: vec![(current.id(), ThreadInfo { tid: 0, name })],
            main_thread_stage_self_ns: 0,
            max_end_ns: 0,
            finished: false,
        };
        let collector = Arc::new(Self {
            session_id,
            label,
            started_at: Instant::now(),
            state: Mutex::new(state),
        });
        (collector, 0)
    }

    pub(super) fn session_id(&self) -> u64 {
        self.session_id
    }

    pub(super) fn started_at(&self) -> Instant {
        self.started_at
    }

    pub(super) fn register_current_thread(&self) -> u32 {
        let current = thread::current();
        let id = current.id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, info)) = state.threads.iter().find(|(tid_id, _)| *tid_id == id) {
            return info.tid;
        }
        let tid = u32::try_from(state.threads.len()).unwrap_or(u32::MAX);
        let name = current
            .name()
            .filter(|n| !n.is_empty())
            .map_or_else(|| format!("worker-{tid}"), str::to_owned);
        state.threads.push((id, ThreadInfo { tid, name }));
        tid
    }

    pub(super) fn record_stage(
        &self,
        stage: Stage,
        start_ns: u64,
        dur_ns: u64,
        self_ns: u64,
        count_total: bool,
        tid: u32,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        let entry = &mut state.stages[stage.index()];
        entry.count = entry.count.saturating_add(1);
        entry.first_start_ns = Some(entry.first_start_ns.map_or(start_ns, |p| p.min(start_ns)));
        if count_total {
            entry.total_ns = entry.total_ns.saturating_add(dur_ns);
        }
        entry.self_ns = entry.self_ns.saturating_add(self_ns);
        if tid == 0 {
            state.main_thread_stage_self_ns =
                state.main_thread_stage_self_ns.saturating_add(self_ns);
        }
        state.max_end_ns = state.max_end_ns.max(start_ns.saturating_add(dur_ns));
        push_event(
            &mut state,
            ProfileEvent {
                kind: ProfileEventKind::Stage(stage),
                tid,
                start_us: ns_to_us(start_ns),
                duration_us: ns_to_us(dur_ns),
            },
        );
    }

    pub(super) fn record_op(
        &self,
        op: PaintOp,
        start_ns: u64,
        dur_ns: u64,
        self_ns: u64,
        count_total: bool,
        tid: u32,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        let entry = &mut state.ops[op.index()];
        entry.count = entry.count.saturating_add(1);
        entry.first_start_ns = Some(entry.first_start_ns.map_or(start_ns, |p| p.min(start_ns)));
        if count_total {
            entry.total_ns = entry.total_ns.saturating_add(dur_ns);
        }
        entry.self_ns = entry.self_ns.saturating_add(self_ns);
        state.max_end_ns = state.max_end_ns.max(start_ns.saturating_add(dur_ns));
        push_event(
            &mut state,
            ProfileEvent {
                kind: ProfileEventKind::Op(op),
                tid,
                start_us: ns_to_us(start_ns),
                duration_us: ns_to_us(dur_ns),
            },
        );
    }

    pub(super) fn record_count(&self, counter: Counter, value: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        state.counters.record(counter, value);
    }

    pub(super) fn record_note(&self, code: &str, message: impl FnOnce() -> String) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        if state.notes.iter().any(|note| note.code == code) {
            return;
        }
        state.notes.push(ProfileNote {
            code: code.to_owned(),
            message: message(),
        });
    }

    pub(super) fn set_cache(&self, outcome: CacheOutcome) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        match outcome {
            CacheOutcome::Hit => {
                state.counters.cache_hits = state.counters.cache_hits.saturating_add(1);
            }
            CacheOutcome::Miss => {
                state.counters.cache_misses = state.counters.cache_misses.saturating_add(1);
            }
            CacheOutcome::Bypass => {
                state.counters.cache_bypasses = state.counters.cache_bypasses.saturating_add(1);
            }
            CacheOutcome::Mixed => {}
        }
        state.cache = match (state.cache, outcome) {
            (None, next) => Some(next),
            (Some(prev), next) if prev == next => Some(prev),
            (Some(_), _) => Some(CacheOutcome::Mixed),
        };
    }

    #[cfg(all(not(target_arch = "wasm32"), any(feature = "gpu", test)))]
    pub(super) fn record_gpu_passes(&self, frame_start: Instant, mut passes: Vec<GpuPass>) {
        let anchor = frame_start.saturating_duration_since(self.started_at);
        for pass in &mut passes {
            pass.start_us += anchor.as_secs_f64() * 1e6;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.finished {
            return;
        }
        state.gpu_passes.extend(passes);
    }

    pub(super) fn finish(&self) -> ProfileReport {
        let elapsed_ns = duration_to_ns(Instant::now().saturating_duration_since(self.started_at));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.finished = true;
        let wall_ns = elapsed_ns.max(state.max_end_ns);

        let mut stages: Vec<(u64, usize, StageStat)> = Stage::ALL
            .into_iter()
            .filter_map(|stage| {
                let acc = state.stages[stage.index()];
                if acc.count == 0 {
                    return None;
                }
                let start_ns = acc.first_start_ns.unwrap_or(0);
                Some((
                    start_ns,
                    stage.index(),
                    StageStat {
                        stage,
                        category: stage.category(),
                        count: acc.count,
                        start_ms: ns_to_ms(start_ns),
                        total_ms: ns_to_ms(acc.total_ns),
                        self_ms: ns_to_ms(acc.self_ns),
                    },
                ))
            })
            .collect();
        stages.sort_unstable_by_key(|(start_ns, idx, _)| (*start_ns, *idx));
        let stages = stages.into_iter().map(|(_, _, stat)| stat).collect();

        let mut ops: Vec<(u64, usize, OpStat)> = PaintOp::ALL
            .into_iter()
            .filter_map(|op| {
                let acc = state.ops[op.index()];
                if acc.count == 0 {
                    return None;
                }
                let start_ns = acc.first_start_ns.unwrap_or(0);
                Some((
                    start_ns,
                    op.index(),
                    OpStat {
                        op,
                        count: acc.count,
                        total_ms: ns_to_ms(acc.total_ns),
                        self_ms: ns_to_ms(acc.self_ns),
                    },
                ))
            })
            .collect();
        ops.sort_unstable_by_key(|(start_ns, idx, _)| (*start_ns, *idx));
        let ops = ops.into_iter().map(|(_, _, stat)| stat).collect();

        if state.dropped_events > 0 && !state.notes.iter().any(|n| n.code == NOTE_EVENTS_CAPPED) {
            let dropped = state.dropped_events;
            state.notes.push(ProfileNote {
                code: NOTE_EVENTS_CAPPED.to_owned(),
                message: format!(
                    "dropped {dropped} trace events after reaching the {MAX_EVENTS}-event cap; stage and op totals remain exact"
                ),
            });
        }

        let threads = state.threads.iter().map(|(_, info)| info.clone()).collect();
        let unattributed_ns = wall_ns.saturating_sub(state.main_thread_stage_self_ns);

        ProfileReport {
            label: self.label.clone(),
            wall_ms: ns_to_ms(wall_ns),
            unattributed_ms: ns_to_ms(unattributed_ns),
            stages,
            ops,
            gpu_passes: std::mem::take(&mut state.gpu_passes),
            counters: state.counters,
            cache: state.cache,
            notes: std::mem::take(&mut state.notes),
            events: std::mem::take(&mut state.events),
            threads,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn push_event(state: &mut CollectorState, event: ProfileEvent) {
    if state.events.len() < MAX_EVENTS {
        state.events.push(event);
    } else {
        state.dropped_events = state.dropped_events.saturating_add(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn duration_to_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(not(target_arch = "wasm32"))]
fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1_000_000.0
}

#[cfg(not(target_arch = "wasm32"))]
fn ns_to_us(ns: u64) -> f64 {
    ns as f64 / 1_000.0
}

#[cfg(target_arch = "wasm32")]
pub(super) fn wasm_unavailable_report(label: String) -> ProfileReport {
    ProfileReport {
        label,
        wall_ms: 0.0,
        unattributed_ms: 0.0,
        stages: Vec::new(),
        ops: Vec::new(),
        gpu_passes: Vec::new(),
        counters: ProfileCounters::default(),
        cache: None,
        notes: vec![ProfileNote {
            code: NOTE_WASM_UNAVAILABLE.to_owned(),
            message: "in-engine profiling is unavailable on wasm32 targets (std::time::Instant is unsupported)".to_owned(),
        }],
        events: Vec::new(),
        threads: Vec::new(),
    }
}
