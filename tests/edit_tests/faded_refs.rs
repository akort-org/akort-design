//! Edits of paints and tokens that say `$token/20%`.

use akort_design::edit::{EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, patch_source};
use akort_design::ir::{ColorRgba, NodeId, VariableValue};
use akort_design::limits::DesignLimits;

fn token(name: &str) -> FillValue {
    FillValue::Token(name.to_owned())
}

fn set_fill(value: FillValue) -> EditOp {
    EditOp::SetFill {
        node: NodeId::new("r"),
        index: 0,
        value,
    }
}

fn set_token(name: &str, alias: &str) -> EditOp {
    EditOp::SetToken {
        collection: "T".to_owned(),
        name: name.to_owned(),
        mode: None,
        value: VariableValue::Alias {
            collection: "T".to_owned(),
            name: alias.to_owned(),
        },
    }
}

fn patch(source: &str, op: EditOp) -> Result<String, EditRefusal> {
    match patch_source(source, None, &[op], &DesignLimits::default()) {
        Ok(SourcePatch::Patched { text, .. }) => Ok(text),
        Ok(SourcePatch::Refused { reason, .. }) => Err(reason),
        Err(error) => panic!("{error}\n{source}"),
    }
}

#[test]
fn a_faded_paint_can_be_replaced_in_every_spelling() {
    for (source, faded, plain) in [
        (
            r#"rect id="r" fill=$a/20%"#,
            r#"rect id="r" fill=$b/12.5%"#,
            r#"rect id="r" fill=$b"#,
        ),
        (
            r#"rect id="r" { fill $a/20% opacity=0.5 }"#,
            r#"rect id="r" { fill $b/12.5% opacity=0.5 }"#,
            r#"rect id="r" { fill $b opacity=0.5 }"#,
        ),
        (
            r#"rect id="r" { fill solid color=$a/20% }"#,
            r#"rect id="r" { fill solid color=$b/12.5% }"#,
            r#"rect id="r" { fill solid color=$b }"#,
        ),
        (
            r#"rect id="r" { fill solid token="a{20%}" }"#,
            r#"rect id="r" { fill solid token="b{12.5%}" }"#,
            r#"rect id="r" { fill solid token="b" }"#,
        ),
        (
            r#"rect id="r" fill=$a/20%// note"#,
            r#"rect id="r" fill=$b/12.5%// note"#,
            r#"rect id="r" fill=$b// note"#,
        ),
    ] {
        let patched = patch(source, set_fill(token("b{12.5%}")));
        assert_eq!(patched.as_deref(), Ok(faded));
        let patched = patch(source, set_fill(token("b")));
        assert_eq!(patched.as_deref(), Ok(plain));
    }
}

#[test]
fn a_new_faded_fill_stays_apart_from_the_next_word() {
    let source = r#"frame id="r" {fill #fff}"#;
    let patched = patch(source, set_fill(token("b{20%}")));
    assert_eq!(patched.as_deref(), Ok(r#"frame id="r" {fill $b/20%}"#));
    let source = r#"rect id="r" fill="none"rect id="s""#.replace("\"none\"", "rgba(1,1,1,1)");
    let patched = patch(&source, set_fill(token("b{20%}")));
    let expected = r#"rect id="r" fill=$b/20% rect id="s""#;
    assert_eq!(patched.as_deref(), Ok(expected));
}

#[test]
fn an_override_block_with_a_faded_fill_can_be_replaced() {
    let op = EditOp::SetOverride {
        instance: NodeId::new("i"),
        target_path: "t".to_owned(),
        value: OverrideEdit::Fill(token("b{12.5%}")),
    };
    let source = r#"instance "c" id="i" { override "t" { fill $a/20% } }"#;
    let expected = r#"instance "c" id="i" { override "t" { fill $b/12.5% } }"#;
    assert_eq!(patch(source, op).as_deref(), Ok(expected));
}

#[test]
fn a_colour_does_not_replace_a_faded_token() {
    let source = r#"rect id="r" { fill $a/20% }"#;
    let refusal = patch(source, set_fill(FillValue::Color(ColorRgba::default()))).unwrap_err();
    assert!(refusal.to_string().contains("`$a/20%`"), "{refusal}");
}

#[test]
fn a_token_takes_a_faded_alias_only_if_it_is_a_colour() {
    let source = r#"tokens "T" { color a = #fff color b = $a/20% space s = 4 }"#;
    let patched = patch(source, set_token("b", "a{50%}"));
    let expected = r#"tokens "T" { color a = #fff color b = $a/50% space s = 4 }"#;
    assert_eq!(patched.as_deref(), Ok(expected));
    for (name, alias, message) in [
        ("s", "a{50%}", "only on colours"),
        ("b", "a{50%}{50%}", "malformed alpha"),
    ] {
        let refusal = patch(source, set_token(name, alias)).unwrap_err();
        assert!(refusal.to_string().contains(message), "{refusal}");
    }
    let refusal = patch(r#"rect id="r""#, set_fill(token("a{50%}{50%}"))).unwrap_err();
    assert!(matches!(refusal, EditRefusal::InvalidValue(_)));
}
