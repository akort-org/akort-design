//! Engine-level profiling toggle, last-report storage, and entry-point wrapper.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::perf::{self, CacheOutcome, ProfileReport, ProfileSession};
use crate::raster::PngCompression;

use super::{DesignEngine, ListCacheStatus};

#[derive(Default)]
pub(super) struct ProfilingState {
    enabled: AtomicBool,
    last_report: Mutex<Option<ProfileReport>>,
}

impl ProfilingState {
    pub(super) fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub(super) fn store(&self, report: ProfileReport) {
        let mut slot = self
            .last_report
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(report);
    }

    pub(super) fn take(&self) -> Option<ProfileReport> {
        let mut slot = self
            .last_report
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.take()
    }
}

pub(super) fn record_list_cache_outcome(status: ListCacheStatus) {
    let outcome = match status {
        ListCacheStatus::Hit => CacheOutcome::Hit,
        ListCacheStatus::Stored | ListCacheStatus::Rebuilt => CacheOutcome::Miss,
        ListCacheStatus::Off | ListCacheStatus::Unavailable => CacheOutcome::Bypass,
    };
    perf::set_cache(outcome);
}

impl DesignEngine {
    /// Chooses how the PNG files of later renders are packed ([`PngCompression::Fast`] at first); their pixels stay the same.
    pub fn set_png_compression(&self, compression: PngCompression) {
        let is_compact = compression == PngCompression::Compact;
        self.is_png_compact.store(is_compact, Ordering::Relaxed);
    }

    /// Returns how this engine packs PNG files.
    pub fn png_compression(&self) -> PngCompression {
        if self.is_png_compact.load(Ordering::Relaxed) {
            PngCompression::Compact
        } else {
            PngCompression::Fast
        }
    }

    /// Enables or disables automatic per-call profiling on public engine entry points.
    pub fn set_profiling(&self, enabled: bool) {
        self.profiling.set_enabled(enabled);
    }

    /// Returns whether automatic profiling is currently enabled on this engine.
    pub fn is_profiling(&self) -> bool {
        self.profiling.is_enabled()
    }

    /// Takes the most recent [`ProfileReport`] captured by an entry point on this engine.
    pub fn take_last_profile(&self) -> Option<ProfileReport> {
        self.profiling.take()
    }

    /// Runs `f` inside a fresh [`ProfileSession`] when profiling is on and no session is active on this thread.
    pub(super) fn profiled<T>(&self, label: &'static str, f: impl FnOnce() -> T) -> T {
        if !self.profiling.is_enabled() || perf::has_current_session() {
            return f();
        }
        let session = ProfileSession::start(label);
        let result = f();
        self.profiling.store(session.finish());
        result
    }
}

#[cfg(test)]
#[path = "profiling_stage_tests.rs"]
mod stage_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{ListCacheMode, ListCacheStatus, RenderRequest};
    use crate::ir::RenderBackend;

    const SAMPLE_AKD: &str = r#"
design "Profiling Check" version=1 {
  artboard "Card" id="card" w=120 h=64 fill=#0f172a {
    rect "Accent" id="accent" x=12 y=12 w=40 h=40 fill=#3b82f6
  }
}
"#;

    #[test]
    fn profiling_on_and_off_produce_identical_png_and_take_last_profile_yields_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("card.akd"), SAMPLE_AKD).expect("write akd");
        let engine = DesignEngine::new(dir.path()).expect("engine");

        let req = RenderRequest {
            backend: RenderBackend::Cpu,
            scale: 1.0,
            list_cache: ListCacheMode::Off,
            ..RenderRequest::default()
        };

        assert!(!engine.is_profiling());
        assert!(engine.take_last_profile().is_none());

        let unprofiled = engine
            .render("card.akd", Some("card"), &req)
            .expect("unprofiled render");
        assert!(engine.take_last_profile().is_none());

        engine.set_profiling(true);
        assert!(engine.is_profiling());

        let profiled = engine
            .render("card.akd", Some("card"), &req)
            .expect("profiled render");
        assert_eq!(unprofiled.output.png_bytes, profiled.output.png_bytes);
        assert_eq!(unprofiled.output.png_sha256, profiled.output.png_sha256);

        let report = engine
            .take_last_profile()
            .expect("first take_last_profile yields report");
        assert_eq!(report.label, "render");
        assert!(report.wall_ms >= 0.0);
        assert_eq!(report.cache, Some(CacheOutcome::Bypass));
        assert!(
            engine.take_last_profile().is_none(),
            "second take_last_profile must return None"
        );

        let cached_req = RenderRequest {
            backend: RenderBackend::Cpu,
            scale: 1.0,
            list_cache: ListCacheMode::ReadWrite,
            ..RenderRequest::default()
        };
        let cold = engine
            .render("card.akd", Some("card"), &cached_req)
            .expect("cold cached render");
        assert_eq!(cold.list_cache, ListCacheStatus::Stored);
        assert_eq!(
            engine.take_last_profile().and_then(|r| r.cache),
            Some(CacheOutcome::Miss)
        );
        let warm = engine
            .render("card.akd", Some("card"), &cached_req)
            .expect("warm cached render");
        assert_eq!(warm.list_cache, ListCacheStatus::Hit);
        assert_eq!(
            engine.take_last_profile().and_then(|r| r.cache),
            Some(CacheOutcome::Hit)
        );
        assert_eq!(unprofiled.output.png_bytes, warm.output.png_bytes);

        // Caller's open session receives engine work without being shadowed by engine profiling.
        let caller = ProfileSession::start("caller-session");
        let _ = engine
            .render("card.akd", Some("card"), &cached_req)
            .expect("render under caller session");
        assert!(engine.take_last_profile().is_none());
        let caller_report = caller.finish();
        assert_eq!(caller_report.label, "caller-session");
        assert_eq!(caller_report.cache, Some(CacheOutcome::Hit));
    }
}
