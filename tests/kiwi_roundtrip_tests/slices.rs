//! A slice marks a part of the page for an export. It has a place and a size, and draws nothing.

use akort_design::assets::ValidationMode;
use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::{AssetStore, NodeKind, NodeRecord, ParseMode, PreservedFigData};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::override_keys::{fig, import, layer_nc, wire_nodes};

const SLICE: &str =
    r#"slice "Hero" id="hero" x=4 y=6 w=30 h=20 { export png scale=2 suffix="@2x" }"#;

fn source(slice: &str) -> String {
    format!(
        r#"design "S" version=1 {{
  artboard "A" id="a" w=60 h=40 fill=#ffffff {{
    rect "R" id="r" x=10 y=10 w=30 h=10 fill=#ff0000
    {slice}
  }}
}}
"#
    )
}

fn slice(nodes: &std::collections::BTreeMap<akort_design::ir::NodeId, NodeRecord>) -> &NodeRecord {
    let mut found = nodes.values().filter(|node| node.name == "Hero");
    found.next().expect("a slice")
}

#[test]
fn a_slice_goes_to_the_fig_file_and_comes_back() {
    let parsed = parse_source(&source(SLICE), None, ParseMode::Strict).expect("parse");
    let doc = parsed.document;
    assert_eq!(slice(&doc.nodes).kind, NodeKind::Slice);
    assert!(
        AkDesignFormatter::new()
            .format(&doc)
            .contains("slice \"Hero\"")
    );

    let fig = compile_fig(&doc, &AssetStore::new(), None).expect("build");
    let nodes = wire_nodes(&fig);
    let named = |node: &&KiwiValue| node.field("name").and_then(KiwiValue::as_str) == Some("Hero");
    let stored = nodes.values().find(named).expect("a stored slice");
    assert_eq!(
        stored.field("type").and_then(KiwiValue::as_str),
        Some("SLICE")
    );
    let presets = stored.field("exportSettings").and_then(KiwiValue::as_array);
    assert_eq!(presets.map(<[KiwiValue]>::len), Some(1));
    for look in [
        "fillPaints",
        "strokePaints",
        "effects",
        "fillGeometry",
        "strokeWeight",
    ] {
        assert_eq!(stored.field(look), None, "{look}");
    }

    let (again, assets) = import_fig(&fig).expect("import");
    let own = slice(&again.nodes);
    assert_eq!(
        (own.kind, own.transform.m02, own.transform.m12),
        (NodeKind::Slice, 4.0, 6.0)
    );
    assert_eq!((own.width, own.height), (30.0, 20.0));
    assert_eq!(own.export_presets, slice(&doc.nodes).export_presets);
    let rebuilt = compile_fig(&again, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&rebuilt), nodes);
}

#[test]
fn a_slice_has_no_look_and_no_layers() {
    for (wrong, message) in [
        (
            r#"slice "S" id="s" w=9 h=9 fill=#ff0000"#,
            "a slice draws nothing",
        ),
        (
            r#"slice "S" id="s" w=9 h=9 { stroke solid color=#ff0000 }"#,
            "a slice draws nothing",
        ),
        (
            r#"slice "S" id="s" w=9 h=9 { rect "R" id="q" w=1 h=1 }"#,
            "a slice holds no layers",
        ),
    ] {
        let error = parse_source(&source(wrong), None, ParseMode::Strict).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[test]
fn a_slice_draws_nothing_and_says_so_where_it_is_the_target() {
    let render = |slice: &str, target: &str| {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("s.akdesign"), source(slice)).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let output = engine.render("s.akdesign", Some(target), &RenderRequest::default());
        output.expect("render").output
    };
    let (with, without) = (render(SLICE, "a"), render("", "a"));
    assert!(with.png_bytes == without.png_bytes, "the slice shows");
    let says = |output: &akort_design::raster::RasterOutput| {
        let mut found = output.diagnostics.iter();
        found.any(|found| found.code == "SliceNotDrawn")
    };
    assert!(
        !says(&with),
        "nothing is missing in the picture of the page"
    );
    assert!(says(&render(SLICE, "hero")));
}

#[test]
fn a_slice_over_a_layer_is_no_overlap() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("s.akdesign");
    std::fs::write(path, source(SLICE)).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let checked = engine.check_strict("s.akdesign", ValidationMode::StrictAuthoring);
    let issues = checked.expect("check").lint.issues;
    assert!(issues.is_empty(), "{issues:?}");
}

/// Kinds that the language has no word for are taken for frames, which has to be said.
#[test]
fn a_layer_of_an_unknown_kind_is_reported() {
    let count = |kind| {
        let (doc, _) = import(&fig(vec![layer_nc(10, 1, kind, "box", vec![])], vec![]));
        let preserved = doc.preserved.as_ref().expect("envelope");
        let entries = preserved.import_diagnostics().entries();
        entries.get("LayerKindNotInText").map(|entry| entry.count)
    };
    assert_eq!(count("WIDGET"), Some(1));
    assert_eq!(count("SLICE"), None);
    assert_eq!(count("FRAME"), None);
}

/// Texts of level 8 and older call a slice a frame.
#[test]
fn an_older_text_keeps_the_slice_of_its_file() {
    let doc = parse_source(&source(SLICE), None, ParseMode::Strict);
    let doc = doc.expect("parse").document;
    let fig = compile_fig(&doc, &AssetStore::new(), None).expect("build");
    let (mut doc, assets) = import_fig(&fig).expect("import");
    let mut found = doc.nodes.values_mut().filter(|node| node.name == "Hero");
    found.next().expect("a slice").kind = NodeKind::Frame;
    let mut preserved = PreservedFigData::clone(doc.preserved.as_ref().expect("envelope"));
    preserved.text_level = 8;
    doc.preserved = Some(preserved.into());
    let rebuilt = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&rebuilt), wire_nodes(&fig));
}
