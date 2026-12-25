//! A file that nobody edited comes back from its text with every record as it was.

use akort_design::engine::DesignEngine;
use akort_design::kiwi::KiwiValue;
use tempfile::TempDir;

use crate::override_keys::{fig, instance_nc, text, wire_nodes};
use crate::preserved_roundtrip::{kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Fields = Vec<(&'static str, KiwiValue)>;

fn hidden(local: u32, ty: &str, position: &str, mut fields: Fields) -> KiwiValue {
    fields.push(("parentIndex", mk_pi(0, 1, position)));
    mk_nc(1, local, ty, &format!("Hidden {local}"), fields)
}

/// The internal canvas: a component order that no id gives, and a grid style with a token of a set.
fn source() -> Vec<u8> {
    let word = KiwiValue::enum_named;
    let list = |items| KiwiValue::Array(items);
    let bound = |local| {
        kv_obj([
            (
                "value",
                kv_obj([("alias", kv_obj([("guid", mk_guid(1, local))]))]),
            ),
            ("dataType", word("ALIAS")),
            ("resolvedDataType", word("FLOAT")),
        ])
    };
    let color = ["r", "g", "b", "a"].map(|channel| (channel, KiwiValue::Float(0.5)));
    let guide = kv_obj([
        ("type", word("STRETCH")),
        ("axis", word("X")),
        ("visible", KiwiValue::Bool(true)),
        ("numSections", KiwiValue::Int(4)),
        ("offset", KiwiValue::Float(0.0)),
        ("sectionSize", KiwiValue::Float(10.0)),
        ("gutterSize", KiwiValue::Float(16.0)),
        ("color", kv_obj(color)),
        ("pattern", word("STRIPES")),
        ("gutterSizeVar", bound(72)),
    ]);
    let mode = kv_obj([("id", mk_guid(1, 71)), ("name", text("light"))]);
    let value = kv_obj([
        ("value", kv_obj([("floatValue", KiwiValue::Float(16.0))])),
        ("dataType", word("FLOAT")),
        ("resolvedDataType", word("FLOAT")),
    ]);
    let value = kv_obj([("modeID", mk_guid(1, 71)), ("variableData", value)]);
    let variable = vec![
        ("variableSetID", kv_obj([("guid", mk_guid(1, 70))])),
        ("variableResolvedType", word("FLOAT")),
        (
            "variableDataValues",
            kv_obj([("entries", list(vec![value]))]),
        ),
    ];
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let size = || vec![("size", mk_sz(10.0, 10.0))];
    let style = vec![
        ("styleType", word("GRID")),
        ("layoutGrids", list(vec![guide])),
    ];
    fig(
        vec![
            instance_nc(40, "1:40", 21, vec![]),
            instance_nc(41, "1:41", 22, vec![]),
            instance_nc(42, "1:42", 23, vec![]),
            mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
            hidden(21, "SYMBOL", "~c", size()),
            hidden(22, "SYMBOL", "~a", size()),
            hidden(23, "SYMBOL", "~b", size()),
            hidden(
                70,
                "VARIABLE_SET",
                "a1",
                vec![("variableSetModes", list(vec![mode]))],
            ),
            hidden(72, "VARIABLE", "a2", variable),
            hidden(73, "FRAME", "a3", style),
        ],
        vec![],
    )
}

#[test]
fn every_record_comes_back_from_one_file_and_from_a_split_project() {
    let source = source();
    for split in [false, true] {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("in.fig"), &source).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        let (report, entry) = if split {
            (engine.split_import("in.fig"), "akdesign.toml")
        } else {
            (engine.import("in.fig", "doc"), "doc.akdesign")
        };
        report.expect("import");
        let built = engine.compile_to_fig_reported(entry, None, None);
        let path = built.expect("build").0.path;
        let bytes = std::fs::read(dir.path().join(path)).expect("read .fig");
        let (own, stored) = (wire_nodes(&bytes), wire_nodes(&source));
        assert_eq!(own.len(), stored.len());
        for (guid, record) in &stored {
            assert_eq!(&own[guid], record, "{guid:?}, split: {split}");
        }
    }
}
