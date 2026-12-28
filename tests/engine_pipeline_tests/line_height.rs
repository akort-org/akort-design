//! `line-height` as a percentage and as pixels, drawn and through a `.fig` file.

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::RgbaImage;
use akort_design::kiwi::import_fig;
use akort_design::lang::AkDesignFormatter;
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::common::write_workspace_file;

fn engine(line_height: &str) -> (TempDir, DesignEngine) {
    let source = format!(
        r##"design "Lines" version=1 {{
  artboard "Screen" id="screen" w=120 h=120 fill=#ffffff {{
    text "ab\ncd\nef" id="t" font="Inter" size=20 line-height={line_height} color=#000000 auto-resize=width-and-height
  }}
}}
"##
    );
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

fn render(line_height: &str) -> RgbaImage {
    let (_dir, engine) = engine(line_height);
    let request = RenderRequest::default();
    let result = engine.render_direct("doc.akdesign", Some("screen"), &request);
    let result = result.unwrap_or_else(|err| panic!("{line_height}: {err}"));
    result.output.image
}

#[test]
fn equal_line_heights_draw_the_same_pixels() {
    let same = |a: &str, b: &str| render(a).pixels == render(b).pixels;
    assert!(same("150%", "30px"));
    assert!(!same("150%", "155%"));
    assert!(!same("150%", "1.5px"));
}

#[test]
fn a_fig_file_keeps_the_unit() {
    for line_height in ["24px", "155%"] {
        let (dir, engine) = engine(line_height);
        let artifact = engine.compile_to_fig("doc.akdesign", None, None);
        let artifact = artifact.unwrap_or_else(|err| panic!("{line_height}: {err}"));
        let fig = std::fs::read(dir.path().join(&artifact.path)).expect("read artifact");
        let (doc, _) = import_fig(&fig).expect("import");
        let text = AkDesignFormatter::new().format(&doc);
        let stated = format!(" line-height={line_height} ");
        assert!(text.contains(&stated), "{line_height}: {text}");
    }
}
