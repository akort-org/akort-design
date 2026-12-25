//! Stops of a gradient that take their colour from a variable, whose name is mostly a path like `Collection/Name`.

use akort_design::engine::DesignEngine;
use akort_design::ir::{ParseMode, PreservedFigData};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::lang::parse_source;
use tempfile::TempDir;

use crate::override_keys::wire_nodes;

const SOURCE: &str = r##"design "G" version=1 {
  tokens "Theme" modes=[light] {
    color "Brand/Main" = #ff0000
    color plain = #0000ff
  }
  artboard "A" id="a" w=60 h=40 {
    rect "R" id="r" w=30 h=10 {
      fill linear(#ff0000 token="Theme.Brand/Main" 0, $Theme.plain #0000ff 0.5, #00ff00 1)
    }
  }
}
"##;

/// The variables of the stops of the only gradient of `fig`.
fn stops(fig: &[u8]) -> KiwiValue {
    let nodes = wire_nodes(fig).into_values();
    let paints = nodes.filter_map(|node| node.field("fillPaints").cloned());
    let mut lists =
        paints.filter_map(|paints| paints.as_array()?.first()?.field("stopsVar").cloned());
    lists.next().expect("a gradient")
}

fn bound(stops: &KiwiValue) -> usize {
    let stops = stops.as_array().expect("stops").iter();
    stops
        .filter(|stop| stop.field("colorVar").is_some())
        .count()
}

#[test]
fn a_stop_keeps_a_variable_whose_name_is_a_path() {
    let doc = parse_source(SOURCE, None, ParseMode::Strict)
        .expect("parse")
        .document;
    let fig = compile_fig(&doc, &Default::default(), None).expect("build");
    let stored = stops(&fig);
    assert_eq!(bound(&stored), 2);
    for split in [false, true] {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("in.fig"), &fig).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let (report, entry) = if split {
            (engine.split_import("in.fig"), "akdesign.toml")
        } else {
            (engine.import("in.fig", "doc"), "doc.akdesign")
        };
        report.expect("import");
        let built = engine.compile_to_fig_reported(entry, None, None);
        let path = built.expect("build").0.path;
        let own = std::fs::read(dir.path().join(path)).expect("read .fig");
        let [own, stored] = [&own, &fig].map(|fig| {
            let mut nodes = wire_nodes(fig);
            // The import names the document after the file.
            nodes.remove(&(0, 0)).expect("document");
            nodes
        });
        assert_eq!(own, stored, "split: {split}");
    }
}

/// Texts of level 9 and older left such a variable out.
#[test]
fn an_older_text_keeps_the_variables_of_its_file() {
    let doc = parse_source(SOURCE, None, ParseMode::Strict)
        .expect("parse")
        .document;
    let fig = compile_fig(&doc, &Default::default(), None).expect("build");
    let (mut doc, assets) = import_fig(&fig).expect("import");
    let mut layers = doc.nodes.values_mut();
    let layer = layers.find(|node| node.name == "R").expect("layer");
    let akort_design::ir::PaintKind::GradientLinear { stops: own, .. } = &mut layer.fills[0].kind
    else {
        panic!("a gradient");
    };
    own[0].token_ref = None;
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = 9;
    doc.preserved = Some(preserved.into());
    let rebuilt = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(stops(&rebuilt), stops(&fig));
}
