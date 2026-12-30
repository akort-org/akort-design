//! `$token/20%` wherever a colour token can stand.

use akort_design::ir::{
    AkDesignDocument, ColorRgba, EffectKind, NodeId, OverrideValue, PaintKind, ParseMode,
    VariableValue,
};
use akort_design::lang::parser::syntax::parse_with_syntax;
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::DesignLimits;
use akort_design::traits::{DesignFormatter, DesignParser};

/// Every place for a colour token; `REF` is the token.
const SITES: [&str; 31] = [
    r#"instance "i" id="a" component="c" { override "x" color=REF }"#,
    r#"page "P" id="p" bg=REF { frame "f" id="a" }"#,
    r#"page "P" id="p" background=REF {}"#,
    r#"page "P" id="p" fill=REF {}"#,
    r#"page "P" id="p" bg-token=REF {}"#,
    r#"text "t" id="a" color=REF"#,
    r#"text "t" id="a" fill=REF"#,
    r#"text "t" id="a" color-token=REF"#,
    r#"text "t" id="a" color=#123456 color-token=REF"#,
    r#"text "text" id="a" { span start=0 end=2 color=REF }"#,
    r#"text "text" id="a" { span start=0 end=2 color-token=REF }"#,
    r#"rect "r" id="a" fill=REF"#,
    r#"icon "i" id="a" color=REF"#,
    r#"rect "r" id="a" stroke=REF"#,
    r#"rect "r" id="a" { fill REF opacity=0.5 }"#,
    r#"rect "r" id="a" { fill solid color=REF }"#,
    r#"rect "r" id="a" { fill #123456 color=REF }"#,
    r#"rect "r" id="a" { fill linear(REF 0, REF #123456 0.5, #fff 1) }"#,
    r#"rect "r" id="a" { stroke REF weight=2 }"#,
    r#"rect "r" id="a" { stroke color=REF weight=2 }"#,
    r#"rect "r" id="a" { bind fill = REF }"#,
    r#"rect "r" id="a" { bind "fills[0].stops[1].color" = REF }"#,
    r#"text "t" id="a" { bind text.color = REF }"#,
    r#"rect "r" id="a" { shadow y=2 blur=4 color=REF behind=true }"#,
    r#"rect "r" id="a" { inner-shadow y=2 color-token=REF visible=false }"#,
    r#"instance "i" id="a" component="c" { override "x" fill=REF override "y" stroke=REF }"#,
    r#"instance "i" id="a" component="c" { override "x" { fill REF fill #fff } }"#,
    r#"instance "i" id="a" component="c" { override "x" stroke-paints { fill REF fill #fff } }"#,
    r#"tokens "T" modes=[light, dark] { color veil = REF dark=REF }"#,
    r#"theme-override "T" mode=dark { veil = REF color haze = REF }"#,
    r#"styles { paint "p" fill=REF text "t" color=REF effect "e" { shadow color=REF } }"#,
];

fn wrap(body: &str) -> String {
    format!("design \"D\" version=1 {{\n{body}\n}}\n")
}

fn parse(source: &str) -> AkDesignDocument {
    AkDesignParser::new()
        .parse(source, ParseMode::Strict)
        .unwrap_or_else(|error| panic!("{error}\n{source}"))
        .document
}

/// The canonical text, after the proof that it says the same and is stable.
fn format(document: &AkDesignDocument) -> String {
    let text = AkDesignFormatter::new().format(document);
    let again = parse(&text);
    assert_eq!(&again, document, "{text}");
    assert_eq!(AkDesignFormatter::new().format(&again), text);
    text
}

#[test]
fn every_colour_site_takes_plain_and_faded_tokens() {
    for site in SITES {
        let uses = site.matches("REF").count();
        for (reference, stored) in [
            ("$theme.brand", "\"theme.brand\""),
            ("$theme.brand/20%", "\"theme.brand{20%}\""),
        ] {
            let document = parse(&wrap(&site.replace("REF", reference)));
            assert!(format!("{document:?}").contains(stored), "{site}");
            let text = format(&document);
            // The binding of a stroke is printed beside its paint.
            let printed = text.matches(reference).count();
            assert!(printed >= uses, "{text}");
            assert_eq!(text.matches("$theme.brand").count(), printed, "{text}");
            assert!(!text.contains("{20%}"), "{text}");
        }
    }
}

#[test]
fn every_form_of_an_alpha_is_printed_as_a_percentage() {
    for (alpha, percent) in [
        ("20%", "20%"),
        ("12.5%", "12.5%"),
        ("0", "0%"),
        ("0%", "0%"),
        ("0.07", "7%"),
        ("0.25", "25%"),
        ("1", "100%"),
        ("100%", "100%"),
    ] {
        let source = wrap(&format!(r#"rect "r" id="a" fill=$b/{alpha}"#));
        let document = parse(&source);
        let node = &document.nodes[&NodeId::new("a")];
        let stored = format!("b{{{percent}}}");
        assert_eq!(node.variable_bindings.fields["fill"], stored);
        let PaintKind::Solid { token_ref, .. } = &node.fills[0].kind else {
            panic!("a solid paint");
        };
        assert_eq!(token_ref.as_ref(), Some(&stored));
        let text = format(&document);
        assert!(text.contains(&format!(" fill=$b/{percent}\n")), "{text}");
    }
}

#[test]
fn names_that_no_reference_can_say_keep_their_alpha_in_quotes() {
    for reference in [
        "T/brand",
        "T/brand/20%",
        "T/brand{12.5%}",
        "my brand{20%}",
        "A{B}/has{brace}",
        "A{B}/has{brace}{20%}",
        "T/x{20%}_",
        "T/x{20}",
    ] {
        for site in [
            r#"page "P" id="p" bg-token="REF" {}"#,
            r#"text "t" id="a" color-token="REF""#,
            r#"rect "r" id="a" { fill solid token="REF" }"#,
            r#"rect "r" id="a" { stroke solid token="REF" }"#,
            r#"rect "r" id="a" { fill linear(#fff token="REF" 0, #000 1) }"#,
            r#"rect "r" id="a" { shadow color=#123456 color-token="REF" }"#,
            r#"rect "r" id="a" { inner-shadow color-token="REF" }"#,
            r#"rect "r" id="a" { bind fill = "REF" }"#,
            r#"tokens "T" { color veil = alias("Other", "REF") }"#,
        ] {
            let document = parse(&wrap(&site.replace("REF", reference)));
            let text = format(&document);
            assert!(text.contains(&format!("\"{reference}\"")), "{text}");
        }
    }
    let document = parse(&wrap(r#"rect "r" id="a" { fill solid token="b{20%}" }"#));
    assert!(format(&document).contains("fill $b/20%"));
}

#[test]
fn an_alias_from_another_collection_keeps_its_alpha() {
    let source = wrap(r#"tokens "T" { color veil = alias("Other", "brand{20%}") }"#);
    let document = parse(&source);
    let value = &document.collections["T"].variables["veil"].values_by_mode["default"];
    let expected = VariableValue::Alias {
        collection: "Other".to_owned(),
        name: "brand{20%}".to_owned(),
    };
    assert_eq!(value, &expected);
    assert!(format(&document).contains(r#"alias("Other", "brand{20%}")"#));
}

#[test]
fn a_shadow_keeps_a_colour_beside_its_token_in_either_order() {
    for colors in ["color=#112233 color=$b/20%", "color=$b/20% color=#112233"] {
        let document = parse(&wrap(&format!(r#"rect "r" id="a" {{ shadow {colors} }}"#)));
        let effect = &document.nodes[&NodeId::new("a")].effects[0];
        assert_eq!(effect.color_token.as_deref(), Some("b{20%}"));
        let EffectKind::DropShadow { color, .. } = &effect.kind else {
            panic!("a drop shadow");
        };
        assert_eq!(Some(*color), ColorRgba::from_hex("#112233"));
        assert!(format(&document).contains(" color=#112233 color=$b/20%"));
    }
}

#[test]
fn a_page_keeps_a_colour_beside_its_token() {
    let source = wrap(r#"page "P" id="p" bg=$b/20% bg=#112233 {}"#);
    let document = parse(&source);
    let page = &document.pages[0];
    assert_eq!(page.background, ColorRgba::from_hex("#112233"));
    assert_eq!(page.background_token.as_deref(), Some("b{20%}"));
    assert!(format(&document).contains(" bg=#112233 bg=$b/20% {}"));
}

#[test]
fn a_background_token_keeps_the_implicit_page() {
    let mut document = parse(&wrap(r#"frame "f" id="a""#));
    document.pages[0].background_token = Some("b{20%}".to_owned());
    let text = AkDesignFormatter::new().format(&document);
    assert!(text.contains(" bg=$b/20% {"), "{text}");
}

#[test]
fn an_override_paint_stores_the_faded_reference() {
    let source =
        wrap(r#"instance "i" id="a" component="c" { override "x" fill=$b/20% opacity=0.5 }"#);
    assert!(
        AkDesignParser::new()
            .parse(&source, ParseMode::Strict)
            .is_err()
    );
    let source = wrap(r#"instance "i" id="a" component="c" { override "x" fill=$b/20% }"#);
    let document = parse(&source);
    let node = &document.nodes[&NodeId::new("a")];
    let OverrideValue::Fills(paints) = &node.instance_overrides[0].value else {
        panic!("fills");
    };
    let PaintKind::Solid { token_ref, .. } = &paints[0].kind else {
        panic!("a solid paint");
    };
    assert_eq!(token_ref.as_deref(), Some("b{20%}"));
}

#[test]
fn an_override_takes_color_for_fill() {
    let with = |word| {
        parse(&wrap(&format!(
            r#"instance "i" id="a" component="c" {{ override "x" {word}=$b/60% }}"#
        )))
    };
    assert_eq!(with("color"), with("fill"));
    let text = AkDesignFormatter::new().format(&with("color"));
    assert!(text.contains(r#"override "x" fill=$b/60%"#), "{text}");
}

#[test]
fn the_syntax_map_marks_a_faded_reference_as_a_token() {
    let source = wrap(
        r#"rect "r" id="a" fill=$b/20% { fill $c/30% visible=false fill solid color=$d/40% }"#,
    );
    let limits = DesignLimits::default();
    let (_, syntax) = parse_with_syntax(&source, None, ParseMode::Strict, &limits).unwrap();
    let node = &syntax.nodes[&NodeId::new("a")];
    let attr = node.attrs.iter().find(|attr| attr.key == "fill").unwrap();
    assert!(attr.is_token);
    assert_eq!(&source[attr.value.clone()], "$b/20%");
    let colors: Vec<_> = node
        .fills
        .iter()
        .map(|fill| (fill.is_token, &source[fill.color.clone().unwrap()]))
        .collect();
    assert_eq!(
        colors,
        [(true, "$b/20%"), (true, "$c/30%"), (true, "$d/40%")]
    );
}
