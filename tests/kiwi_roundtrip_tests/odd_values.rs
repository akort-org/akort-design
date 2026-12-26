//! Values that Figma may store and that no file of ours has: an import writes a text that can be read, or says what it left out.

use akort_design::engine::DesignEngine;
use akort_design::ir::{CapabilityDiagnostic, NodeId};
use akort_design::kiwi::KiwiValue;
use tempfile::TempDir;

use crate::override_keys::{export, fig, import, instance_nc, layer_nc, text, wire_nodes};
use crate::preserved_roundtrip::{kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Fields = Vec<(&'static str, KiwiValue)>;

fn paint() -> KiwiValue {
    let color = ["r", "g", "b", "a"].map(|channel| (channel, KiwiValue::Float(1.0)));
    KiwiValue::Array(vec![kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", kv_obj(color)),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ])])
}

/// Imports `source` both ways, builds it again and gives the records and all that both steps said.
fn round_trip(source: &[u8]) -> Vec<CapabilityDiagnostic> {
    let mut said = Vec::new();
    for split in [false, true] {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("in.fig"), source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let (report, entry) = if split {
            (engine.split_import("in.fig"), "akdesign.toml")
        } else {
            (engine.import("in.fig", "doc"), "doc.akdesign")
        };
        said.extend(report.expect("import").diagnostics);
        let built = engine.compile_to_fig_reported(entry, None, None);
        let (artifact, found) = built.expect("build");
        said.extend(found);
        let bytes = std::fs::read(dir.path().join(artifact.path)).expect("read .fig");
        assert_eq!(wire_nodes(&bytes), wire_nodes(source), "split: {split}");
    }
    said
}

fn says(found: &[CapabilityDiagnostic], code: &str) -> bool {
    found.iter().any(|found| found.code == code)
}

#[test]
fn a_slice_with_a_look_and_a_layer_comes_back() {
    let look = vec![("fillPaints", paint())];
    let found = round_trip(&fig(
        vec![
            layer_nc(10, 1, "SLICE", "slice", look),
            layer_nc(11, 10, "RECTANGLE", "inner", vec![]),
        ],
        vec![],
    ));
    assert!(says(&found, "SliceContentNotUsed"), "{found:?}");
    assert!(!says(&found, "ImportedTextUnreadable"), "{found:?}");
}

#[test]
fn a_width_point_before_the_first_segment_comes_back() {
    let point = kv_obj([
        ("position", KiwiValue::Float(0.5)),
        ("ascent", KiwiValue::Float(1.0)),
        ("descent", KiwiValue::Float(2.0)),
        ("segmentId", KiwiValue::Int(-1)),
    ]);
    let fields = vec![
        ("strokePaints", paint()),
        ("variableWidthPoints", KiwiValue::Array(vec![point])),
    ];
    round_trip(&fig(
        vec![layer_nc(10, 1, "RECTANGLE", "r", fields)],
        vec![],
    ));
}

fn text_nc(local: u32, mut fields: Fields) -> KiwiValue {
    let font = kv_obj([
        ("family", text("Inter")),
        ("style", text("Regular")),
        ("postscript", text("")),
    ]);
    fields.push(("fontName", font));
    fields.push(("fontSize", KiwiValue::Float(16.0)));
    layer_nc(local, 1, "TEXT", "t", fields)
}

#[test]
fn a_font_axis_with_an_unreadable_tag_is_named() {
    let axis = |tag: u32| {
        kv_obj([
            ("axisTag", KiwiValue::Uint(tag)),
            ("axisName", text("Odd")),
            ("value", KiwiValue::Float(1.0)),
        ])
    };
    let odd = u32::from_be_bytes([0xc3, 0xa4, b'a', b'b']);
    let slant = u32::from_be_bytes(*b"slnt");
    for (tag, is_odd) in [(odd, true), (0, true), (slant, false)] {
        let fields = vec![
            ("textData", kv_obj([("characters", text("a"))])),
            ("fontVariations", KiwiValue::Array(vec![axis(tag)])),
        ];
        let (doc, _) = import(&fig(vec![text_nc(10, fields)], vec![]));
        let found = doc.preserved.as_ref().expect("envelope");
        let found = found.import_diagnostics().entries();
        assert_eq!(found.contains_key("FontAxisNotInText"), is_odd, "{tag}");
    }
}

#[test]
fn lines_without_a_word_are_named_and_survive_an_edit() {
    let line = |kind: &str, direction: &str| {
        kv_obj([
            ("lineType", KiwiValue::enum_named(kind)),
            ("styleId", KiwiValue::Int(0)),
            ("indentationLevel", KiwiValue::Int(0)),
            ("sourceDirectionality", KiwiValue::enum_named(direction)),
            ("listStartOffset", KiwiValue::Int(0)),
            ("isFirstLineOfList", KiwiValue::Bool(false)),
        ])
    };
    for (kind, direction, is_odd) in [
        ("BLOCKQUOTE", "AUTO", true),
        ("HEADER", "AUTO", true),
        ("PLAIN", "RTL", true),
        ("PLAIN", "AUTO", false),
    ] {
        let lines = KiwiValue::Array(vec![line(kind, direction)]);
        let data = kv_obj([("characters", text("a")), ("lines", lines)]);
        let source = fig(vec![text_nc(10, vec![("textData", data)])], vec![]);
        let (mut doc, assets) = import(&source);
        let found = doc.preserved.as_ref().expect("envelope");
        let found = found.import_diagnostics().entries();
        assert_eq!(found.contains_key("TextLineStyleIgnored"), is_odd, "{kind}");
        doc.nodes.get_mut(&NodeId::new("t")).expect("text").opacity = 0.5;
        let edited = wire_nodes(&export(&doc, &assets));
        let lines = |nodes: &std::collections::BTreeMap<(u32, u32), KiwiValue>| {
            let data = nodes[&(1, 10)].field("textData").expect("textData");
            data.field("lines").cloned()
        };
        assert_eq!(lines(&edited), lines(&wire_nodes(&source)), "{kind}");
    }
}

/// A component that the file has and somebody took out of the text is no part of another library.
#[test]
fn an_instance_of_a_deleted_component_fails_the_build() {
    let source = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "1:10", vec![]),
            instance_nc(12, "1:12", 10, vec![]),
        ],
        vec![],
    );
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), &source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.import("in.fig", "doc").expect("import");
    let path = dir.path().join("doc.akdesign");
    let body = std::fs::read_to_string(&path).expect("read");
    let kept = body.lines().filter(|line| !line.contains("component \""));
    let kept: Vec<_> = kept.collect();
    assert_eq!(kept.len() + 1, body.lines().count(), "{body}");
    std::fs::write(&path, kept.join("\n")).expect("write");
    let error = engine.compile_to_fig_reported("doc.akdesign", None, None);
    let error = error.expect_err("the component is gone").to_string();
    assert!(error.contains("unresolved component `1:10`"), "{error}");
}

/// Scopes of variables that a newer Figma may add.
#[test]
fn a_variable_scope_without_a_word_comes_back_as_it_is() {
    use akort_design::ir::ParseMode;
    use akort_design::lang::{AkDesignFormatter, parse_source};
    use akort_design::traits::DesignFormatter as _;

    let source = "design \"V\" version=1 {\n  tokens \"T\" modes=[light] {\n    color ink = #000000 scopes=[gap, \"NEW_SCOPE\"]\n  }\n}\n";
    let doc = parse_source(source, None, ParseMode::Strict)
        .expect("parse")
        .document;
    let written = AkDesignFormatter::new().format(&doc);
    assert!(written.contains("scopes=[gap, \"NEW_SCOPE\"]"), "{written}");
}

#[test]
fn an_unreadable_guide_of_a_grid_style_is_named() {
    let guide = kv_obj([
        ("type", KiwiValue::enum_named("STRETCH")),
        ("axis", KiwiValue::enum_named("X")),
        ("numSections", KiwiValue::Int(-7)),
    ]);
    let style = vec![
        ("parentIndex", mk_pi(0, 1, "a")),
        ("styleType", KiwiValue::enum_named("GRID")),
        ("size", mk_sz(1.0, 1.0)),
        ("layoutGrids", KiwiValue::Array(vec![guide])),
    ];
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let bound = vec![("styleIdForGrid", kv_obj([("guid", mk_guid(1, 50))]))];
    let source = fig(
        vec![
            layer_nc(10, 1, "FRAME", "f", bound),
            mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
            mk_nc(1, 50, "FRAME", "Columns", style),
        ],
        vec![],
    );
    let (doc, _) = import(&source);
    let found = doc.preserved.as_ref().expect("envelope");
    let found = found.import_diagnostics().entries();
    assert!(found.contains_key("GuideUnreadable"), "{found:?}");
}
