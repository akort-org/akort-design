//! Names of the variables that an export makes for `$brand/20%`: they never stand for a variable of the author.
use std::collections::BTreeMap;

use akort_design::ir::{AkDesignDocument, AssetStore, ColorRgba, NodeId, PaintKind, VariableValue};
use akort_design::kiwi::{KiwiValue, compile_fig, import_fig};
use akort_design::variables::resolve::resolve_token_ref;

use crate::opacity_tokens::{named, parse};
use crate::override_keys::{text, wire_nodes};
use crate::preserved_roundtrip::encode_test_fig;

const NOTE: &str = "`$brand/20%` as a variable, which Figma needs for a color with an alpha";

fn build(doc: &AkDesignDocument, assets: &AssetStore) -> Vec<u8> {
    compile_fig(doc, assets, None).expect("build")
}

fn token(doc: &AkDesignDocument, layer: &str) -> String {
    match &doc.nodes[&NodeId::new(layer)].fills[0].kind {
        PaintKind::Solid {
            token_ref: Some(token),
            ..
        } => token.clone(),
        other => panic!("{layer} has no variable: {other:?}"),
    }
}

/// The colour that the variable of a layer has in the document.
fn shown(doc: &AkDesignDocument, layer: &str) -> ColorRgba {
    let value = resolve_token_ref(doc, &token(doc, layer), None, None).expect("a value");
    let VariableValue::Color(color) = value else {
        panic!("a colour");
    };
    color
}

fn names(doc: &AkDesignDocument) -> Vec<String> {
    let all = doc.collections.iter();
    all.flat_map(|(own, collection)| {
        let names = collection.variables.keys();
        names.map(move |name| format!("{own} | {name}"))
    })
    .collect()
}

fn clashing(faded: &str, own: &str, separator: char) -> AkDesignDocument {
    parse(&format!(
        r##"design "Clash" version=1 {{
  tokens "A{separator}B" {{ color brand = #ff0000 }}
  tokens "A" {{ color "B{separator}brand-alpha-20" = #00ff00 }}
  page "Home" id="home" {{
    rect "Red" id="red" w=10 h=10 {{ fill solid token="{faded}" }}
    rect "Green" id="green" x=12 w=10 h=10 {{ fill solid token="{own}" }}
  }}
}}
"##
    ))
}

#[test]
fn a_generated_name_never_means_a_variable_of_another_collection() {
    let green = ColorRgba::from_hex("#00ff00").expect("hex");
    let red = ColorRgba {
        a: 0.2,
        ..ColorRgba::from_hex("#ff0000").expect("hex")
    };
    for (faded, own, separator) in [
        ("A/B.brand{20%}", "A.B/brand-alpha-20", '/'),
        ("A:B/brand{20%}", "A/B:brand-alpha-20", ':'),
        ("A.B/brand{20%}", "A/B.brand-alpha-20", '.'),
    ] {
        let authored = clashing(faded, own, separator);
        let mut fig = build(&authored, &AssetStore::new());
        let first = wire_nodes(&fig);
        let made = named(&first, "brand-alpha-20-2");
        assert_eq!(made.field("description"), Some(&text(NOTE)), "{separator}");
        for turn in 0..3 {
            let (doc, assets) = import_fig(&fig).expect("import");
            assert_eq!(names(&doc), names(&authored), "{separator} {turn}");
            assert_eq!(shown(&doc, "red"), red, "{separator} {turn}");
            assert_eq!(shown(&doc, "green"), green, "{separator} {turn}");
            fig = build(&doc, &assets);
            assert_eq!(wire_nodes(&fig), first, "{separator} {turn}");
            // An edit writes the layers anew.
            let mut edited = doc.clone();
            for node in edited.nodes.values_mut() {
                node.opacity = 0.5;
            }
            let (edited, _) = import_fig(&build(&edited, &assets)).expect("import the edit");
            assert_eq!(shown(&edited, "red"), red, "{separator} {turn}");
            assert_eq!(shown(&edited, "green"), green, "{separator} {turn}");
        }
    }
}

/// A variable with everything that an export writes but for its name, and a layer that uses it.
fn own_form(name: &str) -> AkDesignDocument {
    parse(&format!(
        r##"design "Form" version=1 {{
  tokens "T" {{
    color brand = #ff0000
    color {name} = #ff000033 description="{NOTE}"
  }}
  page "Home" id="home" {{
    rect "A" id="a" w=10 h=10 {{ fill solid token="T/{name}" }}
  }}
}}
"##
    ))
}

#[test]
fn only_the_names_that_an_export_writes_are_read_as_generated() {
    for (name, is_generated) in [
        ("brand-alpha-20", true),
        ("brand-alpha-20-2", true),
        ("brand-alpha-20-13", true),
        ("brand-alpha-20-foo", false),
        ("brand-alpha-20-1", false),
        ("brand-alpha-20-02", false),
        ("brand-alpha-020", false),
        ("brand-alpha-20-2-3", false),
    ] {
        let fig = build(&own_form(name), &AssetStore::new());
        let (doc, _) = import_fig(&fig).expect("import");
        let expected = if is_generated {
            "T/brand{20%}".to_owned()
        } else {
            format!("T/{name}")
        };
        assert_eq!(token(&doc, "a"), expected, "{name}");
        let is_kept = doc.collections["T"].variables.contains_key(name);
        assert_eq!(is_kept, !is_generated, "{name}");
    }
}

fn object(name: &str, value: KiwiValue) -> KiwiValue {
    KiwiValue::Object(BTreeMap::from([(name.to_owned(), value)]))
}

#[test]
fn a_variable_with_a_record_of_its_own_is_neither_folded_nor_used_again() {
    let name = "brand-alpha-20";
    let fig = build(&own_form(name), &AssetStore::new());
    let everywhere = KiwiValue::Array(vec![KiwiValue::enum_named("ALL_SCOPES")]);
    let code = object("entries", KiwiValue::Array(Vec::new()));
    for (field, value) in [
        ("isPublishable", KiwiValue::Bool(false)),
        ("variableScopes", everywhere),
        ("codeSyntax", code),
        ("symbolDescription", text("other")),
    ] {
        let nodes = wire_nodes(&fig).into_values().map(|mut node| {
            if node.field("name").and_then(KiwiValue::as_str) == Some(name)
                && let KiwiValue::Object(fields) = &mut node
            {
                fields.insert(field.to_owned(), value.clone());
            }
            node
        });
        let edited = encode_test_fig(nodes.collect(), vec![]);
        let (mut doc, assets) = import_fig(&edited).expect("import");
        assert_eq!(token(&doc, "a"), "T/brand-alpha-20", "{field}");
        let again = build(&doc, &assets);
        assert_eq!(wire_nodes(&again), wire_nodes(&edited), "{field}");

        // The author now writes `$brand/20%` on the layer.
        let layer = doc.nodes.get_mut(&NodeId::new("a")).expect("layer");
        if let PaintKind::Solid { token_ref, .. } = &mut layer.fills[0].kind {
            *token_ref = Some("T/brand{20%}".to_owned());
        }
        let nodes = wire_nodes(&build(&doc, &assets));
        let own = named(&wire_nodes(&edited), name).clone();
        assert_eq!(*named(&nodes, name), own, "{field}");
        let made = named(&nodes, "brand-alpha-20-2").field("guid");
        let paint = named(&nodes, "A").field("fillPaints");
        let paint = paint.and_then(KiwiValue::as_array).expect("paints");
        let bound = paint[0]
            .field("colorVar")
            .and_then(|var| var.field("value"));
        let bound = bound.and_then(|value| value.field("alias")?.field("guid"));
        assert_eq!(bound, made, "{field}");
    }
}
