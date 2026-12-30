use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    BlendMode, ColorRgba, Effect, EffectKind, GradientStop, ModuleKind, NodeId, Paint, PaintKind,
    ParseMode, PropertyValue, Transform2D, UnknownEffectRaw, UnknownPaintRaw, VariableValue,
    VectorData,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::limits::MAX_POLYGON_SIDES;
use akort_design::traits::{DesignFormatter, DesignParser};

#[test]
fn lossless_rgba_colors_roundtrip_bit_exact() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let precise = ColorRgba::new(0.05882353, 0.09019608, 0.16470589, 0.35);
    let extended = ColorRgba::new(1.125, 0.25, -0.05, 0.35);
    let exact_hex = ColorRgba::from_hex("#3b82f6").unwrap();

    let base_src = r#"
design "Precision Colors" version=1 {
  tokens "Palette" modes=[dark] {
    color tint = #000000
  }

  page "Main" id="page.main" bg=#000000 {
    frame "Card" id="card" w=200 h=100 {
      rect "FillBox" id="box.fill" w=100 h=50 fill=#000000
      text "Label" id="label" color=#000000
    }
  }
}
"#;
    let mut doc = parser
        .parse(base_src, ParseMode::Strict)
        .expect("base color doc must parse")
        .document;

    doc.collections
        .get_mut("Palette")
        .unwrap()
        .variables
        .get_mut("tint")
        .unwrap()
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Color(precise));
    doc.pages[0].background = Some(precise);

    let card = doc.nodes.get_mut(&NodeId::new("card")).unwrap();
    card.fills.push(Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![
                GradientStop {
                    position: 0.0,
                    color: precise,
                    token_ref: None,
                },
                GradientStop {
                    position: 1.0,
                    color: exact_hex,
                    token_ref: None,
                },
            ],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..Paint::default()
    });
    card.effects.push(Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: precise,
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 12.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: None,
    });

    let fill_box = doc.nodes.get_mut(&NodeId::new("box.fill")).unwrap();
    fill_box.fills[0].kind = PaintKind::Solid {
        color: precise,
        token_ref: None,
    };

    let label = doc.nodes.get_mut(&NodeId::new("label")).unwrap();
    label.text.as_mut().unwrap().default_style.color = Some(extended);

    let formatted = formatter.format(&doc);
    assert!(formatted.contains("rgba(0.05882353, 0.09019608, 0.16470589, 0.35)"));
    assert!(formatted.contains("rgba(1.125, 0.25, -0.05, 0.35)"));
    assert!(formatted.contains("#3b82f6"));

    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted rgba doc must re-parse");
    assert_eq!(reparsed.document, doc);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    match &reparsed.document.nodes[&NodeId::new("card")].effects[0].kind {
        EffectKind::DropShadow { color, .. } => {
            assert_eq!(color.r.to_bits(), precise.r.to_bits());
            assert_eq!(color.g.to_bits(), precise.g.to_bits());
            assert_eq!(color.b.to_bits(), precise.b.to_bits());
            assert_eq!(color.a.to_bits(), precise.a.to_bits());
        }
        other => panic!("expected DropShadow, got {other:?}"),
    }
}

#[test]
fn vector_data_blob_refs_roundtrip_losslessly() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Vector Blobs" version=1 {
  vector "Full" id="vec.full" path="M0 0 L10 10 Z" winding="evenodd" vector-network-blob=7 fill-geometry-blobs=[8, 9] stroke-geometry-blobs=[10]
  vector "BlobsOnly" id="vec.blobs" vector-network-blob=11 fill-geometry-blobs=[12] stroke-geometry-blobs=[13, 14]
  vector "Empty" id="vec.empty" paths=[]
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("vector blob document must parse");

    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.full")].vector,
        Some(VectorData {
            winding_rule: Some("evenodd".to_owned()),
            path_commands: vec!["M0 0 L10 10 Z".to_owned()],
            network_blob_index: Some(7),
            fill_geometry_blobs: vec![8, 9],
            stroke_geometry_blobs: vec![10],
            ..VectorData::default()
        })
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.blobs")].vector,
        Some(VectorData {
            winding_rule: None,
            path_commands: Vec::new(),
            network_blob_index: Some(11),
            fill_geometry_blobs: vec![12],
            stroke_geometry_blobs: vec![13, 14],
            ..VectorData::default()
        })
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("vec.empty")].vector,
        Some(VectorData::default())
    );

    let formatted = formatter.format(&parsed.document);
    assert!(formatted.contains("paths=[]"));
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted vector blob doc must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    let formatted_mod = formatter.format_module(&parsed).unwrap();
    assert!(formatted_mod.contains("paths=[]"));
    let reparsed_mod = parser
        .parse(&formatted_mod, ParseMode::Strict)
        .expect("format_module vector blob doc must re-parse");
    assert_eq!(reparsed_mod.document, parsed.document);
    assert_eq!(
        formatter.format_module(&reparsed_mod).unwrap(),
        formatted_mod
    );
}

#[test]
fn theme_module_and_sparse_mode_tokens_roundtrip() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let theme_src = r#"
theme "Core" mode=dark {
  color bg = #111111
  float gap = 16
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
}
"#;
    let theme_mod = parser
        .parse(theme_src, ParseMode::Strict)
        .expect("theme module must parse");
    assert_eq!(theme_mod.kind, ModuleKind::Theme);
    assert!(
        !theme_mod.document.collections["Core"].variables["gap"]
            .values_by_mode
            .contains_key("high-contrast")
    );

    let theme_fmt = formatter.format_module(&theme_mod).unwrap();
    assert!(theme_fmt.contains("theme-override \"Core\" mode=dark"));
    assert!(theme_fmt.contains("theme-override \"Core\" mode=high-contrast"));
    assert!(!theme_fmt.contains("tokens "));
    let theme_reparsed = parser
        .parse(&theme_fmt, ParseMode::Strict)
        .expect("formatted theme module must re-parse");
    assert_eq!(theme_reparsed.kind, ModuleKind::Theme);
    assert_eq!(theme_reparsed.document, theme_mod.document);
    assert_eq!(formatter.format_module(&theme_reparsed).unwrap(), theme_fmt);

    let sparse_src = r#"
tokens "Sparse" modes=[dark, light] {
  color only.light light=#ffffff
  color only.desc description="No mode values"
  float both = 8 light=12
}
"#;
    let sparse_mod = parser
        .parse(sparse_src, ParseMode::Strict)
        .expect("sparse tokens module must parse");
    assert_eq!(sparse_mod.kind, ModuleKind::Token);
    let col = &sparse_mod.document.collections["Sparse"];
    assert!(
        !col.variables["only.light"]
            .values_by_mode
            .contains_key("dark")
    );
    assert_eq!(
        col.variables["only.light"].values_by_mode.get("light"),
        Some(&VariableValue::Color(
            ColorRgba::from_hex("#ffffff").unwrap()
        ))
    );
    assert!(col.variables["only.desc"].values_by_mode.is_empty());
    assert_eq!(
        col.variables["only.desc"].description.as_deref(),
        Some("No mode values")
    );

    let sparse_fmt = formatter.format_module(&sparse_mod).unwrap();
    let sparse_reparsed = parser
        .parse(&sparse_fmt, ParseMode::Strict)
        .expect("formatted sparse tokens must re-parse");
    assert_eq!(sparse_reparsed.kind, ModuleKind::Token);
    assert_eq!(sparse_reparsed.document, sparse_mod.document);
    assert_eq!(
        formatter.format_module(&sparse_reparsed).unwrap(),
        sparse_fmt
    );
}

#[test]
fn mixed_theme_module_preserves_descriptions_valueless_tokens_and_explicit_default() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();

    let pure_with_desc = r#"
theme "Core" mode=dark {
  color bg = #111111 description="Dark canvas"
  float gap = 16 description="Base gap"
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
}
"#;
    let pure_mod = parser
        .parse(pure_with_desc, ParseMode::Strict)
        .expect("pure theme with descriptions must parse");
    assert_eq!(pure_mod.kind, ModuleKind::Theme);
    assert_eq!(
        pure_mod.document.collections["Core"].variables["bg"]
            .description
            .as_deref(),
        Some("Dark canvas")
    );
    let pure_fmt = formatter.format_module(&pure_mod).unwrap();
    let pure_reparsed = parser
        .parse(&pure_fmt, ParseMode::Strict)
        .expect("formatted pure theme with descriptions must re-parse");
    assert_eq!(pure_reparsed.kind, ModuleKind::Theme);
    assert_eq!(pure_reparsed.document, pure_mod.document);
    assert_eq!(formatter.format_module(&pure_reparsed).unwrap(), pure_fmt);

    let mixed_split_src = r#"
tokens "Core" modes=[light, dark] default=dark {
  color bg = #111111 light=#ffffff description="Primary surface"
  color placeholder description="Unassigned token"
}

theme-override "Core" mode=high-contrast {
  color bg = #000000
  color hc.only = #ffff00 description="High contrast only"
}
"#;
    let mixed_split = parser
        .parse(mixed_split_src, ParseMode::Strict)
        .expect("mixed theme module with third override mode must parse");
    assert_eq!(mixed_split.kind, ModuleKind::Theme);
    let col = &mixed_split.document.collections["Core"];
    assert_eq!(col.default_mode, "dark");
    assert_eq!(
        col.modes
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        vec!["light", "dark", "high-contrast"]
    );
    assert!(col.variables["placeholder"].values_by_mode.is_empty());
    assert_eq!(
        col.variables["placeholder"].description.as_deref(),
        Some("Unassigned token")
    );
    assert_eq!(
        col.variables["hc.only"].description.as_deref(),
        Some("High contrast only")
    );

    let mixed_split_fmt = formatter.format_module(&mixed_split).unwrap();
    let mixed_split_reparsed = parser
        .parse(&mixed_split_fmt, ParseMode::Strict)
        .expect("formatted mixed theme module must re-parse");
    assert_eq!(mixed_split_reparsed.kind, ModuleKind::Theme);
    assert_eq!(mixed_split_reparsed.document, mixed_split.document);
    assert_eq!(
        formatter.format_module(&mixed_split_reparsed).unwrap(),
        mixed_split_fmt
    );

    let mixed_same_last_src = r#"
tokens "Core" modes=[light, dark] default=dark {
  color bg = #111111 light=#ffffff description="Primary surface"
  color placeholder description="Unassigned token"
}

theme-override "Core" mode=dark {
  color bg = #000000
}
"#;
    let mixed_same_last = parser
        .parse(mixed_same_last_src, ParseMode::Strict)
        .expect("mixed theme overriding default last mode must parse");
    assert_eq!(mixed_same_last.kind, ModuleKind::Theme);
    let mixed_same_fmt = formatter.format_module(&mixed_same_last).unwrap();
    let mixed_same_reparsed = parser
        .parse(&mixed_same_fmt, ParseMode::Strict)
        .expect("formatted mixed theme overriding default last mode must re-parse");
    assert_eq!(mixed_same_reparsed.kind, ModuleKind::Theme);
    assert_eq!(mixed_same_reparsed.document, mixed_same_last.document);
    assert_eq!(
        formatter.format_module(&mixed_same_reparsed).unwrap(),
        mixed_same_fmt
    );
}

#[test]
fn body_token_fill_and_text_color_token_do_not_invent_bindings() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Token Paint Bindings" version=1 {
  styles {
    text "Body" color=$palette.ink
  }
  artboard "Screen" id="screen" w=400 h=300 {
    rect "r-body" id="r.body" {
      fill $palette.primary
    }
    rect "r-hdr" id="r.hdr" fill=$palette.primary
    rect "r-diff" id="r.diff" {
      fill $palette.primary
      bind fill = $palette.secondary
    }
    icon "star" id="ico.body" {
      fill $palette.primary
    }
    icon "star" id="ico.hdr" color=$palette.primary
    text "hi" id="t.tok" color-token=$palette.ink
    text "hi" id="t.hdr" color=$palette.ink
    text "hi" id="t.diff" color-token=$palette.ink {
      bind text.color = $palette.muted
    }
    text "hi" id="t.both" color=#112233 color-token="bad name"
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("token paint and text color-token source must parse");
    assert!(
        parsed.document.nodes[&NodeId::new("r.body")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("r.hdr")]
            .variable_bindings
            .fields
            .get("fill")
            .map(String::as_str),
        Some("palette.primary")
    );
    assert!(
        parsed.document.nodes[&NodeId::new("ico.body")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("ico.hdr")]
            .variable_bindings
            .fields
            .get("fill")
            .map(String::as_str),
        Some("palette.primary")
    );
    assert!(
        parsed.document.nodes[&NodeId::new("t.tok")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("t.hdr")]
            .variable_bindings
            .fields
            .get("text.color")
            .map(String::as_str),
        Some("palette.ink")
    );

    let formatted = formatter.format_module(&parsed).unwrap();
    assert!(
        formatted.contains("text \"Body\" font=\"Inter\" weight=400 size=14 color=$palette.ink")
    );
    assert!(formatted.contains("rect \"r-body\" id=\"r.body\" {\n"));
    assert!(!formatted.contains("rect \"r-body\" id=\"r.body\" fill=$palette.primary"));
    assert!(formatted.contains("rect \"r-hdr\" id=\"r.hdr\" fill=$palette.primary\n"));
    assert!(formatted.contains("rect \"r-diff\" id=\"r.diff\" {\n"));
    assert!(formatted.contains("bind fill = $palette.secondary\n"));
    assert!(formatted.contains("icon \"star\" id=\"ico.body\" {\n"));
    assert!(!formatted.contains("icon \"star\" id=\"ico.body\" color=$palette.primary"));
    assert!(formatted.contains("icon \"star\" id=\"ico.hdr\" color=$palette.primary\n"));
    assert!(
        formatted.contains("text \"hi\" id=\"t.tok\" font=\"Inter\" color-token=$palette.ink\n")
    );
    assert!(formatted.contains("text \"hi\" id=\"t.hdr\" font=\"Inter\" color=$palette.ink\n"));
    assert!(
        formatted.contains("text \"hi\" id=\"t.diff\" font=\"Inter\" color-token=$palette.ink {\n")
    );
    assert!(formatted.contains("bind text.color = $palette.muted\n"));
    assert!(formatted.contains("color=#112233 color-token=\"bad name\""));

    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted token paint and text color-token source must reparse");
    assert!(
        reparsed.document.nodes[&NodeId::new("r.body")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert!(
        reparsed.document.nodes[&NodeId::new("ico.body")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert!(
        reparsed.document.nodes[&NodeId::new("t.tok")]
            .variable_bindings
            .fields
            .is_empty()
    );
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
}

#[test]
fn polygon_sides_and_star_points_enforce_max_polygon_sides() {
    let parser = AkDesignParser::new();

    let ok_src = format!(
        "design \"Polys\" version=1 {{\n  polygon \"MaxPoly\" id=\"poly.max\" sides={MAX_POLYGON_SIDES}\n  star \"MaxStar\" id=\"star.max\" points={MAX_POLYGON_SIDES}\n}}\n"
    );
    let parsed = parser
        .parse(&ok_src, ParseMode::Strict)
        .expect("MAX_POLYGON_SIDES must be allowed");
    assert_eq!(
        parsed.document.nodes[&NodeId::new("poly.max")].polygon_sides,
        Some(MAX_POLYGON_SIDES)
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("star.max")].polygon_sides,
        Some(MAX_POLYGON_SIDES)
    );

    let over = MAX_POLYGON_SIDES + 1;
    let bad_poly =
        format!("design \"P\" version=1 {{\n  polygon \"Over\" id=\"p\" sides={over}\n}}\n");
    match parser.parse(&bad_poly, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert_eq!(limit, "MAX_POLYGON_SIDES");
            assert_eq!(actual, u64::from(over));
            assert_eq!(max, u64::from(MAX_POLYGON_SIDES));
        }
        other => panic!("expected LimitExceeded(MAX_POLYGON_SIDES), got {other:?}"),
    }

    let bad_star =
        format!("design \"S\" version=1 {{\n  star \"Over\" id=\"s\" points={over}\n}}\n");
    match parser.parse(&bad_star, ParseMode::Strict).unwrap_err() {
        DesignError::LimitExceeded { limit, actual, max } => {
            assert_eq!(limit, "MAX_POLYGON_SIDES");
            assert_eq!(actual, u64::from(over));
            assert_eq!(max, u64::from(MAX_POLYGON_SIDES));
        }
        other => panic!("expected LimitExceeded(MAX_POLYGON_SIDES), got {other:?}"),
    }
}

#[test]
fn unknown_paints_and_exotic_effects_roundtrip_kiwi_and_legacy_metadata() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Unknown Raw" version=1 {
  rect "Samples" id="samples" w=100 h=100 {
    fill pattern kiwi("AQIDBA==")
    fill custom "FOO" kiwi("BAUG")
    fill pattern {"scale": 2.0, "kind": "tile"}
    fill custom "BAR" kiwi("")
    effect-exotic "GLASS" kiwi("BwgJ")
    effect-exotic "NOISE" {"seed": 7}
    effect-exotic "EMPTY" kiwi("")
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("unknown paints and exotic effects must parse");
    let node = &parsed.document.nodes[&NodeId::new("samples")];
    assert_eq!(
        node.fills[0].kind,
        PaintKind::Pattern {
            raw: UnknownPaintRaw::from_kiwi_bytes(vec![1, 2, 3, 4]),
        }
    );
    assert_eq!(
        node.fills[1].kind,
        PaintKind::Custom {
            kind: "FOO".to_owned(),
            raw: UnknownPaintRaw::from_kiwi_bytes(vec![4, 5, 6]),
        }
    );
    assert_eq!(
        node.fills[2].kind,
        PaintKind::Pattern {
            raw: UnknownPaintRaw::from_metadata(PropertyValue::Object(BTreeMap::from([
                ("kind".to_owned(), PropertyValue::String("tile".to_owned())),
                ("scale".to_owned(), PropertyValue::Float(2.0)),
            ]))),
        }
    );
    assert_eq!(
        node.fills[3].kind,
        PaintKind::Custom {
            kind: "BAR".to_owned(),
            raw: UnknownPaintRaw::default(),
        }
    );
    assert_eq!(
        node.effects[0].kind,
        EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::from_kiwi_bytes(vec![7, 8, 9]),
        }
    );
    assert_eq!(
        node.effects[1].kind,
        EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(BTreeMap::from([(
                "seed".to_owned(),
                PropertyValue::Uint(7),
            )]))),
        }
    );
    assert_eq!(
        node.effects[2].kind,
        EffectKind::Exotic {
            kind: "EMPTY".to_owned(),
            raw: UnknownEffectRaw::default(),
        }
    );

    let formatted = formatter.format(&parsed.document);
    assert!(formatted.contains("fill pattern kiwi(\"AQIDBA==\")"));
    assert!(formatted.contains("fill custom \"FOO\" kiwi(\"BAUG\")"));
    assert!(formatted.contains("fill pattern {\"kind\": \"tile\", \"scale\": 2.0}"));
    assert!(formatted.contains("fill custom \"BAR\" kiwi(\"\")"));
    assert!(formatted.contains("effect-exotic \"GLASS\" kiwi(\"BwgJ\")"));
    assert!(formatted.contains("effect-exotic \"NOISE\" {\"seed\": 7}"));
    assert!(formatted.contains("effect-exotic \"EMPTY\" kiwi(\"\")"));

    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted unknown raw payloads must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(formatter.format(&reparsed.document), formatted);

    for bad_src in [
        "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill pattern kiwi(\"!!!\")\n  }\n}\n",
        "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill custom \"X\" kiwi(\"!!!\")\n  }\n}\n",
        "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    effect-exotic \"E\" kiwi(\"!!!\")\n  }\n}\n",
    ] {
        match parser.parse(bad_src, ParseMode::Strict).unwrap_err() {
            DesignError::Parse(diag) => {
                assert!(diag.message.contains("invalid base64 in kiwi(...)"));
            }
            other => panic!("expected Parse error for invalid base64, got {other:?}"),
        }
    }
}

#[test]
fn noise_and_texture_seed_parse_format_and_rejects_invalid_values() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"design "Seeds" version=1 {
  rect "R" id="r" w=40 h=40 {
    noise mono size=2
    noise mono size=2 seed=0
    noise duo size=2 seed=2133
    noise multi size=2 opacity=0.5 seed=4294967295
    texture size=4 radius=8
    texture size=4 radius=8 clip=false seed=0
    texture size=4 radius=8 seed=2133
  }
}
"#;
    let parsed = parser.parse(src, ParseMode::Strict).unwrap();
    let formatted = formatter.format(&parsed.document);
    assert!(formatted.contains("noise mono size=2\n"), "{formatted}");
    assert!(
        formatted.contains("noise mono size=2 seed=0\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("noise duo size=2 seed=2133\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("noise multi size=2 opacity=0.5 seed=4294967295\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8 clip=false seed=0\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("texture size=4 radius=8 seed=2133\n"),
        "{formatted}"
    );
    let reparsed = parser.parse(&formatted, ParseMode::Strict).unwrap();
    assert_eq!(reparsed.document, parsed.document);

    for (line, bad_val) in [
        ("noise mono seed=-1", "-1"),
        ("noise duo seed=1.5", "1.5"),
        ("noise multi seed=4294967296", "4294967296"),
        ("noise mono seed=1e3", "1e3"),
        ("texture seed=\"abc\"", "abc"),
        ("texture seed=foo", "foo"),
    ] {
        let bad_src = format!(
            "design \"Bad\" version=1 {{\n  rect \"R\" id=\"r\" {{\n    {line}\n  }}\n}}\n"
        );
        let err = parser.parse(&bad_src, ParseMode::Strict).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("seed") && msg.contains(bad_val),
            "{line}: expected error naming `seed` and `{bad_val}`, got: {msg}"
        );
    }

    let glass_err = parser
        .parse(
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    glass seed=1\n  }\n}\n",
            ParseMode::Strict,
        )
        .unwrap_err()
        .to_string();
    assert!(
        glass_err.contains("unknown `glass` attribute `seed`"),
        "unexpected glass seed error: {glass_err}"
    );
}
