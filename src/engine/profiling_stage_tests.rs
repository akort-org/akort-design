use std::collections::BTreeSet;
use std::path::Path;

use crate::engine::inspect::InspectRequest;
use crate::engine::{DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest};
use crate::ir::RenderBackend;
use crate::perf::{CacheOutcome, ProfileReport, ProfileSession, Stage};

const TEXT_CARD_AKD: &str = r#"
design "Stage Profile" version=1 {
  artboard "Card" id="card" w=160 h=80 fill=#0f172a {
    rect "Badge" id="badge" x=12 y=12 w=40 h=24 fill=#3b82f6
    text "Hello Profiler" id="label" x=16 y=44 font="Inter" size=14 fill=#f8fafc
  }
}
"#;

fn stage_set(report: &ProfileReport) -> BTreeSet<Stage> {
    report.stages.iter().map(|s| s.stage).collect()
}

fn cpu_req(list_cache: ListCacheMode) -> RenderRequest {
    RenderRequest {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        list_cache,
        ..RenderRequest::default()
    }
}

#[test]
fn cold_and_warm_akd_renders_report_expected_stages_counters_and_cache_outcomes() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("card.akd"), TEXT_CARD_AKD).expect("write akd");

    let init_session = ProfileSession::start("engine-init");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let init_report = init_session.finish();
    assert!(
        stage_set(&init_report).contains(&Stage::FontDbInit),
        "engine init must record font_db_init, got {:?}",
        init_report.stages
    );

    engine.set_profiling(true);
    let req = cpu_req(ListCacheMode::ReadWrite);

    let cold = engine
        .render("card.akd", Some("card"), &req)
        .expect("cold render");
    assert_eq!(cold.list_cache, ListCacheStatus::Stored);
    let cold_report = engine.take_last_profile().expect("cold profile");
    let cold_stages = stage_set(&cold_report);
    for expected in [
        Stage::FileRead,
        Stage::AkdParse,
        Stage::LinkGraph,
        Stage::TaffyLayout,
        Stage::TextShape,
        Stage::GlyphOutline,
        Stage::CacheKeyHash,
        Stage::CacheDlRead,
        Stage::DisplayListRecord,
        Stage::CacheDlWrite,
        Stage::PngEncode,
        Stage::KiwiDecode,
        Stage::FigZipOpen,
    ] {
        assert!(
            cold_stages.contains(&expected),
            "cold .akd render missing {expected}; got {cold_stages:?}"
        );
    }
    assert_eq!(cold_report.cache, Some(CacheOutcome::Miss));
    assert!(cold_report.counters.display_list_commands > 0);
    assert!(cold_report.counters.peak_request_bytes > 0);

    let warm = engine
        .render("card.akd", Some("card"), &req)
        .expect("warm render");
    assert_eq!(warm.list_cache, ListCacheStatus::Hit);
    assert_eq!(cold.output.png_bytes, warm.output.png_bytes);
    let warm_report = engine.take_last_profile().expect("warm profile");
    let warm_stages = stage_set(&warm_report);
    for expected in [Stage::CacheKeyHash, Stage::CacheDlRead, Stage::PngEncode] {
        assert!(
            warm_stages.contains(&expected),
            "warm .akd render missing {expected}; got {warm_stages:?}"
        );
    }
    for forbidden in [
        Stage::AkdParse,
        Stage::LinkGraph,
        Stage::TaffyLayout,
        Stage::TextShape,
        Stage::GlyphOutline,
        Stage::DisplayListRecord,
        Stage::CacheDlWrite,
        Stage::KiwiDecode,
        Stage::FigZipOpen,
    ] {
        assert!(
            !warm_stages.contains(&forbidden),
            "warm .akd render must not include {forbidden}; got {warm_stages:?}"
        );
    }
    assert_eq!(warm_report.cache, Some(CacheOutcome::Hit));
    assert_eq!(
        warm_report.counters.display_list_commands,
        cold_report.counters.display_list_commands
    );
    assert!(warm_report.counters.peak_request_bytes > 0);

    // Inspect reuses the warm cache entry and reports Hit, and Bypass when cache is Off.
    let inspect_hit = engine
        .inspect_at(
            "card.akd",
            Some("card"),
            &InspectRequest {
                x: 20.0,
                y: 20.0,
                render: cpu_req(ListCacheMode::ReadWrite),
                ..InspectRequest::default()
            },
        )
        .expect("inspect hit");
    assert_eq!(inspect_hit.list_cache, ListCacheStatus::Hit);
    let inspect_hit_report = engine.take_last_profile().expect("inspect hit profile");
    assert_eq!(inspect_hit_report.cache, Some(CacheOutcome::Hit));
    assert!(inspect_hit_report.counters.peak_request_bytes > 0);

    let inspect_off = engine
        .inspect_at(
            "card.akd",
            Some("card"),
            &InspectRequest {
                x: 20.0,
                y: 20.0,
                render: cpu_req(ListCacheMode::Off),
                ..InspectRequest::default()
            },
        )
        .expect("inspect off");
    assert_eq!(inspect_off.list_cache, ListCacheStatus::Off);
    let inspect_off_report = engine.take_last_profile().expect("inspect off profile");
    assert_eq!(inspect_off_report.cache, Some(CacheOutcome::Bypass));
}

#[test]
fn fig_render_direct_reports_ingest_record_encode_and_bypass() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("openpencil_golden.fig");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::copy(&fixture, dir.path().join("golden.fig")).expect("copy golden.fig");

    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.set_profiling(true);

    let req = cpu_req(ListCacheMode::ReadWrite);
    let res = engine
        .render_direct("golden.fig", None, &req)
        .expect("render_direct golden.fig");
    assert_eq!(res.list_cache, ListCacheStatus::Off);

    let report = engine.take_last_profile().expect("fig direct profile");
    let stages = stage_set(&report);
    for expected in [
        Stage::FileRead,
        Stage::FigZipOpen,
        Stage::KiwiDecode,
        Stage::DisplayListRecord,
        Stage::PngEncode,
    ] {
        assert!(
            stages.contains(&expected),
            ".fig render_direct missing {expected}; got {stages:?}"
        );
    }
    for forbidden in [
        Stage::AkdParse,
        Stage::LinkGraph,
        Stage::CacheKeyHash,
        Stage::CacheDlRead,
        Stage::CacheDlWrite,
        Stage::SvgEmit,
    ] {
        assert!(
            !stages.contains(&forbidden),
            ".fig render_direct must not include {forbidden}; got {stages:?}"
        );
    }
    assert_eq!(report.cache, Some(CacheOutcome::Bypass));
    assert!(report.counters.display_list_commands > 0);
    assert!(report.counters.peak_request_bytes > 0);
}

#[test]
fn svg_export_reports_ingest_layout_shape_and_svg_emit() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("card.akd"), TEXT_CARD_AKD).expect("write akd");

    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.set_profiling(true);

    let out = engine
        .export_svg("card.akd", Some("card"), None, None)
        .expect("export_svg");
    assert!(out.svg.contains("<svg"));

    let report = engine.take_last_profile().expect("svg export profile");
    let stages = stage_set(&report);
    for expected in [
        Stage::FileRead,
        Stage::AkdParse,
        Stage::LinkGraph,
        Stage::TaffyLayout,
        Stage::TextShape,
        Stage::SvgEmit,
    ] {
        assert!(
            stages.contains(&expected),
            "svg export missing {expected}; got {stages:?}"
        );
    }
    for forbidden in [
        Stage::PngEncode,
        Stage::DisplayListRecord,
        Stage::CacheDlRead,
        Stage::CacheDlWrite,
    ] {
        assert!(
            !stages.contains(&forbidden),
            "svg export must not include {forbidden}; got {stages:?}"
        );
    }
    assert!(report.counters.peak_request_bytes > 0);
}
