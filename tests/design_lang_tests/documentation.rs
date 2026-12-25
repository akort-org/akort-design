//! Descriptions, links to documentation, and the scopes and code names of tokens.

use akort_design::ir::{AkDesignDocument, Documentation, NodeId, ParseMode, VariableUsage};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

use crate::text_links::{parse, try_parse};

fn module(body: &str) -> akort_design::error::DesignResult<AkDesignDocument> {
    let source = format!("design \"T\" version=1 {{\n{body}\n}}\n");
    let module = AkDesignParser::new().parse(&source, ParseMode::Strict)?;
    Ok(module.document)
}

fn text(text: &str) -> Option<String> {
    Some(text.to_owned())
}

#[test]
fn a_layer_says_its_description_and_where_its_documentation_is() {
    let body = r#"component "Card" id="card" description="Say \"yes\"\nor <b>no</b>" description-html="<p>Say <strong>yes</strong></p>" docs="https://a.b/?q=1&r=\"2\"" {
      rect "a" id="card.a" w=1 h=1 docs=["https://a.b", "https://c.d"]
    }
    instance "i" id="i" component="card" description="" docs=[]"#;
    let (doc, _) = parse(body);
    let of = |id: &str| {
        doc.nodes[&NodeId::new(id)]
            .documentation
            .as_deref()
            .cloned()
    };
    let card = Documentation {
        text: text("Say \"yes\"\nor <b>no</b>"),
        html: text("<p>Say <strong>yes</strong></p>"),
        links: Some(vec!["https://a.b/?q=1&r=\"2\"".to_owned()]),
    };
    assert_eq!(of("card"), Some(card));
    let links = of("card.a").and_then(|own| own.links);
    assert_eq!(links.map(|links| links.len()), Some(2));
    let silent = Documentation {
        text: text(""),
        html: None,
        links: Some(Vec::new()),
    };
    assert_eq!(of("i"), Some(silent));
}

#[test]
fn styles_of_every_kind_have_a_description() {
    let body = r##"  styles {
    paint "Ink" description="v10: $ui-01" fill=#000000
    text "Body" font="Inter" weight=400 size=14 description="Text"
    effect "Card" description="Two\nlines" docs="https://a.b" {
      shadow x=0 y=1 blur=2 color=#000000
    }
    grid "Columns" description="Twelve"
  }"##;
    let doc = module(body).expect(body);
    let of = |name: &str| {
        doc.styles[name]
            .documentation
            .as_deref()
            .unwrap()
            .text
            .clone()
    };
    assert_eq!(of("Ink"), text("v10: $ui-01"));
    assert_eq!(of("Body"), text("Text"));
    assert_eq!(of("Card"), text("Two\nlines"));
    assert_eq!(of("Columns"), text("Twelve"));
    let written = AkDesignFormatter::new().format(&doc);
    let again = AkDesignParser::new().parse(&written, ParseMode::Strict);
    assert_eq!(again.expect(&written).document.styles, doc.styles);
}

fn usage(scopes: Option<&[&str]>, code: &[(&str, &str)]) -> Option<Box<VariableUsage>> {
    let own = |name: &&str| (*name).to_owned();
    let code = code.iter().map(|(key, name)| (own(key), own(name)));
    Some(Box::new(VariableUsage {
        scopes: scopes.map(|scopes| scopes.iter().map(own).collect()),
        code: code.collect(),
    }))
}

#[test]
fn a_token_says_its_scopes_and_its_names_in_code() {
    let body = r##"  tokens "Color" modes=[light, dark] {
    color ink = #000000 dark=#ffffff description="Ink" scopes=[text-fill, stroke] code-web="var(--ink)" code-ios="Ink"
    color hidden = #000000 scopes=[]
    color plain = #000000 scopes=[all]
  }
  theme-override "Color" mode=dark {
    color late = #ffffff description="Late" scopes=[gap] code-android="late"
  }"##;
    let doc = module(body).expect(body);
    let of = |name: &str| doc.collections["Color"].variables[name].usage.clone();
    let code = [("WEB", "var(--ink)"), ("iOS", "Ink")];
    assert_eq!(of("ink"), usage(Some(&["TEXT_FILL", "STROKE"]), &code));
    assert_eq!(of("hidden"), usage(Some(&[]), &[]));
    assert_eq!(of("plain"), None);
    assert_eq!(of("late"), usage(Some(&["GAP"]), &[("ANDROID", "late")]));
    let written = AkDesignFormatter::new().format(&doc);
    let again = AkDesignParser::new().parse(&written, ParseMode::Strict);
    let again = again.expect(&written).document;
    let names = |doc: &AkDesignDocument| {
        let variables = doc.collections["Color"].variables.values();
        let named = variables.map(|var| (var.name.clone(), var.usage.clone()));
        named.collect::<Vec<_>>()
    };
    assert_eq!(names(&again), names(&doc));
    assert!(
        written.contains("scopes=[text-fill, stroke] code-web="),
        "{written}"
    );
}

#[test]
fn a_mode_may_have_the_name_of_a_word_for_tokens() {
    let body = "  tokens \"T\" modes=[a, \"code-web\"] {\n    string s = \"x\" code-web=\"y\"\n  }";
    let doc = module(body).expect(body);
    let var = &doc.collections["T"].variables["s"];
    assert_eq!((var.values_by_mode.len(), &var.usage), (2, &None));
}

#[test]
fn unknown_words_are_errors() {
    let error = module("  tokens \"T\" {\n    color c = #000000 scopes=[fills]\n  }");
    let error = error.expect_err("scope").to_string();
    assert!(error.contains("unknown scope `fills`"), "{error}");
    let error = try_parse("rect \"a\" id=\"a\" w=1 h=1 docs=[1]").expect_err("docs");
    assert!(error.to_string().contains("docs"), "{error}");
}
