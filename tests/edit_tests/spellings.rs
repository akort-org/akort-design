//! Edits of fills, overrides and tokens in every spelling the grammar has for them.

use akort_design::edit::{EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, patch_source};
use akort_design::ir::{ColorRgba, NodeId, VariableValue};
use akort_design::limits::DesignLimits;

fn color() -> ColorRgba {
    ColorRgba::from_hex("#c0ffee").expect("hex")
}

fn token(name: &str) -> FillValue {
    FillValue::Token(name.to_owned())
}

fn set_fill(index: usize, value: FillValue) -> EditOp {
    EditOp::SetFill {
        node: NodeId::new("r"),
        index,
        value,
    }
}

fn override_fill(value: FillValue) -> EditOp {
    EditOp::SetOverride {
        instance: NodeId::new("i"),
        target_path: "t".to_owned(),
        value: OverrideEdit::Fill(value),
    }
}

fn patch(source: &str, op: EditOp) -> Result<String, EditRefusal> {
    match patch_source(source, None, &[op], &DesignLimits::default()) {
        Ok(SourcePatch::Patched { text, .. }) => Ok(text),
        Ok(SourcePatch::Refused { reason, .. }) => Err(reason),
        Err(err) => panic!("{err}\n{source}"),
    }
}

fn assert_patches(cases: &[(&str, &str)], op: &EditOp) {
    for (source, expected) in cases {
        assert_eq!(patch(source, op.clone()).as_deref(), Ok(*expected));
    }
}

#[test]
fn a_moved_fill_stays_apart_from_its_neighbours() {
    assert_patches(
        &[
            (
                r#"frame id="r" fill=#f00 fill=#0f0 {rect id="child"}"#,
                r#"frame id="r" fill=#f00 { fill $blue rect id="child"}"#,
            ),
            (
                r#"frame id="r" fill=#f00 fill=#0f0 {fill #fff}"#,
                r#"frame id="r" fill=#f00 { fill $blue fill #fff}"#,
            ),
            (
                r#"frame id="r" fill=#f00 fill=#0f0{}"#,
                r#"frame id="r" fill=#f00{ fill $blue}"#,
            ),
            (
                r#"frame id="r" fill=#f00 fill=#0f0 {/* a */}"#,
                r#"frame id="r" fill=#f00 { fill $blue/* a */}"#,
            ),
            (
                "frame id=\"r\" fill=#f00 fill=#0f0 {// a\n}",
                "frame id=\"r\" fill=#f00 { fill $blue// a\n}",
            ),
            (
                r#"rect id="r" fill=#f00 fill=rgba(0,0,0,1)w=10"#,
                "rect id=\"r\" fill=#f00 w=10 {\n  fill $blue\n}",
            ),
            (
                "rect id=\"r\" fill=#f00 fill=#0f0 w=10 // note",
                "rect id=\"r\" fill=#f00 w=10 {\n  fill $blue\n} // note",
            ),
        ],
        &set_fill(1, token("blue")),
    );
}

#[test]
fn a_new_value_stays_apart_from_the_next_word() {
    assert_patches(
        &[
            (
                r#"rect id="r" fill=rgba(0,0,0,1)w=10"#,
                r#"rect id="r" fill=$blue w=10"#,
            ),
            (
                r#"frame {rect id="r"rect id="s"}"#,
                r#"frame {rect id="r" fill=$blue rect id="s"}"#,
            ),
            (
                r#"rect id="r" {fill solid color=rgba(0,0,0,1)stroke #000}"#,
                r#"rect id="r" {fill solid color=$blue stroke #000}"#,
            ),
        ],
        &set_fill(0, token("blue")),
    );
    assert_patches(
        &[
            (
                r#"instance "c" id="i" { override "t" color=$ink/60% }"#,
                r#"instance "c" id="i" { override "t" color=$blue }"#,
            ),
            (
                r#"instance "c" id="i" { override t{fill #fff}}"#,
                r#"instance "c" id="i" { override t{fill $blue}}"#,
            ),
        ],
        &override_fill(token("blue")),
    );
}

#[test]
fn a_token_replaces_whatever_decides_the_colour() {
    let paints = [
        ("#fff", "$new"),
        ("$old", "$new"),
        ("solid", "solid color=$new"),
        ("#fff token=\"old\"", "solid token=\"new\""),
        ("solid token=\"old\"", "solid token=\"new\""),
        ("#fff /* a */ token=\"old\"", "solid /* a */ token=\"new\""),
        (
            "solid color=#fff token=\"old\"",
            "solid color=$new token=\"new\"",
        ),
        ("$old color=#fff", "solid color=$new"),
        ("#111 color=#222", "solid color=$new"),
        (
            "solid token=\"old\" color=$b",
            "solid token=\"new\" color=$new",
        ),
        (
            "solid opacity=1 token=\"old\"",
            "solid opacity=1 token=\"new\"",
        ),
    ];
    for (old, new) in paints {
        assert_eq!(
            patch(
                &format!("rect id=\"r\" {{ fill #123 fill {old} fill #456 }}"),
                set_fill(1, token("new"))
            ),
            Ok(format!(
                "rect id=\"r\" {{ fill #123 fill {new} fill #456 }}"
            ))
        );
        assert_eq!(
            patch(
                &format!("instance \"c\" id=\"i\" {{ override \"t\" {{ fill {old} }} }}"),
                override_fill(token("new"))
            ),
            Ok(format!(
                "instance \"c\" id=\"i\" {{ override \"t\" {{ fill {new} }} }}"
            ))
        );
    }
}

#[test]
fn a_colour_replaces_the_last_colour_and_no_token() {
    let value = || FillValue::Color(color());
    for (old, new) in [
        ("#111 color=#222", "#111 color=#c0ffee"),
        ("solid", "solid color=#c0ffee"),
        (
            "solid color=#111 visible=true",
            "solid color=#c0ffee visible=true",
        ),
    ] {
        assert_eq!(
            patch(
                &format!("rect id=\"r\" {{ fill {old} }}"),
                set_fill(0, value())
            ),
            Ok(format!("rect id=\"r\" {{ fill {new} }}"))
        );
    }
    for bound in ["$old", "#fff token=\"old\"", "solid color=$old"] {
        assert_eq!(
            patch(
                &format!("rect id=\"r\" {{ fill {bound} }}"),
                set_fill(0, value())
            ),
            Err(EditRefusal::BoundToToken {
                token: "old".to_owned()
            })
        );
    }
}

#[test]
fn every_none_of_a_text_fill_gives_way() {
    assert_patches(
        &[
            (r#"text id="r" fill=none w=1"#, r#"text id="r" fill=$t w=1"#),
            (
                r#"text id="r" fill=none w=1 fill=none"#,
                r#"text id="r" w=1 fill=$t"#,
            ),
            (
                r#"text id="r" fill=none fill=@s"#,
                r#"text id="r" fill=$t fill=@s"#,
            ),
        ],
        &set_fill(0, token("t")),
    );
}

#[test]
fn new_lines_end_as_the_lines_around_them() {
    // The file mixes both endings; the one next to the change counts.
    assert_patches(
        &[
            (
                "// a\r\nframe id=\"r\" fill=#f00 fill=#0f0 {\n  rect\n}\r\n",
                "// a\r\nframe id=\"r\" fill=#f00 {\n  fill $t\n  rect\n}\r\n",
            ),
            (
                "// a\nframe id=\"r\" fill=#f00 fill=#0f0 { \r\n  rect\r\n}\n",
                "// a\nframe id=\"r\" fill=#f00 { \r\n  fill $t\r\n  rect\r\n}\n",
            ),
            (
                "// a\r\nrect id=\"r\" fill=#f00 fill=#0f0\n// b\r\n",
                "// a\r\nrect id=\"r\" fill=#f00 {\n  fill $t\n}\n// b\r\n",
            ),
            (
                "// a\r\nrect id=\"r\" fill=#f00 fill=#0f0",
                "// a\r\nrect id=\"r\" fill=#f00 {\r\n  fill $t\r\n}",
            ),
        ],
        &set_fill(1, token("t")),
    );
    assert_patches(
        &[
            (
                "// a\r\ninstance \"c\" id=\"i\" {\n}\r\n",
                "// a\r\ninstance \"c\" id=\"i\" {\n  override \"t\" fill=$t\n}\r\n",
            ),
            (
                "// a\ninstance \"c\" id=\"i\" { stroke #000 }\r\n",
                "// a\ninstance \"c\" id=\"i\" { stroke #000 \r\n  override \"t\" fill=$t\r\n}\r\n",
            ),
        ],
        &override_fill(token("t")),
    );
}

#[test]
fn a_text_must_keep_the_lines_its_list_speaks_of() {
    let source = "text \"a\\nb\" id=\"r\" list=[ordered, unordered 2]";
    let set_text = |content: &str| EditOp::SetText {
        node: NodeId::new("r"),
        content: content.to_owned(),
    };
    assert!(patch(source, set_text("one\ntwo")).is_ok());
    assert!(matches!(
        patch(source, set_text("one")),
        Err(EditRefusal::InvalidValue(reason)) if reason.contains("2 lines")
    ));
}

#[test]
fn token_values_go_to_the_mode_they_name() {
    let set_token = |name: &str, mode: Option<&str>| EditOp::SetToken {
        collection: "P".to_owned(),
        name: name.to_owned(),
        mode: mode.map(str::to_owned),
        value: VariableValue::Color(color()),
    };
    // The second block has another default, so its bare value is for `light`.
    let two_blocks = "tokens P { color a = #111 }\ntokens P modes=[light] { color b = #222 }";
    assert_eq!(
        patch(two_blocks, set_token("b", None)).as_deref(),
        Ok(
            "tokens P { color a = #111 }\ntokens P modes=[light] { color b = #222 default=#c0ffee }"
        )
    );
    // `scopes=` would be read as an attribute.
    assert!(matches!(
        patch(
            "tokens P { color a = #111 }",
            set_token("a", Some("scopes"))
        ),
        Err(EditRefusal::InvalidValue(_))
    ));
    assert_eq!(
        patch(
            "tokens P { color a = #111/**/color b = #222 }",
            set_token("a", Some("x"))
        )
        .as_deref(),
        Ok("tokens P { color a = #111 x=#c0ffee/**/color b = #222 }")
    );
    // A new mode of `a` would be listed before `dark`.
    assert!(matches!(
        patch("tokens P { color a = #111 color b = #222 dark=#333 }", set_token("a", Some("x"))),
        Err(EditRefusal::InvalidValue(reason)) if reason.contains("mode `x`")
    ));
}

#[test]
fn a_binding_of_the_first_solid_fill_guards_it_wherever_it_stands() {
    let source = r##"design "D" version=1 {
  tokens P {
    color ink = #111111
  }
  artboard "A" id="a" w=20 h=20 {
    rect "R" id="r" w=10 h=10 {
      fill linear(#ff0000 0, #0000ff 1)
      fill #00ff00
      fill #ffffff
      bind fill $P.ink
    }
  }
}
"##;
    for value in [FillValue::Color(color()), token("P.ink")] {
        let refused = patch(source, set_fill(1, value)).expect_err("bound");
        assert!(
            matches!(refused, EditRefusal::BoundToToken { .. }),
            "{refused:?}"
        );
    }
    let text = patch(source, set_fill(2, FillValue::Color(color()))).expect("free");
    assert_eq!(text, source.replace("#ffffff", "#c0ffee"));
}
