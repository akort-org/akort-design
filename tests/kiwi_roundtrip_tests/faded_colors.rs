//! Colours with an alpha, `$brand/20%`: a `.fig` file holds one generated variable for each of them.
//!
//! The documents are made in code, with references in their stored form `T/brand{20%}`.
use std::collections::{BTreeMap, BTreeSet};

use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, GradientStop, InstanceOverride, NodeId, OverrideValue,
    Paint, PaintKind, VariableValue,
};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};

use crate::opacity_tokens::{named, parse};
use crate::override_keys::{text, wire_nodes};
use crate::preserved_roundtrip::encode_test_fig;

type Nodes = BTreeMap<(u32, u32), KiwiValue>;

const SOURCE: &str = r##"design "F" version=1 {
  tokens "T" modes=[day, night] default=day {
    color brand = #336699 night=#99ccff80
    color link = $brand
    color soft = #000000
  }
  tokens "Other" modes=[one] {
    color far = $T.link
  }
  component "Chip" id="chip" w=20 h=20 fill=#000000
  artboard "S" id="s" w=100 h=100 fill=#ffffff {
    rect "Box" id="box" w=20 h=20 fill=#000000
    rect "Line" id="line" w=20 h=20 fill=#ffffff { stroke #000000 weight=1 }
    rect "Grad" id="grad" w=20 h=20 { fill linear(#ff0000 0, #0000ff 1) }
    text "Hello" id="label" x=30 fill=#000000
    instance "chip" id="use" x=60
  }
}
"##;

fn color(hex: &str, alpha: f32) -> ColorRgba {
    ColorRgba {
        a: alpha,
        ..ColorRgba::from_hex(hex).expect("hex")
    }
}

fn solid(token: &str, color: ColorRgba) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color,
            token_ref: Some(token.to_owned()),
        },
        ..parse(SOURCE).nodes[&NodeId::new("box")].fills[0].clone()
    }
}

fn alias(collection: &str, name: &str) -> VariableValue {
    VariableValue::Alias {
        collection: collection.to_owned(),
        name: name.to_owned(),
    }
}

/// `SOURCE` with a faded colour in every place that a layer has for one, and in the value of a variable.
fn faded() -> AkDesignDocument {
    let mut doc = parse(SOURCE);
    let fifth = color("#336699", 0.2);
    let node = |id: &str| NodeId::new(id);
    doc.nodes.get_mut(&node("box")).unwrap().fills = vec![solid("T/brand{20%}", fifth)];
    let line = doc.nodes.get_mut(&node("line")).unwrap();
    line.strokes[0].paint = solid("T/link{12.5%}", color("#336699", 0.125));
    let grad = doc.nodes.get_mut(&node("grad")).unwrap();
    let PaintKind::GradientLinear { stops, .. } = &mut grad.fills[0].kind else {
        panic!("a gradient");
    };
    stops[0] = GradientStop {
        position: 0.0,
        color: fifth,
        token_ref: Some("T/brand{20%}".to_owned()),
    };
    let label = doc.nodes.get_mut(&node("label")).unwrap();
    label.fills = Vec::new();
    let style = &mut label.text.as_mut().unwrap().default_style;
    style.color = Some(color("#336699", 0.5));
    style.color_token = Some("Other/far{50%}".to_owned());
    let own = InstanceOverride {
        target_path: String::new(),
        value: OverrideValue::Fills(vec![solid("T/brand{100%}", color("#336699", 1.0))]),
    };
    doc.nodes.get_mut(&node("use")).unwrap().instance_overrides = vec![own];
    let theme = doc.collections.get_mut("T").unwrap();
    let soft = theme.variables.get_mut("soft").unwrap();
    soft.values_by_mode = BTreeMap::from([("day".to_owned(), alias("T", "brand{40%}"))]);
    let far = doc.collections.get_mut("Other").unwrap();
    let far = far.variables.get_mut("far").unwrap();
    far.values_by_mode = BTreeMap::from([("one".to_owned(), alias("T", "link"))]);
    doc
}

fn build(doc: &AkDesignDocument) -> Vec<u8> {
    compile_fig(doc, &AssetStore::new(), None).expect("build")
}

fn values(variable: &KiwiValue) -> Vec<KiwiValue> {
    let list = variable.field("variableDataValues");
    let list = list.and_then(|map| map.field("entries")?.as_array());
    let value = |entry: &KiwiValue| entry.field("variableData")?.field("value").cloned();
    list.unwrap_or_default().iter().filter_map(value).collect()
}

fn alphas(variable: &KiwiValue) -> Vec<f32> {
    let values = values(variable).into_iter();
    values
        .filter_map(|value| value.field("colorValue")?.field("a")?.as_f32())
        .collect()
}

/// The guids that the values of a stored variable are aliases of.
fn targets(variable: &KiwiValue) -> Vec<KiwiValue> {
    let values = values(variable).into_iter();
    values
        .filter_map(|value| value.field("alias")?.field("guid").cloned())
        .collect()
}

fn guid(nodes: &Nodes, name: &str) -> KiwiValue {
    named(nodes, name).field("guid").expect("guid").clone()
}

fn color_var(owner: &KiwiValue) -> Option<KiwiValue> {
    let value = owner.field("colorVar")?.field("value")?;
    value.field("alias")?.field("guid").cloned()
}

fn first<'a>(owner: &'a KiwiValue, list: &str) -> &'a KiwiValue {
    let list = owner.field(list).and_then(KiwiValue::as_array);
    list.and_then(<[KiwiValue]>::first).expect("an entry")
}

fn token_names(doc: &AkDesignDocument) -> BTreeSet<String> {
    let all = doc.collections.iter();
    all.flat_map(|(own, collection)| {
        let names = collection.variables.keys();
        names.map(move |name| format!("{own}/{name}"))
    })
    .collect()
}

#[test]
fn each_source_and_alpha_gives_one_variable_with_a_value_per_mode() {
    let nodes = wire_nodes(&build(&faded()));
    assert_eq!(alphas(named(&nodes, "brand-alpha-20"))[0], 0.2);
    let night = alphas(named(&nodes, "brand-alpha-20"))[1];
    assert!((night - 128.0 / 255.0 * 0.2).abs() < 1e-7, "{night}");
    let made: BTreeSet<&str> = nodes
        .values()
        .filter_map(|node| node.field("name")?.as_str())
        .filter(|name| name.contains("-alpha-"))
        .collect();
    let expected = [
        "brand-alpha-100",
        "brand-alpha-12_5",
        "brand-alpha-20",
        "brand-alpha-40",
        "brand-alpha-50",
        "far-alpha-50",
        "link-alpha-12_5",
        "link-alpha-50",
    ];
    assert_eq!(made, BTreeSet::from(expected));

    for (from, to) in [
        ("far-alpha-50", "link-alpha-50"),
        ("link-alpha-50", "brand-alpha-50"),
        ("link-alpha-12_5", "brand-alpha-12_5"),
        ("soft", "brand-alpha-40"),
    ] {
        let found = targets(named(&nodes, from));
        assert!(!found.is_empty(), "{from}");
        let to = guid(&nodes, to);
        assert!(found.iter().all(|target| *target == to), "{from}");
    }
}

#[test]
fn every_place_is_bound_to_the_generated_variable_and_keeps_its_colour() {
    let nodes = wire_nodes(&build(&faded()));
    let paint = |layer: &str, list: &str| first(named(&nodes, layer), list).clone();
    let fill = paint("Box", "fillPaints");
    assert_eq!(color_var(&fill), Some(guid(&nodes, "brand-alpha-20")));
    assert_eq!(fill.field("opacity"), Some(&KiwiValue::Float(0.2)));
    let stroke = paint("Line", "strokePaints");
    assert_eq!(color_var(&stroke), Some(guid(&nodes, "link-alpha-12_5")));
    let grad = paint("Grad", "fillPaints");
    let stop = first(&grad, "stopsVar");
    assert_eq!(color_var(stop), Some(guid(&nodes, "brand-alpha-20")));
    let alpha = stop.field("color").and_then(|color| color.field("a"));
    assert_eq!(alpha, Some(&KiwiValue::Float(0.2)));
    let label = nodes.values().find(|node| {
        node.field("type").and_then(KiwiValue::as_str) == Some("TEXT")
            && node.field("textData").is_some()
    });
    let label = first(label.expect("text"), "fillPaints");
    assert_eq!(color_var(label), Some(guid(&nodes, "far-alpha-50")));
}

#[test]
fn an_import_gives_the_references_back_and_the_same_bytes() {
    let authored = faded();
    let fig = build(&authored);
    let (doc, assets) = import_fig(&fig).expect("import");
    assert_eq!(token_names(&doc), token_names(&authored));
    let theme = &doc.collections["T"].variables;
    assert_eq!(
        theme["soft"].values_by_mode["day"],
        alias("T", "brand{40%}")
    );
    let shown = &doc.nodes[&NodeId::new("box")].fills[0];
    assert_eq!(*shown, solid("T/brand{20%}", color("#336699", 0.2)));
    let label = &doc.nodes[&NodeId::new("label")].fills[0];
    assert_eq!(*label, solid("Other/far{50%}", color("#336699", 0.5)));
    let own = &doc.nodes[&NodeId::new("use")].instance_overrides;
    let own = own.iter().find_map(|own| match &own.value {
        OverrideValue::Fills(paints) => Some(paints[0].clone()),
        _ => None,
    });
    assert_eq!(own, Some(solid("T/brand{100%}", color("#336699", 1.0))));

    let second = compile_fig(&doc, &assets, None).expect("build again");
    assert_eq!(wire_nodes(&second), wire_nodes(&fig));
    let (doc, assets) = import_fig(&second).expect("import again");
    let third = compile_fig(&doc, &assets, None).expect("third build");
    assert!(third == second, "the second round trip changed the file");
}

#[test]
fn a_taken_name_is_left_alone() {
    let mut doc = faded();
    let theme = doc.collections.get_mut("T").unwrap();
    let mut other = theme.variables["brand"].clone();
    other.name = "brand-alpha-20".to_owned();
    theme.variables.insert(other.name.clone(), other);
    let fig = build(&doc);
    let nodes = wire_nodes(&fig);
    assert_eq!(alphas(named(&nodes, "brand-alpha-20"))[0], 1.0);
    assert_eq!(alphas(named(&nodes, "brand-alpha-20-2"))[0], 0.2);
    let bound = color_var(first(named(&nodes, "Box"), "fillPaints"));
    assert_eq!(bound, Some(guid(&nodes, "brand-alpha-20-2")));
    let (again, _) = import_fig(&fig).expect("import");
    assert_eq!(token_names(&again), token_names(&doc));
}

fn set(record: &mut KiwiValue, field: &str, value: KiwiValue) {
    let KiwiValue::Object(fields) = record else {
        panic!("a record");
    };
    fields.insert(field.to_owned(), value);
}

/// The file of [`faded`] after `edit` changed the record of the variable `name`.
fn edited(name: &str, edit: impl Fn(&mut KiwiValue)) -> Vec<u8> {
    let nodes = wire_nodes(&build(&faded())).into_values().map(|mut node| {
        if node.field("name").and_then(KiwiValue::as_str) == Some(name) {
            edit(&mut node);
        }
        node
    });
    encode_test_fig(nodes.collect(), vec![])
}

#[test]
fn a_generated_variable_that_says_more_stays_a_variable() {
    let name = "brand-alpha-20";
    let scopes = KiwiValue::Array(vec![KiwiValue::enum_named("ALL_FILLS")]);
    for (field, value) in [
        ("description", text("mine")),
        ("isPublishable", KiwiValue::Bool(false)),
        ("variableScopes", scopes),
    ] {
        let fig = edited(name, |record| set(record, field, value.clone()));
        let (doc, assets) = import_fig(&fig).expect("import");
        assert!(doc.collections["T"].variables.contains_key(name), "{field}");
        let token = match &doc.nodes[&NodeId::new("box")].fills[0].kind {
            PaintKind::Solid { token_ref, .. } => token_ref.as_deref(),
            _ => None,
        };
        assert_eq!(token, Some("T/brand-alpha-20"), "{field}");
        let again = compile_fig(&doc, &assets, None).expect("build again");
        assert_eq!(wire_nodes(&again), wire_nodes(&fig), "{field}");
    }
}

#[test]
fn a_loop_of_faded_aliases_ends() {
    let mut doc = faded();
    let theme = doc.collections.get_mut("T").unwrap();
    let mode = |day, night| BTreeMap::from([("day".to_owned(), day), ("night".to_owned(), night)]);
    let white = || VariableValue::Color(color("#ffffff", 1.0));
    let brand = theme.variables.get_mut("brand").unwrap();
    brand.values_by_mode = mode(alias("T", "soft{99%}"), white());
    let soft = theme.variables.get_mut("soft").unwrap();
    soft.values_by_mode = mode(white(), alias("T", "brand"));
    let nodes = wire_nodes(&build(&doc));
    let made = nodes.values().filter(|node| {
        let name = node.field("name").and_then(KiwiValue::as_str);
        name.is_some_and(|name| name.contains("-alpha-"))
    });
    assert!(made.count() < 12);
}
