use super::*;
use crate::ir::{
    BlendMode, FontSpec, InstanceOverride, LayerFontOverride, LineHeight, PageMeta, SharedStyle,
    SharedStyleKind, StrokeAlign,
};
use crate::scene::expand_scene;
use crate::variables::{resolve_document_bindings, resolve_view_bindings};

fn solid_paint(r: f32, g: f32, b: f32) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(r, g, b, 1.0),
            token_ref: None,
        },
    }
}

#[test]
fn effective_auto_resize_follows_sizing_unless_stated() {
    use SizingMode::{Fill, Fixed, Hug};
    use TextAutoResize as R;
    let case = |h: (SizingMode, f32), v: (SizingMode, f32), stated: R| {
        let text = TextData {
            auto_resize: stated,
            ..TextData::default()
        };
        NodeRecord {
            id: NodeId::new("t"),
            kind: NodeKind::Text,
            layout_sizing_h: h.0,
            width: h.1,
            layout_sizing_v: v.0,
            height: v.1,
            text: Some(text),
            ..NodeRecord::default()
        }
    };
    let materialize = |node: &NodeRecord, view: &ResolvedView| {
        materialize_node_bindings(node, &OccurrenceId::new("t"), None, view)
            .text
            .as_ref()
            .expect("text")
            .auto_resize
    };
    let unbound = ResolvedView::default();
    let (unset, sized) = ((Fixed, 0.0), (Fixed, 40.0));
    for (h, v, expected) in [
        ((Hug, 0.0), (Hug, 0.0), R::WidthAndHeight),
        ((Hug, 90.0), unset, R::WidthAndHeight),
        (unset, (Hug, 0.0), R::WidthAndHeight),
        (unset, unset, R::WidthAndHeight),
        (sized, (Hug, 0.0), R::Height),
        (sized, unset, R::Height),
        ((Fill, 0.0), unset, R::Height),
        ((Hug, 0.0), sized, R::None),
        (unset, sized, R::None),
        (unset, (Fill, 0.0), R::None),
        (sized, sized, R::None),
    ] {
        let node = case(h, v, R::None);
        assert_eq!(materialize(&node, &unbound), expected, "{h:?} {v:?}");
        for stated in [R::WidthAndHeight, R::Height, R::Truncate] {
            assert_eq!(materialize(&case(h, v, stated), &unbound), stated);
        }
        let imported = NodeRecord {
            wire_guid: Some(crate::ir::WireGuid::new(1, 2)),
            ..node.clone()
        };
        assert_eq!(materialize(&imported, &unbound), R::None);
        let path = NodeRecord {
            kind: NodeKind::TextPath,
            ..node
        };
        assert_eq!(materialize(&path, &unbound), R::None);
    }

    // A bound width counts as a size, so the helper must run after the bindings.
    let mut bound = ResolvedView::default();
    let width = crate::ir::VariableValue::Float(120.0);
    bound.bindings.node_values.insert(
        OccurrenceId::new("t"),
        BTreeMap::from([("width".to_owned(), width)]),
    );
    assert_eq!(materialize(&case(unset, unset, R::None), &bound), R::Height);
}

#[test]
fn stroke_paint_overrides_win_over_component_strokes_and_shared_stroke_style() {
    let comp_red = solid_paint(1.0, 0.0, 0.0);
    let style_green = solid_paint(0.0, 1.0, 0.0);
    let override_blue = solid_paint(0.0, 0.0, 1.0);

    let page_id = NodeId::new("page-1");
    let comp_inner_id = NodeId::new("comp-inner");
    let comp_outer_id = NodeId::new("comp-outer");
    let inst_inner_id = NodeId::new("inst-inner");
    let inst_outer_empty_id = NodeId::new("inst-outer-empty");
    let inst_outer_solid_id = NodeId::new("inst-outer-solid");
    let inst_outer_default_id = NodeId::new("inst-outer-default");

    let comp_inner = NodeRecord {
        id: comp_inner_id.clone(),
        kind: NodeKind::Component,
        name: "Inner".to_owned(),
        width: 80.0,
        height: 40.0,
        strokes: vec![Stroke {
            paint: comp_red,
            weight: 2.0,
            align: StrokeAlign::Outside,
            ..Stroke::default()
        }],
        style_refs: BTreeMap::from([("stroke".to_owned(), "shared_stroke".to_owned())]),
        ..NodeRecord::default()
    };

    let inst_inner = NodeRecord {
        id: inst_inner_id.clone(),
        parent: Some(comp_outer_id.clone()),
        kind: NodeKind::Instance,
        name: "InnerInst".to_owned(),
        component_id: Some(comp_inner_id.clone()),
        ..NodeRecord::default()
    };

    let comp_outer = NodeRecord {
        id: comp_outer_id.clone(),
        kind: NodeKind::Component,
        name: "Outer".to_owned(),
        children: vec![inst_inner_id.clone()],
        width: 100.0,
        height: 60.0,
        ..NodeRecord::default()
    };

    let inst_outer_empty = NodeRecord {
        id: inst_outer_empty_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Instance,
        name: "OuterEmpty".to_owned(),
        component_id: Some(comp_outer_id.clone()),
        instance_overrides: vec![InstanceOverride {
            target_path: inst_inner_id.as_str().to_owned(),
            value: OverrideValue::StrokePaints(Vec::new()),
        }],
        ..NodeRecord::default()
    };

    let inst_outer_solid = NodeRecord {
        id: inst_outer_solid_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Instance,
        name: "OuterSolid".to_owned(),
        component_id: Some(comp_outer_id.clone()),
        instance_overrides: vec![InstanceOverride {
            target_path: inst_inner_id.as_str().to_owned(),
            value: OverrideValue::StrokePaints(vec![override_blue.clone()]),
        }],
        ..NodeRecord::default()
    };

    let inst_outer_default = NodeRecord {
        id: inst_outer_default_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Instance,
        name: "OuterDefault".to_owned(),
        component_id: Some(comp_outer_id.clone()),
        ..NodeRecord::default()
    };

    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background_token: None,
            root_children: vec![
                inst_outer_empty_id.clone(),
                inst_outer_solid_id.clone(),
                inst_outer_default_id.clone(),
            ],
            ..PageMeta::default()
        }],
        nodes: BTreeMap::from([
            (comp_inner_id, comp_inner),
            (inst_inner_id.clone(), inst_inner),
            (comp_outer_id, comp_outer),
            (inst_outer_empty_id.clone(), inst_outer_empty),
            (inst_outer_solid_id.clone(), inst_outer_solid),
            (inst_outer_default_id.clone(), inst_outer_default),
        ]),
        styles: BTreeMap::from([(
            "shared_stroke".to_owned(),
            SharedStyle {
                name: "SharedStroke".to_owned(),
                kind: SharedStyleKind::Paint,
                paints: vec![style_green.clone()],
                ..SharedStyle::default()
            },
        )]),
        ..AkDesignDocument::default()
    };

    let instances = expand_scene(&doc, &page_id).expect("expand_scene succeeds");
    let occ_empty = OccurrenceId::new(inst_outer_empty_id.as_str()).child(inst_inner_id.as_str());
    let occ_solid = OccurrenceId::new(inst_outer_solid_id.as_str()).child(inst_inner_id.as_str());
    let occ_default =
        OccurrenceId::new(inst_outer_default_id.as_str()).child(inst_inner_id.as_str());

    let (view_tokens, view_bindings) =
        resolve_view_bindings(&doc, &instances, None).expect("resolve_view_bindings succeeds");
    let view = ResolvedView {
        active_modes: view_tokens.active_modes.clone(),
        tokens: view_tokens,
        bindings: view_bindings,
        instances: instances.clone(),
        ..ResolvedView::default()
    };

    let (doc_tokens, doc_bindings) =
        resolve_document_bindings(&doc, None).expect("resolve_document_bindings succeeds");
    assert!(
        doc_bindings
            .resolved_styles
            .contains_key(&OccurrenceId::new(inst_inner_id.as_str())),
        "fallback key must carry shared stroke style to exercise fallback gating"
    );
    let doc_view = ResolvedView {
        active_modes: doc_tokens.active_modes.clone(),
        tokens: doc_tokens,
        bindings: doc_bindings,
        instances,
        ..ResolvedView::default()
    };

    for resolved in [&view, &doc_view] {
        let empty_inst = &resolved.instances[&occ_empty];
        let mat_empty = materialize_node_bindings(
            &empty_inst.effective_node,
            &occ_empty,
            Some(&empty_inst.source_node_id),
            resolved,
        );
        assert!(
            mat_empty.strokes.is_empty(),
            "explicit empty StrokePaints must leave 0 strokes"
        );

        let solid_inst = &resolved.instances[&occ_solid];
        let mat_solid = materialize_node_bindings(
            &solid_inst.effective_node,
            &occ_solid,
            Some(&solid_inst.source_node_id),
            resolved,
        );
        assert_eq!(mat_solid.strokes.len(), 1);
        assert_eq!(mat_solid.strokes[0].paint, override_blue);
        assert!((mat_solid.strokes[0].weight - 2.0).abs() < f32::EPSILON);
        assert_eq!(mat_solid.strokes[0].align, StrokeAlign::Outside);

        let default_inst = &resolved.instances[&occ_default];
        let mat_default = materialize_node_bindings(
            &default_inst.effective_node,
            &occ_default,
            Some(&default_inst.source_node_id),
            resolved,
        );
        assert_eq!(mat_default.strokes.len(), 1);
        assert_eq!(mat_default.strokes[0].paint, style_green);
        assert!((mat_default.strokes[0].weight - 2.0).abs() < f32::EPSILON);
    }
}

#[test]
fn layer_font_overrides_win_over_shared_text_style() {
    let node = |id: &str, kind: NodeKind, children: &[&str]| NodeRecord {
        id: NodeId::new(id),
        kind,
        children: children.iter().copied().map(NodeId::new).collect(),
        ..NodeRecord::default()
    };
    let font = |target: &str, family: Option<&str>, size: f32| InstanceOverride {
        target_path: target.to_owned(),
        value: OverrideValue::Layer(Box::new(LayerOverride {
            font: Some(LayerFontOverride {
                family: family.map(str::to_owned),
                size: Some(size),
                ..LayerFontOverride::default()
            }),
            ..LayerOverride::default()
        })),
    };
    let instance = |id: &str, component: &str, instance_overrides| NodeRecord {
        component_id: Some(NodeId::new(component)),
        instance_overrides,
        ..node(id, NodeKind::Instance, &[])
    };
    let label = NodeRecord {
        text: Some(TextData::default()),
        style_refs: BTreeMap::from([("text".to_owned(), "body".to_owned())]),
        ..node("label", NodeKind::Text, &[])
    };
    let nodes = [
        label,
        node("inner", NodeKind::Component, &["label"]),
        instance("nested", "inner", vec![font("label", Some("Roboto"), 20.0)]),
        node("wrap", NodeKind::Frame, &["nested"]),
        node("outer", NodeKind::Component, &["wrap"]),
        instance("plain", "inner", Vec::new()),
        instance("kept", "outer", vec![font("label", None, 99.0)]),
        instance("won", "outer", vec![font("nested/label", None, 24.0)]),
    ];
    let page_id = NodeId::new("page-1");
    let body = TextStyle {
        font: FontSpec {
            family: "Lato".to_owned(),
            ..FontSpec::default()
        },
        font_size: 14.0,
        line_height: LineHeight::Pixels(18.0),
        ..TextStyle::default()
    };
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: page_id.clone(),
            background_token: None,
            root_children: ["nested", "plain", "kept", "won"].map(NodeId::new).to_vec(),
            ..PageMeta::default()
        }],
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        styles: BTreeMap::from([(
            "body".to_owned(),
            SharedStyle {
                name: "Body".to_owned(),
                kind: SharedStyleKind::Text,
                text_style: Some(body.clone()),
                ..SharedStyle::default()
            },
        )]),
        ..AkDesignDocument::default()
    };
    let instances = expand_scene(&doc, &page_id).expect("expand_scene succeeds");
    let (tokens, bindings) =
        resolve_view_bindings(&doc, &instances, None).expect("resolve_view_bindings succeeds");
    let view = ResolvedView {
        tokens,
        bindings,
        instances,
        ..ResolvedView::default()
    };
    for (occ, family, size) in [
        ("nested/label", "Roboto", 20.0),
        ("plain/label", "Lato", 14.0),
        ("kept/wrap/nested/label", "Roboto", 20.0),
        ("won/wrap/nested/label", "Roboto", 24.0),
    ] {
        let occ = OccurrenceId::new(occ);
        let mut expected = body.clone();
        expected.font.family = family.to_owned();
        expected.font_size = size;
        let inst = &view.instances[&occ];
        let source = Some(&inst.source_node_id);
        let out = materialize_node_bindings(&inst.effective_node, &occ, source, &view);
        let style = &out.text.as_ref().expect("text").default_style;
        assert_eq!(*style, expected, "{occ}");
        assert_eq!(
            with_layer_font_overrides(&view, &occ, body.clone()),
            expected
        );
    }
}

#[test]
fn a_fill_style_recolours_wire_text_and_the_runs_that_repeat_its_colour() {
    let styled = |color: ColorRgba, token: Option<&str>| TextStyle {
        color: Some(color),
        color_token: token.map(str::to_owned),
        ..TextStyle::default()
    };
    let run = |start: usize, style: TextStyle| crate::ir::TextRun {
        start,
        end: start + 1,
        style,
    };
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let green = ColorRgba::new(0.0, 1.0, 0.0, 1.0);
    let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
    let cached = styled(red, Some("t.stale"));
    let own = styled(blue, None);
    let node = |wire_guid| NodeRecord {
        id: NodeId::new("t"),
        kind: NodeKind::Text,
        wire_guid,
        fills: vec![solid_paint(1.0, 0.0, 0.0)],
        text: Some(TextData {
            content: "ab".to_owned(),
            default_style: cached.clone(),
            runs: vec![run(0, cached.clone()), run(1, own.clone())],
            ..TextData::default()
        }),
        style_refs: BTreeMap::from([("fill".to_owned(), "ink".to_owned())]),
        ..NodeRecord::default()
    };
    let color = crate::ir::VariableValue::Color(red);
    let values = ["fills[0].color", "text.color", "text.runs[0].color"]
        .map(|key| (key.to_owned(), color.clone()));
    let paint_style = ResolvedStyleSnapshot {
        style_kind: "paint".to_owned(),
        paints: vec![solid_paint(0.0, 1.0, 0.0)],
        ..ResolvedStyleSnapshot::default()
    };
    // Every text style has a default colour, which must not reach a node whose fill has a style.
    let text_style = ResolvedStyleSnapshot {
        style_kind: "text".to_owned(),
        text_style: Some(styled(ColorRgba::default(), None)),
        ..ResolvedStyleSnapshot::default()
    };
    let occ = OccurrenceId::new("t");
    let mut view = ResolvedView::default();
    view.bindings
        .node_values
        .insert(occ.clone(), BTreeMap::from(values));
    view.bindings.resolved_styles.insert(
        occ.clone(),
        BTreeMap::from([
            ("fill".to_owned(), paint_style),
            ("text".to_owned(), text_style),
        ]),
    );

    let wire = node(Some(crate::ir::WireGuid::new(1, 2)));
    let out = materialize_node_bindings(&wire, &occ, None, &view);
    let text = out.text.as_ref().expect("text");
    assert_eq!(out.fills, [solid_paint(0.0, 1.0, 0.0)]);
    for style in [&text.default_style, &text.runs[0].style] {
        assert_eq!(
            (style.color, style.color_token.as_deref()),
            (Some(green), None)
        );
    }
    assert_eq!(text.runs[1].style, own);

    let authored = node(None);
    let out = materialize_node_bindings(&authored, &occ, None, &view);
    let text = out.text.as_ref().expect("text");
    assert_eq!(out.fills, [solid_paint(1.0, 0.0, 0.0)]);
    for style in [&text.default_style, &text.runs[0].style] {
        assert_eq!(style.color, Some(red));
        assert_eq!(style.color_token.as_deref(), Some("t.stale"));
    }
}
