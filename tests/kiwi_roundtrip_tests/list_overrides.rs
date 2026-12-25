//! The lists of texts that an instance fills, by an override or by a text property.

use akort_design::ir::{
    AkDesignDocument, LayerOverride, LayerTextBoxOverride, LineList, ListStyle, OverrideValue,
};
use akort_design::kiwi::KiwiValue;

use crate::override_keys::{
    export, fig, import, instance_nc, layer_nc, node, ov, rename, row, shown, text,
};
use crate::preserved_roundtrip::{kv_obj, mk_guid};

/// `textData` whose lines have the given types and levels.
fn listed(characters: &str, lines: &[(&str, i32)]) -> (&'static str, KiwiValue) {
    let lines = lines.iter().map(|(line_type, level)| {
        kv_obj([
            ("lineType", KiwiValue::enum_named(*line_type)),
            ("indentationLevel", KiwiValue::Int(*level)),
        ])
    });
    let data = [
        ("characters", text(characters)),
        ("lines", KiwiValue::Array(lines.collect())),
    ];
    ("textData", kv_obj(data))
}

#[test]
fn the_list_of_an_overridden_text_round_trips_line_by_line() {
    let bullets = [("UNORDERED_LIST", 1), ("UNORDERED_LIST", 1)];
    let mixed = [("PLAIN", 0), ("ORDERED_LIST", 2), ("UNORDERED_LIST", 1)];
    let plain = [("PLAIN", 0), ("PLAIN", 0)];
    let rows = |lines: (&'static str, KiwiValue)| vec![row(&[(1, 12)], vec![lines])];
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "m", vec![]),
            layer_nc(12, 10, "TEXT", "m.label", vec![listed("a\nb", &bullets)]),
            instance_nc(40, "mixed", 10, rows(listed("c\nd\ne", &mixed))),
            instance_nc(41, "plain", 10, rows(listed("f\ng", &plain))),
        ],
        vec![],
    );
    let item = |style, level| LineList { style, level };
    let expected = |content: &str, list: Vec<LineList>| {
        let layer = LayerOverride {
            text_box: Some(LayerTextBoxOverride {
                list: Some(list),
                ..LayerTextBoxOverride::default()
            }),
            ..LayerOverride::default()
        };
        vec![
            ov("m.label", OverrideValue::Text(content.to_owned())),
            ov("m.label", OverrideValue::Layer(Box::new(layer))),
        ]
    };
    let mixed = vec![
        LineList::default(),
        item(ListStyle::Ordered, 2),
        item(ListStyle::Unordered, 1),
    ];
    let (mut doc, assets) = import(&bytes);
    let check = |doc: &AkDesignDocument| {
        let label = node(doc, "m.label").text.as_ref().expect("text");
        assert_eq!(label.list, [item(ListStyle::Unordered, 1)]);
        let overrides = |id| node(doc, id).instance_overrides.clone();
        assert_eq!(overrides("mixed"), expected("c\nd\ne", mixed.clone()));
        assert_eq!(overrides("plain"), expected("f\ng", vec![]));
        let shown = shown(doc, "mixed", "m.label").text.expect("text");
        assert_eq!(
            (shown.content.as_str(), shown.list),
            ("c\nd\ne", mixed.clone())
        );
    };
    check(&doc);
    rename(&mut doc, "mixed", "edited");
    rename(&mut doc, "plain", "edited too");
    let (edited, _) = import(&export(&doc, &assets));
    check(&edited);
}

/// The value of the text property `1:90` on an instance.
fn text_prop(text: (&'static str, KiwiValue)) -> (&'static str, KiwiValue) {
    let assign = kv_obj([
        ("defID", mk_guid(1, 90)),
        ("value", kv_obj([("textValue", text.1)])),
    ]);
    ("componentPropAssignments", KiwiValue::Array(vec![assign]))
}

#[test]
fn the_list_in_the_value_of_a_text_property_round_trips() {
    let bullet = [("UNORDERED_LIST", 1)];
    let mixed = [("PLAIN", 0), ("ORDERED_LIST", 1), ("ORDERED_LIST", 2)];
    let def = kv_obj([
        ("id", mk_guid(1, 90)),
        ("name", text("Body")),
        ("type", KiwiValue::enum_named("TEXT")),
        (
            "initialValue",
            kv_obj([("textValue", listed("a", &bullet).1)]),
        ),
    ]);
    let bound = kv_obj([
        ("defID", mk_guid(1, 90)),
        ("componentPropNodeField", KiwiValue::enum_named("TEXT_DATA")),
    ]);
    let with_value = |local, id: &str, value| {
        let mut nc = instance_nc(local, id, 10, vec![]);
        if let KiwiValue::Object(fields) = &mut nc {
            let (key, value) = text_prop(value);
            fields.insert(key.to_owned(), value);
        }
        nc
    };
    let defs = vec![("componentPropDefs", KiwiValue::Array(vec![def]))];
    let label = vec![
        listed("a", &bullet),
        ("componentPropRefs", KiwiValue::Array(vec![bound])),
    ];
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "m", defs),
            layer_nc(12, 10, "TEXT", "m.label", label),
            with_value(40, "mixed", listed("b\nc\nd", &mixed)),
            with_value(41, "plain", listed("e", &[("PLAIN", 0)])),
        ],
        vec![],
    );
    let item = |style, level| LineList { style, level };
    let mixed = vec![
        LineList::default(),
        item(ListStyle::Ordered, 1),
        item(ListStyle::Ordered, 2),
    ];
    let (mut doc, assets) = import(&bytes);
    let check = |doc: &AkDesignDocument| {
        for (id, content, list) in [("mixed", "b\nc\nd", mixed.clone()), ("plain", "e", vec![])] {
            let overrides = &node(doc, id).instance_overrides;
            assert_eq!(overrides.len(), 2, "{overrides:?}");
            let text = shown(doc, id, "m.label").text.expect("text");
            assert_eq!((text.content.as_str(), text.list), (content, list), "{id}");
        }
    };
    check(&doc);
    rename(&mut doc, "mixed", "edited");
    rename(&mut doc, "plain", "edited too");
    let (edited, _) = import(&export(&doc, &assets));
    check(&edited);
}
