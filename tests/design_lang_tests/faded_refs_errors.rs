//! Where `/alpha` is refused, and what the message says.

use akort_design::error::{DesignError, ParseDiagnostic};
use akort_design::ir::ParseMode;
use akort_design::lang::AkDesignParser;
use akort_design::traits::DesignParser;

const COLORS_ONLY: &str = "`/alpha` works only on colours";

fn error(body: &str) -> (String, Box<ParseDiagnostic>) {
    let source = format!("design \"D\" version=1 {{\n{body}\n}}\n");
    match AkDesignParser::new().parse(&source, ParseMode::Strict) {
        Err(DesignError::Parse(error)) => (source, error),
        other => panic!("{body} must be a parse error, not {other:?}"),
    }
}

#[test]
fn a_bad_alpha_is_an_error_on_its_slash() {
    for alpha in ["150%", "2", "-10%", "foo", ""] {
        for site in [
            r#"rect "r" id="a" fill=$b/ALPHA"#,
            r#"page "P" id="p" bg=$b/ALPHA {}"#,
            r#"rect "r" id="a" { shadow color=$b/ALPHA }"#,
        ] {
            let (source, error) = error(&site.replace("ALPHA", alpha));
            assert!(error.message.contains(&format!("`$b/{alpha}`")));
            assert_eq!(&source[error.span.0..error.span.1], format!("/{alpha}"));
        }
    }
}

#[test]
fn only_colours_take_an_alpha() {
    for body in [
        r#"frame "f" id="a" p=REF"#,
        r#"frame "f" id="a" px=REF"#,
        r#"frame "f" id="a" pt=REF"#,
        r#"frame "f" id="a" gap=REF"#,
        r#"frame "f" id="a" w=REF"#,
        r#"frame "f" id="a" size=REF"#,
        r#"frame "f" id="a" min-w=REF"#,
        r#"frame "f" id="a" radius=REF"#,
        r#"frame "f" id="a" opacity=REF"#,
        r#"frame "f" id="a" stroke-width=REF"#,
        r#"frame "f" id="a" { layout-guide columns gutter-token=REF }"#,
        r#"frame "f" id="a" { layout-guide columns gutter=REF }"#,
        r#"frame "f" id="a" { bind width = REF }"#,
        r#"frame "f" id="a" { bind nonsense = REF }"#,
        r#"rect "r" id="a" { fill $b opacity=REF }"#,
        r#"rect "r" id="a" { shadow blur=REF }"#,
        r#"text "t" id="a" size=REF"#,
        r#"text "t" id="a" { bind text.content = REF }"#,
        r#"tokens "T" { space s = REF }"#,
        r#"tokens "T" { string s = REF }"#,
        r#"tokens "T" { bool s = true dark=REF }"#,
        r#"theme-override "T" mode=dark { space s = REF }"#,
        r#"tokens "T" { space s = 4 } theme-override "T" mode=dark { s = REF }"#,
    ] {
        let (source, error) = error(&body.replace("REF", "$gutter/50%"));
        assert!(error.message.contains(COLORS_ONLY), "{}", error.message);
        assert!(error.message.contains("$gutter/50%"), "{}", error.message);
        assert_eq!(&source[error.span.0..error.span.1], "$gutter/50%");
    }
}

#[test]
fn a_quoted_alpha_follows_the_same_rule() {
    for body in [
        r#"frame "f" id="a" { bind width = "g{50%}" }"#,
        r#"frame "f" id="a" { layout-guide columns gutter-token="g{50%}" }"#,
        r#"tokens "T" { space s = alias("O", "g{50%}") }"#,
        r#"tokens "T" { space s = 4 } theme-override "T" mode=dark { s = alias("O", "g{50%}") }"#,
    ] {
        let (_, error) = error(body);
        assert!(error.message.contains(COLORS_ONLY), "{}", error.message);
        assert!(error.message.contains("`$g/50%`"), "{}", error.message);
    }
    for body in [
        r#"rect "r" id="a" { fill solid token="{20%}" }"#,
        r#"tokens "T" { color c = alias("O", "b{20%}{20%}") }"#,
    ] {
        let (_, error) = error(body);
        assert!(error.message.contains("malformed alpha"), "{body}");
    }
}

#[test]
fn a_colour_that_must_be_literal_does_not_blame_the_alpha() {
    for body in [
        r#"text "t" id="a" decoration-color=$b/20%"#,
        r#"frame "f" id="a" { layout-guide columns color=$b/20% }"#,
        r#"rect "r" id="a" { fill solid token=$b/20% }"#,
    ] {
        let (_, error) = error(body);
        assert!(error.message.contains("found `$b/20%`"));
        assert!(!error.message.contains(COLORS_ONLY), "{}", error.message);
    }
}

#[test]
fn a_token_cannot_be_named_like_a_faded_reference() {
    for name in ["x{20%}", "{20%}", "x{20%}{10%}", "x{12.5%} "] {
        for body in [
            r#"tokens "T" { color "NAME" = #fff }"#,
            r#"tokens "T" { space "NAME" = 4 }"#,
            r#"theme-override "T" mode=dark { "NAME" = #fff }"#,
            r#"theme-override "T" mode=dark { color "NAME" = #fff }"#,
        ] {
            let (source, error) = error(&body.replace("NAME", name));
            assert!(error.message.contains("reserved ending"), "{body}");
            assert!(error.message.contains(name), "{}", error.message);
            assert_eq!(&source[error.span.0..error.span.1], format!("\"{name}\""));
        }
    }
}
