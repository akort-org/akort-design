use akort_design::error::DesignError;
use akort_design::ir::{ParseMode, TokenAlpha};
use akort_design::lang::AkDesignParser;
use akort_design::lang::lexer::{TokenKind, lex};
use akort_design::traits::DesignParser;

fn kinds(source: &str) -> Vec<TokenKind> {
    let tokens = lex(source, None).expect("source must lex");
    tokens.into_iter().map(|token| token.kind).collect()
}

fn faded(name: &str, alpha: &str) -> TokenKind {
    TokenKind::FadedTokenRef {
        name: name.to_owned(),
        alpha: TokenAlpha::parse_modifier(alpha).unwrap(),
    }
}

fn plain(name: &str) -> TokenKind {
    TokenKind::TokenRef(name.to_owned())
}

#[test]
fn an_alpha_belongs_to_its_token() {
    assert_eq!(
        kinds("[$theme.brand/20%, $b/0.25] $c/1"),
        [
            TokenKind::LBracket,
            faded("theme.brand", "20%"),
            TokenKind::Comma,
            faded("b", "25%"),
            TokenKind::RBracket,
            faded("c", "100%"),
            TokenKind::Eof,
        ]
    );
    let tokens = lex("  $b/20%", None).unwrap();
    assert_eq!((tokens[0].start_byte, tokens[0].end_byte), (2, 8));
}

#[test]
fn a_comment_after_a_token_stays_a_comment() {
    for source in ["$t//20%", "$t// note", "$t/*20%*/", "$t /* a */"] {
        assert_eq!(kinds(source), [plain("t"), TokenKind::Eof], "{source}");
    }
    for source in ["$t/20%//note", "$t/20%/*note*/"] {
        let expected = [faded("t", "20%"), TokenKind::Eof];
        assert_eq!(kinds(source), expected, "{source}");
    }
}

#[test]
fn a_bad_alpha_is_an_error_at_its_slash() {
    for (source, end, message, hint) in [
        ("\n $t/ 20%", 5, "missing", "20%"),
        ("\n $t/", 5, "missing", "20%"),
        ("\n $t/20", 7, "above 1", "`20%`"),
        ("\n $t/120%]", 9, "above 100%", "100%"),
        ("\n $t/-20%", 9, "negative", "0%"),
        ("\n $t/abc,", 8, "not a number", "0%"),
        ("\n $t/é%", 8, "not a number", "0%"),
        ("\n $t/nan", 8, "not finite", "0%"),
        ("\n $t/1e-1", 9, "exponent", "0%"),
    ] {
        let Err(DesignError::Parse(error)) = lex(source, None) else {
            panic!("{source:?} must be a parse error");
        };
        assert_eq!((error.line, error.col), (2, 4), "{source:?}");
        assert_eq!(error.span, (4, end), "{source:?}");
        assert!(error.message.contains(message), "{}", error.message);
        assert!(error.hint.is_some_and(|text| text.contains(hint)));
    }
    assert!(lex("@style/20%", None).is_err());
}

#[test]
fn a_site_without_alpha_shows_the_authored_form() {
    let source = r#"design "D" version=1 { frame "f" id="a" radius=$r/0.2 }"#;
    let error = AkDesignParser::new()
        .parse(source, ParseMode::Strict)
        .unwrap_err()
        .to_string();
    assert!(error.contains("$r/20%"), "{error}");
}
