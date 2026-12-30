use std::fs;

use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

use sha2::{Digest as _, Sha256};

fn build(dir: &std::path::Path, engine: &DesignEngine, source: &str) -> Vec<u8> {
    let artifact = engine.compile_to_fig(source, None, None).expect("build");
    fs::read(dir.join(artifact.path)).expect("read fig")
}

/// Builds, imports and builds three times, each time under the same names in a workspace of its own.
fn roundtrip(source: &str) -> Vec<(tempfile::TempDir, [u8; 32], Vec<u8>)> {
    let mut rounds: Vec<(tempfile::TempDir, [u8; 32], Vec<u8>)> = Vec::new();
    for _ in 0..3 {
        let dir = workspace(&[]);
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let file = match rounds.last() {
            Some((_, _, fig)) => {
                fs::write(dir.path().join("in.fig"), fig).expect("write fig");
                engine.import("in.fig", "a").expect("import");
                "a.akd"
            }
            None => {
                fs::write(dir.path().join("a.akd"), source).expect("write source");
                "a.akd"
            }
        };
        let fig = build(dir.path(), &engine, file);
        rounds.push((dir, Sha256::digest(&fig).into(), fig));
    }
    rounds
}

fn survives(source: String, check: impl Fn(&str, &akort_design::ir::RgbaImage, usize)) {
    let rounds = roundtrip(&source);
    assert_eq!(rounds[1].1, rounds[2].1, "second and third build differ");
    let engines: Vec<_> = rounds
        .iter()
        .map(|(dir, _, fig)| {
            fs::write(dir.path().join("out.fig"), fig).expect("write fig");
            DesignEngine::new(dir.path()).expect("engine")
        })
        .collect();
    for (index, mode) in MODES.iter().enumerate() {
        let req = request(mode, Cpu);
        let image = |round: usize, file: &str| {
            render(&engines[round], file, Some("root"), &req, false)
                .output
                .image
        };
        let authored = image(0, "a.akd");
        check(&format!("{mode} authored"), &authored, index);
        for (round, file) in [(0, "out.fig"), (1, "a.akd"), (2, "a.akd"), (2, "out.fig")] {
            let other = image(round, file);
            let label = format!("{mode} round {round} {file}");
            check(&label, &other, index);
            assert!(
                other == authored,
                "{label} differs from the authored render"
            );
        }
    }
}

#[test]
fn paints_and_shadows_survive_fig_roundtrips() {
    survives(paints(), assert_paints);
}

#[test]
fn gradients_survive_fig_roundtrips() {
    survives(gradients(), assert_linear);
}

#[test]
fn a_page_background_token_is_written_as_its_colour_with_a_warning() {
    let source = r##"design "B" version=1 {
  tokens "Theme" modes=[light, dark] default=light {
    color bg = #c8c8c8 dark=#282828
  }
  page "Home" id="home" bg=$bg {
    rect "a" id="a" w=10 h=10 fill=#ff00ff
    rect "b" id="b" x=30 y=30 w=10 h=10 fill=#ff00ff
  }
}
"##;
    let dir = workspace(&[("a.akd", source)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (_, diagnostics) = engine
        .compile_to_fig_reported("a.akd", None, None)
        .expect("build");
    let codes: Vec<_> = diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["PageBackgroundTokenNotExported"]);

    fs::write(
        dir.path().join("in.fig"),
        build(dir.path(), &engine, "a.akd"),
    )
    .expect("fig");
    engine.import("in.fig", "back").expect("import");
    for mode in MODES {
        let req = request(mode, Cpu);
        let image = render(&engine, "back.akd", None, &req, false).output.image;
        assert_eq!(rgba(&image, 20, 20), [200, 200, 200, 255], "{mode}");
    }
}
