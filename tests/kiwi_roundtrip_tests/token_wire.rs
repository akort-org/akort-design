//! Token wire-format Kiwi round-trip tests.
use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, NodeId, NodeKind, NodeRecord, PageMeta, Paint,
    PaintKind, SharedStyle, SharedStyleKind, SourceId, TextData, TextRun, TextStyle,
    VariableBindings, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, decode_binary_schema, decode_fig_container, decode_message,
    read_zip_archive,
};
use akort_design::traits::FigCompiler;

const INK_LIGHT: ColorRgba = rgb(0.125, 0.25, 0.375);
const INK_DARK: ColorRgba = rgb(0.875, 0.75, 0.625);
const ACCENT_LIGHT: ColorRgba = rgb(0.5, 0.0, 0.25);
const ACCENT_DARK: ColorRgba = rgb(0.0, 0.5, 1.0);
const LITERAL: ColorRgba = rgb(0.25, 1.0, 0.5);

const fn rgb(r: f32, g: f32, b: f32) -> ColorRgba {
    ColorRgba { r, g, b, a: 1.0 }
}

type Guid = (u32, u32);

fn variable(name: &str, light: VariableValue, dark: VariableValue) -> (String, VariableDef) {
    let var_type = match light {
        VariableValue::Color(_) => VariableType::Color,
        _ => VariableType::Float,
    };
    let def = VariableDef {
        name: name.to_owned(),
        var_type,
        values_by_mode: BTreeMap::from([("light".to_owned(), light), ("dark".to_owned(), dark)]),
        ..Default::default()
    };
    (name.to_owned(), def)
}

fn doc_with(nodes: Vec<NodeRecord>) -> AkDesignDocument {
    let page = NodeId::new("page-token");
    let mode = |id: &str| VariableMode {
        id: id.to_owned(),
        name: id.to_owned(),
    };
    let mut doc = AkDesignDocument {
        name: "Token Wire".to_owned(),
        version: 1,
        ..Default::default()
    };
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "light".to_owned(),
            modes: vec![mode("light"), mode("dark")],
            variables: BTreeMap::from([
                variable(
                    "ink",
                    VariableValue::Color(INK_LIGHT),
                    VariableValue::Color(INK_DARK),
                ),
                variable(
                    "accent",
                    VariableValue::Color(ACCENT_LIGHT),
                    VariableValue::Color(ACCENT_DARK),
                ),
                variable("a", VariableValue::Float(4.0), VariableValue::Float(6.0)),
                variable("b", VariableValue::Float(8.0), VariableValue::Float(12.0)),
            ]),
        },
    );
    let mut roots = Vec::new();
    for mut node in nodes {
        match node.parent.clone() {
            Some(parent) => doc
                .nodes
                .get_mut(&parent)
                .expect("parent listed first")
                .children
                .push(node.id.clone()),
            None => {
                node.parent = Some(page.clone());
                roots.push(node.id.clone());
            }
        }
        doc.nodes.insert(node.id.clone(), node);
    }
    doc.pages.push(PageMeta {
        id: page,
        name: "Page 1".to_owned(),
        background: None,
        background_token: None,
        root_children: roots,
    });
    doc
}

fn node(id: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        source_id: Some(SourceId::new(id).expect("source id")),
        kind,
        name: id.to_owned(),
        width: 120.0,
        height: 40.0,
        ..Default::default()
    }
}

fn style(color: Option<ColorRgba>, token: Option<&str>) -> TextStyle {
    TextStyle {
        color,
        color_token: token.map(str::to_owned),
        ..Default::default()
    }
}

fn text_node(id: &str, default_style: TextStyle, spans: &[TextStyle]) -> NodeRecord {
    NodeRecord {
        text: Some(TextData {
            content: "abcdefgh".to_owned(),
            default_style,
            runs: spans
                .iter()
                .enumerate()
                .map(|(i, style)| TextRun {
                    start: i,
                    end: i + 1,
                    style: style.clone(),
                })
                .collect(),
            ..Default::default()
        }),
        ..node(id, NodeKind::Text)
    }
}

fn solid(color: ColorRgba, token: Option<&str>) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color,
            token_ref: token.map(str::to_owned),
        },
        ..Paint::default()
    }
}

fn compile(doc: &AkDesignDocument) -> Vec<u8> {
    KiwiFigCompiler::new()
        .compile_fig(doc, &AssetStore::new(), None)
        .expect("compile fig")
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new()
        .import_fig(fig)
        .expect("import fig")
        .0
}

struct Wire(Vec<KiwiValue>);

impl Wire {
    fn decode(fig: &[u8]) -> Self {
        let zip = read_zip_archive(fig).expect("read fig zip");
        let container = decode_fig_container(&zip["canvas.fig"]).expect("decode canvas.fig");
        let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
        let msg = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
        Self(
            msg.field("nodeChanges")
                .and_then(KiwiValue::as_array)
                .expect("nodeChanges")
                .to_vec(),
        )
    }

    fn named(&self, name: &str) -> &KiwiValue {
        self.0
            .iter()
            .find(|nc| nc.field("name").and_then(KiwiValue::as_str) == Some(name))
            .unwrap_or_else(|| panic!("node change `{name}`"))
    }

    fn variable_name(&self, guid: Guid) -> &str {
        self.0
            .iter()
            .filter(|nc| nc.field("type").and_then(KiwiValue::as_str) == Some("VARIABLE"))
            .find(|nc| nc.field("guid").map(guid_of) == Some(guid))
            .and_then(|nc| nc.field("name"))
            .and_then(KiwiValue::as_str)
            .expect("variable with that guid")
    }

    /// First paint of `owner` as (colour, bound variable name).
    fn first_paint(&self, owner: &KiwiValue) -> Option<(ColorRgba, Option<&str>)> {
        let paint = owner
            .field("fillPaints")
            .and_then(KiwiValue::as_array)?
            .first()?;
        let color = paint.field("color").expect("solid colour");
        let channel = |name: &str| {
            color
                .field(name)
                .and_then(KiwiValue::as_f32)
                .expect("colour channel")
        };
        let rgba = ColorRgba {
            r: channel("r"),
            g: channel("g"),
            b: channel("b"),
            a: channel("a"),
        };
        let token = paint
            .field("colorVar")
            .map(|var| self.variable_name(alias_guid(var)));
        Some((rgba, token))
    }

    fn spans(&self, name: &str) -> Vec<Option<(ColorRgba, Option<&str>)>> {
        self.named(name)
            .field("textData")
            .and_then(|td| td.field("styleOverrideTable"))
            .and_then(KiwiValue::as_array)
            .expect("styleOverrideTable")
            .iter()
            .map(|entry| self.first_paint(entry))
            .collect()
    }

    fn bindings(&self, name: &str) -> Vec<(String, String)> {
        self.named(name)
            .field("variableConsumptionMap")
            .and_then(|map| map.field("entries"))
            .and_then(KiwiValue::as_array)
            .expect("variableConsumptionMap entries")
            .iter()
            .map(|entry| {
                let field = entry
                    .field("variableField")
                    .and_then(KiwiValue::as_str)
                    .expect("variableField");
                let data = entry.field("variableData").expect("variableData");
                (
                    field.to_owned(),
                    self.variable_name(alias_guid(data)).to_owned(),
                )
            })
            .collect()
    }
}

fn guid_of(value: &KiwiValue) -> Guid {
    let part = |name: &str| {
        value
            .field(name)
            .and_then(KiwiValue::as_u32)
            .expect("guid part")
    };
    (part("sessionID"), part("localID"))
}

fn alias_guid(data: &KiwiValue) -> Guid {
    data.field("value")
        .and_then(|value| value.field("alias"))
        .and_then(|alias| alias.field("guid"))
        .map(guid_of)
        .expect("alias guid")
}

/// Re-exports an imported document both verbatim and with every node edited.
fn re_exports(fig: &[u8]) -> [Wire; 2] {
    let untouched = import(fig);
    let mut edited = untouched.clone();
    for node in edited.nodes.values_mut() {
        node.opacity = 0.5;
    }
    [
        Wire::decode(&compile(&untouched)),
        Wire::decode(&compile(&edited)),
    ]
}

#[test]
fn token_only_text_exports_resolved_colour_and_survives_reimport() {
    let mut bound = text_node("text.bound", style(None, None), &[]);
    bound.variable_bindings = VariableBindings {
        fields: BTreeMap::from([("fill".to_owned(), "$Theme.ink".to_owned())]),
    };
    let mut filled = text_node("text.fill", style(None, None), &[]);
    filled.fills = vec![solid(INK_LIGHT, Some("Theme.ink"))];
    let doc = doc_with(vec![
        text_node("text.token", style(None, Some("$Theme.ink")), &[]),
        text_node("text.plain", style(None, None), &[]),
        bound,
        filled,
    ]);
    let fig = compile(&doc);
    let wire = Wire::decode(&fig);
    let expected = Some((INK_LIGHT, Some("ink")));
    for name in ["text.token", "text.bound", "text.fill"] {
        assert_eq!(wire.first_paint(wire.named(name)), expected, "{name}");
        assert_eq!(
            wire.named(name).field("fillPaints"),
            wire.named("text.fill").field("fillPaints"),
            "{name}"
        );
    }
    let black = Some((ColorRgba::default(), None));
    assert_eq!(wire.first_paint(wire.named("text.plain")), black);

    let imported = import(&fig);
    let record = &imported.nodes[&NodeId::new("text.token")];
    assert_eq!(record.fills, vec![solid(INK_LIGHT, Some("Theme/ink"))]);
    let text = record.text.as_ref().expect("text");
    assert_eq!(text.default_style.color, Some(INK_LIGHT));
    assert_eq!(text.default_style.color_token.as_deref(), Some("Theme/ink"));
    for again in re_exports(&fig) {
        assert_eq!(again.first_paint(again.named("text.token")), expected);
    }
}

#[test]
fn ancestor_pinned_mode_selects_the_concrete_colour() {
    let pinned = |id: &str, parent: Option<&str>, mode: &str| NodeRecord {
        parent: parent.map(NodeId::new),
        pinned_modes: BTreeMap::from([("Theme".to_owned(), mode.to_owned())]),
        ..node(id, NodeKind::Frame)
    };
    let mut label = text_node(
        "label",
        style(None, Some("Theme.ink")),
        &[style(None, Some("Theme.accent"))],
    );
    label.parent = Some(NodeId::new("inner"));
    let mut outer_label = text_node("outer.label", style(None, Some("Theme.ink")), &[]);
    outer_label.parent = Some(NodeId::new("outer"));
    let doc = doc_with(vec![
        pinned("outer", None, "light"),
        pinned("inner", Some("outer"), "dark"),
        label,
        outer_label,
    ]);
    let wire = Wire::decode(&compile(&doc));
    assert_eq!(
        wire.first_paint(wire.named("label")),
        Some((INK_DARK, Some("ink")))
    );
    assert_eq!(
        wire.spans("label"),
        vec![Some((ACCENT_DARK, Some("accent")))]
    );
    assert_eq!(
        wire.first_paint(wire.named("outer.label")),
        Some((INK_LIGHT, Some("ink")))
    );
}

#[test]
fn spans_override_only_when_they_differ_from_the_default_paint() {
    let doc = doc_with(vec![
        text_node(
            "by.token",
            style(None, Some("$Theme.ink")),
            &[
                style(None, Some("Theme.accent")),
                style(None, Some("Theme/ink")),
                style(Some(INK_LIGHT), None),
                style(Some(LITERAL), None),
                style(None, None),
            ],
        ),
        text_node(
            "by.literal",
            style(Some(LITERAL), None),
            &[style(Some(LITERAL), None), style(Some(INK_LIGHT), None)],
        ),
        text_node(
            "no.default",
            style(None, None),
            &[style(Some(ColorRgba::default()), None)],
        ),
    ]);
    let fig = compile(&doc);
    let by_token = [
        Some((ACCENT_LIGHT, Some("accent"))),
        None,
        Some((INK_LIGHT, None)),
        Some((LITERAL, None)),
    ];
    let wire = Wire::decode(&fig);
    let spans = wire.spans("by.token");
    assert_eq!(spans[..4], by_token);
    assert_eq!(spans[4], None);
    assert_eq!(
        wire.spans("by.literal"),
        vec![None, Some((INK_LIGHT, None))]
    );
    assert_eq!(
        wire.spans("no.default"),
        vec![None],
        "the text itself is black"
    );

    let imported = import(&fig);
    let runs = &imported.nodes[&NodeId::new("by.token")]
        .text
        .as_ref()
        .expect("text")
        .runs;
    let colors: Vec<_> = runs
        .iter()
        .take(4)
        .map(|run| (run.style.color, run.style.color_token.as_deref()))
        .collect();
    assert_eq!(
        colors,
        vec![
            (Some(ACCENT_LIGHT), Some("Theme/accent")),
            (Some(INK_LIGHT), Some("Theme/ink")),
            (Some(INK_LIGHT), None),
            (Some(LITERAL), None),
        ]
    );
    for again in re_exports(&fig) {
        assert_eq!(again.spans("by.token")[..4], by_token);
        assert_eq!(
            again.spans("by.literal"),
            vec![None, Some((INK_LIGHT, None))]
        );
    }
}

#[test]
fn shared_styles_supply_the_default_text_paint() {
    let mut heading = text_node("heading", style(None, None), &[]);
    heading.style_refs = BTreeMap::from([("text".to_owned(), "@Heading".to_owned())]);
    heading.pinned_modes = BTreeMap::from([("Theme".to_owned(), "dark".to_owned())]);
    let mut painted = text_node("painted", style(None, None), &[]);
    painted.style_refs = BTreeMap::from([("fill".to_owned(), "@Brand".to_owned())]);
    let mut rebound = painted.clone();
    rebound.id = NodeId::new("rebound");
    rebound.source_id = Some(SourceId::new("rebound").expect("source id"));
    rebound.name = "rebound".to_owned();
    rebound
        .variable_bindings
        .fields
        .insert("fill".to_owned(), "Theme.accent".to_owned());
    let mut doc = doc_with(vec![heading, painted, rebound]);
    doc.styles.insert(
        "Heading".to_owned(),
        SharedStyle {
            name: "Heading".to_owned(),
            kind: SharedStyleKind::Text,
            text_style: Some(style(None, Some("Theme.ink"))),
            ..Default::default()
        },
    );
    doc.styles.insert(
        "Brand".to_owned(),
        SharedStyle {
            name: "Brand".to_owned(),
            kind: SharedStyleKind::Paint,
            paints: vec![solid(LITERAL, None)],
            ..Default::default()
        },
    );
    let wire = Wire::decode(&compile(&doc));
    let paint = |name: &str| wire.first_paint(wire.named(name));
    assert_eq!(paint("Heading"), Some((INK_LIGHT, Some("ink"))));
    assert_eq!(paint("heading"), Some((INK_DARK, Some("ink"))));
    assert_eq!(paint("painted"), Some((LITERAL, None)));
    assert_eq!(paint("rebound"), Some((ACCENT_LIGHT, Some("accent"))));
}

#[test]
fn unresolvable_token_only_colour_fails_the_export() {
    for token in ["Theme.missing", "Theme.a"] {
        let as_default = text_node("broken", style(None, Some(token)), &[]);
        let as_span = text_node("broken", style(None, None), &[style(None, Some(token))]);
        for node in [as_default, as_span] {
            let err = KiwiFigCompiler::new()
                .compile_fig(&doc_with(vec![node]), &AssetStore::new(), None)
                .expect_err("token must not fall back to black")
                .to_string();
            assert!(err.contains("broken") && err.contains(token), "{err}");
        }
    }
}

#[test]
fn shorthand_bindings_expand_on_the_wire_and_after_reimport() {
    const TL: &str = "RECTANGLE_TOP_LEFT_CORNER_RADIUS";
    const TR: &str = "RECTANGLE_TOP_RIGHT_CORNER_RADIUS";
    const BR: &str = "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS";
    const BL: &str = "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS";
    const PT: &str = "STACK_PADDING_TOP";
    const PR: &str = "STACK_PADDING_RIGHT";
    const PB: &str = "STACK_PADDING_BOTTOM";
    const PL: &str = "STACK_PADDING_LEFT";
    type Pairs = &'static [(&'static str, &'static str)];
    let cases: &[(Pairs, Pairs)] = &[
        (
            &[("corner_radii", "a")],
            &[(TL, "a"), (TR, "a"), (BR, "a"), (BL, "a")],
        ),
        (
            &[("radius", "a")],
            &[(TL, "a"), (TR, "a"), (BR, "a"), (BL, "a")],
        ),
        (
            &[("corner_radii", "a"), ("top_left_radius", "b")],
            &[(TL, "b"), (TR, "a"), (BR, "a"), (BL, "a")],
        ),
        (&[("corner_radius", "a")], &[("CORNER_RADIUS", "a")]),
        (
            &[("padding", "a")],
            &[(PT, "a"), (PR, "a"), (PB, "a"), (PL, "a")],
        ),
        (&[("padding_x", "a")], &[(PL, "a"), (PR, "a")]),
        (&[("padding_y", "a")], &[(PT, "a"), (PB, "a")]),
        (
            &[("padding", "a"), ("padding_left", "b")],
            &[(PT, "a"), (PR, "a"), (PB, "a"), (PL, "b")],
        ),
        (&[("padding.left", "b")], &[(PL, "b")]),
        (&[("size", "a")], &[("WIDTH", "a"), ("HEIGHT", "a")]),
        (
            &[("size", "a"), ("width", "b")],
            &[("WIDTH", "b"), ("HEIGHT", "a")],
        ),
        (
            &[("gap", "a"), ("opacity", "b")],
            &[("STACK_SPACING", "a"), ("OPACITY", "b-opacity-percent")],
        ),
    ];
    let ir_name = |wire: &str| match wire {
        TL => "top_left_radius",
        TR => "top_right_radius",
        BR => "bottom_right_radius",
        BL => "bottom_left_radius",
        PT => "padding_top",
        PR => "padding_right",
        PB => "padding_bottom",
        PL => "padding_left",
        "CORNER_RADIUS" => "corner_radius",
        "WIDTH" => "width",
        "HEIGHT" => "height",
        "STACK_SPACING" => "gap",
        "OPACITY" => "opacity",
        other => panic!("unexpected wire field {other}"),
    };
    let nodes = cases
        .iter()
        .enumerate()
        .map(|(i, (bindings, _))| {
            let mut frame = node(&format!("case.n{i}"), NodeKind::Frame);
            frame.variable_bindings.fields = bindings
                .iter()
                .map(|(key, var)| ((*key).to_owned(), format!("$Theme.{var}")))
                .collect();
            frame
        })
        .collect();
    let fig = compile(&doc_with(nodes));
    let wire = Wire::decode(&fig);
    let imported = import(&fig);
    let again = re_exports(&fig);
    for (i, (bindings, expected)) in cases.iter().enumerate() {
        let name = format!("case.n{i}");
        let on_wire: Vec<(String, String)> = expected
            .iter()
            .map(|(field, var)| ((*field).to_owned(), (*var).to_owned()))
            .collect();
        assert_eq!(wire.bindings(&name), on_wire, "{bindings:?}");
        let in_ir: BTreeMap<String, String> = expected
            .iter()
            .map(|(field, var)| {
                let var = var.trim_end_matches("-opacity-percent");
                (ir_name(field).to_owned(), format!("Theme/{var}"))
            })
            .collect();
        assert_eq!(
            imported.nodes[&NodeId::new(name.as_str())]
                .variable_bindings
                .fields,
            in_ir,
            "{bindings:?}"
        );
        // Re-import keys the bindings by IR name, so only the entry order may change.
        let mut sorted = on_wire;
        sorted.sort();
        for second in &again {
            let mut entries = second.bindings(&name);
            entries.sort();
            assert_eq!(entries, sorted, "{bindings:?}");
        }
    }
}
