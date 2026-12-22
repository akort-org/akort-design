use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, InstanceOverride, LayerOverride, LayerPaddingOverride,
    LayerSizingOverride, LayerSpacingOverride, LayoutMode, NodeId, NodeKind, NodeRecord,
    OverrideValue, Padding, Paint, PaintKind, PropertyValue, SizingMode, SourceId, Stroke,
    StrokeWeights,
};
use crate::scene::expand_subtree;

const RED: &str = "#ff0000";
const GREEN: &str = "#00ff00";
const BLUE: &str = "#0000ff";

fn paint(hex: &str) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex(hex).expect("hex"),
            token_ref: None,
        },
        ..Paint::default()
    }
}

fn node(id: &str, kind: NodeKind, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        kind,
        children: children.iter().map(|child| NodeId::new(*child)).collect(),
        ..NodeRecord::default()
    }
}

fn instance(id: &str, component: &str, overrides: Vec<InstanceOverride>) -> NodeRecord {
    NodeRecord {
        component_id: Some(NodeId::new(component)),
        instance_overrides: overrides,
        ..node(id, NodeKind::Instance, &[])
    }
}

fn stated(path: &str, value: OverrideValue) -> InstanceOverride {
    InstanceOverride {
        target_path: path.to_owned(),
        value,
    }
}

fn fills(path: &str, hexes: &[&str]) -> InstanceOverride {
    let paints = hexes.iter().map(|hex| paint(hex)).collect();
    stated(path, OverrideValue::Fills(paints))
}

fn layer(path: &str, layer: LayerOverride) -> InstanceOverride {
    stated(path, OverrideValue::Layer(Box::new(layer)))
}

fn size_prop(path: &str, value: &str) -> InstanceOverride {
    let value = PropertyValue::String(value.to_owned());
    stated(path, OverrideValue::Property(value))
}

fn bind(node: &mut NodeRecord, bindings: &[(&str, &str)]) {
    for (key, token) in bindings {
        let fields = &mut node.variable_bindings.fields;
        fields.insert((*key).to_owned(), (*token).to_owned());
    }
}

/// A component with every kind of fill, whose only child has a fill of its own.
fn filled(id: &str, leaf: &str, hex: &str) -> [NodeRecord; 2] {
    let mut component = node(id, NodeKind::Component, &[leaf]);
    component.fills = vec![paint(hex)];
    let style = ("fill".to_owned(), "surface".to_owned());
    component.style_refs = BTreeMap::from([style]);
    bind(&mut component, &[("fill", "t.fill"), ("opacity", "t.dim")]);
    component.strokes = vec![Stroke {
        paint: paint(hex),
        weight: 2.0,
        ..Stroke::default()
    }];
    let mut child = node(leaf, NodeKind::Rectangle, &[]);
    child.fills = vec![paint(GREEN)];
    bind(&mut child, &[("fill", "t.leaf")]);
    [component, child]
}

fn expand(nodes: impl IntoIterator<Item = NodeRecord>, root: &str) -> BTreeMap<String, NodeRecord> {
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    };
    expand_subtree(&doc, &NodeId::new(root))
        .expect("expand")
        .into_iter()
        .map(|(occ, exp)| (occ.as_str().to_owned(), exp.effective_node))
        .collect()
}

/// `o` is an instance of `w`, which holds `inner` as `i`.
fn nested(
    mut nodes: Vec<NodeRecord>,
    inner: NodeRecord,
    outer: Vec<InstanceOverride>,
) -> BTreeMap<String, NodeRecord> {
    nodes.push(node("w", NodeKind::Component, &["i"]));
    nodes.push(inner);
    nodes.push(instance("o", "w", outer));
    expand(nodes, "o")
}

fn bound(node: &NodeRecord) -> Vec<(&str, &str)> {
    let fields = &node.variable_bindings.fields;
    fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

fn assert_cleared(root: &NodeRecord) {
    assert!(root.fills.is_empty(), "{:?}", root.fills);
    assert!(root.style_refs.is_empty(), "{:?}", root.style_refs);
    assert_eq!(bound(root), [("opacity", "t.dim")]);
    assert_eq!(root.strokes.len(), 1, "only the fills are cleared");
}

#[test]
fn component_target_clears_the_root_and_nothing_inside() {
    for target in ["c", "c.source"] {
        let mut nodes = Vec::from(filled("c", "leaf", RED));
        nodes[0].source_id = Some(SourceId::new("c.source").expect("source id"));
        nodes.push(instance("i", "c", vec![fills(target, &[])]));
        let view = expand(nodes, "i");
        assert_cleared(&view["i"]);
        assert_eq!(view["i/leaf"].fills, [paint(GREEN)]);
        assert_eq!(bound(&view["i/leaf"]), [("fill", "t.leaf")]);
    }
}

#[test]
fn root_clear_removes_the_instances_own_fill_too() {
    let mut inst = instance("i", "c", vec![fills("c", &[])]);
    inst.fills = vec![paint(BLUE)];
    bind(&mut inst, &[("fills[0].color", "t.own")]);
    let view = expand(filled("c", "leaf", RED).into_iter().chain([inst]), "i");
    assert_cleared(&view["i"]);
}

fn component_set() -> Vec<NodeRecord> {
    let mut nodes = vec![node("set", NodeKind::ComponentSet, &["sm", "lg"])];
    nodes.extend(filled("sm", "sm-leaf", RED));
    nodes.extend(filled("lg", "lg-leaf", BLUE));
    for (index, name) in [(1, "size=sm"), (3, "size=lg")] {
        nodes[index].name = name.to_owned();
    }
    nodes
}

#[test]
fn component_set_and_selected_variant_both_name_the_root() {
    for target in ["set", "lg"] {
        let mut nodes = component_set();
        let own = vec![size_prop("size", "lg"), fills(target, &[])];
        nodes.push(instance("i", "set", own));
        let view = expand(nodes, "i");
        assert_cleared(&view["i"]);
        assert_eq!(view["i/lg-leaf"].fills, [paint(GREEN)]);
    }
    let mut nodes = component_set();
    nodes.push(instance("i", "set", vec![fills("lg", &[])]));
    let view = expand(nodes, "i");
    assert_eq!(view["i"].fills, [paint(RED)], "`lg` is not shown");
}

#[test]
fn root_clear_survives_an_outer_variant_change() {
    let inner = instance("i", "set", vec![fills("sm", &[])]);
    let view = nested(component_set(), inner, vec![size_prop("i/size", "lg")]);
    assert_cleared(&view["o/i"]);
    assert!(view.contains_key("o/i/lg-leaf"));
}

#[test]
fn outer_fills_win_over_the_local_root_fills() {
    let component = || Vec::from(filled("c", "leaf", RED));
    let clear = || instance("i", "c", vec![fills("c", &[])]);
    for target in ["i", "i/c"] {
        let view = nested(component(), clear(), vec![fills(target, &[BLUE])]);
        assert_eq!(view["o/i"].fills, [paint(BLUE)], "{target}");
        assert_eq!(view["o/i/leaf"].fills, [paint(GREEN)]);
    }
    let blue = instance("i", "c", vec![fills("c", &[BLUE])]);
    let view = nested(component(), blue, vec![fills("i/c", &[])]);
    assert_cleared(&view["o/i"]);
    let view = nested(component(), clear(), Vec::new());
    assert_cleared(&view["o/i"]);
}

#[test]
fn swapping_the_component_forgets_the_root_clear() {
    let mut nodes = Vec::from(filled("c", "leaf", RED));
    nodes.extend(filled("d", "d-leaf", BLUE));
    let inner = instance("i", "c", vec![fills("c", &[])]);
    let swap = OverrideValue::ComponentSwap(NodeId::new("d"));
    let view = nested(nodes, inner, vec![stated("i", swap)]);
    assert_eq!(view["o/i"].fills, [paint(BLUE)]);
}

fn laid_out() -> NodeRecord {
    NodeRecord {
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 6.0,
            padding: Padding::uniform(10.0),
            ..AutoLayout::default()
        }),
        layout_sizing_h: SizingMode::Hug,
        height: 40.0,
        strokes: vec![Stroke {
            paint: paint(RED),
            weight: 2.0,
            ..Stroke::default()
        }],
        stroke_weights: Some(StrokeWeights {
            top: 3.0,
            ..StrokeWeights::default()
        }),
        ..node("c", NodeKind::Component, &[])
    }
}

fn restyle() -> LayerOverride {
    LayerOverride {
        stroke_weight: Some(5.0),
        padding: Some(LayerPaddingOverride {
            left: Some(0.0),
            ..LayerPaddingOverride::default()
        }),
        sizing: Some(LayerSizingOverride {
            horizontal: Some(SizingMode::Fill),
            vertical: None,
        }),
        ..LayerOverride::default()
    }
}

#[test]
fn layer_on_a_nested_instance_beats_component_literals() {
    let plain = nested(vec![laid_out()], instance("i", "c", Vec::new()), Vec::new());
    let mut want = plain["o/i"].clone();
    assert_eq!(want.strokes[0].weight, 2.0);
    want.strokes[0].weight = 5.0;
    want.stroke_weights = None;
    want.auto_layout.as_mut().expect("layout").padding.left = 0.0;
    want.layout_sizing_h = SizingMode::Fill;
    let overrides = vec![layer("i", restyle())];
    let view = nested(vec![laid_out()], instance("i", "c", Vec::new()), overrides);
    assert_eq!(view["o/i"], want, "unstated fields still inherit");
}

#[test]
fn layer_on_a_nested_instance_beats_component_bindings() {
    let mut component = laid_out();
    let tokens = [
        ("BORDER_TOP_WEIGHT", "t.border"),
        ("gap", "t.gap"),
        ("padding", "t.pad"),
        ("stroke_weight", "t.stroke"),
    ];
    bind(&mut component, &tokens);
    let inner = || instance("i", "c", Vec::new());
    let view = nested(vec![component.clone()], inner(), Vec::new());
    assert_eq!(bound(&view["o/i"]), tokens);

    let view = nested(
        vec![component.clone()],
        inner(),
        vec![layer("i", restyle())],
    );
    let sides = [
        ("gap", "t.gap"),
        ("padding_bottom", "t.pad"),
        ("padding_right", "t.pad"),
        ("padding_top", "t.pad"),
    ];
    assert_eq!(bound(&view["o/i"]), sides);
    assert_eq!(view["o/i"].strokes[0].weight, 5.0);

    let gap = LayerOverride {
        spacing: Some(LayerSpacingOverride {
            gap: Some(1.0),
            counter_axis: None,
        }),
        ..LayerOverride::default()
    };
    let view = nested(vec![component], inner(), vec![layer("i", gap)]);
    let kept = [tokens[0], tokens[2], tokens[3]];
    assert_eq!(bound(&view["o/i"]), kept);
    assert_eq!(view["o/i"].auto_layout.as_ref().expect("layout").gap, 1.0);
}

#[test]
fn layer_weight_does_not_pin_the_paint_copied_from_the_old_variant() {
    let nodes = component_set();
    let mut inner = instance("i", "set", Vec::new());
    inner.strokes.clone_from(&nodes[1].strokes);
    let weight = LayerOverride {
        stroke_weight: Some(9.0),
        ..LayerOverride::default()
    };
    let outer = vec![layer("i", weight), size_prop("i/size", "lg")];
    let view = nested(nodes, inner, outer);
    let stroke = &view["o/i"].strokes[0];
    assert_eq!((&stroke.paint, stroke.weight), (&paint(BLUE), 9.0));
}

#[test]
fn layer_reaches_a_swapped_in_component() {
    let mut other = laid_out();
    other.id = NodeId::new("d");
    let nodes = vec![node("c", NodeKind::Component, &[]), other];
    let swap = OverrideValue::ComponentSwap(NodeId::new("d"));
    let outer = vec![layer("i", restyle()), stated("i", swap)];
    let view = nested(nodes, instance("i", "c", Vec::new()), outer);
    let inner = &view["o/i"];
    let padding = inner.auto_layout.as_ref().expect("layout").padding;
    assert_eq!((padding.left, padding.top), (0.0, 10.0));
    assert_eq!(inner.strokes[0].weight, 5.0);
    assert_eq!(inner.layout_sizing_h, SizingMode::Fill);
}

#[test]
fn stated_hug_survives_a_size_override_on_the_same_instance() {
    let mut inner = instance("i", "c", Vec::new());
    inner.layout_sizing_h = SizingMode::Hug;
    inner.layout_sizing_v = SizingMode::Hug;
    let size = OverrideValue::Size {
        width: 100.0,
        height: 20.0,
    };
    let hug = LayerOverride {
        sizing: Some(LayerSizingOverride {
            horizontal: Some(SizingMode::Hug),
            vertical: None,
        }),
        ..LayerOverride::default()
    };
    for hug_first in [true, false] {
        let mut outer = vec![layer("i", hug.clone()), stated("i", size.clone())];
        if !hug_first {
            outer.reverse();
        }
        let view = nested(vec![laid_out()], inner.clone(), outer);
        let got = &view["o/i"];
        assert_eq!(
            (got.layout_sizing_h, got.layout_sizing_v),
            (SizingMode::Hug, SizingMode::Fixed)
        );
        assert_eq!((got.width, got.height), (100.0, 20.0));
    }
}
