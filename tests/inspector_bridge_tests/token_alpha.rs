//! The v1 schema names whole tokens only, so a faded one is projected as its colour.

use std::collections::BTreeMap;

use akort_design::inspector_bridge::{ProjectionOptions, project_to_inspector_v1};
use akort_design::ir::{VariableCollection, VariableValue};
use serde_json::Value;

use crate::common::{layout_box, make_artboard, make_doc_with_page, solid_paint};

const TOKENS: &str = r##"{"theme": {"name": "theme", "default_mode": "m",
    "modes": [{"id": "m", "name": "m"}], "variables": {"brand": {"name": "brand",
    "var_type": "Color", "description": null,
    "values_by_mode": {"m": {"Color": {"r": 1.0, "g": 0.0, "b": 0.0, "a": 1.0}}}}}}}"##;

#[test]
fn a_faded_token_becomes_its_colour() {
    let mut board = make_artboard("home", "Home", 100.0, 100.0);
    let id = board.id.clone();
    let layout = BTreeMap::from([(
        akort_design::ir::OccurrenceId::new("home"),
        layout_box(0.0, 0.0, 100.0, 100.0),
    )]);
    let mut collections: BTreeMap<String, VariableCollection> =
        serde_json::from_str(TOKENS).unwrap();
    let theme = collections.get_mut("theme").unwrap();
    let mut soft = theme.variables["brand"].clone();
    soft.name = "soft".to_owned();
    let alias = VariableValue::Alias {
        collection: "theme".to_owned(),
        name: "brand{50%}".to_owned(),
    };
    soft.values_by_mode.insert("m".to_owned(), alias);
    theme.variables.insert("soft".to_owned(), soft);

    for (token, fill) in [
        ("theme.brand", "$brand"),
        ("theme.brand{20%}", "#ff000033"),
        ("theme.soft", "$soft"),
        ("theme.soft{50%}", "#ff000040"),
    ] {
        board.fills = vec![solid_paint(0.0, 0.0, 0.0, 1.0, 1.0, Some(token))];
        let mut doc = make_doc_with_page("D", vec![id.clone()], vec![board.clone()]);
        doc.collections = collections.clone();
        let result =
            project_to_inspector_v1(&doc, &layout, &ProjectionOptions::default()).expect("project");
        let json: Value = serde_json::from_str(&result.json).unwrap();
        assert_eq!(json["artboards"][0]["fill"], fill, "{token}");
        assert_eq!(json["tokens"]["colors"]["soft"], "#ff000080");
    }
}
