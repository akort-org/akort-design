use super::*;
use crate::ir::wire_render_only::RetainedMessageBuilder;
use crate::ir::{
    AkDesignDocument, CompactWireStore, Effect, EffectKind, InstanceOverride, LayerOverride,
    LayerVisualOverride, NodeId, NodeKind, OverrideValue, Padding, PreservedFigData,
    SharedPreservedFigData, SourceId, StrokeAlign, UnpaintedStrokeStyle, VisualField, WireGuid,
};
use crate::limits::RequestMemoryBudget;
use crate::scene::expand_subtree;

const SIZE: OverrideFlags = OverrideFlags {
    fills_overridden: false,
    strokes_overridden: false,
    opacity_overridden: false,
    size_overridden: true,
    component_swapped: false,
    render_only: false,
};

type Axis = (SizingMode, f32);

fn record(mode: LayoutMode, pad: f32, h: Axis, v: Axis) -> NodeRecord {
    NodeRecord {
        auto_layout: (mode != LayoutMode::None).then(|| AutoLayout {
            mode,
            gap: pad,
            padding: Padding {
                top: pad,
                right: pad,
                bottom: pad,
                left: pad,
            },
            ..AutoLayout::default()
        }),
        layout_sizing_h: h.0,
        width: h.1,
        layout_sizing_v: v.0,
        height: v.1,
        ..NodeRecord::default()
    }
}

fn axes(node: &NodeRecord) -> (Axis, Axis) {
    (
        (node.layout_sizing_h, node.width),
        (node.layout_sizing_v, node.height),
    )
}

const HUG: Axis = (SizingMode::Hug, 0.0);
const fn fixed(size: f32) -> Axis {
    (SizingMode::Fixed, size)
}

fn bind(node: &mut NodeRecord, key: &str, token: &str) {
    let fields = &mut node.variable_bindings.fields;
    fields.insert(key.to_owned(), token.to_owned());
}

fn swapped(
    mut inst: NodeRecord,
    old: &NodeRecord,
    new: &NodeRecord,
    flags: OverrideFlags,
) -> NodeRecord {
    inherit_component_properties(&mut inst, new, ComponentChange::Swapped(Some(old)), flags);
    inst
}

#[test]
fn swap_takes_layout_and_bindings_from_the_new_component() {
    let old = record(LayoutMode::Horizontal, 8.0, HUG, HUG);
    let mut new = record(LayoutMode::Vertical, 20.0, HUG, HUG);
    bind(&mut new, "gap", "new-gap");
    bind(&mut new, "padding", "new-pad");
    // As imported from a compiled file: old layout, measured size, old token.
    let hug = |size| (SizingMode::Hug, size);
    let mut inst = record(LayoutMode::Horizontal, 8.0, hug(46.0), hug(26.0));
    bind(&mut inst, "padding", "old-pad");
    let inst = swapped(inst, &old, &new, OverrideFlags::default());
    assert_eq!(inst.auto_layout, new.auto_layout);
    assert_eq!(axes(&inst), (HUG, HUG));
    assert_eq!(inst.variable_bindings, new.variable_bindings);

    let plain = record(LayoutMode::None, 0.0, fixed(50.0), fixed(60.0));
    let inst = record(LayoutMode::Horizontal, 8.0, hug(46.0), hug(26.0));
    let inst = swapped(inst, &old, &plain, OverrideFlags::default());
    assert_eq!(inst.auto_layout, None);
    assert_eq!(axes(&inst), (fixed(50.0), fixed(60.0)));
}

fn bordered(weight: f32, bindings: &[(&str, &str)]) -> NodeRecord {
    let mut node = NodeRecord {
        strokes: vec![Stroke {
            weight,
            ..Stroke::default()
        }],
        stroke_weights: Some(StrokeWeights {
            top: weight,
            ..StrokeWeights::default()
        }),
        ..NodeRecord::default()
    };
    for (key, token) in bindings {
        bind(&mut node, key, token);
    }
    node
}

const PAINTS: OverrideFlags = OverrideFlags {
    strokes_overridden: true,
    size_overridden: false,
    ..SIZE
};

#[test]
fn swap_takes_stroke_weights_and_their_bindings_from_the_new_component() {
    let old = bordered(
        3.0,
        &[
            ("stroke_weight", "old"),
            ("border_top_weight", "old"),
            ("borderRightWeight", "old"),
            ("border_bottom_weight", "old"),
            ("BORDER_LEFT_WEIGHT", "old"),
        ],
    );
    let new = bordered(2.0, &[("border_top_weight", "new")]);
    for flags in [OverrideFlags::default(), PAINTS] {
        let inst = swapped(old.clone(), &old, &new, flags);
        assert_eq!(inst.variable_bindings, new.variable_bindings);
        assert_eq!(inst.stroke_weights, new.stroke_weights);
        assert_eq!(inst.strokes, new.strokes);
    }
    let plain = swapped(old.clone(), &old, &NodeRecord::default(), PAINTS);
    assert!(plain.variable_bindings.fields.is_empty());
    assert_eq!(plain.stroke_weights, None);
    assert_eq!(plain.strokes, [Stroke::default()]);
}

#[test]
fn swap_takes_unpainted_stroke_geometry_from_the_new_component() {
    let style = |weight| {
        Some(Box::new(UnpaintedStrokeStyle {
            weight,
            align: StrokeAlign::Outside,
            cap: Default::default(),
            join: Default::default(),
            miter_limit: 4.0,
            dash_pattern: vec![5.0],
        }))
    };
    let unpainted = |weight| NodeRecord {
        unpainted_stroke_style: style(weight),
        ..NodeRecord::default()
    };
    let (old, mut new) = (unpainted(3.0), unpainted(7.0));
    bind(&mut new, "stroke_weight", "new");
    let inst = swapped(old.clone(), &old, &new, OverrideFlags::default());
    assert_eq!(inst.unpainted_stroke_style, style(7.0));
    assert!(inst.strokes.is_empty());
    let plain = NodeRecord::default();
    let reset = swapped(old.clone(), &old, &plain, OverrideFlags::default());
    assert_eq!(reset.unpainted_stroke_style, None);

    let paint = Paint {
        opacity: 0.25,
        ..Paint::default()
    };
    let mut painted = bordered(3.0, &[]);
    painted.strokes[0].paint = paint.clone();
    let inst = swapped(painted, &old, &new, PAINTS);
    let stroke = &inst.strokes[0];
    assert_eq!(stroke.paint, paint);
    assert_eq!((stroke.weight, stroke.align), (7.0, StrokeAlign::Outside));
    assert_eq!(stroke.dash_pattern, [5.0]);
    assert_eq!(inst.variable_bindings, new.variable_bindings);
}

#[test]
fn swap_takes_opacity_and_clip_from_the_new_component() {
    let look = |opacity, clips_content, token: Option<&str>| {
        let mut node = NodeRecord {
            opacity,
            clips_content,
            ..NodeRecord::default()
        };
        if let Some(token) = token {
            bind(&mut node, "opacity", token);
        }
        node
    };
    let render_only = OverrideFlags {
        render_only: true,
        ..OverrideFlags::default()
    };
    let old = look(0.4, true, Some("old"));
    for new in [
        look(1.0, false, None),
        look(0.7, true, None),
        look(0.7, false, Some("new")),
    ] {
        let inst = swapped(old.clone(), &old, &new, render_only);
        assert_eq!(inst.opacity, new.opacity);
        assert_eq!(inst.clips_content, new.clips_content);
        assert_eq!(inst.variable_bindings, new.variable_bindings);
    }

    let stated = OverrideFlags {
        opacity_overridden: true,
        ..render_only
    };
    let new = look(0.7, false, Some("new"));
    let inst = swapped(look(0.5, true, None), &old, &new, stated);
    assert_eq!(inst.opacity, 0.5);
    assert!(!inst.clips_content);
    assert!(inst.variable_bindings.fields.is_empty());

    // Authored nested instance keeps its own opacity, opacity binding, and clip on swap (F289).
    let authored = look(0.25, true, Some("own"));
    let kept = swapped(
        authored.clone(),
        &old,
        &look(1.0, false, None),
        OverrideFlags::default(),
    );
    assert_eq!((kept.opacity, kept.clips_content), (0.25, true));
    assert_eq!(kept.variable_bindings, authored.variable_bindings);
}

#[test]
fn swap_keeps_fill_bound_and_resized_axes() {
    let old = record(LayoutMode::Horizontal, 8.0, fixed(24.0), fixed(24.0));
    let new = record(LayoutMode::Vertical, 20.0, HUG, fixed(48.0));
    let swap = |h, v, bound: Option<&str>| {
        let mut inst = record(LayoutMode::Horizontal, 8.0, h, v);
        if let Some(key) = bound {
            bind(&mut inst, key, "w");
        }
        axes(&swapped(inst, &old, &new, OverrideFlags::default()))
    };
    let fill = (SizingMode::Fill, 300.0);
    assert_eq!(swap(fill, fill, None).0.0, SizingMode::Fill);
    assert_eq!(swap(fill, fill, None).1, (SizingMode::Fill, 48.0));
    assert_eq!(
        swap(fixed(24.0), fixed(24.0), None),
        (HUG, fixed(48.0)),
        "the old component's own size is not a resize"
    );
    assert_eq!(
        swap(fixed(16.0), fixed(16.0), None),
        (fixed(16.0), fixed(16.0))
    );
    assert_eq!(
        swap(fixed(24.0), fixed(24.0), Some("width")),
        (fixed(24.0), fixed(48.0))
    );
}

#[test]
fn size_override_fixes_a_hug_axis_with_and_without_swap() {
    let comp = record(LayoutMode::Vertical, 20.0, HUG, HUG);
    for change in [
        ComponentChange::None,
        ComponentChange::Swapped(Some(&comp)),
        ComponentChange::Variant(&comp),
    ] {
        let mut inst = record(
            LayoutMode::Horizontal,
            8.0,
            (SizingMode::Hug, 120.0),
            (SizingMode::Fill, 60.0),
        );
        inherit_component_properties(&mut inst, &comp, change, SIZE);
        assert_eq!(axes(&inst), (fixed(120.0), (SizingMode::Fill, 60.0)));
    }
}

#[test]
fn swapped_out_variant_decides_what_counts_as_a_resize() {
    let mut doc = AkDesignDocument::default();
    let mut add = |id: &str, kind, name: &str, parent: Option<&str>, w: f32| {
        let mut node = record(LayoutMode::None, 0.0, fixed(w), fixed(w));
        (node.id, node.kind) = (NodeId::new(id), kind);
        (node.name, node.parent) = (name.to_owned(), parent.map(NodeId::new));
        if let Some(owner) = parent.and_then(|p| doc.nodes.get_mut(&NodeId::new(p))) {
            owner.children.push(node.id.clone());
        }
        doc.nodes.insert(node.id.clone(), node);
    };
    add("set", NodeKind::ComponentSet, "", None, 0.0);
    add("sm", NodeKind::Component, "size=sm", Some("set"), 10.0);
    add("lg", NodeKind::Component, "size=lg", Some("set"), 30.0);
    add("new", NodeKind::Component, "", None, 50.0);
    add("wrap", NodeKind::Component, "", None, 90.0);
    add("inner", NodeKind::Instance, "", Some("wrap"), 30.0);
    add("outer", NodeKind::Instance, "", None, 90.0);
    let stated = |path: &str, value| InstanceOverride {
        target_path: path.to_owned(),
        value,
    };
    let lg = OverrideValue::Property(crate::ir::PropertyValue::String("lg".to_owned()));
    let inner = doc.nodes.get_mut(&NodeId::new("inner")).expect("inner");
    inner.component_id = Some(NodeId::new("set"));
    inner.instance_overrides = vec![stated("size", lg)];
    let outer = doc.nodes.get_mut(&NodeId::new("outer")).expect("outer");
    outer.component_id = Some(NodeId::new("wrap"));
    let swap = OverrideValue::ComponentSwap(NodeId::new("new"));
    outer.instance_overrides = vec![stated("inner", swap)];

    let width = |doc: &AkDesignDocument| {
        let view = expand_subtree(doc, &NodeId::new("outer")).expect("expand");
        let inner = view
            .values()
            .find(|occ| occ.source_node_id.as_str() == "inner");
        inner.expect("inner occurrence").effective_node.width
    };
    assert_eq!(width(&doc), 50.0);
    let inner = doc.nodes.get_mut(&NodeId::new("inner")).expect("inner");
    inner.instance_overrides.clear();
    assert_eq!(width(&doc), 30.0, "30 differs from the default variant");
}

fn node(id: &str, kind: NodeKind, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        kind,
        children: children.iter().map(|child| NodeId::new(*child)).collect(),
        ..NodeRecord::default()
    }
}

/// An instance of `component` that aims every value of `overrides` at `path`.
fn instance(id: &str, component: &str, path: &str, overrides: Vec<OverrideValue>) -> NodeRecord {
    let stated = |value| InstanceOverride {
        target_path: path.to_owned(),
        value,
    };
    NodeRecord {
        component_id: Some(NodeId::new(component)),
        instance_overrides: overrides.into_iter().map(stated).collect(),
        ..node(id, NodeKind::Instance, &[])
    }
}

fn document(nodes: impl IntoIterator<Item = NodeRecord>) -> AkDesignDocument {
    AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    }
}

/// The effective record of the only occurrence of `id` below `top`.
fn effective(doc: &AkDesignDocument, id: &str) -> NodeRecord {
    let view = expand_subtree(doc, &NodeId::new("top")).expect("expand");
    let mut found = view
        .into_values()
        .filter(|occ| occ.source_node_id.as_str() == id);
    found.next().expect("occurrence").effective_node
}

#[test]
fn the_outer_override_wins_whatever_kind_the_inner_one_has() {
    // `top` holds `mid`, which holds `i`; both state something for `i`.
    let stated = |inner: Vec<OverrideValue>, outer: Vec<OverrideValue>| {
        let mut component = node("c", NodeKind::Component, &[]);
        component.fills = vec![Paint::default()];
        let doc = document([
            component,
            node("w", NodeKind::Component, &["i"]),
            instance("i", "c", "", Vec::new()),
            node("m", NodeKind::Component, &["mid"]),
            instance("mid", "w", "i", inner),
            instance("top", "m", "mid/i", outer),
        ]);
        effective(&doc, "i")
    };
    let layer = || {
        let dim: (Box<str>, Option<Box<str>>) = ("opacity".into(), Some("t.dim".into()));
        let fields = vec![
            VisualField::FillStyle(Some("ink".into())),
            VisualField::Bindings(Box::new([dim])),
        ];
        OverrideValue::Layer(Box::new(LayerOverride {
            visual: Some(Box::new(LayerVisualOverride::new(fields))),
            ..LayerOverride::default()
        }))
    };
    let paint = Paint {
        opacity: 0.25,
        ..Paint::default()
    };
    let values = || {
        vec![
            OverrideValue::Fills(vec![paint.clone()]),
            OverrideValue::Opacity(0.5),
        ]
    };

    let literal = stated(vec![layer()], values());
    assert_eq!(literal.fills, std::slice::from_ref(&paint));
    assert_eq!(literal.opacity, 0.5);
    assert!(literal.style_refs.is_empty(), "{:?}", literal.style_refs);
    assert!(literal.variable_bindings.fields.is_empty());

    let styled = stated(values(), vec![layer()]);
    let style = styled.style_refs.get("fill").map(String::as_str);
    assert_eq!(style, Some("ink"));
    let token = styled.variable_bindings.fields.get("opacity");
    assert_eq!(token.map(String::as_str), Some("t.dim"));
}

fn render_only_data(is_compiled: bool) -> SharedPreservedFigData {
    let budget = RequestMemoryBudget::default();
    let builder = RetainedMessageBuilder::new(&budget).expect("builder");
    let mut message = builder.finish().expect("message").message;
    if is_compiled {
        message.mark_compiled_from_akdesign();
    }
    SharedPreservedFigData::new(PreservedFigData {
        wire_store: CompactWireStore {
            render_only: Some(message),
            ..CompactWireStore::default()
        },
        ..PreservedFigData::default()
    })
}

#[test]
fn a_complete_wire_instance_inherits_only_after_a_swap() {
    let component = |id: &str| NodeRecord {
        fills: vec![Paint::default()],
        effects: vec![Effect {
            visible: true,
            blend_mode: Default::default(),
            kind: EffectKind::LayerBlur { radius: 4.0 },
        }],
        corner_radii: CornerRadii::uniform(8.0),
        ..node(id, NodeKind::Component, &[])
    };
    let values = |node: NodeRecord| (node.fills, node.effects, node.corner_radii);
    let shown = |render_only: bool, source_id: Option<&str>, swap: Option<&str>| {
        let mut inner = instance("i", "c", "", Vec::new());
        inner.wire_guid = Some(WireGuid::new(1, 2));
        inner.source_id = source_id.map(|id| SourceId::new(id).expect("source id"));
        let swap = swap.map(|id| OverrideValue::ComponentSwap(NodeId::new(id)));
        let mut doc = document([
            component("c"),
            component("d"),
            node("w", NodeKind::Component, &["i"]),
            inner,
            instance("top", "w", "i", swap.into_iter().collect()),
        ]);
        doc.preserved = render_only.then(|| render_only_data(source_id.is_some()));
        values(effective(&doc, "i"))
    };
    let inherited = values(component("c"));
    let cleared = values(NodeRecord::default());
    assert_eq!(shown(true, None, None), cleared);
    assert_eq!(shown(true, None, Some("d")), inherited);
    assert_eq!(shown(true, None, Some("c")), cleared, "no other component");
    assert_eq!(shown(true, Some("card.item"), None), inherited);
    assert_eq!(shown(false, None, None), inherited);
}

#[test]
fn instance_inherits_stroke_look_and_seed_while_override_wins() {
    use crate::ir::{DynamicStroke, StrokeLook, WidthPoint};

    let comp_look = StrokeLook {
        width_points: vec![
            WidthPoint {
                position: 0.0,
                ascent: 0.2,
                descent: 0.2,
                segment: 0,
            },
            WidthPoint {
                position: 1.0,
                ascent: 1.0,
                descent: 1.0,
                segment: 0,
            },
        ],
        dynamic: Some(DynamicStroke {
            frequency: 0.4,
            wiggle: 0.8,
            smoothen: 0.5,
        }),
        stroke_seed: Some(7),
    };
    let comp = NodeRecord {
        strokes: vec![Stroke {
            weight: 4.0,
            ..Stroke::default()
        }],
        stroke_look: Some(Box::new(comp_look.clone())),
        ..NodeRecord::default()
    };

    // Un-overridden instance inherits the full stroke_look (width_points, dynamic, seed).
    let plain = with_component_properties(&NodeRecord::default(), &comp);
    assert_eq!(plain.stroke_look.as_deref(), Some(&comp_look));

    // Partial override (stroke_seed only) overrides seed and keeps component width/dynamic.
    let seed_only = NodeRecord {
        stroke_look: Some(Box::new(StrokeLook {
            width_points: Vec::new(),
            dynamic: None,
            stroke_seed: Some(99),
        })),
        ..NodeRecord::default()
    };
    let merged = with_component_properties(&seed_only, &comp);
    assert_eq!(
        merged.stroke_look.as_deref(),
        Some(&StrokeLook {
            stroke_seed: Some(99),
            ..comp_look.clone()
        })
    );

    // Full override on instance wins completely.
    let override_look = StrokeLook {
        width_points: vec![WidthPoint {
            position: 0.5,
            ascent: 0.9,
            descent: 0.9,
            segment: 0,
        }],
        dynamic: Some(DynamicStroke {
            frequency: 1.0,
            wiggle: 0.3,
            smoothen: 0.0,
        }),
        stroke_seed: Some(42),
    };
    let overridden = NodeRecord {
        stroke_look: Some(Box::new(override_look.clone())),
        ..NodeRecord::default()
    };
    let kept = with_component_properties(&overridden, &comp);
    assert_eq!(kept.stroke_look.as_deref(), Some(&override_look));

    // Component swap replaces old stroke_look with new component's stroke_look.
    let new_comp = NodeRecord {
        strokes: vec![Stroke {
            weight: 2.0,
            ..Stroke::default()
        }],
        stroke_look: Some(Box::new(override_look.clone())),
        ..NodeRecord::default()
    };
    let swapped_inst = swapped(comp.clone(), &comp, &new_comp, OverrideFlags::default());
    assert_eq!(swapped_inst.stroke_look.as_deref(), Some(&override_look));
}

fn look(opacity: f32, radius: f32) -> NodeRecord {
    NodeRecord {
        kind: NodeKind::Instance,
        opacity,
        corner_radii: CornerRadii::uniform(radius),
        ..NodeRecord::default()
    }
}

fn stated_defaults() -> NodeRecord {
    let mut own = look(0.0, 9.0);
    own.state_opacity(1.0);
    own.state_corner_radii(CornerRadii::default());
    own
}

fn drawn(node: &NodeRecord) -> (f32, CornerRadii) {
    (node.opacity, node.corner_radii)
}

#[test]
fn an_unset_opacity_and_radius_are_inherited_and_a_stated_one_replaces() {
    let mut comp = look(0.5, 8.0);
    let inherited = |own: &NodeRecord, comp: &NodeRecord| with_component_properties(own, comp);
    let sharp = CornerRadii::default();
    for bound in [false, true] {
        if bound {
            bind(&mut comp, "opacity", "dim");
            bind(&mut comp, "corner_radii", "r");
        }
        let unset = inherited(&look(1.0, 0.0), &comp);
        assert_eq!(drawn(&unset), drawn(&comp));
        assert_eq!(unset.variable_bindings, comp.variable_bindings);
        let own = inherited(&stated_defaults(), &comp);
        assert_eq!(drawn(&own), (1.0, sharp));
        assert!(own.variable_bindings.fields.is_empty());
        assert_eq!(inherited(&look(0.25, 0.0), &comp).opacity, 0.25);
    }

    let mut token = look(1.0, 0.0);
    bind(&mut token, "opacity", "mine");
    assert_eq!(inherited(&token, &look(0.5, 8.0)).opacity, 1.0);
}

#[test]
fn a_stated_corner_of_zero_hides_the_token_of_the_component() {
    let mut comp = look(1.0, 0.0);
    bind(&mut comp, "corner_radii", "r");
    let mut own = look(1.0, 0.0);
    own.state_corner_radii(CornerRadii {
        top_left: 8.0,
        ..CornerRadii::default()
    });
    let out = with_component_properties(&own, &comp);
    assert_eq!(out.corner_radii, own.corner_radii);
    assert!(out.variable_bindings.fields.is_empty());
}

#[test]
fn stated_defaults_survive_a_variant_and_a_swap_keeps_the_opacity() {
    let (old, new) = (look(0.5, 8.0), look(0.25, 4.0));
    let changed = |own: &NodeRecord, change| {
        let mut own = own.clone();
        inherit_component_properties(&mut own, &new, change, OverrideFlags::default());
        drawn(&own)
    };
    let variant = ComponentChange::Variant(&old);
    let swap = ComponentChange::Swapped(Some(&old));
    let sharp = CornerRadii::default();
    for change in [variant, swap] {
        assert_eq!(changed(&look(1.0, 0.0), change), drawn(&new));
        assert_eq!(changed(&old, change), drawn(&new), "a copy of the old one");
    }
    assert_eq!(changed(&stated_defaults(), variant), (1.0, sharp));
    // As with a radius of 9, a swap takes the radii of the new component.
    assert_eq!(changed(&stated_defaults(), swap), (1.0, new.corner_radii));
}
