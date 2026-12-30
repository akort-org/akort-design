use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, Effect, EffectKind, GradientStop, InstanceOverride,
    NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue, PageMeta, Paint, PaintKind,
    ResolvedBindings, SharedStyle, SharedStyleKind, TextData, TextRun, TextStyle, ThemeOverlay,
    VariableType, VariableValue,
};
use akort_design::scene::expand_scene;
use akort_design::variables::resolve::resolve_view_bindings_with_diagnostics;
use akort_design::variables::{
    TokenExportFormat, export_tokens, merge_theme_overlays_for_doc, parse_token_override_value,
    resolve_document_bindings, resolve_shared_style, resolve_token_ref, resolve_tokens,
};

use crate::common::{hex, make_collection, make_var};

fn alias(collection: &str, name: &str) -> VariableValue {
    VariableValue::Alias {
        collection: collection.to_owned(),
        name: name.to_owned(),
    }
}

fn color(value: &str) -> VariableValue {
    VariableValue::Color(hex(value))
}

/// `Base` and `Theme` have modes of their own; `half` is translucent by itself.
fn tokens() -> AkDesignDocument {
    use VariableType::{Color, Float};
    let modes = || vec![("light", "Light"), ("dark", "Dark")];
    let both = |light, dark| vec![("light", light), ("dark", dark)];
    let base = make_collection(
        "Base",
        "light",
        modes(),
        vec![
            make_var("ink", Color, both(color("#ff0000"), color("#00ff00")), None),
            make_var("half", Color, vec![("light", color("#ff000080"))], None),
            make_var(
                "pad",
                Float,
                vec![("light", VariableValue::Float(8.0))],
                None,
            ),
        ],
    );
    let theme = make_collection(
        "Theme",
        "light",
        modes(),
        vec![
            make_var(
                "soft",
                Color,
                both(alias("Base", "ink{50%}"), alias("Base", "ink{20%}")),
                None,
            ),
            make_var(
                "softer",
                Color,
                vec![("light", alias("", "$Theme.soft{50%}"))],
                None,
            ),
        ],
    );
    AkDesignDocument {
        collections: BTreeMap::from([base, theme]),
        ..AkDesignDocument::default()
    }
}

fn modes(entries: &[(&str, &str)]) -> ThemeOverlay {
    let entries = entries.iter();
    ThemeOverlay {
        active_modes: entries
            .map(|(c, m)| ((*c).to_owned(), (*m).to_owned()))
            .collect(),
        ..ThemeOverlay::default()
    }
}

fn solid(token: &str) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::default(),
            token_ref: Some(token.to_owned()),
        },
        ..Paint::default()
    }
}

fn gradient(tokens: [&str; 2]) -> Paint {
    let mut paint = Paint::default();
    let stop = |(position, token): (f32, &str)| GradientStop {
        position,
        token_ref: Some(token.to_owned()),
        ..GradientStop::default()
    };
    paint.kind = PaintKind::GradientLinear {
        stops: [0.0, 1.0].into_iter().zip(tokens).map(stop).collect(),
        transform: Default::default(),
        interpolation: Default::default(),
    };
    paint
}

fn shadow(token: &str) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::InnerShadow {
            color: ColorRgba::default(),
            offset_x: 0.0,
            offset_y: 1.0,
            radius: 2.0,
            spread: 0.0,
        },
        color_token: Some(token.to_owned()),
    }
}

fn shadow_color(effect: &Effect) -> ColorRgba {
    match effect.kind {
        EffectKind::InnerShadow { color, .. } => color,
        _ => panic!("no inner shadow: {effect:?}"),
    }
}

fn faded(alpha: f32, dark: bool) -> VariableValue {
    let own = hex(if dark { "#00ff00" } else { "#ff0000" });
    VariableValue::Color(ColorRgba { a: alpha, ..own })
}

fn add(doc: &mut AkDesignDocument, node: NodeRecord) {
    doc.nodes.insert(node.id.clone(), node);
}

fn scene() -> AkDesignDocument {
    let mut doc = tokens();
    let run = TextRun {
        start: 0,
        end: 1,
        style: TextStyle {
            color_token: Some("Base.ink{30%}".to_owned()),
            ..TextStyle::default()
        },
    };
    let text = TextData {
        content: "ab".to_owned(),
        default_style: TextStyle {
            color_token: Some("Base.ink{40%}".to_owned()),
            ..TextStyle::default()
        },
        runs: vec![run],
        ..TextData::default()
    };
    let node = |id: &str, kind| NodeRecord {
        id: NodeId::new(id),
        kind,
        name: id.to_owned(),
        width: 10.0,
        height: 10.0,
        ..NodeRecord::default()
    };
    let children = ["box", "label", "inst", "pinned"].map(NodeId::new).to_vec();
    for child in ["box", "label", "inst", "pinned"] {
        let kind = match child {
            "box" | "pinned" => NodeKind::Rectangle,
            "label" => NodeKind::Text,
            _ => NodeKind::Instance,
        };
        let mut child = node(child, kind);
        child.parent = Some(NodeId::new("root"));
        match child.id.as_str() {
            "box" => {
                child.fills = vec![
                    solid("Base.ink{20%}"),
                    gradient(["Base.ink{10%}", "Base.ink"]),
                ];
                child.effects = vec![shadow("Base.ink{25%}"), shadow("Base.ink")];
            }
            "label" => child.text = Some(text.clone()),
            "pinned" => {
                child.effects = vec![shadow("Base.ink{25%}")];
                child.pinned_modes = BTreeMap::from([("Base".to_owned(), "dark".to_owned())]);
            }
            _ => {
                child.component_id = Some(NodeId::new("comp"));
                child.instance_overrides = vec![InstanceOverride {
                    target_path: "part".to_owned(),
                    value: OverrideValue::Fills(vec![solid("Base.ink{60%}")]),
                }];
            }
        }
        add(&mut doc, child);
    }
    let mut root = node("root", NodeKind::Frame);
    root.children = children;
    add(&mut doc, root);
    let mut comp = node("comp", NodeKind::Component);
    comp.children = vec![NodeId::new("part")];
    comp.effects = vec![shadow("Base.ink{70%}")];
    add(&mut doc, comp);
    let mut part = node("part", NodeKind::Rectangle);
    part.parent = Some(NodeId::new("comp"));
    add(&mut doc, part);
    doc.pages = vec![PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        root_children: vec![NodeId::new("root")],
        ..PageMeta::default()
    }];
    doc
}

fn value<'a>(bindings: &'a ResolvedBindings, occ: &str, key: &str) -> &'a VariableValue {
    let props = bindings.node_values.get(&OccurrenceId::new(occ));
    let found = props.and_then(|props| props.get(key));
    found.unwrap_or_else(|| panic!("no `{key}` on `{occ}`: {props:?}"))
}

#[test]
fn every_place_that_takes_a_colour_is_faded_in_each_mode() {
    let doc = scene();
    let instances = expand_scene(&doc, &NodeId::new("page")).expect("expand");
    for dark in [false, true] {
        let overlay = modes(&[("Base", if dark { "dark" } else { "light" })]);
        let view = resolve_view_bindings_with_diagnostics(&doc, &instances, Some(&overlay));
        let (_, viewed, _) = view.expect("view");
        let (_, whole) = resolve_document_bindings(&doc, Some(&overlay)).expect("document");
        for (occ, key, alpha) in [
            ("box", "fills[0].color", 0.2),
            ("box", "fills[1].stops[0].color", 0.1),
            ("box", "fills[1].stops[1].color", 1.0),
            ("box", "effects[0].color", 0.25),
            ("box", "effects[1].color", 1.0),
            ("label", "text.color", 0.4),
            ("label", "text.runs[0].color", 0.3),
            ("inst", "effects[0].color", 0.7),
            ("inst/part", "fills[0].color", 0.6),
        ] {
            let occ_in_view = instances
                .keys()
                .find(|id| id.as_str() == occ || id.as_str().ends_with(&format!("/{occ}")))
                .expect("occurrence");
            let expected = faded(alpha, dark);
            assert_eq!(
                value(&viewed, occ_in_view.as_str(), key),
                &expected,
                "{occ} {key}"
            );
            if occ != "inst/part" {
                assert_eq!(value(&whole, occ, key), &expected, "{occ} {key}");
            }
        }
        assert_eq!(
            value(&whole, "pinned", "effects[0].color"),
            &faded(0.25, true)
        );
    }
}

#[test]
fn an_alias_multiplies_its_alpha_once_per_level_in_the_mode_of_each_collection() {
    let doc = tokens();
    for (base, theme, soft) in [
        ("light", "light", 0.5),
        ("dark", "light", 0.5),
        ("light", "dark", 0.2),
        ("dark", "dark", 0.2),
    ] {
        let overlay = modes(&[("Base", base), ("Theme", theme)]);
        let resolve = |name: &str| resolve_token_ref(&doc, name, Some(&overlay), None);
        let is_dark = base == "dark";
        for (name, alpha) in [
            ("Theme.soft", soft),
            ("$Theme/soft{50%}", soft * 0.5),
            ("Theme.softer", soft * 0.5),
            ("softer{10%}", soft * 0.5 * 0.1),
            ("Theme.soft{0%}", 0.0),
            ("Theme.soft{100%}", soft),
        ] {
            let VariableValue::Color(found) = resolve(name).expect(name) else {
                panic!("no colour for {name}");
            };
            let VariableValue::Color(expected) = faded(alpha, is_dark) else {
                unreachable!()
            };
            assert_eq!((found.r, found.g), (expected.r, expected.g), "{name}");
            assert!(
                (found.a - alpha).abs() < 1e-6,
                "{name}: {} {alpha}",
                found.a
            );
        }
    }
    let VariableValue::Color(half) = resolve_token_ref(&doc, "Base.half{50%}", None, None).unwrap()
    else {
        panic!("no colour");
    };
    assert!((half.a - hex("#ff000080").a * 0.5).abs() < 1e-6);
}

#[test]
fn a_style_holds_faded_colours_and_the_plain_values_of_its_tokens() {
    let mut doc = scene();
    let style = SharedStyle {
        name: "card".to_owned(),
        kind: SharedStyleKind::Effect,
        paints: vec![solid("Base.ink{20%}"), solid("Base.ink{80%}")],
        text_style: Some(TextStyle {
            color_token: Some("Base.ink{40%}".to_owned()),
            ..TextStyle::default()
        }),
        effects: vec![shadow("Base.ink{50%}"), shadow("Theme.soft")],
        documentation: None,
        guides: Vec::new(),
    };
    doc.styles.insert("card".to_owned(), style);
    let node = doc.nodes.get_mut(&NodeId::new("box")).unwrap();
    node.style_refs
        .insert("effect".to_owned(), "card".to_owned());

    let overlay = modes(&[("Base", "dark")]);
    let (tokens, bindings) = resolve_document_bindings(&doc, Some(&overlay)).expect("resolve");
    let snapshot = &bindings.resolved_styles[&OccurrenceId::new("box")]["effect"];
    let paint_color = |paint: &Paint| match paint.kind {
        PaintKind::Solid { color, .. } => VariableValue::Color(color),
        _ => panic!("not solid"),
    };
    let found: Vec<_> = snapshot.paints.iter().map(paint_color).collect();
    assert_eq!(found, [faded(0.2, true), faded(0.8, true)]);
    let text = snapshot.text_style.as_ref().and_then(|text| text.color);
    assert_eq!(text.map(VariableValue::Color), Some(faded(0.4, true)));
    let shadows: Vec<_> = snapshot.effects.iter().map(shadow_color).collect();
    assert_eq!(
        shadows
            .into_iter()
            .map(VariableValue::Color)
            .collect::<Vec<_>>(),
        [faded(0.5, true), faded(0.5, true)]
    );

    let expected = BTreeMap::from([
        ("Base.ink".to_owned(), faded(1.0, true)),
        ("Theme.soft".to_owned(), faded(0.5, true)),
    ]);
    assert_eq!(snapshot.resolved_tokens, expected);
    assert!(tokens.values.keys().all(|key| !key.contains('{')));
    assert_eq!(tokens.values["Base.ink"], faded(1.0, true));

    let alone = resolve_shared_style(&doc, "card", Some(&overlay), None).expect("style");
    assert_eq!(alone.effects, snapshot.effects);
}

#[test]
fn unknown_and_non_colour_tokens_are_errors_in_authored_form() {
    for (token, expected) in [
        ("Base.nope{20%}", "unknown variable `$Base.nope/20%`"),
        (
            "Base.pad{20%}",
            "token `$Base.pad/20%` must resolve to Color, got Float",
        ),
        ("Base.ink{20}", "unknown variable `Base.ink{20}`"),
        ("Base.ink{20%}{10%}", "malformed alpha"),
    ] {
        for place in ["fill", "stop", "text", "shadow", "bind"] {
            let mut doc = tokens();
            let mut node = NodeRecord {
                id: NodeId::new("n"),
                kind: NodeKind::Text,
                ..NodeRecord::default()
            };
            match place {
                "fill" => node.fills = vec![solid(token)],
                "stop" => node.fills = vec![gradient([token, "Base.ink"])],
                "shadow" => node.effects = vec![shadow(token)],
                "bind" => {
                    let fields = &mut node.variable_bindings.fields;
                    fields.insert("opacity".to_owned(), token.to_owned());
                }
                _ => {
                    let mut text = TextData::default();
                    text.default_style.color_token = Some(token.to_owned());
                    node.text = Some(text);
                }
            }
            add(&mut doc, node);
            let error = resolve_document_bindings(&doc, None)
                .expect_err(place)
                .to_string();
            assert!(error.contains(expected), "{place}: {error}");
        }
    }
    let mut doc = tokens();
    let theme = doc.collections.get_mut("Theme").unwrap();
    let soft = theme.variables.get_mut("soft").unwrap();
    soft.values_by_mode = BTreeMap::from([("light".to_owned(), alias("Base", "pad{50%}"))]);
    let error = resolve_tokens(&doc, None).expect_err("alias").to_string();
    assert!(error.contains("`$Base.pad/50%`"), "{error}");
    assert!(error.contains("must resolve to Color"), "{error}");
    assert!(!error.contains('{'), "{error}");
}

fn overriding(doc: &AkDesignDocument, key: &str, raw: &str) -> Result<VariableValue, String> {
    let value = parse_token_override_value(raw, None).map_err(|err| err.to_string())?;
    let overlay = ThemeOverlay {
        token_overrides: BTreeMap::from([(key.to_owned(), value)]),
        ..ThemeOverlay::default()
    };
    let merged = merge_theme_overlays_for_doc(doc, &[overlay]).map_err(|err| err.to_string())?;
    let found = resolve_token_ref(doc, "Theme.soft{50%}", Some(&merged), None);
    found.map_err(|err| err.to_string())
}

#[test]
fn an_override_value_may_be_an_alias_with_an_alpha() {
    let doc = tokens();
    for (raw, expected) in [
        ("#ff0000", 0.5),
        ("$Base.ink", 0.5),
        ("$Base/ink", 0.5),
        ("$Base.ink/20%", 0.1),
        ("$Base/ink/0.2", 0.1),
        ("$ink/20%", 0.1),
    ] {
        assert_eq!(
            overriding(&doc, "Theme.soft", raw),
            Ok(faded(expected, false)),
            "{raw}"
        );
    }
    let source = overriding(&doc, "Base.ink", "#00ff00");
    assert_eq!(source, Ok(faded(0.25, true)));

    let error = overriding(&doc, "Theme.soft", "$Base.ink/20").unwrap_err();
    assert!(error.contains("write `20%`"), "{error}");
    let error = overriding(&doc, "Theme.soft", "$Base.nope/20%").unwrap_err();
    assert!(error.contains("unknown variable"), "{error}");
    let error = overriding(&doc, "Theme.soft", "$Base.ink{20%}").unwrap_err();
    assert!(error.contains("cannot end in `{N%}`"), "{error}");
}

#[test]
fn a_variable_really_named_like_an_alpha_wins_over_one() {
    let mut doc = tokens();
    let base = doc.collections.get_mut("Base").unwrap();
    let (name, var) = make_var(
        "ink/20%",
        VariableType::Color,
        vec![("light", color("#00ff00"))],
        None,
    );
    base.variables.insert(name, var);
    let own = resolve_token_ref(&doc, "Base.ink/20%", None, None).expect("own");
    assert_eq!(own, faded(1.0, true));
    let found = resolve_token_ref(&doc, "Base.ink/20%{50%}", None, None).expect("faded");
    assert_eq!(found, faded(0.5, true));
    let through_override = overriding(&doc, "Theme.soft", "$Base.ink/20%");
    assert_eq!(through_override, Ok(faded(0.5, true)));
}

#[test]
fn exports_write_the_faded_colour_of_an_alias() {
    let doc = tokens();
    let resolved = resolve_tokens(&doc, None).expect("resolve");
    let half = ColorRgba {
        a: 0.5,
        ..hex("#ff0000")
    };
    for format in [
        TokenExportFormat::Css,
        TokenExportFormat::Tailwind,
        TokenExportFormat::Json,
    ] {
        let text = export_tokens(&doc, &resolved, format).expect("export");
        assert!(text.contains(&half.to_hex_string()), "{format}: {text}");
        assert!(!text.contains("ink{"), "{format}: {text}");
    }
    let mut raw = resolved.clone();
    raw.values
        .insert("Theme.soft".to_owned(), alias("Base", "ink{50%}"));
    for format in [TokenExportFormat::Dtcg, TokenExportFormat::Gpui] {
        let error = export_tokens(&doc, &raw, format)
            .expect_err("alias")
            .to_string();
        assert!(error.contains("`$ink/50%`"), "{error}");
    }
}

#[test]
fn a_faded_paint_whose_opacity_was_folded_has_no_ignored_opacity() {
    for (token, opacity, warns) in [
        ("Base.ink{10%}", 1.0, false),
        ("Base.ink", 1.0, false),
        ("Base.ink", 0.5, true),
    ] {
        let mut doc = scene();
        let node = doc.nodes.get_mut(&NodeId::new("box")).unwrap();
        node.fills = vec![Paint {
            opacity,
            ..solid(token)
        }];
        let instances = expand_scene(&doc, &NodeId::new("page")).expect("expand");
        let view = resolve_view_bindings_with_diagnostics(&doc, &instances, None);
        let (_, _, diagnostics) = view.expect("view");
        let is_warned = diagnostics
            .iter()
            .any(|diag| diag.code == "PaintOpacityIgnoredByVariableAlpha");
        assert_eq!(is_warned, warns, "{token} {opacity}");
    }
}
