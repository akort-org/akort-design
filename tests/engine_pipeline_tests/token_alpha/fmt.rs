use std::fs;

use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

#[test]
fn fmt_is_idempotent_and_keeps_the_render() {
    let source = paints()
        .replace("fill=$brand/20%\n", "fill=$brand/0.2\n")
        .replace("$soft/50%", "$soft/0.5")
        .replace("stroke $ink/15%", "stroke $ink/0.15")
        .replace(
            "artboard \"root\"",
            "page \"Home\" id=\"home\" bg=$bg/1 {\n  artboard \"root\"",
        )
        .replace("\n  }\n}\n", "\n  }\n  }\n}\n");
    let gradient = gradients().replace("$brand/0 1", "$brand/0.0 1");
    let dir = workspace(&[("p.akd", &source), ("g.akd", &gradient)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let shoot = |file: &str, mode: &str| {
        let req = request(mode, Cpu);
        render(&engine, file, Some("root"), &req, true).output.image
    };
    for file in ["p.akd", "g.akd"] {
        let before: Vec<_> = MODES.iter().map(|mode| shoot(file, mode)).collect();
        engine.fmt(file, false, true).expect("fmt");
        let once = fs::read_to_string(dir.path().join(file)).expect("read");
        engine.fmt(file, false, true).expect("fmt again");
        let twice = fs::read_to_string(dir.path().join(file)).expect("read");
        assert_eq!(once, twice, "{file}: fmt is not idempotent");
        for (mode, image) in MODES.iter().zip(before) {
            assert!(
                shoot(file, mode) == image,
                "{file} {mode}: fmt changed the render"
            );
        }
    }
    let text = fs::read_to_string(dir.path().join("p.akd")).expect("read");
    for written in [
        "$brand/20%",
        "$soft/50%",
        "$ink/15%",
        "bg=$bg/100%",
        "color=$ink/20%",
    ] {
        assert!(text.contains(written), "no `{written}`:\n{text}");
    }
    assert!(text.contains("$brand/20% opacity=0.5"), "{text}");
    let text = fs::read_to_string(dir.path().join("g.akd")).expect("read");
    assert!(text.contains("$brand/0%"), "{text}");
}
