use std::fs;
use std::path::{Path, PathBuf};

use akort_design::ir::{NodeId, ParseMode};
use akort_design::lang::parser::parse_source_with_limits;
use akort_design::lang::parser::syntax::{ModuleSyntax, parse_with_syntax};
use akort_design::limits::DesignLimits;

fn assert_all_ranges_utf8(source: &str, syntax: &ModuleSyntax) {
    let check_range = |label: &str, range: &std::ops::Range<usize>| {
        assert!(
            range.start <= range.end && range.end <= source.len(),
            "{label} out of bounds: {range:?} (len {})",
            source.len()
        );
        assert!(
            source.is_char_boundary(range.start) && source.is_char_boundary(range.end),
            "{label} not on UTF-8 boundary: {range:?}"
        );
    };

    for (id, node) in &syntax.nodes {
        check_range(&format!("{id}.span"), &node.span);
        assert!(
            node.header_end <= source.len() && source.is_char_boundary(node.header_end),
            "{id}.header_end invalid: {}",
            node.header_end
        );
        assert!(node.span.start <= node.header_end && node.header_end <= node.span.end);
        for attr in &node.attrs {
            check_range(&format!("{id}.attr.{}", attr.key), &attr.value);
        }
        if let Some(body) = &node.body {
            check_range(&format!("{id}.body"), body);
            assert!(source[body.clone()].starts_with('{'));
            assert!(source[body.clone()].ends_with('}'));
        }
        for (idx, fill) in node.fills.iter().enumerate() {
            check_range(&format!("{id}.fill[{idx}].paint"), &fill.paint);
            let in_header = fill.paint.start < node.header_end;
            let before = &source[node.span.start..fill.paint.start];
            assert!(
                before
                    .trim_end()
                    .ends_with(if in_header { "=" } else { "fill" })
                    || before.contains("//")
                    || before.contains("/*"),
                "{id}.fill[{idx}].paint does not follow its keyword"
            );
            assert!(!fill.paint.is_empty() && fill.paint.end <= node.span.end);
            if let Some(color) = &fill.color {
                check_range(&format!("{id}.fill[{idx}]"), color);
                assert!(fill.paint.start <= color.start && color.end <= fill.paint.end);
            }
        }
        for (idx, ov) in node.overrides.iter().enumerate() {
            if let Some(value) = &ov.value {
                check_range(&format!("{id}.override[{idx}]"), value);
            }
        }
    }

    for tok in &syntax.tokens {
        if let Some(default) = &tok.default {
            check_range(&format!("{}.{}.default", tok.collection, tok.name), default);
        }
        for (mode, range) in &tok.modes {
            check_range(
                &format!("{}.{}.mode.{mode}", tok.collection, tok.name),
                range,
            );
        }
        assert!(
            tok.end <= source.len() && source.is_char_boundary(tok.end),
            "{}.{}.end invalid: {}",
            tok.collection,
            tok.name,
            tok.end
        );
    }
}

fn attr_text<'a>(source: &'a str, syntax: &ModuleSyntax, id: &str, key: &str) -> &'a str {
    let attr = syntax.nodes[&NodeId::new(id)]
        .attrs
        .iter()
        .find(|a| a.key == key)
        .unwrap_or_else(|| panic!("missing attr `{key}` on `{id}`"));
    &source[attr.value.clone()]
}

#[test]
fn syntax_map_handles_crlf_comments_non_ascii_and_nested_nodes() {
    let source = concat!(
        "design \"Başlık — 测试\" version=1 {\r\n",
        "  // Üst düzey yorum\r\n",
        "  frame \"Kart 🎨\" id=\"card\" // satır sonu yorumu\r\n",
        "    x=12\r\n",
        "    /* blok yorum */\r\n",
        "    y=24 w=320 h=180 opacity=0.85 {\r\n",
        "    text \"Özet\" id=\"card.title\" content=\"Merhaba 日本語! 🚀\" size=18 {\r\n",
        "      bind opacity = $fade\r\n",
        "    }\r\n",
        "  }\r\n",
        "}\r\n",
    );
    let limits = DesignLimits::default();
    let (module, syntax) =
        parse_with_syntax(source, Some("crlf.akdesign"), ParseMode::Strict, &limits)
            .expect("parse_with_syntax must succeed");
    let normal =
        parse_source_with_limits(source, Some("crlf.akdesign"), ParseMode::Strict, &limits)
            .expect("parse_source_with_limits must succeed");
    assert_eq!(module, normal);
    assert_all_ranges_utf8(source, &syntax);

    let card = &syntax.nodes[&NodeId::new("card")];
    assert!(source[card.span.clone()].starts_with("frame \"Kart 🎨\""));
    assert!(source[card.span.clone()].ends_with('}'));
    assert!(source[..card.header_end].ends_with("opacity=0.85"));
    assert_eq!(attr_text(source, &syntax, "card", "x"), "12");
    assert_eq!(attr_text(source, &syntax, "card", "y"), "24");
    assert_eq!(attr_text(source, &syntax, "card", "w"), "320");
    assert_eq!(attr_text(source, &syntax, "card", "h"), "180");
    assert_eq!(attr_text(source, &syntax, "card", "opacity"), "0.85");

    let title = &syntax.nodes[&NodeId::new("card.title")];
    assert!(source[title.span.clone()].starts_with("text \"Özet\""));
    assert_eq!(
        attr_text(source, &syntax, "card.title", "content"),
        "\"Merhaba 日本語! 🚀\""
    );
    assert_eq!(attr_text(source, &syntax, "card.title", "size"), "18");

    let bind_attr = title
        .attrs
        .iter()
        .find(|a| a.key == "bind:opacity")
        .expect("bind:opacity must be recorded");
    assert!(bind_attr.is_token);
    assert_eq!(&source[bind_attr.value.clone()], "$fade");
}

#[test]
fn syntax_map_preserves_fills_order_and_token_flags() {
    let source = r##"
design "Fills" version=1 {
  tokens Palette modes=[dark, light] default=dark {
    color bg = #111111 light=#fafafa
    color accent = #3366ff
  }
  rect "TwoFills" id="two" fill=#aa0000 w=$width opacity=$alpha {
    fill $bg opacity=0.5
    fill solid color=#00ff00
    fill solid color=$accent
    fill solid token="bg"
    fill #123456 token="bg"
    fill #111111 color=#222222
    fill linear(#000000 0, #ffffff 1)
    fill rgba(1, 0, 0, 0.5)
    bind fill = $accent
    bind stroke_weight "my-weight"
  }
  rect "Styled" id="styled" fill=@surface color=#abcdef {
  }
  text "Label" id="label" fill=none color=$bg {
  }
}
"##;
    let limits = DesignLimits::default();
    let (module, syntax) =
        parse_with_syntax(source, Some("fills.akdesign"), ParseMode::Strict, &limits)
            .expect("parse_with_syntax must succeed");
    assert_all_ranges_utf8(source, &syntax);

    let two_doc = &module.document.nodes[&NodeId::new("two")];
    let two = &syntax.nodes[&NodeId::new("two")];
    assert_eq!(two.fills.len(), two_doc.fills.len());
    assert_eq!(two.fills.len(), 9);

    let fill_range = |i: usize| two.fills[i].color.clone().map(|r| &source[r]);
    assert_eq!(
        (fill_range(0), two.fills[0].is_token),
        (Some("#aa0000"), false)
    );
    assert_eq!((fill_range(1), two.fills[1].is_token), (Some("$bg"), true));
    assert_eq!(
        (fill_range(2), two.fills[2].is_token),
        (Some("#00ff00"), false)
    );
    assert_eq!(
        (fill_range(3), two.fills[3].is_token),
        (Some("$accent"), true)
    );
    assert_eq!((fill_range(4), two.fills[4].is_token), (None, true));
    assert_eq!((fill_range(5), two.fills[5].is_token), (None, true));
    assert_eq!((fill_range(6), two.fills[6].is_token), (None, false));
    assert_eq!((fill_range(7), two.fills[7].is_token), (None, false));
    assert_eq!(
        (fill_range(8), two.fills[8].is_token),
        (Some("rgba(1, 0, 0, 0.5)"), false)
    );

    let paints: Vec<&str> = two.fills.iter().map(|f| &source[f.paint.clone()]).collect();
    assert_eq!(
        paints,
        [
            "#aa0000",
            "$bg opacity=0.5",
            "solid color=#00ff00",
            "solid color=$accent",
            "solid token=\"bg\"",
            "#123456 token=\"bg\"",
            "#111111 color=#222222",
            "linear(#000000 0, #ffffff 1)",
            "rgba(1, 0, 0, 0.5)",
        ]
    );

    let w_attr = two.attrs.iter().find(|a| a.key == "w").unwrap();
    assert!(w_attr.is_token);
    assert_eq!(&source[w_attr.value.clone()], "$width");
    let opacity_attr = two.attrs.iter().find(|a| a.key == "opacity").unwrap();
    assert!(opacity_attr.is_token);
    assert_eq!(&source[opacity_attr.value.clone()], "$alpha");
    let bind_fill = two.attrs.iter().find(|a| a.key == "bind:fill").unwrap();
    assert!(bind_fill.is_token);
    assert_eq!(&source[bind_fill.value.clone()], "$accent");
    let bind_sw = two
        .attrs
        .iter()
        .find(|a| a.key == "bind:stroke_weight")
        .unwrap();
    assert!(bind_sw.is_token);
    assert_eq!(&source[bind_sw.value.clone()], "\"my-weight\"");

    let styled = &syntax.nodes[&NodeId::new("styled")];
    assert_eq!(
        styled.fills.len(),
        module.document.nodes[&NodeId::new("styled")].fills.len()
    );
    assert_eq!(styled.fills.len(), 1);
    assert_eq!(
        styled.fills[0].color.clone().map(|r| &source[r]),
        Some("#abcdef")
    );
    assert_eq!(&source[styled.fills[0].paint.clone()], "#abcdef");

    let label = &syntax.nodes[&NodeId::new("label")];
    assert!(label.fills.is_empty());
    assert!(
        module.document.nodes[&NodeId::new("label")]
            .fills
            .is_empty()
    );
    let label_color = label.attrs.iter().find(|a| a.key == "color").unwrap();
    assert!(label_color.is_token);
    assert_eq!(&source[label_color.value.clone()], "$bg");
}

#[test]
fn a_paint_range_keeps_comments_between_its_words_and_none_around_it() {
    let source = "rect id=\"r\" fill = /* a */ rgba(1, /* b */ 0, 0, 1) /* c */ {\r\n  fill /* d */ #fff // e\r\n    token = \"x\" /* f */\r\n  stroke #000\r\n}";
    let (_, syntax) = parse_with_syntax(source, None, ParseMode::Strict, &DesignLimits::default())
        .expect("parse_with_syntax must succeed");
    let fills = &syntax.nodes[&NodeId::new("r")].fills;
    let paints: Vec<&str> = fills.iter().map(|f| &source[f.paint.clone()]).collect();
    assert_eq!(
        paints,
        ["rgba(1, /* b */ 0, 0, 1)", "#fff // e\r\n    token = \"x\""]
    );
}

#[test]
fn syntax_map_records_overrides_and_token_modes() {
    let source = r##"
design "OverridesAndTokens" version=1 {
  tokens Theme modes=[dark, light] default=dark {
    color surface = #101010 light=#f5f5f5 // trailing comment
    color border dark=#333333 light=#cccccc description="border color"
  }
  theme-override Theme mode=contrast {
    surface = #000000
    color border = #ffffff
  }
  component "Button" id="btn" {
    text "Go" id="btn.label"
  }
  instance "btn" id="inst" {
    override btn.label text="Kaydet"
    override btn.bg fill=$surface
    override btn.bg {
      fill #112233
    }
    override btn.icon visible=false
    override btn.box opacity=0.4
    override btn.size size=[120, 40]
    override btn.prop = "value"
    override btn.stroke stroke-paints {
      fill #445566
    }
    override btn.layer layer {
      name="Renamed"
    }
  }
}
"##;
    let limits = DesignLimits::default();
    let (module, syntax) =
        parse_with_syntax(source, Some("ov.akdesign"), ParseMode::Strict, &limits)
            .expect("parse_with_syntax must succeed");
    assert_all_ranges_utf8(source, &syntax);

    assert_eq!(syntax.tokens.len(), 4);
    let surface = &syntax.tokens[0];
    assert_eq!(
        (surface.collection.as_str(), surface.name.as_str()),
        ("Theme", "surface")
    );
    assert_eq!(surface.default.clone().map(|r| &source[r]), Some("#101010"));
    assert_eq!(
        surface.modes.get("light").cloned().map(|r| &source[r]),
        Some("#f5f5f5")
    );
    assert!(source[..surface.end].ends_with("#f5f5f5"));

    let border = &syntax.tokens[1];
    assert_eq!(border.default, None);
    assert_eq!(
        border.modes.get("dark").cloned().map(|r| &source[r]),
        Some("#333333")
    );
    assert_eq!(
        border.modes.get("light").cloned().map(|r| &source[r]),
        Some("#cccccc")
    );
    assert!(source[..border.end].ends_with("\"border color\""));

    let ov_surface = &syntax.tokens[2];
    assert_eq!(
        ov_surface
            .modes
            .get("contrast")
            .cloned()
            .map(|r| &source[r]),
        Some("#000000")
    );
    let ov_border = &syntax.tokens[3];
    assert_eq!(
        ov_border.modes.get("contrast").cloned().map(|r| &source[r]),
        Some("#ffffff")
    );

    let inst_doc = &module.document.nodes[&NodeId::new("inst")];
    let inst = &syntax.nodes[&NodeId::new("inst")];
    assert_eq!(inst.overrides.len(), inst_doc.instance_overrides.len());
    assert_eq!(inst.overrides.len(), 9);

    let ov = |i: usize| {
        let o = &inst.overrides[i];
        (
            o.target_path.as_str(),
            o.key.as_deref(),
            o.value.clone().map(|r| &source[r]),
        )
    };
    assert_eq!(ov(0), ("btn.label", Some("text"), Some("\"Kaydet\"")));
    assert_eq!(ov(1), ("btn.bg", Some("fill"), Some("$surface")));
    assert_eq!(ov(2).0, "btn.bg");
    assert_eq!(ov(2).1, None);
    assert!(ov(2).2.unwrap().starts_with('{') && ov(2).2.unwrap().ends_with('}'));
    assert_eq!(ov(3), ("btn.icon", Some("visible"), Some("false")));
    assert_eq!(ov(4), ("btn.box", Some("opacity"), Some("0.4")));
    assert_eq!(ov(5), ("btn.size", Some("size"), Some("[120, 40]")));
    assert_eq!(ov(6), ("btn.prop", None, Some("\"value\"")));
    assert_eq!(ov(7).1, Some("stroke-paints"));
    assert!(ov(7).2.unwrap().starts_with('{') && ov(7).2.unwrap().ends_with('}'));
    assert_eq!(ov(8).1, Some("layer"));
    assert!(ov(8).2.unwrap().starts_with('{') && ov(8).2.unwrap().ends_with('}'));
}

#[test]
fn syntax_map_remaps_generated_ids() {
    let source = r##"
design "AutoIds" version=1 {
  frame "Outer" {
    rect "Box" fill=#ff0000 w=40 h=20
  }
}
"##;
    let limits = DesignLimits::default();
    let (module, syntax) = parse_with_syntax(
        source,
        Some("auto.akdesign"),
        ParseMode::DraftAssignIds,
        &limits,
    )
    .expect("draft parse must succeed");
    assert_all_ranges_utf8(source, &syntax);
    assert_eq!(syntax.nodes.len(), module.document.nodes.len());
    for id in module.document.nodes.keys() {
        assert!(
            syntax.nodes.contains_key(id),
            "syntax map missing remapped node id `{id}`"
        );
    }
    let box_id = module
        .document
        .nodes
        .values()
        .find(|n| n.name == "Box")
        .map(|n| n.id.clone())
        .expect("Box node");
    assert_eq!(
        syntax.nodes[&box_id].fills[0]
            .color
            .clone()
            .map(|r| &source[r]),
        Some("#ff0000")
    );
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
fn parse_with_syntax_matches_normal_parse_for_all_test_files() {
    let mut files = Vec::new();
    collect_akdesign_files(Path::new("tests"), &mut files);
    files.sort();
    assert!(
        !files.is_empty(),
        "expected .akdesign fixtures under tests/"
    );

    let limits = DesignLimits::default();
    for path in files {
        let source = fs::read_to_string(&path).expect("read .akdesign fixture");
        let rel = path.to_string_lossy().into_owned();
        let normal =
            parse_source_with_limits(&source, Some(&rel), ParseMode::LosslessImport, &limits);
        let with_syn = parse_with_syntax(&source, Some(&rel), ParseMode::LosslessImport, &limits);
        match (normal, with_syn) {
            (Ok(n), Ok((m, syn))) => {
                assert_eq!(m, n, "parsed module mismatch for {rel}");
                assert_all_ranges_utf8(&source, &syn);
                assert_eq!(
                    syn.nodes.len(),
                    m.document.nodes.len(),
                    "node count mismatch for {rel}"
                );
                for (id, node) in &m.document.nodes {
                    assert_eq!(
                        syn.nodes[id].fills.len(),
                        node.fills.len(),
                        "fills count mismatch for {rel} node {id}"
                    );
                    assert_eq!(
                        syn.nodes[id].overrides.len(),
                        node.instance_overrides.len(),
                        "overrides count mismatch for {rel} node {id}"
                    );
                }
            }
            (Err(ne), Err(se)) => {
                assert_eq!(
                    format!("{ne:?}"),
                    format!("{se:?}"),
                    "error mismatch for {rel}"
                );
            }
            (n, s) => panic!("result mismatch for {rel}: normal={n:?}, syntax={s:?}"),
        }
    }
}
