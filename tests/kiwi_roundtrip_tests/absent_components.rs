//! Instances of components, and paints with tokens, that a `.fig` file names but does not hold.

use akort_design::engine::DesignEngine;
use akort_design::ir::CapabilityDiagnostic;
use akort_design::kiwi::KiwiValue;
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
