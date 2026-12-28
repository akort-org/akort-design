//! Components and instances as Figma reads them.

use std::collections::BTreeMap;

use akort_design::ir::{AkDesignDocument, AssetStore, ParseMode};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message, import_fig,
    read_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::traits::DesignFormatter as _;

type Fields = BTreeMap<String, KiwiValue>;

const SOURCE: &str = r##"design "Instances" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=600 h=400 {
      component "Main" id="main" x=0 y=0 w=96 h=60 fill=#ffffff radius=4 clip=true layout=horizontal gap=6 {
        prop "Label" type=text default="Play"
        prop "Shown" type=boolean default=true
        rect "Dot" id="dot" w=16 h=16 fill=#ffcc00
        text "Play" id="label" name="label" w=56 h=20 font="Inter" size=14 fill=#000000 {
          prop-ref TEXT_DATA="Label"
        }
      }
      instance "Main" id="same" x=0 y=80 w=96 h=60 component="main"
      instance "Named" id="named" x=0 y=160 w=96 h=60 component="main"
      instance "Main" id="sized" x=0 y=240 w=170 h=90 component="main"
      instance "Main" id="drawn" x=200 y=0 w=96 h=60 component="main" fill=#336699 opacity=0.5 radius=9 {
        stroke #112233 weight=3 align=outside
        shadow color=#000000 x=0 y=2 blur=4
        override "dot" fill=#aa3300
        override "label" text="Stop"
      }
    }
  }
}
"##;

fn compile(doc: &AkDesignDocument) -> Vec<u8> {
    compile_fig(doc, &AssetStore::new(), None).unwrap()
}

fn document() -> AkDesignDocument {
    let parsed = parse_source(SOURCE, None, ParseMode::Strict);
    parsed.unwrap().document
}

/// The nodes of a file in their order.
fn nodes(fig: &[u8]) -> Vec<Fields> {
    let container = decode_fig_container(&read_zip_archive(fig).unwrap()["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let nodes = message.field("nodeChanges").unwrap().as_array().unwrap();
    let nodes = nodes.iter().map(|node| node.as_object().unwrap().clone());
    nodes.collect()
}

fn word<'v>(node: &'v Fields, field: &str) -> Option<&'v str> {
    node.get(field)?.as_str()
}

/// The rows of an instance that change the instance itself.
fn root_rows(node: &Fields) -> Vec<Fields> {
    let data = &node["symbolData"];
    let rows = data.field("symbolOverrides").and_then(KiwiValue::as_array);
    let is_root = |row: &&KiwiValue| {
        let guids = row.field("guidPath").unwrap().field("guids").unwrap();
        guids.as_array().unwrap() == [data.field("symbolID").unwrap().clone()]
    };
    let rows = rows.unwrap_or(&[]).iter().filter(is_root);
    rows.map(|row| row.as_object().unwrap().clone()).collect()
}

/// The changed fields of each instance, by the place of the instance in the source.
fn changes(fig: &[u8]) -> Vec<Vec<String>> {
    let nodes = nodes(fig);
    let instances = nodes
        .iter()
        .filter(|node| word(node, "type") == Some("INSTANCE"));
    let changes = instances.map(|node| {
        let rows = root_rows(node);
        assert!(rows.len() < 2);
        let row = rows.into_iter().next().unwrap_or_default();
        for (field, value) in row.iter().filter(|(field, _)| *field != "guidPath") {
            assert_eq!(node.get(field), Some(value), "{field}");
        }
        let fields = row.into_keys().filter(|field| field != "guidPath");
        fields.collect()
    });
    changes.collect()
}

#[test]
fn an_instance_says_what_it_changes_on_itself_in_a_row_for_its_component() {
    let mut found = changes(&compile(&document()));
    found.sort();
    let drawn = [
        "borderBottomWeight",
        "borderLeftWeight",
        "borderRightWeight",
        "borderTopWeight",
        "cornerRadius",
        "effects",
        "fillPaints",
        "opacity",
        "strokeAlign",
        "strokePaints",
        "strokeWeight",
    ];
    let drawn: Vec<_> = drawn
        .into_iter()
        .filter(|field| !field.starts_with("border") || found[1].iter().any(|have| have == field))
        .collect();
    assert_eq!(found[0], [""; 0]);
    assert_eq!(found[1], drawn);
    assert_eq!(found[2], ["name"]);
    assert_eq!(found[3], ["size"]);
}

#[test]
fn a_property_definition_has_every_value_that_figma_reads() {
    let nodes = nodes(&compile(&document()));
    let main = nodes
        .iter()
        .find(|node| node.contains_key("componentPropDefs"));
    let defs = main.unwrap()["componentPropDefs"].as_array().unwrap();
    let def = |name: &str| {
        let named = |def: &&KiwiValue| def.field("name").and_then(KiwiValue::as_str) == Some(name);
        defs.iter().find(named).unwrap()
    };
    for (name, data_type) in [("Label", "TEXT_DATA"), ("Shown", "BOOLEAN")] {
        let value = def(name).field("varValue").unwrap();
        for field in ["dataType", "resolvedDataType"] {
            assert_eq!(
                value.field(field).and_then(KiwiValue::as_str),
                Some(data_type)
            );
        }
        assert!(def(name).field("preferredValues").is_some());
    }
    let text = def("Label")
        .field("varValue")
        .unwrap()
        .field("value")
        .unwrap();
    let text = text.field("textDataValue").unwrap();
    assert_eq!(
        text.field("characters").and_then(KiwiValue::as_str),
        Some("Play")
    );
    assert_eq!(
        text.field("lines")
            .and_then(KiwiValue::as_array)
            .map(<[_]>::len),
        Some(1)
    );
    let shown = def("Shown")
        .field("varValue")
        .unwrap()
        .field("value")
        .unwrap();
    assert_eq!(
        shown.field("boolValue").and_then(KiwiValue::as_bool),
        Some(true)
    );
}

#[test]
fn components_and_instances_come_back_unchanged() {
    let format = |doc: &AkDesignDocument| AkDesignFormatter::new().format(doc);
    let fig = compile(&document());
    let (imported, assets) = import_fig(&fig).unwrap();
    let mut moved = imported.clone();
    for node in moved.nodes.values_mut() {
        node.locked = true;
    }
    let again = compile_fig(&moved, &assets, None).unwrap();
    assert_eq!(changes(&again), changes(&fig));
    let (mut back, _) = import_fig(&again).unwrap();
    for node in back.nodes.values_mut() {
        node.locked = false;
    }
    assert_eq!(format(&back), format(&imported));
}

#[test]
fn instance_inherits_component_stroke_look_across_fig_roundtrip() {
    use akort_design::ir::{DynamicStroke, ResolvedView, StrokeLook};
    use akort_design::layout::{resolve_occurrence, resolve_root_occurrence};
    use akort_design::scene::expand_scene;

    let src = r##"design "WaveInst" version=1 {
  page "Page" id="page" {
    frame "Board" id="board" x=0 y=0 w=400 h=200 {
      component "WaveCard" id="comp" x=0 y=0 w=120 h=60 fill=#ffffff {
        stroke #000000 weight=4 align=center
        dynamic-stroke frequency=0.4 wiggle=0.8 smoothen=0.5 seed=7
      }
      instance "Plain" id="plain" x=140 y=0 w=120 h=60 component="comp"
      instance "Override" id="ovr" x=280 y=0 w=120 h=60 component="comp" {
        dynamic-stroke frequency=0.6 wiggle=0.5 smoothen=0 seed=3
      }
    }
  }
}
"##;
    let doc = parse_source(src, None, ParseMode::Strict).unwrap().document;
    let comp_look = StrokeLook {
        width_points: Vec::new(),
        dynamic: Some(DynamicStroke {
            frequency: 0.4,
            wiggle: 0.8,
            smoothen: 0.5,
        }),
        stroke_seed: Some(7),
    };
    let ovr_look = StrokeLook {
        width_points: Vec::new(),
        dynamic: Some(DynamicStroke {
            frequency: 0.6,
            wiggle: 0.5,
            smoothen: 0.0,
        }),
        stroke_seed: Some(3),
    };

    let check = |doc: &AkDesignDocument, label: &str| {
        let resolved = ResolvedView {
            instances: expand_scene(doc, &doc.pages[0].id).unwrap(),
            ..Default::default()
        };
        let board_id = doc
            .nodes
            .values()
            .find(|n| n.name == "Board")
            .unwrap()
            .id
            .clone();
        let board = resolve_root_occurrence(doc, &resolved, &board_id).unwrap();
        let find_child = |name: &str| {
            board
                .children
                .iter()
                .filter_map(|(occ, src)| resolve_occurrence(doc, &resolved, occ, src))
                .find(|child| child.node.name == name)
                .unwrap_or_else(|| panic!("{label}: missing child {name}"))
        };
        let plain_occ = find_child("Plain");
        let ovr_occ = find_child("Override");
        assert_eq!(
            plain_occ.node.stroke_look.as_deref(),
            Some(&comp_look),
            "{label}: plain instance should inherit component stroke_look"
        );
        assert_eq!(
            ovr_occ.node.stroke_look.as_deref(),
            Some(&ovr_look),
            "{label}: overridden instance should keep its stroke_look override"
        );
    };

    check(&doc, "authored");
    let fig = compile(&doc);
    let (imported, _assets) = import_fig(&fig).unwrap();
    check(&imported, "fig_roundtrip");
}
