//! What an export reports of colours that the file cannot hold as they are written.

use crate::ir::{
    AkDesignDocument, AssetStore, BlendMode, CapabilityDiagnostic, ColorRgba, Effect, EffectKind,
    NodeId, NodeKind, NodeRecord, PageMeta, PreservedFigData, VariableCollection, VariableDef,
    VariableMode, VariableType, VariableValue,
};
use crate::kiwi::schema_table::{KiwiValue, encode_binary_schema, try_default_fig_schema};
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::utf::color_from_kiwi;
use super::{compile_fig_with_diagnostics, import_fig};

const BRAND: ColorRgba = ColorRgba {
    r: 0.25,
    g: 0.5,
    b: 0.75,
    a: 1.0,
};

/// A page and a shadow that take their colour from `T/brand`.
fn document(background: &str, shadow: &str) -> AkDesignDocument {
    let brand = VariableDef {
        name: "brand".to_owned(),
        var_type: VariableType::Color,
        values_by_mode: [("day".to_owned(), VariableValue::Color(BRAND))].into(),
        description: None,
        semantic: None,
        usage: None,
    };
    let day = VariableMode {
        id: "day".to_owned(),
        name: "day".to_owned(),
    };
    let theme = VariableCollection {
        name: "T".to_owned(),
        default_mode: "day".to_owned(),
        modes: vec![day],
        variables: [("brand".to_owned(), brand)].into(),
    };
    let (page, card) = (NodeId::new("home"), NodeId::new("card"));
    let node = NodeRecord {
        id: card.clone(),
        kind: NodeKind::Rectangle,
        name: "Card".to_owned(),
        width: 10.0,
        height: 10.0,
        effects: vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: BRAND,
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 2.0,
                spread: 0.0,
                show_shadow_behind_node: false,
            },
            color_token: Some(shadow.to_owned()),
        }],
        ..NodeRecord::default()
    };
    AkDesignDocument {
        name: "D".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page,
            name: "Home".to_owned(),
            background: None,
            background_token: Some(background.to_owned()),
            root_children: vec![card.clone()],
        }],
        nodes: [(card, node)].into(),
        collections: [("T".to_owned(), theme)].into(),
        ..AkDesignDocument::default()
    }
}

fn build(
    doc: &AkDesignDocument,
) -> crate::error::DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)> {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    compile_fig_with_diagnostics(doc, &AssetStore::new(), None, &budget, &limits)
}

fn codes(found: &[CapabilityDiagnostic]) -> Vec<(&str, Option<&str>)> {
    let code = |own| -> (&str, Option<&str>) {
        let own: &CapabilityDiagnostic = own;
        (&own.code, own.node_id.as_deref())
    };
    found.iter().map(code).collect()
}

#[test]
fn a_page_gets_the_colour_of_its_variable_and_says_that_the_link_is_lost() {
    for (reference, alpha, name) in [
        ("T/brand", 1.0, "`$T/brand`"),
        ("T/brand{50%}", 0.5, "`$T/brand/50%`"),
    ] {
        let (fig, found) = build(&document(reference, "T/brand")).expect("build");
        let lost = ("PageBackgroundTokenNotExported", Some("home"));
        assert_eq!(codes(&found), [lost]);
        assert!(found[0].message.contains(name), "{}", found[0].message);
        let (doc, _) = import_fig(&fig).expect("import");
        let shown = doc.pages[0].background;
        assert_eq!(shown, Some(ColorRgba { a: alpha, ..BRAND }));
        assert!(
            !doc.collections["T"]
                .variables
                .contains_key("brand-alpha-50")
        );
    }
}

#[test]
fn a_page_background_without_a_variable_keeps_its_colour_or_fails() {
    let mut doc = document("T/gone{50%}", "T/brand");
    let error = build(&doc).expect_err("no colour at all").to_string();
    assert!(error.contains("$T/gone/50%"), "{error}");
    doc.pages[0].background = Some(BRAND);
    let (fig, found) = build(&doc).expect("build");
    let unresolved = ("PageBackgroundTokenUnresolved", Some("home"));
    assert_eq!(codes(&found), [unresolved]);
    let (doc, _) = import_fig(&fig).expect("import");
    assert_eq!(doc.pages[0].background, Some(BRAND));
}

#[test]
fn a_shadow_that_the_file_cannot_bind_is_reported() {
    let lost_page = ("PageBackgroundTokenNotExported", Some("home"));
    let (_, found) = build(&document("T/brand", "T/gone")).expect("build");
    let unknown = ("ShadowTokenNotExported", Some("card"));
    assert_eq!(codes(&found), [lost_page, unknown]);
    let (_, found) = build(&document("T/brand", "T/gone{20%}")).expect("build");
    let faded = ("ColorAlphaNotExported", Some("card"));
    assert_eq!(codes(&found), [faded, lost_page, unknown]);

    let mut older = try_default_fig_schema().expect("schema").clone();
    let at = older.defs_by_name["Effect"];
    older.defs[at]
        .fields
        .retain(|field| field.name != "colorVar");
    let mut doc = document("T/brand", "T/brand{20%}");
    let preserved = PreservedFigData {
        schema_blob: encode_binary_schema(&older).expect("encode"),
        ..PreservedFigData::default()
    };
    doc.preserved = Some(preserved.into());
    let (fig, found) = build(&doc).expect("build");
    let missing = ("ShadowTokenNotInSchema", Some("card"));
    assert_eq!(codes(&found), [lost_page, missing]);
    let (doc, _) = import_fig(&fig).expect("import");
    let card = doc.nodes.values().find(|node| node.name == "Card");
    let effect = &card.expect("layer").effects[0];
    assert_eq!(effect.color_token, None);
    assert!(matches!(effect.kind, EffectKind::DropShadow { color, .. } if color == BRAND));
}

#[test]
fn an_expression_on_a_shadow_is_no_plain_variable() {
    let object = |name: &str, value| KiwiValue::Object([(name.to_owned(), value)].into());
    let color = super::utf::color_to_kiwi(BRAND);
    assert_eq!(color_from_kiwi(&color), Some(BRAND));
    let guid = super::utf::guid_to_kiwi(crate::ir::WireGuid::new(1, 2));
    let alias = object("value", object("alias", object("guid", guid)));
    let arguments = object("expressionArguments", KiwiValue::Array(vec![alias.clone()]));
    let expression = object("value", object("expressionValue", arguments));
    let read = |variable| super::shadow_tokens::read(&object("colorVar", variable), &[].into());
    assert_eq!(read(alias), Some("1:2".to_owned()));
    assert_eq!(read(expression), None);
}
