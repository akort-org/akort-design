//! Ambient thread-local in-engine profiler with zero overhead when inactive.

mod collector;
mod trace;
mod types;
mod waterfall;

pub use collector::{
    MAX_EVENTS, NOTE_EVENTS_CAPPED, NOTE_SPAN_MOVED_THREAD, NOTE_WASM_UNAVAILABLE,
};
pub use trace::{
    CPU_PID, ChromeTrace, ChromeTraceEvent, CompleteEvent, GPU_CLOCK_NOTE, GPU_PID, GpuPassArgs,
    MetadataEvent, MetadataNameArgs, build_chrome_trace, format_chrome_trace,
};
pub use types::{
    CacheOutcome, Counter, GpuPass, OpStat, PaintOp, ProfileCounters, ProfileEvent,
    ProfileEventKind, ProfileNote, ProfileReport, Stage, StageCategory, StageStat, ThreadInfo,
};
pub use waterfall::{format_notes, format_waterfall};

#[cfg(target_arch = "wasm32")]
use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, ThreadId};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use collector::{Collector, duration_to_ns};

#[cfg(not(target_arch = "wasm32"))]
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
#[cfg(not(target_arch = "wasm32"))]
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
struct SpanFrame<T> {
    frame_id: u64,
    kind: T,
    start: Instant,
    child_ns: u64,
    abandoned: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
struct SpanCommit<T> {
    collector: Arc<Collector>,
    kind: T,
    start_ns: u64,
    dur_ns: u64,
    self_ns: u64,
    count_total: bool,
    tid: u32,
}

#[cfg(not(target_arch = "wasm32"))]
struct InstalledSession {
    session_id: u64,
    collector: Arc<Collector>,
    tid: u32,
    next_frame_id: u64,
    stage_stack: Vec<SpanFrame<Stage>>,
    op_stack: Vec<SpanFrame<PaintOp>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn evict_abandoned<T>(stack: &mut Vec<SpanFrame<T>>) {
    let mut i = stack.len();
    while i > 0 {
        i -= 1;
        if stack[i].abandoned.load(Ordering::Acquire) {
            let removed = stack.remove(i);
            if i > 0 {
                stack[i - 1].child_ns = stack[i - 1].child_ns.saturating_add(removed.child_ns);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl InstalledSession {
    fn new(collector: Arc<Collector>, tid: u32) -> Self {
        Self {
            session_id: collector.session_id(),
            collector,
            tid,
            next_frame_id: 1,
            stage_stack: Vec::new(),
            op_stack: Vec::new(),
        }
    }

    fn push_stage(&mut self, stage: Stage, start: Instant) -> (u64, Arc<AtomicBool>) {
        evict_abandoned(&mut self.stage_stack);
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let abandoned = Arc::new(AtomicBool::new(false));
        self.stage_stack.push(SpanFrame {
            frame_id,
            kind: stage,
            start,
            child_ns: 0,
            abandoned: Arc::clone(&abandoned),
        });
        (frame_id, abandoned)
    }

    fn pop_stage(&mut self, frame_id: u64, end: Instant) -> Option<SpanCommit<Stage>> {
        evict_abandoned(&mut self.stage_stack);
        let pos = if self
            .stage_stack
            .last()
            .is_some_and(|f| f.frame_id == frame_id)
        {
            self.stage_stack.len() - 1
        } else {
            self.stage_stack
                .iter()
                .rposition(|f| f.frame_id == frame_id)?
        };
        let frame = if pos + 1 == self.stage_stack.len() {
            self.stage_stack.pop()?
        } else {
            self.stage_stack.remove(pos)
        };
        let stage = frame.kind;
        let count_total = !self.stage_stack[..pos].iter().any(|f| f.kind == stage);
        let start_ns = duration_to_ns(
            frame
                .start
                .saturating_duration_since(self.collector.started_at()),
        );
        let dur_ns = duration_to_ns(end.saturating_duration_since(frame.start));
        let self_ns = dur_ns.saturating_sub(frame.child_ns);
        if pos > 0 {
            let parent = &mut self.stage_stack[pos - 1];
            parent.child_ns = parent.child_ns.saturating_add(dur_ns);
        }
        Some(SpanCommit {
            collector: Arc::clone(&self.collector),
            kind: stage,
            start_ns,
            dur_ns,
            self_ns,
            count_total,
            tid: self.tid,
        })
    }

    fn push_op(&mut self, op: PaintOp, start: Instant) -> (u64, Arc<AtomicBool>) {
        evict_abandoned(&mut self.op_stack);
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let abandoned = Arc::new(AtomicBool::new(false));
        self.op_stack.push(SpanFrame {
            frame_id,
            kind: op,
            start,
            child_ns: 0,
            abandoned: Arc::clone(&abandoned),
        });
        (frame_id, abandoned)
    }

    fn pop_op(&mut self, frame_id: u64, end: Instant) -> Option<SpanCommit<PaintOp>> {
        evict_abandoned(&mut self.op_stack);
        let pos = if self.op_stack.last().is_some_and(|f| f.frame_id == frame_id) {
            self.op_stack.len() - 1
        } else {
            self.op_stack.iter().rposition(|f| f.frame_id == frame_id)?
        };
        let frame = if pos + 1 == self.op_stack.len() {
            self.op_stack.pop()?
        } else {
            self.op_stack.remove(pos)
        };
        let op = frame.kind;
        let count_total = !self.op_stack[..pos].iter().any(|f| f.kind == op);
        let start_ns = duration_to_ns(
            frame
                .start
                .saturating_duration_since(self.collector.started_at()),
        );
        let dur_ns = duration_to_ns(end.saturating_duration_since(frame.start));
        let self_ns = dur_ns.saturating_sub(frame.child_ns);
        if pos > 0 {
            let parent = &mut self.op_stack[pos - 1];
            parent.child_ns = parent.child_ns.saturating_add(dur_ns);
        }
        Some(SpanCommit {
            collector: Arc::clone(&self.collector),
            kind: op,
            start_ns,
            dur_ns,
            self_ns,
            count_total,
            tid: self.tid,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static SESSIONS: RefCell<Vec<InstalledSession>> = const { RefCell::new(Vec::new()) };
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static WASM_SESSION_DEPTH: Cell<usize> = const { Cell::new(0) };
}

#[cfg(not(target_arch = "wasm32"))]
fn current_collector() -> Option<Arc<Collector>> {
    SESSIONS
        .try_with(|cell| cell.borrow().last().map(|s| Arc::clone(&s.collector)))
        .ok()
        .flatten()
}

#[cfg(not(target_arch = "wasm32"))]
fn uninstall_session(session_id: u64) {
    let _ = SESSIONS.try_with(|cell| {
        let mut stack = cell.borrow_mut();
        if let Some(pos) = stack.iter().rposition(|s| s.session_id == session_id) {
            stack.remove(pos);
        }
    });
}

/// Active thread-local profiling session; dropping without [`Self::finish`] uninstalls cleanly.
pub struct ProfileSession {
    #[cfg(not(target_arch = "wasm32"))]
    collector: Option<Arc<Collector>>,
    #[cfg(target_arch = "wasm32")]
    label: Option<String>,
    _not_send: PhantomData<Rc<()>>,
}

impl fmt::Debug for ProfileSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileSession").finish_non_exhaustive()
    }
}

impl ProfileSession {
    /// Starts a profiling session on the current thread, nesting over any outer session.
    pub fn start(label: impl Into<String>) -> Self {
        let label = label.into();
        #[cfg(target_arch = "wasm32")]
        {
            let _ = WASM_SESSION_DEPTH.try_with(|d| d.set(d.get().saturating_add(1)));
            Self {
                label: Some(label),
                _not_send: PhantomData,
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
            let (collector, tid) = Collector::new(session_id, label);
            ACTIVE.fetch_add(1, Ordering::Relaxed);
            let installed = InstalledSession::new(Arc::clone(&collector), tid);
            SESSIONS.with(|cell| cell.borrow_mut().push(installed));
            Self {
                collector: Some(collector),
                _not_send: PhantomData,
            }
        }
    }

    /// Ends the session, restores any outer session, and returns the collected [`ProfileReport`].
    pub fn finish(mut self) -> ProfileReport {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = WASM_SESSION_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
            let label = self.label.take().unwrap_or_default();
            collector::wasm_unavailable_report(label)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(collector) = self.collector.take() {
                uninstall_session(collector.session_id());
                ACTIVE.fetch_sub(1, Ordering::Relaxed);
                collector.finish()
            } else {
                ProfileReport {
                    label: String::new(),
                    wall_ms: 0.0,
                    unattributed_ms: 0.0,
                    stages: Vec::new(),
                    ops: Vec::new(),
                    gpu_passes: Vec::new(),
                    counters: ProfileCounters::default(),
                    cache: None,
                    notes: Vec::new(),
                    events: Vec::new(),
                    threads: Vec::new(),
                }
            }
        }
    }
}

impl Drop for ProfileSession {
    fn drop(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            if self.label.take().is_some() {
                let _ = WASM_SESSION_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(collector) = self.collector.take() {
                uninstall_session(collector.session_id());
                ACTIVE.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

/// Cheap, cloneable handle for attaching a worker thread to the caller's ambient session.
#[derive(Clone, Default)]
pub struct ProfileHandle {
    #[cfg(not(target_arch = "wasm32"))]
    collector: Option<Arc<Collector>>,
}

impl fmt::Debug for ProfileHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(not(target_arch = "wasm32"))]
        let active = self.collector.is_some();
        #[cfg(target_arch = "wasm32")]
        let active = false;
        f.debug_struct("ProfileHandle")
            .field("active", &active)
            .finish()
    }
}

/// Guard returned by [`ProfileHandle::enter`]; dropping restores the worker thread's previous state.
pub struct ProfileEnterGuard {
    #[cfg(not(target_arch = "wasm32"))]
    session_id: Option<u64>,
    _not_send: PhantomData<Rc<()>>,
}

impl fmt::Debug for ProfileEnterGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileEnterGuard").finish_non_exhaustive()
    }
}

impl ProfileHandle {
    /// Installs this handle's session on the current thread until the returned guard drops.
    pub fn enter(&self) -> ProfileEnterGuard {
        #[cfg(target_arch = "wasm32")]
        {
            ProfileEnterGuard {
                _not_send: PhantomData,
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if ACTIVE.load(Ordering::Relaxed) == 0 {
                return ProfileEnterGuard {
                    session_id: None,
                    _not_send: PhantomData,
                };
            }
            let Some(collector) = &self.collector else {
                return ProfileEnterGuard {
                    session_id: None,
                    _not_send: PhantomData,
                };
            };
            let target_id = collector.session_id();
            let already_current = SESSIONS
                .try_with(|cell| {
                    cell.borrow()
                        .last()
                        .is_some_and(|s| s.session_id == target_id)
                })
                .unwrap_or(false);
            if already_current {
                return ProfileEnterGuard {
                    session_id: None,
                    _not_send: PhantomData,
                };
            }
            let tid = collector.register_current_thread();
            let installed = InstalledSession::new(Arc::clone(collector), tid);
            let pushed = SESSIONS
                .try_with(|cell| cell.borrow_mut().push(installed))
                .is_ok();
            ProfileEnterGuard {
                session_id: pushed.then_some(target_id),
                _not_send: PhantomData,
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ProfileEnterGuard {
    fn drop(&mut self) {
        if let Some(session_id) = self.session_id.take() {
            uninstall_session(session_id);
        }
    }
}

/// Captures a handle to the current thread's active profiling session (empty when inactive).
pub fn handle() -> ProfileHandle {
    #[cfg(target_arch = "wasm32")]
    {
        ProfileHandle {}
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return ProfileHandle { collector: None };
        }
        ProfileHandle {
            collector: current_collector(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct ActiveSpan {
    session_id: u64,
    frame_id: u64,
    origin_thread: ThreadId,
    collector: Arc<Collector>,
    abandoned: Arc<AtomicBool>,
}

/// RAII guard for a timed [`Stage`] span; ends the span when dropped.
#[must_use = "dropping a SpanGuard immediately ends the span; bind it to a local variable"]
pub struct SpanGuard {
    #[cfg(not(target_arch = "wasm32"))]
    active: Option<ActiveSpan>,
}

impl fmt::Debug for SpanGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpanGuard").finish_non_exhaustive()
    }
}

/// RAII guard for a timed [`PaintOp`] span.
pub(crate) struct OpGuard {
    #[cfg(not(target_arch = "wasm32"))]
    active: Option<ActiveSpan>,
}

#[cfg(not(target_arch = "wasm32"))]
fn abandon_moved_span(active: ActiveSpan) {
    active.abandoned.store(true, Ordering::Release);
    active.collector.record_note(NOTE_SPAN_MOVED_THREAD, || {
        "a profiling span was dropped on a different thread than the one that started it and was discarded".to_owned()
    });
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for SpanGuard {
    fn drop(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        if thread::current().id() != active.origin_thread {
            abandon_moved_span(active);
            return;
        }
        let end = Instant::now();
        let commit = SESSIONS
            .try_with(|cell| {
                let mut stack = cell.borrow_mut();
                let session = stack
                    .iter_mut()
                    .rev()
                    .find(|s| s.session_id == active.session_id)?;
                session.pop_stage(active.frame_id, end)
            })
            .ok()
            .flatten();
        if let Some(c) = commit {
            c.collector.record_stage(
                c.kind,
                c.start_ns,
                c.dur_ns,
                c.self_ns,
                c.count_total,
                c.tid,
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OpGuard {
    fn drop(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        if thread::current().id() != active.origin_thread {
            abandon_moved_span(active);
            return;
        }
        let end = Instant::now();
        let commit = SESSIONS
            .try_with(|cell| {
                let mut stack = cell.borrow_mut();
                let session = stack
                    .iter_mut()
                    .rev()
                    .find(|s| s.session_id == active.session_id)?;
                session.pop_op(active.frame_id, end)
            })
            .ok()
            .flatten();
        if let Some(c) = commit {
            c.collector.record_op(
                c.kind,
                c.start_ns,
                c.dur_ns,
                c.self_ns,
                c.count_total,
                c.tid,
            );
        }
    }
}

/// Starts a timed [`Stage`] span on the current thread's active session; no-op when inactive.
pub fn span(stage: Stage) -> SpanGuard {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = stage;
        SpanGuard {}
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return SpanGuard { active: None };
        }
        let origin_thread = thread::current().id();
        let active = SESSIONS
            .try_with(|cell| {
                let mut stack = cell.borrow_mut();
                let session = stack.last_mut()?;
                let (frame_id, abandoned) = session.push_stage(stage, Instant::now());
                Some(ActiveSpan {
                    session_id: session.session_id,
                    frame_id,
                    origin_thread,
                    collector: Arc::clone(&session.collector),
                    abandoned,
                })
            })
            .ok()
            .flatten();
        SpanGuard { active }
    }
}

pub(crate) fn op(op: PaintOp) -> OpGuard {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = op;
        OpGuard {}
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return OpGuard { active: None };
        }
        let origin_thread = thread::current().id();
        let active = SESSIONS
            .try_with(|cell| {
                let mut stack = cell.borrow_mut();
                let session = stack.last_mut()?;
                let (frame_id, abandoned) = session.push_op(op, Instant::now());
                Some(ActiveSpan {
                    session_id: session.session_id,
                    frame_id,
                    origin_thread,
                    collector: Arc::clone(&session.collector),
                    abandoned,
                })
            })
            .ok()
            .flatten();
        OpGuard { active }
    }
}

pub(crate) fn count(counter: Counter, value: u64) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (counter, value);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return;
        }
        if let Some(collector) = current_collector() {
            collector.record_count(counter, value);
        }
    }
}

#[cfg(any(feature = "gpu", test))]
pub(crate) fn note(code: &str, message: impl FnOnce() -> String) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (code, message);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return;
        }
        if let Some(collector) = current_collector() {
            collector.record_note(code, message);
        }
    }
}

pub(crate) fn set_cache(outcome: CacheOutcome) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = outcome;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return;
        }
        if let Some(collector) = current_collector() {
            collector.set_cache(outcome);
        }
    }
}

pub(crate) fn is_active() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ACTIVE.load(Ordering::Relaxed) == 0 {
            return false;
        }
        SESSIONS
            .try_with(|cell| !cell.borrow().is_empty())
            .unwrap_or(false)
    }
}

/// True when a `ProfileSession` is already active on this thread (including wasm32 sessions).
pub(crate) fn has_current_session() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        WASM_SESSION_DEPTH
            .try_with(|d| d.get() > 0)
            .unwrap_or(false)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        is_active()
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "gpu", test)))]
pub(crate) fn record_gpu_passes(frame_start: Instant, passes: Vec<GpuPass>) {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(collector) = current_collector() {
        collector.record_gpu_passes(frame_start, passes);
    }
}

#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;
