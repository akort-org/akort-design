//! `lock-ratio` and `aspect-ratio` on layers and in overrides.

use akort_design::ir::{
    AspectRatio, NodeId, OverrideValue, Proportions, ProportionsOverride, RatioOverride,
};

use crate::text_links::{parse, try_parse};

#[test]
fn a_layer_and_its_overrides_say_the_lock_and_the_ratio() {
    let body = r#"component "Card" id="card" w=16 h=9 lock-ratio=true aspect-ratio=[16, 9] {
      rect "a" id="card.a" w=1 h=1 aspect-ratio=[116.00038, 205]
    }
    instance "i" id="i" component="card" w=32 h=18 aspect-ratio=[16, 9] {
      override "card.a" layer { lock-ratio=false aspect-ratio=none }
    }"#;
    let (doc, text) = parse(body);
    let card = &doc.nodes[&NodeId::new("card")];
    let ratio = AspectRatio::new(16.0, 9.0);
    let expected = Proportions {
        locked: true,
        ratio,
    };
    assert_eq!(card.proportions, expected);
    let OverrideValue::Layer(layer) = &doc.nodes[&NodeId::new("i")].instance_overrides[0].value
    else {
        panic!("a layer override");
    };
    let expected = ProportionsOverride {
        locked: Some(false),
        ratio: Some(RatioOverride::None),
    };
    assert_eq!(layer.proportions, Some(expected));
    assert!(text.contains("aspect-ratio=[116.00038, 205]"), "{text}");
}

#[test]
fn a_side_that_is_not_above_zero_is_an_error() {
    for sides in ["0, 9", "16, -9", "16, 0"] {
        let body = format!("rect \"a\" id=\"a\" w=1 h=1 aspect-ratio=[{sides}]");
        let error = try_parse(&body).expect_err(&body).to_string();
        assert!(error.contains("a width and a height above zero"), "{error}");
        assert!(error.contains("found width"), "{error}");
    }
}
