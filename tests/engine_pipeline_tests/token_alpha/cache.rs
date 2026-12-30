use akort_design::engine::{DesignEngine, ListCacheStatus};
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

fn source(value: &str, body: &str) -> String {
    format!(
        r##"design "C" version=1 {{
  tokens "Theme" modes=[light] {{
    color bg = #c8c8c8
    color t = {value}
  }}
{body}
}}
"##
    )
}

/// Renders, edits the value of `t` in the source and renders again with a new engine.
fn edited_token_shows(body: &str, node: Option<&str>, at: (u32, u32), old: [u8; 3], new: [u8; 3]) {
    let dir = workspace(&[("c.akd", &source("#000000", body))]);
    let pixel = |status: ListCacheStatus| {
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let result = render(&engine, "c.akd", node, &request("light", Cpu), false);
        assert_eq!(result.list_cache, status, "{:?}", result.output.diagnostics);
        let [r, g, b, _] = rgba(&result.output.image, at.0, at.1);
        [r, g, b]
    };
    assert_eq!(pixel(ListCacheStatus::Stored), old);
    assert_eq!(pixel(ListCacheStatus::Hit), old);
    std::fs::write(dir.path().join("c.akd"), source("#0000c8", body)).expect("edit");
    assert_eq!(pixel(ListCacheStatus::Rebuilt), new);
}

#[test]
fn a_token_used_only_by_a_shadow_invalidates_the_cached_render() {
    edited_token_shows(
        r##"  artboard "root" id="root" w=40 h=40 fill=#c8c8c8 {
    rect "r" id="r" w=20 h=20 fill=#ffffff { shadow y=10 blur=0 color=$t }
  }"##,
        Some("root"),
        (10, 25),
        [0, 0, 0],
        [0, 0, 200],
    );
}

#[test]
fn a_token_used_only_by_a_page_background_invalidates_the_cached_render() {
    edited_token_shows(
        r##"  page "Home" id="home" bg=$t {
    rect "a" id="a" w=10 h=10 fill=#ffffff
    rect "b" id="b" x=30 y=30 w=10 h=10 fill=#ffffff
  }"##,
        None,
        (20, 20),
        [0, 0, 0],
        [0, 0, 200],
    );
}

#[test]
fn a_token_used_only_through_a_faded_reference_invalidates_the_cached_render() {
    edited_token_shows(
        r##"  artboard "root" id="root" w=20 h=20 fill=#c8c8c8 {
    rect "r" id="r" w=20 h=20 fill=$t/20%
  }"##,
        Some("root"),
        (10, 10),
        [160, 160, 160],
        [160, 160, 200],
    );
}
