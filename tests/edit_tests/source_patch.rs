use std::fs;
use std::path::{Path, PathBuf};

use akort_design::edit::{
    EditOp, EditRefusal, FillValue, OverrideEdit, SourcePatch, TextChange, apply_to_document,
    patch_source,
};
use akort_design::error::DesignError;
use akort_design::ir::{ColorRgba, NodeId, NodeKind, ParseMode, VariableType, VariableValue};
use akort_design::lang::parse_source_with_limits;
use akort_design::limits::DesignLimits;

fn id(s: &str) -> NodeId {
    NodeId::new(s)
}

fn hex(s: &str) -> ColorRgba {
    ColorRgba::from_hex(s).expect("valid hex color")
}

fn tok(s: &str) -> FillValue {
    FillValue::Token(s.to_owned())
}

fn col(s: &str) -> FillValue {
    FillValue::Color(hex(s))
}

fn assert_changes_reconstruct(source: &str, text: &str, changes: &[TextChange]) {
    for ch in changes {
        assert!(ch.range.start <= ch.range.end && ch.range.end <= source.len());
        assert!(source.is_char_boundary(ch.range.start) && source.is_char_boundary(ch.range.end));
    }
    for pair in changes.windows(2) {
        assert!(pair[0].range.end <= pair[1].range.start);
    }

    let mut rebuilt = source.to_owned();
    for ch in changes.iter().rev() {
        rebuilt.replace_range(ch.range.clone(), &ch.inserted);
    }
    assert_eq!(rebuilt, text, "applying changes to source must yield text");

    let (mut src_pos, mut txt_pos) = (0usize, 0usize);
    for ch in changes {
        let gap = &source[src_pos..ch.range.start];
        assert_eq!(&text[txt_pos..txt_pos + gap.len()], gap);
        txt_pos += gap.len() + ch.inserted.len();
        src_pos = ch.range.end;
    }
    assert_eq!(&text[txt_pos..], &source[src_pos..]);
}

fn patch_ok(source: &str, ops: &[EditOp]) -> (String, Vec<TextChange>) {
    let limits = DesignLimits::default();
    match patch_source(source, Some("test.akdesign"), ops, &limits).expect("patch_source ok") {
        SourcePatch::Patched { text, changes } => {
            assert_changes_reconstruct(source, &text, &changes);
            (text, changes)
        }
        SourcePatch::Refused { op, reason } => {
            panic!("expected Patched, got Refused at op {op}: {reason:?}");
        }
    }
}

fn patch_refused(source: &str, ops: &[EditOp]) -> EditRefusal {
    let limits = DesignLimits::default();
    match patch_source(source, Some("test.akdesign"), ops, &limits).expect("patch_source ok") {
        SourcePatch::Patched { text, .. } => panic!("expected Refused, got Patched:\n{text}"),
        SourcePatch::Refused { reason, .. } => reason,
    }
}

#[test]
fn move_and_resize_preserve_comments_crlf_and_siblings() {
    let source = concat!(
        "design \"Başlık\" version=1 {\r\n",
        "  // Üst yorum\r\n",
        "  artboard \"Root\" id=\"root\" w=400 h=300 {\r\n",
        "    rect \"A\" id=\"a\" /* c1 */ x=10 /* c2 */ y=20 size=40 fill=#112233\r\n",
        "    rect \"B\" id=\"b\" fill=#445566 // keep me\r\n",
        "    text \"NotSize\" id=\"t\" size=18\r\n",
        "    rect \"Shadowed\" id=\"sh\" size=40 w=50\r\n",
        "  }\r\n",
        "}\r\n",
    );

    let (text, changes) = patch_ok(
        source,
        &[
            EditOp::MoveNode {
                node: id("a"),
                x: 35.5,
                y: -4.0,
            },
            EditOp::ResizeNode {
                node: id("a"),
                width: 80.0,
                height: 60.0,
            },
            EditOp::MoveNode {
                node: id("b"),
                x: 5.0,
                y: 6.0,
            },
            EditOp::ResizeNode {
                node: id("t"),
                width: 120.0,
                height: 24.0,
            },
            EditOp::ResizeNode {
                node: id("sh"),
                width: 70.0,
                height: 30.0,
            },
        ],
    );
    assert!(!changes.is_empty());
    assert!(text.contains("/* c1 */ x=35.5 /* c2 */ y=-4 w=80 h=60 fill=#112233\r\n"));
    assert!(text.contains("rect \"B\" id=\"b\" fill=#445566 x=5 y=6 // keep me\r\n"));
    assert!(text.contains("text \"NotSize\" id=\"t\" size=18 w=120 h=24\r\n"));
    assert!(text.contains("rect \"Shadowed\" id=\"sh\" size=30 w=70\r\n"));

    let (eq_text, _) = patch_ok(
        source,
        &[EditOp::ResizeNode {
            node: id("a"),
            width: 90.0,
            height: 90.0,
        }],
    );
    assert!(eq_text.contains("size=90 fill=#112233"));
}

#[test]
fn fill_opacity_and_text_edits_respect_order_tokens_and_names() {
    let source = concat!(
        "design \"Edits\" version=1 {\n",
        "  tokens Palette {\n",
        "    color primary = #3366ff\n",
        "    color accent = #ff6600\n",
        "  }\n",
        "  rect \"HeaderAndBody\" id=\"hb\" fill=#111111 {\n",
        "    fill #222222 opacity=0.5\n",
        "    fill solid color=#333333\n",
        "    fill $primary\n",
        "  }\n",
        "  rect \"Empty\" id=\"empty\"\n",
        "  rect \"HdrTok\" id=\"ht\" fill=$primary\n",
        "  text \"KeepMe\" id=\"label\" fill=none\n",
        "}\n",
    );

    let (text, _) = patch_ok(
        source,
        &[
            EditOp::SetFill {
                node: id("hb"),
                index: 0,
                value: col("#abcdef"),
            },
            EditOp::SetFill {
                node: id("hb"),
                index: 1,
                value: col("#fedcba"),
            },
            EditOp::SetFill {
                node: id("hb"),
                index: 2,
                value: tok("accent"),
            },
            EditOp::SetFill {
                node: id("hb"),
                index: 3,
                value: tok("accent"),
            },
            EditOp::SetFill {
                node: id("empty"),
                index: 0,
                value: col("#00ff00"),
            },
            EditOp::SetFill {
                node: id("ht"),
                index: 0,
                value: tok("accent"),
            },
            EditOp::SetOpacity {
                node: id("empty"),
                opacity: 0.4,
            },
            EditOp::SetText {
                node: id("label"),
                content: "Merhaba \"世界\"\n🚀".to_owned(),
            },
            EditOp::SetFill {
                node: id("label"),
                index: 0,
                value: col("#ff00ff"),
            },
        ],
    );

    let parsed = parse_source_with_limits(&text, None, ParseMode::Strict, &DesignLimits::default())
        .expect("patched source parses");
    let label = &parsed.document.nodes[&id("label")];
    assert_eq!(label.name, "KeepMe");
    assert_eq!(
        label.text.as_ref().map(|t| t.content.as_str()),
        Some("Merhaba \"世界\"\n🚀")
    );
    assert_eq!(label.text.as_ref().map(|t| t.no_fill), Some(false));
    assert!(text.contains(
        "text \"KeepMe\" id=\"label\" fill=#ff00ff content=\"Merhaba \\\"世界\\\"\\n🚀\""
    ));
    assert!(text.contains("rect \"Empty\" id=\"empty\" fill=#00ff00 opacity=0.4\n"));
    assert!(text.contains("rect \"HdrTok\" id=\"ht\" fill=$accent\n"));
    assert!(text.contains("fill #fedcba opacity=0.5\n"));
    assert!(text.contains("fill solid color=$accent\n"));
    assert!(text.contains("    fill $accent\n"));

    let hdr_src = "design \"H\" version=1 {\n  tokens P { color c = #112233 }\n  rect \"R\" id=\"r\" fill=#000000\n}\n";
    let (hdr_tok_text, _) = patch_ok(
        hdr_src,
        &[EditOp::SetFill {
            node: id("r"),
            index: 0,
            value: tok("c"),
        }],
    );
    assert!(hdr_tok_text.contains("rect \"R\" id=\"r\" fill=$c\n"));
    let parsed_hdr = parse_source_with_limits(
        &hdr_tok_text,
        None,
        ParseMode::Strict,
        &DesignLimits::default(),
    )
    .expect("header token fill parses");
    assert_eq!(
        parsed_hdr.document.nodes[&id("r")]
            .variable_bindings
            .fields
            .get("fill")
            .map(String::as_str),
        Some("c")
    );
}

#[test]
fn overrides_edit_existing_append_and_create_body() {
    let source = concat!(
        "design \"Ov\" version=1 {\r\n",
        "  tokens Theme {\r\n",
        "    color c1 = #111111\r\n",
        "    color c2 = #222222\r\n",
        "  }\r\n",
        "  component \"Btn\" id=\"btn\" {\r\n",
        "    text \"Go\" id=\"btn.label\"\r\n",
        "  }\r\n",
        "  component \"Alt\" id=\"alt\"\r\n",
        "  instance \"btn\" id=\"inst\" {\r\n",
        "    // keep comment\r\n",
        "    override btn.label text=\"Old\"\r\n",
        "    override btn.bg fill=$c1\r\n",
        "    override btn.block {\r\n",
        "      fill #112233\r\n",
        "    }\r\n",
        "    override btn.none fill=none\r\n",
        "    override btn.icon visible=true\r\n",
        "    override btn.box opacity=0.2\r\n",
        "    override btn.swap component=\"btn\"\r\n",
        "  }\r\n",
        "  instance \"btn\" id=\"bare\"\r\n",
        "}\r\n",
    );

    let ov = |inst: &str, path: &str, value: OverrideEdit| EditOp::SetOverride {
        instance: id(inst),
        target_path: path.to_owned(),
        value,
    };
    let (text, _) = patch_ok(
        source,
        &[
            ov("inst", "btn.label", OverrideEdit::Text("New".to_owned())),
            ov("inst", "btn.bg", OverrideEdit::Fill(tok("c2"))),
            ov("inst", "btn.block", OverrideEdit::Fill(col("#445566"))),
            ov("inst", "btn.none", OverrideEdit::Fill(col("#778899"))),
            ov("inst", "btn.icon", OverrideEdit::Visible(false)),
            ov("inst", "btn.box", OverrideEdit::Opacity(0.9)),
            ov("inst", "btn.swap", OverrideEdit::Component(id("alt"))),
            ov("inst", "btn.extra", OverrideEdit::Text("Added".to_owned())),
            ov("bare", "btn.label", OverrideEdit::Text("Body".to_owned())),
        ],
    );

    assert!(text.contains("// keep comment\r\n"));
    assert!(text.contains("override btn.label text=\"New\"\r\n"));
    assert!(text.contains("override btn.bg fill=$c2\r\n"));
    assert!(text.contains("override btn.block {\r\n      fill #445566\r\n    }\r\n"));
    assert!(text.contains("override btn.none fill=#778899\r\n"));
    assert!(text.contains("override btn.icon visible=false\r\n"));
    assert!(text.contains("override btn.box opacity=0.9\r\n"));
    assert!(text.contains("override btn.swap component=\"alt\"\r\n"));
    assert!(text.contains("    override \"btn.extra\" text=\"Added\"\r\n  }\r\n"));
    assert!(text.contains(
        "instance \"btn\" id=\"bare\" {\r\n    override \"btn.label\" text=\"Body\"\r\n  }\r\n"
    ));
}

#[test]
fn tokens_edit_default_modes_overrides_and_refuse_ambiguity() {
    let source = concat!(
        "design \"Tokens\" version=1 {\n",
        "  tokens Theme modes=[light, dark] default=light {\n",
        "    color surface = #fafafa dark=#111111 // keep\n",
        "    float gap = 8\n",
        "    string label = \"Hi\"\n",
        "    bool flag = true\n",
        "  }\n",
        "  tokens Standalone modes=[light, dark] default=light {\n",
        "    color ink = #111111 // end\n",
        "  }\n",
        "  theme-override Theme mode=contrast {\n",
        "    color surface = #000000\n",
        "  }\n",
        "}\n",
    );
    let set_tok = |c: &str, n: &str, mode: Option<&str>, value: VariableValue| EditOp::SetToken {
        collection: c.to_owned(),
        name: n.to_owned(),
        mode: mode.map(ToOwned::to_owned),
        value,
    };

    let (text, _) = patch_ok(
        source,
        &[
            set_tok(
                "Theme",
                "surface",
                None,
                VariableValue::Color(hex("#ffffff")),
            ),
            set_tok(
                "Theme",
                "surface",
                Some("dark"),
                VariableValue::Color(hex("#222222")),
            ),
            set_tok(
                "Theme",
                "surface",
                Some("contrast"),
                VariableValue::Color(hex("#010101")),
            ),
            set_tok(
                "Standalone",
                "ink",
                Some("high-contrast"),
                VariableValue::Color(hex("#fefefe")),
            ),
            set_tok("Theme", "gap", None, VariableValue::Float(12.0)),
            set_tok(
                "Theme",
                "label",
                None,
                VariableValue::String("Bye".to_owned()),
            ),
            set_tok("Theme", "flag", None, VariableValue::Boolean(false)),
        ],
    );
    assert!(text.contains("color surface = #ffffff dark=#222222 // keep\n"));
    assert!(text.contains("color ink = #111111 high-contrast=#fefefe // end\n"));
    assert!(text.contains("color surface = #010101\n"));
    assert!(text.contains("float gap = 12\n"));
    assert!(text.contains("string label = \"Bye\"\n"));
    assert!(text.contains("bool flag = false\n"));

    let r = patch_refused(
        source,
        &[set_tok(
            "Theme",
            "surface",
            Some("high-contrast"),
            VariableValue::Color(hex("#fefefe")),
        )],
    );
    assert!(matches!(r, EditRefusal::InvalidValue(_)));

    let ambiguous = concat!(
        "design \"Dup\" version=1 {\n",
        "  tokens Theme modes=[light, dark] default=light {\n",
        "    color surface = #fafafa dark=#111111\n",
        "  }\n",
        "  theme-override Theme mode=dark {\n",
        "    color surface = #000000\n",
        "  }\n",
        "}\n",
    );
    let r = patch_refused(
        ambiguous,
        &[set_tok(
            "Theme",
            "surface",
            Some("dark"),
            VariableValue::Color(hex("#333333")),
        )],
    );
    assert!(matches!(r, EditRefusal::SeveralDeclarations { .. }));

    let override_only = "design \"OvOnly\" version=1 {\n  theme-override Theme mode=contrast {\n    color surface = #000000\n  }\n}\n";
    let r = patch_refused(
        override_only,
        &[set_tok(
            "Theme",
            "surface",
            Some("extra"),
            VariableValue::Color(hex("#111111")),
        )],
    );
    assert!(matches!(r, EditRefusal::InvalidValue(_)));
}

#[test]
fn every_refusal_variant_and_bind_directive_is_enforced() {
    let source = r##"
design "Refuse" version=1 {
  tokens T {
    color c = #111111
    float w = 10
    float a = 0.5
  }
  rect "Matrix" id="mat" matrix=[1, 0, 10, 0, 1, 20]
  rect "Xform" id="xf" transform=[1, 0, 10, 0, 1, 20]
  rect "FillSz" id="fs" w=fill h=20
  rect "HugSz" id="hs" w=20 h=hug
  rect "TokW" id="tw" w=$w h=20
  rect "TokOp" id="to" opacity=$a
  rect "BindOp" id="bo" opacity=0.5 { bind opacity = $a }
  rect "Grad" id="gr" { fill linear(#000000 0, #ffffff 1) }
  rect "TokFill" id="tf" fill=$c
  rect "BindBefore" id="bb" { bind fill = $c fill #123456 }
  rect "BindAfter" id="ba" fill=#123456 { bind fill = $c }
  rect "BindBg" id="bg" fill=#123456 { bind background = $c }
  rect "BindIdx1" id="bi" fill=#111111 { fill #222222 bind "fills[1]" = $c }
  rect "PlainTokenKw" id="ptk" { fill solid token="c" }
  rect "DualColor" id="dc" { fill #111111 color=#222222 }
  text "Spanned" id="sp" content="hello" { span start=0 end=2 weight=700 }
  text "BoundText" id="bt" { bind text.content = $c }
  component "C" id="comp"
  instance "comp" id="inst" {
    override c.f fill=$c
    override c.g { fill linear(#000000 0, #ffffff 1) }
  }
}
"##;

    type RefusalCase<'a> = (EditOp, fn(&EditRefusal) -> bool, &'a str);
    let cases: Vec<RefusalCase<'_>> = vec![
        (
            EditOp::MoveNode {
                node: id("nope"),
                x: 0.0,
                y: 0.0,
            },
            |r| matches!(r, EditRefusal::NodeNotFound),
            "missing node",
        ),
        (
            EditOp::SetToken {
                collection: "Missing".to_owned(),
                name: "x".to_owned(),
                mode: None,
                value: VariableValue::Float(1.0),
            },
            |r| matches!(r, EditRefusal::TokenNotFound),
            "missing token",
        ),
        (
            EditOp::MoveNode {
                node: id("mat"),
                x: 1.0,
                y: 2.0,
            },
            |r| matches!(r, EditRefusal::PlacedByMatrix),
            "matrix",
        ),
        (
            EditOp::MoveNode {
                node: id("xf"),
                x: 1.0,
                y: 2.0,
            },
            |r| matches!(r, EditRefusal::PlacedByMatrix),
            "transform",
        ),
        (
            EditOp::ResizeNode {
                node: id("fs"),
                width: 10.0,
                height: 10.0,
            },
            |r| matches!(r, EditRefusal::SizedByLayout),
            "fill size",
        ),
        (
            EditOp::ResizeNode {
                node: id("hs"),
                width: 10.0,
                height: 10.0,
            },
            |r| matches!(r, EditRefusal::SizedByLayout),
            "hug size",
        ),
        (
            EditOp::ResizeNode {
                node: id("tw"),
                width: 10.0,
                height: 10.0,
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "w"),
            "token width",
        ),
        (
            EditOp::SetOpacity {
                node: id("to"),
                opacity: 0.2,
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "a"),
            "token opacity",
        ),
        (
            EditOp::SetOpacity {
                node: id("bo"),
                opacity: 0.2,
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "a"),
            "bound opacity",
        ),
        (
            EditOp::SetFill {
                node: id("gr"),
                index: 0,
                value: col("#ff0000"),
            },
            |r| matches!(r, EditRefusal::NoSolidFill),
            "gradient fill",
        ),
        (
            EditOp::SetFill {
                node: id("fs"),
                index: 1,
                value: col("#ff0000"),
            },
            |r| matches!(r, EditRefusal::NoSolidFill),
            "index 1 on empty",
        ),
        (
            EditOp::SetFill {
                node: id("tf"),
                index: 0,
                value: col("#ff0000"),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "token fill color",
        ),
        (
            EditOp::SetFill {
                node: id("bb"),
                index: 0,
                value: tok("c"),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "bind before fill",
        ),
        (
            EditOp::SetFill {
                node: id("ba"),
                index: 0,
                value: tok("c"),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "bind after fill",
        ),
        (
            EditOp::SetFill {
                node: id("bg"),
                index: 0,
                value: col("#ff0000"),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "bind background",
        ),
        (
            EditOp::SetFill {
                node: id("bi"),
                index: 1,
                value: col("#ff0000"),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "bind fills[1]",
        ),
        (
            EditOp::SetText {
                node: id("sp"),
                content: "nope".to_owned(),
            },
            |r| matches!(r, EditRefusal::TextHasSpans),
            "text has spans",
        ),
        (
            EditOp::SetText {
                node: id("bt"),
                content: "nope".to_owned(),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "bound text",
        ),
        (
            EditOp::SetText {
                node: id("mat"),
                content: "nope".to_owned(),
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "text on non-text",
        ),
        (
            EditOp::SetOverride {
                instance: id("inst"),
                target_path: "c.f".to_owned(),
                value: OverrideEdit::Fill(col("#ff0000")),
            },
            |r| matches!(r, EditRefusal::BoundToToken { token } if token == "c"),
            "token ov fill",
        ),
        (
            EditOp::SetOverride {
                instance: id("inst"),
                target_path: "c.g".to_owned(),
                value: OverrideEdit::Fill(col("#ff0000")),
            },
            |r| matches!(r, EditRefusal::NoSolidFill),
            "grad ov fill",
        ),
        (
            EditOp::SetOverride {
                instance: id("mat"),
                target_path: "c.g".to_owned(),
                value: OverrideEdit::Visible(false),
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "ov on non-inst",
        ),
        (
            EditOp::MoveNode {
                node: id("fs"),
                x: f32::NAN,
                y: 0.0,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "nan move",
        ),
        (
            EditOp::ResizeNode {
                node: id("mat"),
                width: f32::INFINITY,
                height: 10.0,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "inf resize",
        ),
        (
            EditOp::ResizeNode {
                node: id("mat"),
                width: -5.0,
                height: 10.0,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "neg resize",
        ),
        (
            EditOp::SetOpacity {
                node: id("mat"),
                opacity: 1.5,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "opacity > 1",
        ),
        (
            EditOp::SetOpacity {
                node: id("mat"),
                opacity: -0.1,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "opacity < 0",
        ),
        (
            EditOp::SetOpacity {
                node: id("mat"),
                opacity: f32::NAN,
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "opacity nan",
        ),
        (
            EditOp::SetFill {
                node: id("mat"),
                index: 0,
                value: tok("bad tok"),
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "invalid tok",
        ),
        (
            EditOp::SetToken {
                collection: "T".to_owned(),
                name: "c".to_owned(),
                mode: None,
                value: VariableValue::Float(1.0),
            },
            |r| matches!(r, EditRefusal::InvalidValue(_)),
            "wrong token type",
        ),
    ];
    for (op, pred, label) in cases {
        let reason = patch_refused(source, &[op]);
        assert!(
            pred(&reason),
            "case `{label}` got unexpected refusal: {reason:?}"
        );
    }

    let (ok_text, _) = patch_ok(
        source,
        &[EditOp::SetFill {
            node: id("bi"),
            index: 0,
            value: col("#abcdef"),
        }],
    );
    assert!(ok_text.contains("rect \"BindIdx1\" id=\"bi\" fill=#abcdef"));
}

#[test]
fn multiple_ops_on_same_node_compose_cleanly() {
    let source = "design \"Multi\" version=1 {\n  rect \"Box\" id=\"box\" x=1 y=2 size=10\n}\n";
    let (text, changes) = patch_ok(
        source,
        &[
            EditOp::MoveNode {
                node: id("box"),
                x: 100.0,
                y: 200.0,
            },
            EditOp::ResizeNode {
                node: id("box"),
                width: 50.0,
                height: 25.0,
            },
            EditOp::ResizeNode {
                node: id("box"),
                width: 75.0,
                height: 25.0,
            },
            EditOp::SetOpacity {
                node: id("box"),
                opacity: 0.3,
            },
            EditOp::SetOpacity {
                node: id("box"),
                opacity: 0.8,
            },
            EditOp::SetFill {
                node: id("box"),
                index: 0,
                value: col("#112233"),
            },
            EditOp::MoveNode {
                node: id("box"),
                x: 12.0,
                y: 34.0,
            },
        ],
    );
    assert_eq!(
        text,
        "design \"Multi\" version=1 {\n  rect \"Box\" id=\"box\" x=12 y=34 w=75 h=25 opacity=0.8 fill=#112233\n}\n"
    );
    assert!(!changes.is_empty());

    let too_many: Vec<EditOp> = (0..1025)
        .map(|i| EditOp::SetOpacity {
            node: id("box"),
            opacity: (i % 2) as f32 * 0.5,
        })
        .collect();
    let err = patch_source(source, None, &too_many, &DesignLimits::default()).unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_EDIT_OPS",
            ..
        }
    ));
}

fn collect_akdesign_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_akdesign_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("akdesign") {
            out.push(path);
        }
    }
}

#[test]
fn patches_every_test_akdesign_fixture_with_each_applicable_op() {
    let mut files = Vec::new();
    collect_akdesign_files(Path::new("tests"), &mut files);
    files.sort();
    assert!(!files.is_empty(), "expected .akdesign fixtures in tests/");

    let limits = DesignLimits::default();
    let mut counts = [0usize; 7];
    for path in files {
        let source = fs::read_to_string(&path).expect("read fixture");
        let rel = path.to_string_lossy().into_owned();
        let Ok(module) =
            parse_source_with_limits(&source, Some(&rel), ParseMode::LosslessImport, &limits)
        else {
            continue;
        };
        let mut ops: Vec<(usize, EditOp)> = Vec::new();
        for (nid, node) in &module.document.nodes {
            ops.push((
                0,
                EditOp::MoveNode {
                    node: nid.clone(),
                    x: 13.0,
                    y: 27.0,
                },
            ));
            ops.push((
                1,
                EditOp::ResizeNode {
                    node: nid.clone(),
                    width: 111.0,
                    height: 55.0,
                },
            ));
            ops.push((
                2,
                EditOp::SetFill {
                    node: nid.clone(),
                    index: 0,
                    value: col("#123456"),
                },
            ));
            ops.push((
                3,
                EditOp::SetOpacity {
                    node: nid.clone(),
                    opacity: 0.65,
                },
            ));
            if node.text.is_some() {
                ops.push((
                    4,
                    EditOp::SetText {
                        node: nid.clone(),
                        content: "Patched".to_owned(),
                    },
                ));
            }
            if node.kind == NodeKind::Instance {
                ops.push((
                    5,
                    EditOp::SetOverride {
                        instance: nid.clone(),
                        target_path: "probe.target".to_owned(),
                        value: OverrideEdit::Visible(false),
                    },
                ));
            }
        }
        for (cname, c) in &module.document.collections {
            if let Some((vname, var)) = c.variables.iter().next() {
                let value = match var.var_type {
                    VariableType::Color => VariableValue::Color(hex("#654321")),
                    VariableType::Float => VariableValue::Float(42.0),
                    VariableType::String => VariableValue::String("updated".to_owned()),
                    VariableType::Boolean => VariableValue::Boolean(false),
                };
                ops.push((
                    6,
                    EditOp::SetToken {
                        collection: cname.clone(),
                        name: vname.clone(),
                        mode: None,
                        value,
                    },
                ));
            }
        }
        let mut seen = [false; 7];
        for (k, op) in ops {
            if seen[k] {
                continue;
            }
            let mut probe = module.document.clone();
            let doc_res = apply_to_document(&mut probe, &op);
            let res = patch_source(&source, Some(&rel), &[op], &limits).expect("patch_source ok");
            match (doc_res, res) {
                (Ok(()), SourcePatch::Patched { text, changes }) => {
                    assert_changes_reconstruct(&source, &text, &changes);
                    seen[k] = true;
                    counts[k] += 1;
                }
                (Err(exp), SourcePatch::Refused { reason, .. }) => assert_eq!(exp, reason),
                (Ok(()), SourcePatch::Refused { .. }) => {}
                (Err(e), SourcePatch::Patched { .. }) => panic!("mismatch ({e:?}) on {rel}"),
            }
        }
    }
    for k in [0, 1, 2, 3, 4, 6] {
        assert!(counts[k] > 0, "expected op kind {k} applied on fixtures");
    }
}

#[test]
fn an_opacity_set_on_an_instance_is_a_statement_even_if_it_is_the_default() {
    let source = "design \"D\" version=1 {\n  component \"C\" id=\"c\" w=9 h=9 opacity=0.5\n  artboard \"S\" id=\"s\" w=90 h=90 {\n    instance \"c\" id=\"i\"\n  }\n}\n";
    for opacity in [1.0, 0.5, 0.25] {
        let op = EditOp::SetOpacity {
            node: id("i"),
            opacity,
        };
        let (text, _) = patch_ok(source, &[op]);
        let limits = DesignLimits::default();
        let module = parse_source_with_limits(&text, None, ParseMode::Strict, &limits);
        let doc = module.expect("parse").document;
        let own = &doc.nodes[&id("i")];
        assert!(own.states_opacity(), "{text}");
        assert_eq!(own.opacity, opacity);
    }
}
