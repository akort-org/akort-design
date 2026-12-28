//! The units of `line-height`, wherever a text can state it.

use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{AkDesignDocument, LineHeight, NodeId, OverrideValue, ParseMode};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

/// The places that take a line height.
const PLACES: [&str; 3] = ["node", "style", "override"];

fn parse(source: &str) -> DesignResult<AkDesignDocument> {
    let module = AkDesignParser::new().parse(source, ParseMode::Strict)?;
    Ok(module.document)
}

/// A document that states `value` in `place`, with an attribute right after it.
fn source(place: &str, value: &str) -> String {
    let stated = |at: &str, after: &str| {
        if at == place {
            format!("line-height={value} {after}")
        } else {
            String::new()
        }
    };
    let (node, style, layer) = (
        stated("node", "letter-spacing=1"),
        stated("style", "letter-spacing=1"),
        stated("override", "letter-spacing=1"),
    );
    format!(
        r##"design "T" version=1 {{
  styles {{
    text "body" font="Inter" size=20 {style}
  }}
  page "P" id="p" {{
    component "Card" id="card" w=100 h=100 {{
      text "a" id="t" size=20 {node}
    }}
    instance "Card" id="inst" component="card" {{
      override "t" layer {{ name="b" {layer} }}
    }}
  }}
}}
"##
    )
}

fn line_height(doc: &AkDesignDocument, place: &str) -> LineHeight {
    match place {
        "node" => {
            let text = doc.nodes[&NodeId::new("t")].text.as_ref().expect("text");
            text.default_style.line_height
        }
        "style" => {
            let mut styles = doc.styles.values();
            let style = styles.find_map(|style| style.text_style.as_ref());
            style.expect("text style").line_height
        }
        _ => {
            let overrides = &doc.nodes[&NodeId::new("inst")].instance_overrides;
            let font = overrides.iter().find_map(|entry| match &entry.value {
                OverrideValue::Layer(layer) => layer.font.as_ref(),
                _ => None,
            });
            let font = font.expect("font override");
            font.line_height.expect("line height")
        }
    }
}

/// What `value` means in `place` and how it is written, which reads back as the same.
fn read(place: &str, value: &str) -> (LineHeight, Option<String>) {
    let source = source(place, value);
    let doc = parse(&source).unwrap_or_else(|err| panic!("{err}\n{source}"));
    let text = AkDesignFormatter::new().format(&doc);
    let again = parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
    assert_eq!(AkDesignFormatter::new().format(&again), text);
    let height = line_height(&doc, place);
    assert_eq!(line_height(&again, place), height, "{text}");
    let written = text.split_once(" line-height=").map(|(_, rest)| rest);
    let written = written.and_then(|rest| rest.split_whitespace().next());
    assert!(text.contains(" letter-spacing=1"), "{text}");
    (height, written.map(ToOwned::to_owned))
}

fn error(place: &str, value: &str) -> String {
    match parse(&source(place, value)) {
        Ok(_) => panic!("{place}: `{value}` must fail"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn each_unit_is_read_and_written_in_every_place() {
    for place in PLACES {
        for (value, height, written) in [
            ("155%", LineHeight::Percent(155.0), "155%"),
            ("24px", LineHeight::Pixels(24.0), "24px"),
            ("1.55px", LineHeight::Pixels(1.55), "1.55px"),
            ("2%", LineHeight::Percent(2.0), "2%"),
            ("0px", LineHeight::Pixels(0.0), "0px"),
        ] {
            let expected = (height, Some(written.to_owned()));
            assert_eq!(read(place, value), expected, "{place}: {value}");
        }
        let (height, written) = read(place, "auto");
        assert_eq!(height, LineHeight::Auto, "{place}");
        let stated = (place == "override").then(|| "auto".to_owned());
        assert_eq!(written, stated, "{place}");
    }
}

#[test]
fn a_unit_must_be_known_and_touch_the_number() {
    for place in PLACES {
        for unit in ["em", "rem", "pt", "PX", "pxx"] {
            let message = error(place, &format!("1.5{unit}"));
            assert!(
                message.contains(&format!("unknown unit `{unit}` for line-height")),
                "{message}"
            );
            for form in ["auto", "155%", "24px"] {
                assert!(message.contains(&format!("`{form}`")), "{message}");
            }
        }
        let apart = error(place, "1.5 px");
        assert!(apart.contains("line-height needs a unit"), "{apart}");
    }
    let percent = LineHeight::Percent(155.0);
    assert_eq!(read("node", "155 %"), (percent, Some("155%".to_owned())));
}

#[test]
fn a_number_without_a_unit_is_an_error_that_gives_both_forms() {
    for place in PLACES {
        for (value, percent) in [
            ("1.55", "155%"),
            ("1.1", "110%"),
            ("1.15", "115%"),
            ("1", "100%"),
            ("0", "0%"),
            ("24", "2400%"),
        ] {
            let source = source(place, value);
            let Err(DesignError::Parse(found)) = parse(&source) else {
                panic!("{place}: `{value}` must be a parse error");
            };
            assert_eq!(found.message, "line-height needs a unit");
            let hint = format!(
                "write `{percent}` for a {value}x multiplier, `{value}px` for pixels (bare numbers meant pixels up to 1.0.0), or `auto`"
            );
            assert_eq!(found.hint.as_deref(), Some(hint.as_str()), "{place}");

            let start = source.find("line-height=").expect("stated") + "line-height=".len();
            let before = &source[..start];
            let col = start - before.rfind('\n').expect("a line before");
            let position = (found.line as usize, found.col as usize, found.span);
            let expected = (before.lines().count(), col, (start, start + value.len()));
            assert_eq!(position, expected, "{place}: {value}");
            read(place, percent);
            read(place, &format!("{value}px"));
        }
    }
}

#[test]
fn a_number_no_percentage_can_state_gets_the_general_hint() {
    for value in ["1e-46", "1e-9", "3e38", "4e38", "1e300"] {
        let Err(DesignError::Parse(found)) = parse(&source("node", value)) else {
            panic!("`{value}` must be a parse error");
        };
        assert_eq!(found.message, "line-height needs a unit", "{value}");
        let hint = found.hint.expect("hint");
        assert!(hint.starts_with("expected `auto`"), "{value}: {hint}");
    }
}
