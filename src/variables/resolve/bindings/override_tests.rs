use super::*;
use crate::ir::{
    AutoLayout, LayerFontOverride, LayerPaddingOverride, LayerSpacingOverride, SharedStyle,
    SharedStyleKind, SourceId, Stroke, TextData, VariableCollection, VariableDef, VariableMode,
    VariableType,
};
use crate::scene::expand_subtree;

const TOKENS: [(&str, f32); 4] = [("pad", 16.0), ("side", 20.0), ("gap", 6.0), ("weight", 3.0)];

fn node(id: &str, kind: NodeKind, children: &[&str], bindings: &[(&str, &str)]) -> NodeRecord {
    let mut node = NodeRecord {
        id: NodeId::new(id),
        kind,
        children: children.iter().map(|child| NodeId::new(*child)).collect(),
        ..NodeRecord::default()
    };
    node.variable_bindings.fields = bindings
        .iter()
        .map(|(key, token)| ((*key).to_owned(), format!("$m.{token}")))
        .collect();
    node
}

fn instance(id: &str, component: &str, overrides: Vec<InstanceOverride>) -> NodeRecord {
    NodeRecord {
        component_id: Some(NodeId::new(component)),
        instance_overrides: overrides,
        ..node(id, NodeKind::Instance, &[], &[])
    }
}

fn layer(path: &str, layer: LayerOverride) -> InstanceOverride {
    InstanceOverride {
        target_path: path.to_owned(),
        value: OverrideValue::Layer(Box::new(layer)),
    }
}

fn clear(path: &str) -> InstanceOverride {
    InstanceOverride {
        target_path: path.to_owned(),
        value: OverrideValue::Fills(Vec::new()),
    }
}

fn document(nodes: impl IntoIterator<Item = NodeRecord>) -> AkDesignDocument {
    let variable = |name: &str, value: f32| VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Float,
        values_by_mode: BTreeMap::from([("base".to_owned(), VariableValue::Float(value))]),
        ..VariableDef::default()
    };
    let collection = VariableCollection {
        name: "m".to_owned(),
        default_mode: "base".to_owned(),
        modes: vec![VariableMode {
            id: "base".to_owned(),
            name: "base".to_owned(),
        }],
        variables: TOKENS
            .iter()
            .map(|(name, value)| ((*name).to_owned(), variable(name, *value)))
            .collect(),
    };
    let style = SharedStyle {
        name: "surface".to_owned(),
        kind: SharedStyleKind::Paint,
        ..SharedStyle::default()
    };
    AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        collections: BTreeMap::from([("m".to_owned(), collection)]),
        styles: BTreeMap::from([("surface".to_owned(), style)]),
        ..AkDesignDocument::default()
    }
}

type Values = Vec<(String, f32)>;

fn values_at(bindings: &ResolvedBindings, occ: &str) -> Values {
    let props = bindings.node_values.get(&OccurrenceId::new(occ));
    let float = |value: &VariableValue| match value {
        VariableValue::Float(v) => *v,
        other => unreachable!("only floats are bound, got {other:?}"),
    };
    props
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), float(value)))
        .collect()
}

/// The values at `occ` from the document path and from the expanded view of `root`.
fn both_paths(doc: &AkDesignDocument, root: &str, occ: &str) -> [Values; 2] {
    let (_, from_doc) = resolve_document_bindings(doc, None).expect("document bindings");
    let instances = expand_subtree(doc, &NodeId::new(root)).expect("expand");
    let (_, from_view) = resolve_view_bindings(doc, &instances, None).expect("view bindings");
    [values_at(&from_doc, occ), values_at(&from_view, occ)]
}

fn values(expected: &[(&str, f32)]) -> Values {
    expected
        .iter()
        .map(|(k, v)| ((*k).to_owned(), *v))
        .collect()
}

fn left_padding() -> LayerOverride {
    LayerOverride {
        padding: Some(LayerPaddingOverride {
            left: Some(1.0),
            ..LayerPaddingOverride::default()
        }),
        ..LayerOverride::default()
    }
}

#[test]
fn layer_beats_the_master_binding_field_by_field() {
    let restyle = LayerOverride {
        stroke_weight: Some(9.0),
        spacing: Some(LayerSpacingOverride {
            gap: Some(2.0),
            counter_axis: None,
        }),
        ..LayerOverride::default()
    };
    let master = [
        ("STACK_COUNTER_SPACING", "side"),
        ("STACK_SPACING", "gap"),
        ("borderTopWeight", "weight"),
        ("opacity", "weight"),
        ("stroke_weight", "weight"),
    ];
    let mut row = node("row", NodeKind::Frame, &[], &master);
    row.auto_layout = Some(AutoLayout::default());
    row.strokes = vec![Stroke::default()];
    let doc = document([
        node("c", NodeKind::Component, &["row"], &[]),
        row,
        instance("i", "c", vec![layer("row", restyle)]),
    ]);
    let kept = values(&[("STACK_COUNTER_SPACING", 20.0), ("opacity", 3.0)]);
    assert_eq!(both_paths(&doc, "i", "i/row"), [kept.clone(), kept]);
    let (_, bindings) = resolve_document_bindings(&doc, None).expect("document bindings");
    assert_eq!(values_at(&bindings, "row").len(), 5, "the master is intact");
}

#[test]
fn partly_overridden_padding_shorthand_keeps_driving_the_other_sides() {
    let master = [("padding", "pad"), ("paddingX", "side")];
    let mut row = node("row", NodeKind::Frame, &[], &master);
    row.auto_layout = Some(AutoLayout::default());
    let doc = document([
        node("c", NodeKind::Component, &["row"], &[]),
        row,
        instance("i", "c", vec![layer("row", left_padding())]),
    ]);
    let kept = values(&[
        ("padding_bottom", 16.0),
        ("padding_right", 20.0),
        ("padding_top", 16.0),
    ]);
    assert_eq!(both_paths(&doc, "i", "i/row"), [kept.clone(), kept]);
}

#[test]
fn layout_gate_counts_the_layout_of_a_nested_component() {
    for has_layout in [true, false] {
        let mut icon = node("icon", NodeKind::Component, &[], &[("padding_left", "pad")]);
        icon.auto_layout = has_layout.then(AutoLayout::default);
        let doc = document([
            icon,
            node("c", NodeKind::Component, &["slot"], &[]),
            instance("slot", "icon", Vec::new()),
            instance("i", "c", vec![layer("slot", left_padding())]),
        ]);
        let kept: &[(&str, f32)] = if has_layout {
            &[]
        } else {
            &[("padding_left", 16.0)]
        };
        let kept = values(kept);
        assert_eq!(both_paths(&doc, "i", "i/slot"), [kept.clone(), kept]);
    }
}

#[test]
fn font_values_are_dropped_only_from_text() {
    let font = LayerOverride {
        font: Some(LayerFontOverride {
            size: Some(12.0),
            ..LayerFontOverride::default()
        }),
        ..LayerOverride::default()
    };
    let bound = [("font_size", "pad"), ("line_height", "side")];
    let mut text = node("text", NodeKind::Text, &[], &bound);
    text.text = Some(TextData::default());
    let doc = document([
        node("c", NodeKind::Component, &["text", "box"], &[]),
        text,
        node("box", NodeKind::Frame, &[], &bound),
        instance(
            "i",
            "c",
            vec![layer("text", font.clone()), layer("box", font)],
        ),
    ]);
    let kept = values(&[("line_height", 20.0)]);
    assert_eq!(both_paths(&doc, "i", "i/text"), [kept.clone(), kept]);
    let all = values(&[("font_size", 16.0), ("line_height", 20.0)]);
    assert_eq!(both_paths(&doc, "i", "i/box"), [all.clone(), all]);
}

#[test]
fn root_clear_drops_fill_values_and_styles_of_the_instance_only() {
    let master = [("fill", "pad"), ("opacity", "weight")];
    let styled = |mut node: NodeRecord| {
        node.style_refs = BTreeMap::from([("fill".to_owned(), "surface".to_owned())]);
        node
    };
    for (component, target) in [("c", "c"), ("c", "c.source"), ("set", "set"), ("set", "c")] {
        let mut comp = styled(node("c", NodeKind::Component, &["leaf"], &master));
        comp.source_id = Some(SourceId::new("c.source").expect("source id"));
        let mut inst = styled(instance("i", component, vec![clear(target)]));
        inst.variable_bindings = comp.variable_bindings.clone();
        let doc = document([
            node("set", NodeKind::ComponentSet, &["c"], &[]),
            comp,
            styled(node("leaf", NodeKind::Frame, &[], &[("fill", "pad")])),
            inst,
        ]);
        let kept = values(&[("opacity", 3.0)]);
        let got = both_paths(&doc, "i", "i");
        assert_eq!(got, [kept.clone(), kept], "{component} {target}");

        let (_, bindings) = resolve_document_bindings(&doc, None).expect("document bindings");
        let styles = |occ: &str| bindings.resolved_styles.get(&OccurrenceId::new(occ));
        assert_eq!(styles("i"), None, "{component} {target}");
        if component == "c" {
            assert_eq!(values_at(&bindings, "i/leaf"), values(&[("fill", 16.0)]));
            assert!(styles("i/leaf").is_some());
        }
    }
}
