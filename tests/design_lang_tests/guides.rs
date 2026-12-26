//! Layout guides, rulers, hanging punctuation, and what an instance says about guides and presets.

use akort_design::ir::{
    ColorRgba, GuideFrom, GuideKind, LayoutGuide, NodeId, OverrideValue, ParseMode, Ruler,
};
use akort_design::lang::parse_source;

use crate::text_links::{parse, try_parse};

#[test]
fn a_frame_has_guides_and_rulers() {
    let body = r##"frame "F" id="f" w=100 h=100 {
      layout-guide columns count=12 margin=16 gutter=24 color=rgba(0.72, 0.72, 0.72, 0.5) visible=false margin-token="Space.M"
      layout-guide rows from=start count=auto offset=4 size=60 gutter=12
      layout-guide grid size=8
      ruler x=432
      ruler y=-29.5
    }"##;
    let (doc, text) = parse(body);
    let guides = doc.nodes[&NodeId::new("f")]
        .guides
        .as_deref()
        .expect("guides");
    let columns = LayoutGuide {
        count: Some(12),
        offset: 16.0,
        gutter: 24.0,
        color: ColorRgba::new(0.72, 0.72, 0.72, 0.5),
        visible: false,
        tokens: [("offset".to_owned(), "Space.M".to_owned())].into(),
        ..LayoutGuide::new(GuideKind::Columns)
    };
    let rows = LayoutGuide {
        from: GuideFrom::Start,
        count: None,
        offset: 4.0,
        size: 60.0,
        gutter: 12.0,
        ..LayoutGuide::new(GuideKind::Rows)
    };
    let grid = LayoutGuide {
        size: 8.0,
        ..LayoutGuide::new(GuideKind::Grid)
    };
    assert_eq!(guides.layout, [columns, rows, grid]);
    assert_eq!(guides.rulers, [Ruler::X(432.0), Ruler::Y(-29.5)]);
    assert!(text.contains("layout-guide grid size=8\n"), "{text}");
}

#[test]
fn an_override_empties_the_guides_and_sets_the_presets() {
    let body = r#"component "C" id="c" w=1 h=1 {
      frame "a" id="c.a" w=1 h=1
      frame "b" id="c.b" w=1 h=1
    }
    instance "i" id="i" component="c" {
      override "c.a" layer { layout-guides=none export png scale=2 suffix="@2x" export svg scale=1 }
      override "c.b" layer { locked=true export=none }
    }"#;
    let (doc, _) = parse(body);
    let overrides = &doc.nodes[&NodeId::new("i")].instance_overrides;
    let layer = |index: usize| match &overrides[index].value {
        OverrideValue::Layer(layer) => layer.clone(),
        other => panic!("{other:?}"),
    };
    assert!(layer(0).clears_guides);
    assert_eq!(layer(0).exports.map(|own| own.len()), Some(2));
    assert_eq!(layer(1).exports, Some(Vec::new()));
}

#[test]
fn a_text_says_that_its_punctuation_hangs() {
    let (doc, _) = parse(r#"text "a" id="t" hanging-punctuation=true"#);
    let text = doc.nodes[&NodeId::new("t")].text.as_ref().expect("text");
    assert!(text.hanging_punctuation);
}

#[test]
fn guides_that_make_no_sense_are_errors() {
    for (line, message) in [
        ("layout-guide stripes", "unknown layout guide `stripes`"),
        ("layout-guide rows from=top", "unknown start `top`"),
        (
            "layout-guide rows from=start margin=4",
            "has `offset`, not `margin`",
        ),
        (
            "layout-guide columns offset=4",
            "has `margin`, not `offset`",
        ),
        ("ruler z=4", "a ruler lies at `x` or at `y`"),
    ] {
        let body = format!("frame \"F\" id=\"f\" w=1 h=1 {{\n{line}\n}}");
        let error = try_parse(&body).expect_err(line).to_string();
        assert!(error.contains(message), "{line}: {error}");
    }
}

#[test]
fn a_count_that_no_file_can_hold_is_an_error() {
    let source = |count: &str| {
        format!(
            "design \"G\" version=1 {{\n  artboard \"A\" id=\"a\" w=9 h=9 {{\n    layout-guide columns count={count}\n  }}\n}}\n"
        )
    };
    let read = |count| parse_source(&source(count), None, ParseMode::Strict);
    assert!(read("2147483647").is_ok());
    let error = read("2147483648").unwrap_err().to_string();
    assert!(
        error.contains("`count` of a layout guide is too large"),
        "{error}"
    );
}

#[test]
fn a_negative_radius_of_a_vertex_is_an_error() {
    let source = "design \"V\" version=1 {\n  vector \"V\" id=\"v\" w=9 h=9 path=\"M 0 0 L 9 9\" {\n    stroke #000000\n    vertex 0 radius=-1\n  }\n}\n";
    let error = parse_source(source, None, ParseMode::Strict).unwrap_err();
    assert!(error.to_string().contains("cannot be negative"), "{error}");
}
