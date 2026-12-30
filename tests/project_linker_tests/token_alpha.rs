use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, InstanceOverride, ModuleKind,
    NodeId, NodeKind, OverrideValue, PageMeta, Paint, PaintKind, ParsedModule, SharedStyle,
    SharedStyleKind, Stroke, TextData, TextRun, TextStyle, UseDecl, VariableDef, VariableType,
    VariableValue,
};
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};

use crate::common::{
    JsonMockParser, MemoryFs, make_artboard, make_node, make_tokens_module, solid_paint,
};

const PAGE: &str = "pages/main.akdesign";

fn shadow(token: &str) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::default(),
            offset_x: 0.0,
            offset_y: 1.0,
            radius: 2.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: Some(token.to_owned()),
    }
}

fn paint(token: &str, opacity: f32) -> Paint {
    Paint {
        opacity,
        ..solid_paint(ColorRgba::default(), Some(token))
    }
}

fn token_of(paint: &Paint) -> (&str, f32) {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(token),
            ..
        } => (token, paint.opacity),
        _ => panic!("no token: {paint:?}"),
    }
}

fn page_module() -> ParsedModule {
    let mut board = make_artboard("board", "Board");
    board.children = vec![NodeId::new("n")];
    let mut node = make_node("n", NodeKind::Rectangle, "N");
    node.parent = Some(board.id.clone());
    ParsedModule {
        kind: ModuleKind::Page,
        uses: vec![UseDecl {
            module_path: "tokens/base.akdesign".to_owned(),
            alias: "t".to_owned(),
            span: None,
        }],
        document: AkDesignDocument {
            pages: vec![PageMeta {
                id: NodeId::new("page"),
                name: "Main".to_owned(),
                root_children: vec![board.id.clone()],
                ..PageMeta::default()
            }],
            nodes: BTreeMap::from([(board.id.clone(), board), (node.id.clone(), node)]),
            ..AkDesignDocument::default()
        },
        ..ParsedModule::default()
    }
}

fn link(tokens: &ParsedModule, page: &ParsedModule) -> Result<AkDesignDocument, String> {
    let json = |module: &ParsedModule| serde_json::to_vec(module).expect("json");
    let fs = MemoryFs::new(BTreeMap::from([
        (MANIFEST_FILE.to_owned(), b"name = \"alpha\"\n".to_vec()),
        ("tokens/base.akdesign".to_owned(), json(tokens)),
        (PAGE.to_owned(), json(page)),
    ]));
    let graph = load_project_graph(&fs, &JsonMockParser, PAGE, Default::default());
    let graph = graph.map_err(|err| err.to_string())?;
    let linked = link_project(graph).map_err(|err| err.to_string())?;
    Ok(linked.document)
}

#[test]
fn every_reference_keeps_its_alpha_and_gets_its_canonical_name() {
    let mut tokens = make_tokens_module();
    let vars = &mut tokens
        .document
        .collections
        .get_mut("brand")
        .unwrap()
        .variables;
    for (name, target) in [("soft", "primary{50%}"), ("softer", "$brand.soft{10%}")] {
        let value = VariableValue::Alias {
            collection: "brand".to_owned(),
            name: target.to_owned(),
        };
        let var = VariableDef {
            name: name.to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([("light".to_owned(), value)]),
            ..vars["primary"].clone()
        };
        // The second form names its collection as a sigil-free dotted path.
        let var = if name == "softer" {
            VariableDef {
                values_by_mode: BTreeMap::from([(
                    "light".to_owned(),
                    VariableValue::Alias {
                        collection: String::new(),
                        name: "brand.soft{10%}".to_owned(),
                    },
                )]),
                ..var
            }
        } else {
            var
        };
        vars.insert(name.to_owned(), var);
    }
    tokens.document.styles.insert(
        "card".to_owned(),
        SharedStyle {
            name: "card".to_owned(),
            kind: SharedStyleKind::Effect,
            paints: vec![paint("primary{40%}", 0.5)],
            text_style: None,
            effects: vec![shadow("primary{30%}")],
            documentation: None,
            guides: Vec::new(),
        },
    );
    let mut page = page_module();
    page.document.pages[0].background_token = Some("$t.ink{50%}".to_owned());
    let node = page.document.nodes.get_mut(&NodeId::new("n")).unwrap();
    node.fills = vec![
        paint("$t.primary{20%}", 1.0),
        paint("$t.primary{20%}", 0.5),
        paint("$t.primary", 0.5),
    ];
    node.effects = vec![shadow("$t.accent{12.5%}"), shadow("$t.accent")];
    let faded_text = |alpha: &str| TextStyle {
        color_token: Some(format!("$t.ink{{{alpha}}}")),
        ..TextStyle::default()
    };
    node.text = Some(TextData {
        content: "ab".to_owned(),
        default_style: faded_text("7%"),
        runs: vec![TextRun {
            start: 0,
            end: 1,
            style: faded_text("8%"),
        }],
        ..TextData::default()
    });
    node.instance_overrides = vec![InstanceOverride {
        target_path: "x".to_owned(),
        value: OverrideValue::Fills(vec![paint("$t.primary{50%}", 0.5)]),
    }];

    let doc = link(&tokens, &page).expect("link");
    let node = &doc.nodes[&NodeId::new("n")];
    let fills: Vec<_> = node.fills.iter().map(token_of).collect();
    assert_eq!(
        fills,
        [
            ("brand.primary{20%}", 1.0),
            ("brand.primary{10%}", 1.0),
            ("brand.primary", 0.5)
        ]
    );
    let shadows: Vec<_> = node
        .effects
        .iter()
        .map(|own| own.color_token.as_deref())
        .collect();
    assert_eq!(shadows, [Some("brand.accent{12.5%}"), Some("brand.accent")]);
    let text = node.text.as_ref().unwrap();
    assert_eq!(
        text.default_style.color_token.as_deref(),
        Some("brand.ink{7%}")
    );
    assert_eq!(
        text.runs[0].style.color_token.as_deref(),
        Some("brand.ink{8%}")
    );
    let OverrideValue::Fills(paints) = &node.instance_overrides[0].value else {
        panic!("fills expected");
    };
    assert_eq!(token_of(&paints[0]), ("brand.primary{25%}", 1.0));
    let style = &doc.styles["card"];
    assert_eq!(token_of(&style.paints[0]), ("brand.primary{20%}", 1.0));
    assert_eq!(
        style.effects[0].color_token.as_deref(),
        Some("brand.primary{30%}")
    );
    assert_eq!(
        doc.pages[0].background_token.as_deref(),
        Some("brand.ink{50%}")
    );
    let vars = &doc.collections["brand"].variables;
    for (name, target) in [("soft", "primary{50%}"), ("softer", "soft{10%}")] {
        let expected = VariableValue::Alias {
            collection: "brand".to_owned(),
            name: target.to_owned(),
        };
        assert_eq!(vars[name].values_by_mode["light"], expected, "{name}");
    }
}

#[test]
fn bad_references_are_reported_as_they_are_written() {
    for (token, expected) in [
        ("$t.nope{20%}", "unresolved token `$t.nope/20%`"),
        ("$x.ink{20%}", "for token reference `$x.ink/20%`"),
        (
            "$t.space.md{20%}",
            "`$t.space.md/20%` in `pages/main.akdesign` is Float",
        ),
        ("$t.ink{x%}", "unresolved token `$t.ink{x%}`"),
        ("$t.ink{20%}{10%}", "malformed alpha"),
    ] {
        for place in ["fill", "shadow", "page"] {
            let mut page = page_module();
            let node = page.document.nodes.get_mut(&NodeId::new("n")).unwrap();
            match place {
                "fill" => node.fills = vec![paint(token, 1.0)],
                "shadow" => node.effects = vec![shadow(token)],
                _ => page.document.pages[0].background_token = Some(token.to_owned()),
            }
            let error = link(&make_tokens_module(), &page).expect_err(place);
            assert!(error.contains(expected), "{place}: {error}");
        }
    }
    // Without an alpha the message is that of v1.4.0, but a page and a shadow take nothing but a colour.
    let mut page = page_module();
    page.document.pages[0].background_token = Some("$t.nope".to_owned());
    let error = link(&make_tokens_module(), &page).unwrap_err();
    assert!(error.contains("unresolved token `$t.nope`"), "{error}");
    page.document.pages[0].background_token = Some("$t.space.md".to_owned());
    let error = link(&make_tokens_module(), &page).unwrap_err();
    assert!(
        error.contains("the background of a page takes a colour"),
        "{error}"
    );

    let mut tokens = make_tokens_module();
    let vars = &mut tokens
        .document
        .collections
        .get_mut("brand")
        .unwrap()
        .variables;
    let pad = vars.get_mut("space.md").unwrap();
    let value = VariableValue::Alias {
        collection: "brand".to_owned(),
        name: "primary{50%}".to_owned(),
    };
    pad.values_by_mode = BTreeMap::from([("light".to_owned(), value)]);
    let error = link(&tokens, &page_module()).unwrap_err();
    assert!(error.contains("`$primary/50%` has an alpha"), "{error}");
}

fn stroke(paint: Paint) -> Stroke {
    Stroke {
        paint,
        ..Stroke::default()
    }
}

/// `(own tokens and opacities, bindings, linked tokens and opacities, linked bindings)`
type FoldCase = (
    &'static [(&'static str, f32)],
    &'static [(&'static str, &'static str)],
    &'static [(&'static str, f32)],
    &'static [&'static str],
);

#[test]
fn an_opacity_is_folded_once_into_the_reference_that_colours_the_paint() {
    // `LIST` is `fills` or `strokes`, `ONE` is `fill` or `stroke`; an empty token is a plain colour.
    let cases: [FoldCase; 10] = [
        (
            &[("", 0.5)],
            &[("ONE", "ink{20%}")],
            &[("", 1.0)],
            &["ink{10%}"],
        ),
        (
            &[("", 0.5)],
            &[("LIST[0].color", "ink{20%}")],
            &[("", 1.0)],
            &["ink{10%}"],
        ),
        // An attribute such as `fill=$ink/20%` stores the reference twice.
        (
            &[("ink{20%}", 0.5)],
            &[("ONE", "ink{20%}")],
            &[("ink{10%}", 1.0)],
            &["ink{10%}"],
        ),
        (
            &[("ink{20%}", 0.5)],
            &[("LIST[0].color", "ink{20%}"), ("ONE", "ink{20%}")],
            &[("ink{10%}", 1.0)],
            &["ink{10%}", "ink{10%}"],
        ),
        // The binding under the key of the paint wins over the paint, and the paint over the short one.
        (
            &[("primary{40%}", 0.5)],
            &[("LIST[0].color", "ink{20%}")],
            &[("primary{40%}", 1.0)],
            &["ink{10%}"],
        ),
        (
            &[("primary{40%}", 0.5)],
            &[("ONE", "ink{20%}")],
            &[("primary{20%}", 1.0)],
            &["ink{20%}"],
        ),
        // A plain token replaces the opacity, which the renderer reports.
        (&[("", 0.5)], &[("ONE", "ink")], &[("", 0.5)], &["ink"]),
        (
            &[("primary", 0.5)],
            &[("ONE", "ink{20%}")],
            &[("primary", 0.5)],
            &["ink{20%}"],
        ),
        (
            &[("", 1.0)],
            &[("ONE", "ink{20%}")],
            &[("", 1.0)],
            &["ink{20%}"],
        ),
        // Each paint takes its own opacity.
        (
            &[("", 0.5), ("", 0.25)],
            &[("LIST[1].color", "ink{20%}"), ("ONE", "ink{20%}")],
            &[("", 1.0), ("", 1.0)],
            &["ink{5%}", "ink{10%}"],
        ),
    ];
    for (paints, bindings, linked, linked_bindings) in cases {
        for (list, one) in [("fills", "fill"), ("strokes", "stroke")] {
            let mut page = page_module();
            let node = page.document.nodes.get_mut(&NodeId::new("n")).unwrap();
            let paints = paints.iter().map(|(token, opacity)| match *token {
                "" => Paint {
                    opacity: *opacity,
                    ..solid_paint(ColorRgba::default(), None)
                },
                token => paint(&format!("$t.{token}"), *opacity),
            });
            if list == "fills" {
                node.fills = paints.collect();
            } else {
                node.strokes = paints.map(stroke).collect();
            }
            let key = |raw: &str| raw.replace("LIST", list).replace("ONE", one);
            let fields = &mut node.variable_bindings.fields;
            for (raw, token) in bindings {
                fields.insert(key(raw), format!("$t.{token}"));
            }
            let doc = link(&make_tokens_module(), &page).expect("link");
            let node = &doc.nodes[&NodeId::new("n")];
            let found: Vec<(String, f32)> = node
                .fills
                .iter()
                .chain(node.strokes.iter().map(|own| &own.paint))
                .map(|own| match &own.kind {
                    PaintKind::Solid { token_ref, .. } => {
                        (token_ref.clone().unwrap_or_default(), own.opacity)
                    }
                    other => panic!("{other:?}"),
                })
                .collect();
            let full = |token: &str| match token {
                "" => String::new(),
                token => format!("brand.{token}"),
            };
            let expected: Vec<_> = linked.iter().map(|(own, by)| (full(own), *by)).collect();
            assert_eq!(found, expected, "{list} {bindings:?}");
            for ((raw, _), token) in bindings.iter().zip(linked_bindings) {
                let held = &node.variable_bindings.fields[&key(raw)];
                assert_eq!(*held, full(token), "{list} {raw}");
            }
        }
    }
}

#[test]
fn an_opacity_out_of_range_cannot_be_folded() {
    let mut page = page_module();
    let node = page.document.nodes.get_mut(&NodeId::new("n")).unwrap();
    node.fills = vec![paint("$t.ink{20%}", 1.5)];
    let error = link(&make_tokens_module(), &page).unwrap_err();
    assert!(
        error.contains("opacity of the paint `$brand.ink/20%`"),
        "{error}"
    );
}
