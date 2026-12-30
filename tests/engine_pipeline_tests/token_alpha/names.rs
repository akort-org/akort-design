//! Braces in the names of collections and variables, which a file from Figma may have.

use std::fs;

use akort_design::assets::ValidationMode;
use akort_design::engine::DesignEngine;
use akort_design::raster::RenderBackend::Cpu;

use crate::token_alpha_fixtures::*;

const BRACES: &str = r##"design "Brace" version=1 {
  tokens "A{B}" {
    color brand = #c80000
    color "has{brace}" = #0000c8
    color "soft{20}" = alias("A{B}", "has{brace}{50%}")
  }
  artboard "root" id="root" w=80 h=20 fill=#c8c8c8 {
    rect "a" id="a" w=20 h=20 { fill solid token="A{B}/brand" }
    rect "b" id="b" x=20 w=20 h=20 { fill solid token="A{B}/has{brace}" }
    rect "c" id="c" x=40 w=20 h=20 { fill solid token="A{B}/has{brace}{20%}" }
    rect "d" id="d" x=60 w=20 h=20 { fill solid token="A{B}/soft{20}" }
  }
}
"##;

#[test]
fn an_import_with_braces_in_its_names_can_be_checked_built_and_imported_again() {
    let dir = workspace(&[("a.akd", BRACES)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mut file = "a.akd".to_owned();
    for round in 0..3 {
        let check = engine.check(&file, ValidationMode::LosslessImport);
        assert!(check.expect("check").passed, "{file}");
        let req = request("light", Cpu);
        let req = akort_design::engine::RenderRequest {
            overlay: None,
            ..req
        };
        let image = render(&engine, &file, Some("root"), &req, false)
            .output
            .image;
        for (x, color) in [
            (10, [200, 0, 0]),
            (30, [0, 0, 200]),
            (50, [160, 160, 200]),
            (70, [100, 100, 200]),
        ] {
            let [r, g, b] = color;
            assert_eq!(rgba(&image, x, 10), [r, g, b, 255], "{file} at {x}");
        }
        let fig = engine.compile_to_fig(&file, None, None).expect("build");
        let name = format!("r{round}.fig");
        fs::copy(dir.path().join(fig.path), dir.path().join(&name)).expect("copy");
        let report = engine.import(&name, &format!("r{round}")).expect("import");
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        file = format!("r{round}.akd");
        let text = fs::read_to_string(dir.path().join(&file)).expect("text");
        for part in [r#"tokens "A{B}""#, r#"token="A{B}/has{brace}{20%}""#] {
            assert!(text.contains(part), "{text}");
        }
    }
}

#[test]
fn an_unknown_name_with_braces_is_an_unknown_token() {
    let source = BRACES.replace("A{B}/brand", "A{B}/bra{nd}");
    let dir = workspace(&[("a.akd", &source)]);
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let check = engine.check("a.akd", ValidationMode::LosslessImport);
    let error = check.expect_err("check must fail").to_string();
    assert!(error.contains("A{B}/bra{nd}"), "{error}");
}
