use std::collections::BTreeMap;

use akort_design::error::{DesignError, ErrorCode};
use akort_design::ir::{
    BlendMode, ComponentPropDef, ComponentPropType, Effect, EffectKind, InstanceOverride,
    ModuleKind, NodeId, OverrideValue, Paint, PaintKind, ParseMode, PropertyValue, SourceId,
    UnknownEffectRaw, UnknownPaintRaw, is_valid_source_id,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser, TokenKind, lex};
use akort_design::traits::{DesignFormatter, DesignParser};

#[test]
fn strict_mode_rejects_missing_invalid_and_duplicate_ids_with_exact_locations() {
    let parser = AkDesignParser::new();

    let missing_id = "design \"App\" version=1 {\n  artboard \"Home\" w=100 h=100\n}\n";
    let err = parser
        .parse_with_file(missing_id, Some("missing.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("missing.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 3);
            assert!(diag.message.contains("missing required `id`"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let bad_id = "design \"App\" version=1 {\n  rect \"Box\" id=\"Bad_ID\" w=10 h=10\n}\n";
    let err = parser
        .parse_with_file(bad_id, Some("bad.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("bad.akdesign"));
            assert_eq!(diag.line, 2);
            assert_eq!(diag.col, 17);
            assert!(diag.message.contains("invalid SourceId"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }

    let dup_id = "design \"App\" version=1 {\n  rect \"A\" id=\"dup\" w=10 h=10\n  rect \"B\" id=\"dup\" w=10 h=10\n}\n";
    let err = parser
        .parse_with_file(dup_id, Some("dup.akdesign"), ParseMode::Strict)
        .unwrap_err();
    match err {
        DesignError::Parse(diag) => {
            assert_eq!(diag.file.as_deref(), Some("dup.akdesign"));
            assert_eq!(diag.line, 3);
            assert_eq!(diag.col, 15);
            assert!(diag.message.contains("duplicate node id `dup`"));
        }
        other => panic!("expected Parse error, got {other:?}"),
    }
}

#[test]
fn draft_assign_ids_backfills_deterministically_and_disambiguates_collisions() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Draft" version=1 {
  artboard "Foo" w=800 h=600 {
    frame "Foo" w=100 h=100 {
      rect "Foo" w=50 h=50
    }
    text "123 Numeric"
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::DraftAssignIds)
        .expect("draft mode must assign missing IDs");

    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo")));
    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo-2")));
    assert!(parsed.document.nodes.contains_key(&NodeId::new("foo-3")));
    assert!(
        parsed
            .document
            .nodes
            .contains_key(&NodeId::new("text-123-numeric"))
    );

    for (id, node) in &parsed.document.nodes {
        assert!(is_valid_source_id(id.as_str()));
        assert_eq!(node.id, *id);
        assert_eq!(
            node.source_id.as_ref().map(SourceId::as_str),
            Some(id.as_str())
        );
        assert!(parsed.spans.contains_key(id));
    }

    let root = &parsed.document.nodes[&NodeId::new("foo")];
    assert_eq!(
        root.children,
        vec![NodeId::new("foo-2"), NodeId::new("text-123-numeric")]
    );
    let mid = &parsed.document.nodes[&NodeId::new("foo-2")];
    assert_eq!(mid.parent, Some(NodeId::new("foo")));
    assert_eq!(mid.children, vec![NodeId::new("foo-3")]);
    assert_eq!(
        parsed.document.pages[0].root_children,
        vec![NodeId::new("foo")]
    );

    let formatted = formatter.format_module(&parsed).unwrap();
    let strict_reparse = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted draft must pass strict mode");
    assert_eq!(strict_reparse.document, parsed.document);

    let dup_explicit =
        "design \"D\" version=1 {\n  rect \"A\" id=\"same\"\n  rect \"B\" id=\"same\"\n}\n";
    let err = parser
        .parse(dup_explicit, ParseMode::DraftAssignIds)
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ParseError);
}

#[test]
fn lossless_import_preserves_raw_ids_and_display_names() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Imported Fig" version=1 {
  artboard "Header / Primary (v2)" id="12:34" w=1200 h=80 {
    text "Hello — World" id="12:35" name="Title / Main" font="Inter" size=20
    rect "Valid Kebab" id="valid.kebab-1" w=10 h=10
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::LosslessImport)
        .expect("lossless import must accept non-kebab IDs");

    let ab = &parsed.document.nodes[&NodeId::new("12:34")];
    assert_eq!(ab.name, "Header / Primary (v2)");
    assert!(ab.source_id.is_none());

    let txt = &parsed.document.nodes[&NodeId::new("12:35")];
    assert_eq!(txt.name, "Title / Main");
    assert_eq!(txt.text.as_ref().unwrap().content, "Hello — World");
    assert!(txt.source_id.is_none());

    let valid = &parsed.document.nodes[&NodeId::new("valid.kebab-1")];
    assert_eq!(
        valid.source_id.as_ref().map(SourceId::as_str),
        Some("valid.kebab-1")
    );

    let formatted = formatter.format(&parsed.document);
    let reparsed = parser
        .parse(&formatted, ParseMode::LosslessImport)
        .expect("formatted lossless doc must re-parse in LosslessImport");
    assert_eq!(reparsed.document, parsed.document);

    let dup = "design \"X\" version=1 {\n  rect \"A\" id=\"1:2\"\n  rect \"B\" id=\"1:2\"\n}\n";
    assert_eq!(
        parser
            .parse(dup, ParseMode::LosslessImport)
            .unwrap_err()
            .code(),
        ErrorCode::ParseError
    );
}

#[test]
fn split_module_files_parse_without_design_wrapper() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let token_src = "tokens \"Core\" modes=[dark] {\n  color primary = #3b82f6\n}\n";
    let tok_mod = parser.parse(token_src, ParseMode::Strict).unwrap();
    assert_eq!(tok_mod.kind, ModuleKind::Token);
    let tok_fmt = formatter.format_module(&tok_mod).unwrap();
    assert!(!tok_fmt.starts_with("design "));
    assert_eq!(
        parser.parse(&tok_fmt, ParseMode::Strict).unwrap().document,
        tok_mod.document
    );

    let theme_src = "theme-override \"Core\" mode=contrast {\n  color primary = #ffffff\n}\n";
    let theme_mod = parser.parse(theme_src, ParseMode::Strict).unwrap();
    assert_eq!(theme_mod.kind, ModuleKind::Theme);

    let comp_src = "component \"Chip\" id=\"chip\" w=80 h=24\n";
    let comp_mod = parser.parse(comp_src, ParseMode::Strict).unwrap();
    assert_eq!(comp_mod.kind, ModuleKind::Component);

    let screen_src = "artboard \"Login\" id=\"login\" w=1440 h=900\n";
    let screen_mod = parser.parse(screen_src, ParseMode::Strict).unwrap();
    assert_eq!(screen_mod.kind, ModuleKind::Screen);
}

#[test]
fn lexer_handles_comments_escapes_and_refs() {
    let src =
        "// line comment\n/* block\ncomment */ \"hi\\n\\u{2603}\" $a.b @c.d #abc #11223344 -42.5";
    let tokens = lex(src, None).expect("lex must succeed");
    assert_eq!(
        tokens[0].kind,
        TokenKind::StringLit("hi\n\u{2603}".to_owned())
    );
    assert_eq!(tokens[0].line, 3);
    assert_eq!(tokens[1].kind, TokenKind::TokenRef("a.b".to_owned()));
    assert_eq!(tokens[2].kind, TokenKind::StyleRef("c.d".to_owned()));
    assert_eq!(tokens[3].kind, TokenKind::HexColor("#abc".to_owned()));
    assert_eq!(tokens[4].kind, TokenKind::HexColor("#11223344".to_owned()));
    assert_eq!(tokens[5].kind, TokenKind::Number(-42.5));
    assert_eq!(tokens[6].kind, TokenKind::Eof);
}

#[test]
fn malformed_and_fuzz_corpus_never_panics() {
    let parser = AkDesignParser::new();
    let corpus = [
        "",
        "   \n\t\r\n",
        "{",
        "}",
        "[[[[[",
        "design",
        "design \"\" version=-1 {}",
        "design \"x\" version=1 { tokens \"T\" modes=[a b] {} }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" w= }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" fill=$ }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" fill=@ }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" radius=[1, 2] }",
        "design \"x\" version=1 { text \"hi\" id=\"a\" { span start=10 end=2 } }",
        "design \"x\" version=1 { text \"é\" id=\"a\" { span start=0 end=1 } }",
        "design \"x\" version=1 { code-connect \"a\" }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" { fill linear( } }",
        "design \"x\" version=1 { frame \"f\" id=\"a\" { override \"x\" } }",
        "\"\\u{}\" ",
        "\"\\u{110000}\"",
        "\"\\q\"",
        "#12",
        "#12345",
        "#1234567",
        "$.bad",
        "@bad.",
        "???",
        "\0\0\0",
        "design \"A\" version=1 { frame \"x\" id=\"a\" { prop \"p\" default=[[[[[[[[[[ } }",
    ];

    for input in corpus {
        for mode in [
            ParseMode::Strict,
            ParseMode::DraftAssignIds,
            ParseMode::LosslessImport,
        ] {
            if let Err(err) = parser.parse(input, mode) {
                assert!(matches!(
                    err,
                    DesignError::Parse(_) | DesignError::LimitExceeded { .. }
                ));
            }
        }
    }
}

#[test]
fn string_escapes_json_control_chars_and_large_integers_roundtrip() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let tokens = lex(r#""\b\f\/\x1b\x7f\u001b\uD83D\uDE00\u{7f}""#, None)
        .expect("extended escapes must lex");
    assert_eq!(
        tokens[0].kind,
        TokenKind::StringLit("\u{0008}\u{000c}/\x1b\x7f\x1b😀\x7f".to_owned())
    );
    assert!(lex(r#""\uD83D""#, None).is_err());
    assert!(lex(r#""\uDE00""#, None).is_err());

    let base_src = r#"
design "EscapesAndInts" version=1 {
  component "Widget" id="widget" w=100 h=40 {
    text "seed" id="widget.label"
  }
  instance "Widget" id="inst" component="widget"
}
"#;
    let mut doc = parser
        .parse(base_src, ParseMode::Strict)
        .expect("base doc must parse")
        .document;

    let ctrl = "\u{0008}\u{000c}\x1b\x7f\0\t\n\"\\".to_owned();
    let big_pos: i64 = 9_007_199_254_740_993;
    let big_neg: i64 = -9_007_199_254_740_993;
    let big_u64: u64 = u64::MAX;

    let label = doc.nodes.get_mut(&NodeId::new("widget.label")).unwrap();
    label.text.as_mut().unwrap().content = ctrl.clone();

    let widget = doc.nodes.get_mut(&NodeId::new("widget")).unwrap();
    widget.fills.push(Paint {
        kind: PaintKind::Pattern {
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "ctrl".to_owned(),
                PropertyValue::String(ctrl.clone()),
            )]))),
        },
        ..Paint::default()
    });
    widget.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "noise".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "esc".to_owned(),
                PropertyValue::String("\x1b\x7f".to_owned()),
            )]))),
        },
        color_token: None,
    });
    widget.component_props.insert(
        "meta".to_owned(),
        ComponentPropDef {
            name: "meta".to_owned(),
            prop_type: ComponentPropType::Text,
            default_value: PropertyValue::Object(BTreeMap::from([
                (
                    "key\x1b".to_owned(),
                    PropertyValue::String("\u{0008}\u{000c}\x1b\x7f".to_owned()),
                ),
                ("big_pos".to_owned(), PropertyValue::Uint(big_pos as u64)),
                ("big_neg".to_owned(), PropertyValue::Int(big_neg)),
                ("big_u64".to_owned(), PropertyValue::Uint(big_u64)),
            ])),
            variant_options: Vec::new(),
        },
    );

    let inst = doc.nodes.get_mut(&NodeId::new("inst")).unwrap();
    inst.instance_overrides.push(InstanceOverride {
        target_path: "meta".to_owned(),
        value: OverrideValue::Property(PropertyValue::Uint(big_pos as u64)),
    });

    let formatted = formatter.format(&doc);
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted control-char & 64-bit int doc must re-parse");
    assert_eq!(reparsed.document, doc);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    let meta = &reparsed.document.nodes[&NodeId::new("widget")].component_props["meta"];
    assert_eq!(
        meta.default_value
            .get("big_pos")
            .and_then(PropertyValue::as_i64),
        Some(big_pos)
    );
    assert_eq!(
        meta.default_value
            .get("big_neg")
            .and_then(PropertyValue::as_i64),
        Some(big_neg)
    );
    assert_eq!(
        meta.default_value
            .get("big_u64")
            .and_then(PropertyValue::as_u64),
        Some(big_u64)
    );
    match &reparsed.document.nodes[&NodeId::new("inst")].instance_overrides[0].value {
        OverrideValue::Property(val) => assert_eq!(val.as_i64(), Some(big_pos)),
        other => panic!("expected Property override, got {other:?}"),
    }
}

#[test]
fn lossless_import_preserves_explicit_missing_prefix_ids() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let explicit_first = r#"
design "Case 1" version=1 {
  rect "Raw" id="__missing_0" w=10 h=10
  rect "NoId" w=20 h=20
}
"#;
    let p1 = parser
        .parse(explicit_first, ParseMode::LosslessImport)
        .expect("explicit __missing_0 before missing-ID node must parse");
    assert_eq!(p1.document.nodes.len(), 2);
    assert_eq!(p1.document.nodes[&NodeId::new("__missing_0")].name, "Raw");
    assert!(
        p1.document.nodes[&NodeId::new("__missing_0")]
            .source_id
            .is_none()
    );
    assert!(p1.document.nodes.contains_key(&NodeId::new("noid")));
    let f1 = formatter.format(&p1.document);
    assert_eq!(
        parser
            .parse(&f1, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p1.document
    );

    let missing_first = r#"
design "Case 2" version=1 {
  rect "NoId" w=20 h=20
  rect "Raw" id="__missing_0" w=10 h=10
}
"#;
    let p2 = parser
        .parse(missing_first, ParseMode::LosslessImport)
        .expect("missing-ID node before explicit __missing_0 must parse");
    assert_eq!(p2.document.nodes.len(), 2);
    assert_eq!(p2.document.nodes[&NodeId::new("__missing_0")].name, "Raw");
    assert!(
        p2.document.nodes[&NodeId::new("__missing_0")]
            .source_id
            .is_none()
    );
    assert!(p2.document.nodes.contains_key(&NodeId::new("noid")));
    let f2 = formatter.format(&p2.document);
    assert_eq!(
        parser
            .parse(&f2, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p2.document
    );

    let missing_parent = r#"
design "Case 3" version=1 {
  frame "Container" w=100 h=100 {
    rect "RawChild" id="__missing_0" w=10 h=10
  }
}
"#;
    let p3 = parser
        .parse(missing_parent, ParseMode::LosslessImport)
        .expect("missing-ID parent with explicit __missing_0 child must parse");
    assert_eq!(p3.document.nodes.len(), 2);
    let container = &p3.document.nodes[&NodeId::new("container")];
    assert_eq!(container.children, vec![NodeId::new("__missing_0")]);
    let child = &p3.document.nodes[&NodeId::new("__missing_0")];
    assert_eq!(child.name, "RawChild");
    assert!(child.source_id.is_none());
    assert_eq!(child.parent, Some(NodeId::new("container")));
    assert!(p3.spans.contains_key(&NodeId::new("container")));
    assert!(p3.spans.contains_key(&NodeId::new("__missing_0")));
    let f3 = formatter.format(&p3.document);
    assert_eq!(
        parser
            .parse(&f3, ParseMode::LosslessImport)
            .unwrap()
            .document,
        p3.document
    );

    let missing_page = r#"
design "Case 4" version=1 {
  page "Canvas" {
    rect "RawChild" id="__missing_0" w=10 h=10
  }
}
"#;
    let p4 = parser
        .parse(missing_page, ParseMode::LosslessImport)
        .expect("missing-ID page with explicit __missing_0 child must parse");
    assert_eq!(p4.document.pages.len(), 1);
    assert_eq!(p4.document.pages[0].id, NodeId::new("canvas"));
    assert_eq!(
        p4.document.pages[0].root_children,
        vec![NodeId::new("__missing_0")]
    );
    assert_eq!(
        p4.document.nodes[&NodeId::new("__missing_0")].name,
        "RawChild"
    );
    assert!(p4.spans.contains_key(&NodeId::new("canvas")));
    assert!(p4.spans.contains_key(&NodeId::new("__missing_0")));
}

#[test]
fn use_alias_quotes_non_ident_and_rejects_bare_number() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
use "components/1card.akdesign"
use "legacy/My Card.akdesign"
use "components/card.akdesign"
instance "1card.Button" id="btn"
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("use declarations with derived non-ident aliases must parse");
    assert_eq!(parsed.uses.len(), 3);
    assert_eq!(parsed.uses[0].alias, "1card");
    assert_eq!(parsed.uses[1].alias, "My Card");
    assert_eq!(parsed.uses[2].alias, "card");

    let formatted = formatter.format_module(&parsed).unwrap();
    assert!(formatted.contains("use \"components/1card.akdesign\" as \"1card\"\n"));
    assert!(formatted.contains("use \"legacy/My Card.akdesign\" as \"My Card\"\n"));
    assert!(formatted.contains("use \"components/card.akdesign\" as card\n"));
    assert!(formatted.contains("instance \"1card.Button\" id=\"btn\""));

    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted use declarations with quoted aliases must reparse");
    let orig_uses: Vec<(&str, &str)> = parsed
        .uses
        .iter()
        .map(|u| (u.module_path.as_str(), u.alias.as_str()))
        .collect();
    let reparsed_uses: Vec<(&str, &str)> = reparsed
        .uses
        .iter()
        .map(|u| (u.module_path.as_str(), u.alias.as_str()))
        .collect();
    assert_eq!(reparsed_uses, orig_uses);
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);

    match parser.parse("use \"x.akdesign\" as 123\n", ParseMode::Strict) {
        Err(DesignError::Parse(diag)) => {
            assert!(diag.message.contains("module alias after `as`"));
        }
        other => panic!("expected Parse error for numeric alias, got {other:?}"),
    }
}
