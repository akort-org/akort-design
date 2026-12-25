//! Links of texts, of parts of texts and in overrides.

use akort_design::error::DesignResult;
use akort_design::ir::{
    AkDesignDocument, LinkOverride, LinkTarget, NodeId, OverrideValue, ParseMode, TextLink,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

pub(crate) fn try_parse(body: &str) -> DesignResult<AkDesignDocument> {
    let source = format!("design \"T\" version=1 {{\n  page \"P\" id=\"p\" {{\n{body}\n  }}\n}}\n");
    let module = AkDesignParser::new().parse(&source, ParseMode::Strict)?;
    Ok(module.document)
}

/// The document of `body`, which its written form gives again.
pub(crate) fn parse(body: &str) -> (AkDesignDocument, String) {
    let doc = try_parse(body).unwrap_or_else(|err| panic!("{body}: {err}"));
    let text = AkDesignFormatter::new().format(&doc);
    let again = AkDesignParser::new().parse(&text, ParseMode::Strict);
    let again = again.expect("written text").document;
    assert_eq!(AkDesignFormatter::new().format(&again), text);
    (doc, text)
}

fn url(url: &str, new_tab: bool) -> TextLink {
    TextLink {
        target: LinkTarget::Url(url.to_owned()),
        new_tab,
    }
}

fn node(id: &str) -> TextLink {
    TextLink {
        target: LinkTarget::Node(NodeId::new(id)),
        new_tab: false,
    }
}

#[test]
fn a_text_and_its_parts_have_links_of_their_own() {
    let body = r#"text "ab" id="t" link="https://a.b/?q=\"x\"&r=1" link-new-tab=true {
      span "cd" link-to="p"
      span "ef" link=none
      span "gh"
    }"#;
    let (doc, text) = parse(body);
    let of_text = doc.nodes[&NodeId::new("t")].text.as_ref().expect("text");
    let whole = url("https://a.b/?q=\"x\"&r=1", true);
    assert_eq!(of_text.default_style.link, Some(whole.clone()));
    let runs: Vec<_> = of_text
        .runs
        .iter()
        .map(|run| run.style.link.clone())
        .collect();
    assert_eq!(runs, [Some(node("p")), None, Some(whole)]);
    assert!(
        text.contains(r#"link="https://a.b/?q=\"x\"&r=1" link-new-tab=true"#),
        "{text}"
    );
}

#[test]
fn an_override_gives_another_link_or_takes_it_away() {
    let body = r#"component "C" id="c" { text "x" id="c.t" link="u" }
    instance "I" id="i" component="c" {
      override "c.t" layer { link-to="c" }
      override "c.t" layer { link=none }
    }"#;
    let (doc, _) = parse(body);
    let overrides = &doc.nodes[&NodeId::new("i")].instance_overrides;
    let links: Vec<_> = overrides
        .iter()
        .map(|own| match &own.value {
            OverrideValue::Layer(layer) => layer.link.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    let expected = [LinkOverride::To(node("c")), LinkOverride::None];
    assert_eq!(links, expected.map(Some));
}

#[test]
fn contradicting_words_are_errors() {
    for (body, message) in [
        (r#"text "x" link="a" link-to="p""#, "a text has one link"),
        (
            r#"text "x" link-new-tab=true"#,
            "needs a `link` or a `link-to`",
        ),
        (r#"rect "r" link="a""#, "unknown attribute `link`"),
        (
            r#"text "x" id="t" { span "y" link-new-tab=true }"#,
            "needs a `link` or a `link-to`",
        ),
    ] {
        let err = try_parse(body).expect_err(body).to_string();
        assert!(err.contains(message), "{body}: {err}");
    }
}
