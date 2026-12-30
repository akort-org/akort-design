//! Instance property inheritance tests.

use std::collections::BTreeMap;

use akort_design::ir::binding::{BindingField, effective_binding};
use akort_design::ir::{
    AkDesignDocument, AutoLayout, ColorRgba, CornerRadii, InstanceOverride, LayoutMode, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Padding, PageMeta, Paint, PaintKind,
    SizingMode, TextData, TextPaintSource, node_text_paint_source,
};
use akort_design::scene::expand_scene;

use crate::common::make_node;

const PADDING: [BindingField; 4] = [
    BindingField::PaddingTop,
    BindingField::PaddingRight,
    BindingField::PaddingBottom,
    BindingField::PaddingLeft,
];
const CORNERS: [BindingField; 4] = [
    BindingField::CornerRadiusTopLeft,
    BindingField::CornerRadiusTopRight,
    BindingField::CornerRadiusBottomRight,
    BindingField::CornerRadiusBottomLeft,
];

fn component() -> NodeRecord {
    let mut comp = make_node("comp", NodeKind::Component, "Comp");
    comp.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 6.0,
        ..AutoLayout::default()
    });
    comp
}

fn instance() -> NodeRecord {
    let mut inst = make_node("inst", NodeKind::Instance, "Inst");
    inst.component_id = Some(NodeId::new("comp"));
    inst
}

fn bind(mut node: NodeRecord, bindings: &[(&str, &str)]) -> NodeRecord {
    for (key, token) in bindings {
        node.variable_bindings
            .fields
            .insert((*key).to_owned(), (*token).to_owned());
    }
    node
}

fn expand(nodes: Vec<NodeRecord>) -> BTreeMap<OccurrenceId, NodeRecord> {
    let page = NodeId::new("page-1");
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: page.clone(),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("inst")],
        }],
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        ..AkDesignDocument::default()
    };
    expand_scene(&doc, &page)
        .expect("expand scene")
        .into_iter()
        .map(|(occ, exp)| (occ, exp.effective_node))
        .collect()
}

fn effective(comp: NodeRecord, inst: NodeRecord) -> NodeRecord {
    expand(vec![comp, inst])
        .remove(&OccurrenceId::new("inst"))
        .expect("instance occurrence")
}

fn tokens(node: &NodeRecord, fields: [BindingField; 4]) -> [Option<&str>; 4] {
    fields.map(|field| effective_binding(&node.variable_bindings.fields, field))
}

#[test]
fn literal_radius_drops_the_inherited_radius_binding() {
    for key in ["corner_radii", "corner_radius", "cornerRadius"] {
        let comp = bind(component(), &[(key, "r.md"), ("opacity", "o.dim")]);
        let mut inst = instance();
        inst.state_corner_radii(CornerRadii::uniform(4.0));
        let eff = effective(comp.clone(), inst);
        assert_eq!(tokens(&eff, CORNERS), [None; 4], "{key}");
        assert_eq!(eff.corner_radii, CornerRadii::uniform(4.0));
        assert_eq!(
            effective_binding(&eff.variable_bindings.fields, BindingField::Opacity),
            Some("o.dim"),
            "unrelated bindings stay"
        );

        let untouched = effective(comp, instance());
        assert_eq!(tokens(&untouched, CORNERS), [Some("r.md"); 4], "{key}");
    }
}

#[test]
fn one_bound_corner_keeps_the_other_three_bound() {
    let comp = bind(
        component(),
        &[("corner_radii", "r.md"), ("topRightRadius", "r.lg")],
    );
    let mut inst = bind(instance(), &[("topLeftRadius", "r.own")]);
    inst.state_bindings();
    assert_eq!(
        tokens(&effective(comp, inst), CORNERS),
        [Some("r.own"), Some("r.lg"), Some("r.md"), Some("r.md")]
    );
}

#[test]
fn stated_radii_hide_every_token_whatever_their_values() {
    let mut comp = bind(component(), &[("corner_radii", "r.md")]);
    comp.corner_radii = CornerRadii::uniform(12.0);
    for top_left in [0.0, 4.0, 12.0] {
        let mut inst = instance();
        inst.state_corner_radii(CornerRadii {
            top_left,
            ..CornerRadii::uniform(12.0)
        });
        let eff = effective(comp.clone(), inst.clone());
        assert_eq!(tokens(&eff, CORNERS), [None; 4]);
        assert_eq!(eff.corner_radii, inst.corner_radii);
    }
}

#[test]
fn radii_that_are_not_stated_are_a_copy() {
    let mut comp = bind(component(), &[("corner_radii", "r.md")]);
    comp.corner_radii = CornerRadii::uniform(8.0);
    for copy in [0.0, 8.0, 3.0] {
        let mut inst = instance();
        inst.corner_radii = CornerRadii::uniform(copy);
        let eff = effective(comp.clone(), inst);
        assert_eq!(tokens(&eff, CORNERS), [Some("r.md"); 4]);
        assert_eq!(eff.corner_radii, comp.corner_radii);
    }
}

#[test]
fn literal_left_padding_keeps_the_other_sides_bound_and_the_layout() {
    let partial = AutoLayout {
        padding: Padding {
            left: 8.0,
            ..Padding::default()
        },
        ..AutoLayout::default()
    };
    let mut inst = instance();
    inst.auto_layout = Some(partial);
    let eff = effective(bind(component(), &[("padding", "s.md")]), inst.clone());
    assert_eq!(
        tokens(&eff, PADDING),
        [Some("s.md"), Some("s.md"), Some("s.md"), None]
    );
    let al = eff.auto_layout.expect("auto layout");
    assert_eq!(al.mode, LayoutMode::Horizontal, "mode comes from component");
    assert_eq!((al.gap, al.padding.left), (6.0, 8.0));

    let comp = bind(component(), &[("padding_x", "s.x"), ("padding_y", "s.y")]);
    assert_eq!(
        tokens(&effective(comp, inst), PADDING),
        [Some("s.y"), Some("s.x"), Some("s.y"), None]
    );
}

#[test]
fn explicit_layout_none_is_not_replaced() {
    let mut inst = instance();
    inst.auto_layout = Some(AutoLayout::default());
    let eff = effective(component(), inst);
    assert_eq!(eff.auto_layout, Some(AutoLayout::default()));
}

#[test]
fn instance_binding_wins_even_over_a_more_specific_component_key() {
    let comp = bind(
        component(),
        &[("padding_left", "c.left"), ("padding", "c.all")],
    );
    let all = effective(comp.clone(), bind(instance(), &[("padding", "i.all")]));
    assert_eq!(tokens(&all, PADDING), [Some("i.all"); 4]);

    let axis = effective(comp, bind(instance(), &[("padding_x", "i.x")]));
    assert_eq!(
        tokens(&axis, PADDING),
        [Some("c.all"), Some("i.x"), Some("c.all"), Some("i.x")]
    );
}

#[test]
fn unsized_axis_inherits_size_and_mode() {
    for mode in [SizingMode::Hug, SizingMode::Fill, SizingMode::Fixed] {
        let mut comp = component();
        comp.width = 120.0;
        comp.height = 40.0;
        comp.layout_sizing_h = mode;
        let eff = effective(comp.clone(), instance());
        assert_eq!((eff.width, eff.layout_sizing_h), (120.0, mode));
        assert_eq!((eff.height, eff.layout_sizing_v), (40.0, SizingMode::Fixed));

        let mut sized = instance();
        sized.width = 77.0;
        let eff = effective(comp.clone(), sized);
        assert_eq!((eff.width, eff.layout_sizing_h), (77.0, SizingMode::Fixed));

        let mut filling = instance();
        filling.layout_sizing_h = SizingMode::Fill;
        let eff = effective(comp, filling);
        assert_eq!(eff.layout_sizing_h, SizingMode::Fill);
    }
}

#[test]
fn token_bound_axis_never_inherits_hug_or_fill() {
    for mode in [SizingMode::Hug, SizingMode::Fill] {
        let mut comp = component();
        comp.width = 120.0;
        comp.height = 40.0;
        comp.layout_sizing_h = mode;
        comp.layout_sizing_v = mode;
        for (key, sizing) in [
            ("width", (SizingMode::Fixed, mode)),
            ("HEIGHT", (mode, SizingMode::Fixed)),
            ("size", (SizingMode::Fixed, SizingMode::Fixed)),
        ] {
            let eff = effective(comp.clone(), bind(instance(), &[(key, "s.w")]));
            assert_eq!((eff.layout_sizing_h, eff.layout_sizing_v), sizing, "{key}");
        }
    }
}

#[test]
fn overriding_one_axis_keeps_the_other_half_of_a_size_binding() {
    let comp = bind(component(), &[("size", "s.icon")]);
    let mut wide = instance();
    wide.width = 64.0;
    let mut filling = instance();
    filling.layout_sizing_h = SizingMode::Fill;
    for inst in [wide, filling] {
        let eff = effective(comp.clone(), inst);
        let fields = &eff.variable_bindings.fields;
        assert_eq!(effective_binding(fields, BindingField::Width), None);
        assert_eq!(
            effective_binding(fields, BindingField::Height),
            Some("s.icon")
        );
    }
}

fn solid(color: ColorRgba, token_ref: Option<&str>) -> Paint {
    Paint {
        kind: PaintKind::Solid {
            color,
            token_ref: token_ref.map(str::to_owned),
        },
        ..Paint::default()
    }
}

#[test]
fn instance_fill_binding_beats_the_inherited_paint_token() {
    let mut comp = bind(component(), &[("fills[0].color", "c.brand")]);
    comp.fills = vec![solid(ColorRgba::default(), Some("c.brand"))];
    let eff = effective(comp, bind(instance(), &[("fill", "c.accent")]));
    assert_eq!(
        effective_binding(&eff.variable_bindings.fields, BindingField::Fill(0)),
        Some("c.accent")
    );
    assert_eq!(eff.fills, vec![solid(ColorRgba::default(), None)]);
}

#[test]
fn fill_override_beats_component_text_color() {
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
    for (color, token) in [(Some(red), None), (None, Some("c.brand"))] {
        for paints in [vec![solid(blue, None)], Vec::new()] {
            let mut comp = component();
            comp.children = vec![NodeId::new("label")];
            let mut label = make_node("label", NodeKind::Text, "Label");
            label.parent = Some(NodeId::new("comp"));
            let mut text = TextData::default();
            text.default_style.color = color;
            text.default_style.color_token = token.map(str::to_owned);
            label.text = Some(text);
            if let Some(token) = token {
                label = bind(label, &[("text.color", token)]);
            }
            let mut inst = instance();
            inst.instance_overrides = vec![InstanceOverride {
                target_path: "label".to_owned(),
                value: OverrideValue::Fills(paints.clone()),
            }];

            let expanded = expand(vec![comp, label, inst]);
            let eff = &expanded[&OccurrenceId::new("inst/label")];
            assert!(eff.variable_bindings.fields.is_empty());
            let style = &eff.text.as_ref().expect("text").default_style;
            assert_eq!((style.color, style.color_token.as_deref()), (None, None));
            let TextPaintSource::Fills(fills) = node_text_paint_source(eff) else {
                panic!("fills must supply the text paint");
            };
            if paints.is_empty() {
                assert!(fills.iter().all(|p| !p.visible), "no fill stays invisible");
            } else {
                assert_eq!(fills, paints);
            }
        }
    }
}
