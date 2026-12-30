//! Variables of a Figma file whose names end like the alpha of a reference.

use std::fs;

use akort_design::assets::ValidationMode;
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

/// An export writes each name without the `_` at its end, so the file has the reserved ones.
const SOURCE: &str = r##"design "R" version=1 {
  tokens "x{20%}" {
    color "x{20%}_" = #c80000
    color "{20%}_" = #00c800
    color "x{20%}{10%}_" = #0000c8
    color "x{20%}__" = #c8c800
    color soft = alias("x{20%}", "x{20%}_{50%}")
  }
  artboard "root" id="root" w=100 h=20 fill=#c8c8c8 {
    rect "a" id="a" w=20 h=20 { fill solid token="x{20%}/x{20%}_" }
    rect "b" id="b" x=20 w=20 h=20 { fill solid token="x{20%}/{20%}_" }
    rect "c" id="c" x=40 w=20 h=20 { fill solid token="x{20%}/x{20%}{10%}_" }
    rect "d" id="d" x=60 w=20 h=20 { fill solid token="x{20%}/x{20%}__" }
    rect "e" id="e" x=80 w=20 h=20 { fill solid token="x{20%}/soft" }
  }
}
"##;

#[test]
fn reserved_names_get_a_name_that_can_be_read_and_go_back_unchanged() {
    let dir = workspace(&[("a.akd", SOURCE)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut file = "a.akd".to_owned();
    let mut texts = Vec::new();
    for round in 0..3 {
        let check = engine.check(&file, ValidationMode::LosslessImport);
        assert!(check.expect("check").passed, "{file}");
        let req = RenderRequest {
            backend: Cpu,
            ..RenderRequest::default()
        };
        let image = render(&engine, &file, Some("root"), &req, false)
            .output
            .image;
        for (x, [r, g, b]) in [
            (10, [200, 0, 0]),
            (30, [0, 200, 0]),
            (50, [0, 0, 200]),
            (70, [200, 200, 0]),
            (90, [200, 100, 100]),
        ] {
            assert_eq!(rgba(&image, x, 10), [r, g, b, 255], "{file} at {x}");
        }
        let fig = engine.compile_to_fig(&file, None, None).expect("build");
        fs::copy(dir.path().join(fig.path), dir.path().join("in.fig")).expect("copy");
        file = format!("r{round}.akd");
        let report = engine.import("in.fig", &file).expect("import");
        let codes: Vec<_> = report.diagnostics.iter().map(|d| &d.code).collect();
        assert_eq!(codes, ["VariableNameReserved"]);
        assert!(report.diagnostics[0].message.contains("4 occurrences"));
        let text = fs::read_to_string(dir.path().join(&file)).expect("text");
        for name in ["x{20%}_", "{20%}_", "x{20%}{10%}_", "x{20%}__"] {
            assert!(text.contains(&format!("color \"{name}\" =")), "{text}");
        }
        // The first line names the design after its file.
        let (_, body) = text.split_once('\n').expect("a body");
        texts.push(body.to_owned());
    }
    assert_eq!(texts[1], texts[2]);
}
