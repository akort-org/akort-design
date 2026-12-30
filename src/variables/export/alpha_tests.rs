//! Variables that alias a faded variable, in each export format.

use std::collections::BTreeMap;

use super::*;
use crate::ir::{ColorRgba, VariableCollection, VariableMode};

fn document() -> (AkDesignDocument, ResolvedTokens) {
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let alias = |name: &str| VariableValue::Alias {
        collection: "t".to_owned(),
        name: name.to_owned(),
    };
    let values = [
        ("brand", VariableValue::Color(red), 1.0),
        ("soft", alias("brand{12.5%}"), 0.125),
    ];
    let mut resolved = ResolvedTokens::default();
    let mut variables = BTreeMap::new();
    for (name, value, a) in values {
        let color = VariableValue::Color(ColorRgba { a, ..red });
        resolved.values.insert(format!("t.{name}"), color);
        let own = VariableDef {
            name: name.to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([("m".to_owned(), value)]),
            description: None,
            semantic: None,
            usage: None,
        };
        variables.insert(name.to_owned(), own);
    }
    let mode = VariableMode {
        id: "m".to_owned(),
        name: "m".to_owned(),
    };
    let collection = VariableCollection {
        name: "t".to_owned(),
        default_mode: "m".to_owned(),
        modes: vec![mode],
        variables,
    };
    let doc = AkDesignDocument {
        collections: BTreeMap::from([("t".to_owned(), collection)]),
        ..AkDesignDocument::default()
    };
    (doc, resolved)
}

#[test]
fn css_mixes_the_variable_and_the_other_formats_hold_the_colour() {
    let (doc, resolved) = document();
    let overlay = ThemeOverlay::default();
    for (format, expected) in [
        (
            TokenExportFormat::Css,
            "color-mix(in srgb, var(--t-brand) 12.5%, transparent)",
        ),
        (TokenExportFormat::Tailwind, "#ff000020"),
        (TokenExportFormat::Json, "#ff000020"),
        (TokenExportFormat::Dtcg, "\"alpha\": 0.125"),
        (TokenExportFormat::Gpui, "0xff000020"),
    ] {
        let text = export_tokens_with_overlay(&doc, &resolved, Some(&overlay), format).unwrap();
        let found = text.to_ascii_lowercase().contains(expected);
        assert!(found, "{format}: {text}");
        assert!(!text.contains("%}"), "{text}");
    }
}

#[test]
fn an_unresolved_faded_alias_is_an_error() {
    let (doc, mut resolved) = document();
    let alias = VariableValue::Alias {
        collection: "t".to_owned(),
        name: "brand{20%}".to_owned(),
    };
    resolved.values.insert("t.soft".to_owned(), alias);
    for format in [
        TokenExportFormat::Css,
        TokenExportFormat::Tailwind,
        TokenExportFormat::Json,
        TokenExportFormat::Dtcg,
        TokenExportFormat::Gpui,
    ] {
        let error = export_tokens(&doc, &resolved, format).unwrap_err();
        assert!(error.to_string().contains("`$brand/20%`"), "{error}");
    }
}

#[test]
fn a_faded_reference_has_the_css_name_of_its_variable() {
    let (doc, resolved) = document();
    let name = |token| tailwind_css_var_name(&doc, &resolved, token);
    assert_eq!(name("t.brand{20%}"), name("t.brand"));
}
