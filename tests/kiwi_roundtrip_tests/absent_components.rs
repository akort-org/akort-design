//! Instances of components, and paints with tokens, that a `.fig` file names but does not hold.

use akort_design::engine::DesignEngine;
use akort_design::ir::{AkDesignDocument, CapabilityDiagnostic, NodeId};
use akort_design::kiwi::{KiwiValue, import_fig};
use akort_design::variables::get_variable_defs;
use akort_design::vcs::merge_scenes;
use tempfile::TempDir;

use crate::override_keys::{fig, instance_nc, layer_nc, row, text, wire_nodes};
use crate::preserved_roundtrip::{kv_obj, mk_guid, mk_nc, mk_pi};

const CODE: &str = "ComponentNotInFile";
/// Two components, a variable and a style that the file does not have.
const ABSENT: u32 = 900;
const OTHER: u32 = 901;
const TOKEN: u32 = 902;
const STYLE: u32 = 903;

fn paint(token: Option<u32>) -> KiwiValue {
    let color = ["r", "g", "b", "a"].map(|channel| (channel, KiwiValue::Float(1.0)));
    let word = KiwiValue::enum_named;
    let mut fields = vec![
        ("type", word("SOLID")),
        ("color", kv_obj(color)),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ];
    if let Some(token) = token {
        let alias = kv_obj([("alias", kv_obj([("guid", mk_guid(1, token))]))]);
        let bound = kv_obj([
            ("value", alias),
            ("dataType", word("ALIAS")),
            ("resolvedDataType", word("COLOR")),
        ]);
        fields.push(("colorVar", bound));
    }
    let fields = fields.into_iter();
    KiwiValue::Object(fields.map(|(k, v)| (k.to_owned(), v)).collect())
}

fn source() -> Vec<u8> {
    let swap = row(&[(1, 11)], vec![("overriddenSymbolID", mk_guid(1, OTHER))]);
    let words = row(
        &[(1, 77)],
        vec![("textData", kv_obj([("characters", text("Action"))]))],
    );
    let on_canvas = |local: u32| ("parentIndex", mk_pi(0, 1, &format!("a{local}")));
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let sample = || ("fillPaints", KiwiValue::Array(vec![paint(None)]));
    let style = |kind| vec![("styleType", KiwiValue::enum_named(kind)), sample()];
    let with_place = |local, mut fields: Vec<_>| {
        fields.push(on_canvas(local));
        fields
    };
    let bound = vec![
        ("fillPaints", KiwiValue::Array(vec![paint(Some(TOKEN))])),
        ("styleIdForFill", kv_obj([("guid", mk_guid(1, STYLE))])),
    ];
    let nested = vec![("symbolData", kv_obj([("symbolID", mk_guid(1, ABSENT))]))];
    fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "1:10", vec![]),
            layer_nc(11, 10, "INSTANCE", "1:11", nested),
            layer_nc(20, 1, "RECTANGLE", "1:20", bound),
            instance_nc(40, "1:40", ABSENT, vec![words]),
            instance_nc(41, "1:41", 10, vec![swap]),
            mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
            mk_nc(1, 50, "FRAME", "Columns", with_place(50, style("GRID"))),
            mk_nc(1, 51, "RECTANGLE", "Card", with_place(51, style("EFFECT"))),
        ],
        vec![],
    )
}

fn absent(found: &[CapabilityDiagnostic]) -> Vec<&str> {
    let of_code = found.iter().filter(|found| found.code == CODE);
    of_code.map(|found| found.message.as_str()).collect()
}

fn built(target: &str, entry: &str, edit: bool) -> (Vec<u8>, Vec<CapabilityDiagnostic>) {
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), source()).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let report = if target == "split" {
        engine.split_import("in.fig")
    } else {
        engine.import("in.fig", "doc")
    };
    let report = report.expect("import");
    assert_eq!(absent(&report.diagnostics).len(), 1, "{report:?}");
    if edit {
        let path = dir.path().join(entry);
        let body = std::fs::read_to_string(&path).expect("read");
        // Every layer but the instance keeps its record; the instance is written anew.
        let edited = body.replacen("id=\"1:40\"", "id=\"1:40\" opacity=0.5", 1);
        assert_ne!(edited, body);
        std::fs::write(&path, edited).expect("write");
    }
    let built = engine.compile_to_fig_reported(entry, None, None);
    let (artifact, found) = built.expect("build");
    let bytes = std::fs::read(dir.path().join(&artifact.path)).expect("read .fig");
    (bytes, found)
}

#[test]
fn an_instance_of_an_absent_component_comes_back_with_all_it_states() {
    let stored = wire_nodes(&source());
    for (target, entry) in [("single", "doc.akdesign"), ("split", "akdesign.toml")] {
        let (bytes, found) = built(target, entry, false);
        let messages = absent(&found);
        assert_eq!(messages.len(), 2, "one for each component: {found:?}");
        assert!(messages[0].contains("`1:900`"), "{messages:?}");
        assert!(messages[0].contains("2 instance(s)"), "{messages:?}");
        assert!(messages[1].contains("1 instance(s)"), "{messages:?}");
        let styles = found.iter().filter(|found| found.code == "StyleNotInFile");
        assert_eq!(styles.count(), 1, "{found:?}");
        let tokens = found.iter().filter(|found| found.code == "TokenNotInFile");
        let tokens: Vec<_> = tokens.map(|found| found.message.as_str()).collect();
        assert!(
            matches!(&tokens[..], [only] if only.contains("`1:902`")),
            "{found:?}"
        );
        assert_eq!(wire_nodes(&bytes), stored, "{target}");
    }
}

#[test]
fn an_edited_instance_keeps_the_reference_and_its_overrides() {
    let stored = wire_nodes(&source());
    let edited = wire_nodes(&built("single", "doc.akdesign", true).0);
    let symbol = |nodes: &std::collections::BTreeMap<(u32, u32), KiwiValue>| {
        let data = nodes[&(1, 40)].field("symbolData").cloned();
        data.expect("symbolData")
    };
    assert_eq!(symbol(&edited).field("symbolID"), Some(&mk_guid(1, ABSENT)));
    let rows = |data: &KiwiValue| {
        let rows = data.field("symbolOverrides").and_then(KiwiValue::as_array);
        let texts = rows.expect("rows").iter().filter_map(|row| {
            let data = row.field("textData")?.field("characters")?;
            Some((row.field("guidPath")?.clone(), data.clone()))
        });
        texts.collect::<Vec<_>>()
    };
    assert_eq!(rows(&symbol(&edited)), rows(&symbol(&stored)));
}

#[test]
fn a_reference_that_no_file_wrote_is_still_an_error() {
    let dir = TempDir::new().expect("temp dir");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let body = "design \"T\" version=1 {\n  page \"P\" id=\"p\" {\n    instance \"a\" id=\"a\" component=\"crad\"\n  }\n}\n";
    std::fs::write(dir.path().join("doc.akdesign"), body).expect("write");
    let error = engine.compile_to_fig_reported("doc.akdesign", None, None);
    let error = error.expect_err("no such component").to_string();
    assert!(error.contains("unresolved component `crad`"), "{error}");
}

/// Edits the layer whose paint and style name absent records, and drops the envelope or not.
fn edited_layer(target: &str, has_envelope: bool) -> (TempDir, DesignEngine, String) {
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), source()).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let (entry, envelope) = if target == "split" {
        engine.split_import("in.fig").expect("import");
        ("akdesign.toml", "preservation/fig-envelope.json")
    } else {
        engine.import("in.fig", "doc").expect("import");
        ("doc.akdesign", "doc.akdesign.fig-envelope.json")
    };
    let texts = walk(dir.path());
    let edited = texts.iter().filter(|path| {
        let body = std::fs::read_to_string(path).expect("read");
        let edited = body.replacen("id=\"1:20\"", "id=\"1:20\" opacity=0.5", 1);
        std::fs::write(path, &edited).expect("write");
        edited != body
    });
    assert_eq!(edited.count(), 1);
    if !has_envelope {
        std::fs::remove_file(dir.path().join(envelope)).expect("remove");
        for path in texts {
            let body = std::fs::read_to_string(&path).expect("read");
            let line = format!("  preservation \"{envelope}\"\n");
            std::fs::write(&path, body.replace(&line, "")).expect("write");
        }
    }
    (dir, engine, entry.to_owned())
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir)
        .expect("list")
        .map(|entry| entry.expect("entry").path());
    let found = entries.flat_map(|path| {
        if path.is_dir() {
            walk(&path)
        } else {
            vec![path]
        }
    });
    found
        .filter(|path| path.extension().is_some_and(|ext| ext == "akdesign"))
        .collect()
}

#[test]
fn an_edited_layer_keeps_an_absent_token_and_style() {
    let stored = wire_nodes(&source());
    for target in ["single", "split"] {
        let (dir, engine, entry) = edited_layer(target, true);
        let built = engine.compile_to_fig_reported(&entry, None, None);
        let (artifact, found) = built.expect("build");
        for code in ["TokenNotInFile", "StyleNotInFile"] {
            let of_code = found.iter().filter(|found| found.code == code);
            assert_eq!(of_code.count(), 1, "{code}: {found:?}");
        }
        let bytes = std::fs::read(dir.path().join(&artifact.path)).expect("read .fig");
        let own = &wire_nodes(&bytes)[&(1, 20)];
        assert_eq!(own.field("opacity"), Some(&KiwiValue::Float(0.5)));
        let of = |record: &KiwiValue| {
            let paint = record.field("fillPaints")?.as_array()?.first()?;
            Some((
                paint.field("colorVar")?.clone(),
                paint.field("color")?.clone(),
            ))
        };
        assert!(of(own).is_some());
        assert_eq!(of(own), of(&stored[&(1, 20)]), "{target}");
        let style = |record: &KiwiValue| record.field("styleIdForFill").cloned();
        assert_eq!(style(own), style(&stored[&(1, 20)]), "{target}");
    }
}

#[test]
fn a_project_without_its_envelope_builds_with_absent_references() {
    for target in ["single", "split"] {
        let (_dir, engine, entry) = edited_layer(target, false);
        let built = engine.compile_to_fig_reported(&entry, None, None);
        let found = built.expect("build").1;
        for code in ["EnvelopeMissing", "TokenNotInFile", "StyleNotInFile", CODE] {
            assert!(
                found.iter().any(|found| found.code == code),
                "{code}: {found:?}"
            );
        }
    }
}

#[test]
fn the_variables_of_a_file_are_listed_beside_absent_ones() {
    let (doc, _) = import_fig(&source()).expect("import");
    for node in [None, Some("1:20")] {
        let report = get_variable_defs(&doc, node, None, None).expect("variables");
        let codes = report.diagnostics.iter().map(|found| found.code.as_str());
        let codes: Vec<_> = codes.collect();
        assert_eq!(
            codes,
            ["UnresolvedVariableBinding", "UnresolvedStyleReference"]
        );
    }
}

#[test]
fn a_merge_keeps_absent_references() {
    let (base, _) = import_fig(&source()).expect("import");
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let set = |doc: &mut AkDesignDocument, id: &str, opacity| {
        doc.nodes.get_mut(&NodeId::new(id)).expect("layer").opacity = opacity;
    };
    set(&mut ours, "1:20", 0.5);
    set(&mut theirs, "1:40", 0.25);
    let merged = merge_scenes(&base, &ours, &theirs).expect("merge");
    assert!(merged.conflicts.is_empty());
    set(&mut ours, "1:40", 0.25);
    assert_eq!(merged.document.nodes, ours.nodes);
}

/// A shared paint style is baked with the colours of its variables, and keeps the ids of those that are absent.
#[test]
fn an_edited_paint_style_keeps_absent_tokens() {
    let word = KiwiValue::enum_named;
    let gradient = {
        let bound = paint(Some(TOKEN));
        let variable = bound.field("colorVar").expect("variable").clone();
        let color = bound.field("color").expect("color").clone();
        let stop = |position, variable: Option<KiwiValue>| {
            let mut fields = vec![
                ("color".to_owned(), color.clone()),
                ("position".to_owned(), KiwiValue::Float(position)),
            ];
            fields.extend(variable.map(|variable| ("colorVar".to_owned(), variable)));
            KiwiValue::Object(fields.into_iter().collect())
        };
        kv_obj([
            ("type", word("GRADIENT_LINEAR")),
            ("opacity", KiwiValue::Float(1.0)),
            ("visible", KiwiValue::Bool(true)),
            (
                "stops",
                KiwiValue::Array(vec![stop(0.0, None), stop(1.0, None)]),
            ),
            (
                "stopsVar",
                KiwiValue::Array(vec![stop(0.0, Some(variable)), stop(1.0, None)]),
            ),
        ])
    };
    let paints = KiwiValue::Array(vec![paint(Some(TOKEN)), gradient]);
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let style = vec![
        ("parentIndex", mk_pi(0, 1, "a")),
        ("styleType", word("FILL")),
        ("fillPaints", paints),
    ];
    let source = fig(
        vec![
            mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
            mk_nc(1, 60, "RECTANGLE", "Ink", style),
        ],
        vec![],
    );
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), &source).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.import("in.fig", "doc").expect("import");
    let path = dir.path().join("doc.akdesign");
    let body = std::fs::read_to_string(&path).expect("read");
    let edited = body.replacen("paint \"Ink\"", "paint \"Ink\" description=\"Edited\"", 1);
    assert_ne!(edited, body);
    std::fs::write(&path, edited).expect("write");
    let built = engine.compile_to_fig_reported("doc.akdesign", None, None);
    let bytes = std::fs::read(dir.path().join(built.expect("build").0.path)).expect("read .fig");
    let ids = |fig: &[u8]| {
        let record = wire_nodes(fig)[&(1, 60)].clone();
        let paints = record.field("fillPaints").and_then(KiwiValue::as_array);
        let paints = paints.expect("paints").to_vec();
        let stops = paints[1].field("stopsVar").and_then(KiwiValue::as_array);
        let stop = stops.expect("stops")[0].field("colorVar").cloned();
        (paints[0].field("colorVar").cloned(), stop)
    };
    assert_eq!(ids(&bytes), ids(&source));
}
