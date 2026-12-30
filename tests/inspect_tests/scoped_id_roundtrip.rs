use akort_design::engine::inspect::{InspectDepth, InspectRequest};
use akort_design::engine::{DesignEngine, ListCacheMode, ListCacheStatus, RenderRequest};
use akort_design::ir::{RenderBackend, scoped_id};
use tempfile::TempDir;

use crate::{pixel_at, write_file};

const MANIFEST: &str = r#"version = 1
name = "ScopedRoundtrip"
entry = "screens/home.akd"
pages = ["screens/home.akd", "screens/settings.akd"]
"#;

const CARD_AKD: &str = r##"component "Card" id="card" w=120 h=60 layout=column {
  rect "Header" id="header" w=120 h=30 fill=#0000ff
  text "Card Title" id="title" size=14 color=#111111
}
"##;

const HOME_AKD: &str = r##"use "components/card.akd" as card

page "Home" id="page.home" {
  artboard "Home" id="home" w=300 h=220 {
    rect "Header" id="header" x=0 y=0 w=200 h=60 fill=#ff0000
    text "Home Title" id="title" x=10 y=70 size=16 color=#111111
    instance id="form.save" component="card.card" x=0 y=100
  }
}
"##;

const SETTINGS_AKD: &str = r##"use "components/card.akd" as card

page "Settings" id="page.settings" {
  artboard "Settings" id="settings" w=300 h=220 {
    rect "Spacer" id="spacer" x=0 y=0 w=10 h=10 fill=#cccccc
    rect "Header" id="header" x=0 y=20 w=200 h=60 fill=#00ff00
    text "Settings Title" id="title" x=10 y=90 size=16 color=#222222
    instance id="form.save" component="card.card" x=0 y=120
  }
}
"##;

fn create_project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "akdesign.toml", MANIFEST.as_bytes());
    write_file(dir.path(), "components/card.akd", CARD_AKD.as_bytes());
    write_file(dir.path(), "screens/home.akd", HOME_AKD.as_bytes());
    write_file(dir.path(), "screens/settings.akd", SETTINGS_AKD.as_bytes());
    dir
}

fn cpu_req(list_cache: ListCacheMode) -> RenderRequest {
    RenderRequest {
        backend: RenderBackend::Cpu,
        list_cache,
        ..RenderRequest::default()
    }
}

#[test]
fn cached_render_of_colliding_addresses_gives_own_pixels_and_separate_cache_entries() {
    let dir = create_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let direct_req = cpu_req(ListCacheMode::Off);
    let cached_req = cpu_req(ListCacheMode::ReadWrite);

    let cases = [
        ("screens/home.akd#header", [255, 0, 0, 255]),
        ("screens/settings.akd#header", [0, 255, 0, 255]),
        ("components/card.akd#header", [0, 0, 255, 255]),
    ];

    // Direct render first, then cached render (cold -> Stored, warm -> Hit) for each address.
    for (addr, expected_rgba) in cases {
        let direct = engine
            .render_direct("akdesign.toml", Some(addr), &direct_req)
            .unwrap_or_else(|e| panic!("direct render `{addr}`: {e}"));
        assert_eq!(
            pixel_at(
                &direct.output.image,
                direct.output.image.width / 2,
                direct.output.image.height / 2,
            ),
            expected_rgba,
            "direct pixels for `{addr}`"
        );

        let cold = engine
            .render("akdesign.toml", Some(addr), &cached_req)
            .unwrap_or_else(|e| panic!("cached cold render `{addr}`: {e}"));
        assert_eq!(
            cold.list_cache,
            ListCacheStatus::Stored,
            "`{addr}` must not share a cache entry with another colliding `header`"
        );
        assert_eq!(
            cold.output.image.pixels, direct.output.image.pixels,
            "cached cold pixels must match direct render for `{addr}`"
        );

        let warm = engine
            .render("akdesign.toml", Some(addr), &cached_req)
            .unwrap_or_else(|e| panic!("cached warm render `{addr}`: {e}"));
        assert_eq!(warm.list_cache, ListCacheStatus::Hit);
        assert_eq!(
            warm.output.image.pixels, direct.output.image.pixels,
            "cached hit pixels must match direct render for `{addr}`"
        );
    }
}

#[test]
fn inspect_at_on_colliding_addresses_reports_exact_file_and_line() {
    let dir = create_project();
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = InspectRequest {
        x: 20.0,
        y: 15.0,
        depth: InspectDepth::All,
        pad_px: 8,
        render: cpu_req(ListCacheMode::ReadWrite),
    };

    let cases = [
        (
            "screens/home.akd#header",
            scoped_id("header", "screens/home.akd"),
            "screens/home.akd",
            5u32,
            [255, 0, 0, 255],
        ),
        (
            "screens/settings.akd#header",
            scoped_id("header", "screens/settings.akd"),
            "screens/settings.akd",
            6u32,
            [0, 255, 0, 255],
        ),
        (
            "components/card.akd#header",
            scoped_id("header", "components/card.akd"),
            "components/card.akd",
            2u32,
            [0, 0, 255, 255],
        ),
    ];

    for (addr, expected_id, expected_file, expected_line, expected_rgba) in cases {
        let report = engine
            .inspect_at("akdesign.toml", Some(addr), &req)
            .unwrap_or_else(|e| panic!("inspect_at `{addr}`: {e}"));
        assert_eq!(report.rgba, expected_rgba, "rgba for `{addr}`");
        let hit = report
            .hits
            .first()
            .unwrap_or_else(|| panic!("expected hit for `{addr}`"));
        assert_eq!(hit.node_id, expected_id, "canonical NodeId for `{addr}`");
        let span = hit
            .details
            .source
            .as_ref()
            .unwrap_or_else(|| panic!("expected source span for `{addr}`"));
        assert_eq!(span.file, expected_file, "source file for `{addr}`");
        assert_eq!(
            span.position().map(|(line, _)| line),
            Some(expected_line),
            "source line for `{addr}` (span={span:?})"
        );
    }
}
