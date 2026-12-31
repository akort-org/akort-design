#![forbid(unsafe_code)]

mod aspect_ratio;
mod boolean_scaling;
mod common;
mod figma_flex_rules;
mod flex_grid;
mod implicit_size;
mod regressions;
mod sizing;
mod text_hug;
mod token_bindings;
mod transforms;

use std::collections::BTreeMap;

use akort_design::ir::{
    Align, AutoLayout, ExpandedInstance, LayoutMode, LineHeight, NodeId, NodeKind, NodeRecord,
    OccurrenceId, Padding, ResolvedStyleSnapshot, ResolvedView, SizingMode, SourceId,
    TextAutoResize, TextData, TextStyle, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue,
};
use akort_design::layout::{TaffyLayoutEngine, resolve_occurrence, resolve_root_occurrence};
use akort_design::scene::expand_scene;
use akort_design::traits::LayoutEngine;
use akort_design::variables::resolve_view_bindings;

use common::{MockTextShaper, assert_approx, make_doc, make_frame, make_rect};

#[test]
fn expanded_instances_layout_via_resolved_view() {
    let mut root = make_frame("root", 0.0, 0.0, 0.0, 0.0, vec!["inst-a"]);
    root.layout_sizing_h = SizingMode::Hug;
    root.layout_sizing_v = SizingMode::Hug;
    root.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(8.0),
        gap: 12.0,
        ..Default::default()
    });
    let mut inst_placeholder = make_frame("inst-a", 0.0, 0.0, 0.0, 0.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;

    let mut eff_btn = make_frame("btn-comp", 0.0, 0.0, 0.0, 0.0, vec![]);
    eff_btn.layout_sizing_h = SizingMode::Hug;
    eff_btn.layout_sizing_v = SizingMode::Hug;
    eff_btn.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(10.0),
        gap: 6.0,
        ..Default::default()
    });
    let eff_icon = make_rect("btn-icon", 0.0, 0.0, 16.0, 16.0);
    let eff_label = make_rect("btn-label", 0.0, 0.0, 64.0, 20.0);

    let occ_inst = OccurrenceId::new("inst-a");
    let occ_icon = occ_inst.child("icon");
    let occ_label = occ_inst.child("label");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-a"),
            component_id: Some(NodeId::new("btn-comp")),
            parent: Some(OccurrenceId::new("root")),
            children: vec![occ_icon.clone(), occ_label.clone()],
            effective_node: eff_btn,
        },
    );
    resolved.instances.insert(
        occ_icon.clone(),
        ExpandedInstance {
            occurrence_id: occ_icon.clone(),
            source_node_id: NodeId::new("btn-icon"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_icon,
        },
    );
    resolved.instances.insert(
        occ_label.clone(),
        ExpandedInstance {
            occurrence_id: occ_label.clone(),
            source_node_id: NodeId::new("btn-label"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_label,
        },
    );

    let doc = make_doc(vec!["root"], vec![root, inst_placeholder]);
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("instance layout succeeds");

    assert_approx(map[&occ_icon].x, 18.0, "icon.x");
    assert_approx(map[&occ_icon].y, 18.0, "icon.y");
    assert_approx(map[&occ_label].x, 40.0, "label.x");
    assert_approx(map[&occ_label].y, 18.0, "label.y");
    assert_approx(map[&occ_inst].width, 106.0, "inst.w");
    assert_approx(map[&occ_inst].height, 40.0, "inst.h");
    assert_approx(map[&OccurrenceId::new("root")].width, 122.0, "root.w");
    assert_approx(map[&OccurrenceId::new("root")].height, 56.0, "root.h");
}

#[test]
fn layout_honors_resolved_variable_bindings() {
    let mut row = make_frame(
        "row",
        0.0,
        0.0,
        0.0,
        0.0,
        vec!["c1", "c2", "lbl", "lbl-styled", "inst-override"],
    );
    row.layout_sizing_h = SizingMode::Hug;
    row.layout_sizing_v = SizingMode::Hug;
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        padding: Padding::uniform(0.0),
        ..Default::default()
    });
    row.variable_bindings
        .fields
        .insert("gap".to_owned(), "space.md".to_owned());

    let c1 = make_rect("c1", 0.0, 0.0, 20.0, 30.0);
    let c2 = make_rect("c2", 0.0, 0.0, 10.0, 20.0);

    let lbl = NodeRecord {
        id: NodeId::new("lbl"),
        name: "lbl".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "hello".to_owned(),
            default_style: TextStyle {
                font_size: 10.0,
                line_height: LineHeight::Auto,
                ..Default::default()
            },
            auto_resize: TextAutoResize::WidthAndHeight,
            ..Default::default()
        }),
        ..Default::default()
    };

    let lbl_styled = NodeRecord {
        id: NodeId::new("lbl-styled"),
        name: "lbl-styled".to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: "hello".to_owned(),
            default_style: TextStyle {
                font_size: 10.0,
                line_height: LineHeight::Auto,
                ..Default::default()
            },
            auto_resize: TextAutoResize::WidthAndHeight,
            ..Default::default()
        }),
        ..Default::default()
    };

    let mut inst_placeholder = make_frame("inst-override", 0.0, 0.0, 20.0, 20.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;

    let mut eff_box = make_rect("comp-box", 0.0, 0.0, 20.0, 20.0);
    eff_box
        .variable_bindings
        .fields
        .insert("height".to_owned(), "tokens.h".to_owned());
    let occ_inst = OccurrenceId::new("row").child("inst-override");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-override"),
            component_id: Some(NodeId::new("comp-box")),
            parent: Some(OccurrenceId::new("row")),
            children: Vec::new(),
            effective_node: eff_box,
        },
    );

    resolved.bindings.node_values.insert(
        OccurrenceId::new("row"),
        BTreeMap::from([
            ("gap".to_owned(), VariableValue::Float(24.0)),
            ("padding".to_owned(), VariableValue::Float(10.0)),
            ("padding.left".to_owned(), VariableValue::Float(16.0)),
        ]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("c1"),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(80.0))]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("c2"),
        BTreeMap::from([("min_width".to_owned(), VariableValue::Float(50.0))]),
    );
    resolved.bindings.resolved_styles.insert(
        OccurrenceId::new("lbl"),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "body".to_owned(),
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    font_size: 15.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("lbl"),
        BTreeMap::from([("text.font_size".to_owned(), VariableValue::Float(20.0))]),
    );
    resolved.bindings.resolved_styles.insert(
        OccurrenceId::new("lbl-styled"),
        BTreeMap::from([(
            "text".to_owned(),
            ResolvedStyleSnapshot {
                style_name: "body".to_owned(),
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    font_size: 15.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("comp-box"),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(40.0))]),
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("inst-override"),
        BTreeMap::from([("height".to_owned(), VariableValue::Float(35.0))]),
    );
    resolved.bindings.node_values.insert(
        occ_inst.clone(),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(90.0))]),
    );

    let doc = make_doc(
        vec!["row"],
        vec![row, c1, c2, lbl, lbl_styled, inst_placeholder],
    );
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("bound variable layout succeeds");

    let c1_b = map[&OccurrenceId::new("c1")];
    assert_approx(c1_b.x, 16.0, "c1.x honors padding.left");
    assert_approx(c1_b.y, 10.0, "c1.y honors padding shorthand");
    assert_approx(c1_b.width, 80.0, "c1.w honors width binding");

    let c2_b = map[&OccurrenceId::new("c2")];
    assert_approx(c2_b.x, 120.0, "c2.x honors 24px gap");
    assert_approx(c2_b.width, 50.0, "c2.w honors min_width binding");

    let lbl_b = map[&OccurrenceId::new("lbl")];
    assert_approx(lbl_b.x, 194.0, "lbl.x honors 24px gap");
    assert_approx(lbl_b.width, 60.0, "lbl.w honors text.font_size=20");
    assert_approx(lbl_b.height, 24.0, "lbl.h honors text.font_size=20");

    let lbl_s_b = map[&OccurrenceId::new("lbl-styled")];
    assert_approx(lbl_s_b.x, 278.0, "lbl-styled.x");
    assert_approx(
        lbl_s_b.width,
        45.0,
        "lbl-styled.w honors resolved_styles=15",
    );
    assert_approx(
        lbl_s_b.height,
        18.0,
        "lbl-styled.h honors resolved_styles=15",
    );

    let inst_b = map[&occ_inst];
    assert_approx(inst_b.x, 347.0, "inst.x");
    assert_approx(inst_b.width, 90.0, "occ override beats unscoped fallback");
    assert_approx(inst_b.height, 35.0, "source_node_id fallback applies");

    let row_b = map[&OccurrenceId::new("row")];
    assert_approx(row_b.width, 447.0, "row.w");
    assert_approx(row_b.height, 55.0, "row.h");

    // End-to-end real VariableCollection -> expand_scene -> resolve_view_bindings -> layout.
    let mut e2e_row = make_frame("e2e-row", 0.0, 0.0, 0.0, 0.0, vec!["e2e-a", "e2e-b"]);
    e2e_row.layout_sizing_h = SizingMode::Hug;
    e2e_row.layout_sizing_v = SizingMode::Hug;
    e2e_row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        ..Default::default()
    });
    e2e_row
        .variable_bindings
        .fields
        .insert("gap".to_owned(), "space.md".to_owned());
    let e2e_a = make_rect("e2e-a", 0.0, 0.0, 50.0, 20.0);
    let e2e_b = make_rect("e2e-b", 0.0, 0.0, 60.0, 20.0);

    let mut e2e_doc = make_doc(vec!["e2e-row"], vec![e2e_row, e2e_a, e2e_b]);
    e2e_doc.collections.insert(
        "space".to_owned(),
        VariableCollection {
            name: "space".to_owned(),
            default_mode: "default".to_owned(),
            modes: vec![VariableMode {
                id: "default".to_owned(),
                name: "Default".to_owned(),
            }],
            variables: BTreeMap::from([(
                "md".to_owned(),
                VariableDef {
                    name: "md".to_owned(),
                    var_type: VariableType::Float,
                    values_by_mode: BTreeMap::from([(
                        "default".to_owned(),
                        VariableValue::Float(24.0),
                    )]),
                    description: None,
                    semantic: None,
                    usage: None,
                },
            )]),
        },
    );
    let e2e_instances =
        expand_scene(&e2e_doc, &NodeId::new("page-1")).expect("expand scene succeeds");
    let (e2e_tokens, e2e_bindings) = resolve_view_bindings(&e2e_doc, &e2e_instances, None)
        .expect("resolve view bindings succeeds");
    let e2e_resolved = ResolvedView {
        active_modes: e2e_tokens.active_modes.clone(),
        tokens: e2e_tokens,
        bindings: e2e_bindings,
        instances: e2e_instances,
        ..Default::default()
    };
    let e2e_map = TaffyLayoutEngine
        .compute_layout(
            &e2e_doc,
            &NodeId::new("page-1"),
            &e2e_resolved,
            &MockTextShaper,
        )
        .expect("e2e variable collection layout succeeds");
    let e2e_occ_row = OccurrenceId::new("e2e-row");
    let e2e_occ_a = e2e_occ_row.child("e2e-a");
    let e2e_occ_b = e2e_occ_row.child("e2e-b");
    assert_approx(e2e_map[&e2e_occ_a].x, 0.0, "e2e a.x");
    assert_approx(
        e2e_map[&e2e_occ_b].x,
        74.0,
        "e2e b.x honors resolved 24px gap",
    );
    assert_approx(e2e_map[&e2e_occ_row].width, 134.0, "e2e row.w");

    // Occurrence-specific shorthand overrides flat per-side/per-corner fallback, and raw scoped child resolves without an ExpandedInstance.
    let pad_root = make_frame("pad-root", 0.0, 0.0, 200.0, 100.0, vec!["pad-box"]);
    let mut pad_box = make_frame("pad-box", 0.0, 0.0, 0.0, 0.0, vec!["pad-child"]);
    pad_box.layout_sizing_h = SizingMode::Hug;
    pad_box.layout_sizing_v = SizingMode::Hug;
    pad_box.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(0.0),
        ..Default::default()
    });
    let pad_child = make_rect("pad-child", 0.0, 0.0, 30.0, 20.0);

    let scoped_pad_box = OccurrenceId::new("pad-root").child("pad-box");
    let scoped_pad_child = scoped_pad_box.child("pad-child");

    let mut prec_resolved = ResolvedView::default();
    prec_resolved.bindings.node_values.insert(
        OccurrenceId::new("pad-box"),
        BTreeMap::from([
            ("padding.left".to_owned(), VariableValue::Float(4.0)),
            (
                "corner_radius.top_left".to_owned(),
                VariableValue::Float(4.0),
            ),
        ]),
    );
    prec_resolved.bindings.node_values.insert(
        scoped_pad_box.clone(),
        BTreeMap::from([
            ("padding".to_owned(), VariableValue::Float(16.0)),
            ("corner_radius".to_owned(), VariableValue::Float(12.0)),
        ]),
    );
    prec_resolved.bindings.node_values.insert(
        scoped_pad_child.clone(),
        BTreeMap::from([("width".to_owned(), VariableValue::Float(50.0))]),
    );

    let prec_doc = make_doc(vec!["pad-root"], vec![pad_root, pad_box, pad_child]);
    let root_occ = resolve_root_occurrence(&prec_doc, &prec_resolved, &NodeId::new("pad-root"))
        .expect("root resolves");
    assert_eq!(
        root_occ.children,
        vec![(scoped_pad_box.clone(), NodeId::new("pad-box"))]
    );
    let resolved_pad = resolve_occurrence(
        &prec_doc,
        &prec_resolved,
        &scoped_pad_box,
        &NodeId::new("pad-box"),
    )
    .expect("scoped raw box resolves");
    assert_approx(
        resolved_pad.node.auto_layout.as_ref().unwrap().padding.left,
        16.0,
        "occ shorthand padding overrides flat padding.left",
    );
    assert_approx(
        resolved_pad.node.corner_radii.top_left,
        12.0,
        "occ shorthand corner_radius overrides flat corner_radius.top_left",
    );
    assert_eq!(
        resolved_pad.children,
        vec![(scoped_pad_child.clone(), NodeId::new("pad-child"))]
    );
    let resolved_child = resolve_occurrence(
        &prec_doc,
        &prec_resolved,
        &scoped_pad_child,
        &NodeId::new("pad-child"),
    )
    .expect("scoped raw child resolves without ExpandedInstance");
    assert_approx(resolved_child.node.width, 50.0, "scoped raw child width");
    let prec_map = TaffyLayoutEngine
        .compute_layout(
            &prec_doc,
            &NodeId::new("page-1"),
            &prec_resolved,
            &MockTextShaper,
        )
        .expect("precedence layout succeeds");
    assert_approx(prec_map[&scoped_pad_child].x, 16.0, "scoped child x=16");
    assert_approx(prec_map[&scoped_pad_child].y, 16.0, "scoped child y=16");
    assert_approx(prec_map[&scoped_pad_child].width, 50.0, "scoped child w=50");
    assert_approx(
        prec_map[&scoped_pad_box].width,
        82.0,
        "scoped box w=16+50+16",
    );
    assert_approx(
        prec_map[&scoped_pad_box].height,
        52.0,
        "scoped box h=16+20+16",
    );
}

#[test]
fn structural_instance_beats_sibling_binding_alias_and_merges_bindings() {
    let root = make_frame("root", 0.0, 0.0, 300.0, 100.0, vec!["inst-node"]);
    let mut inst_placeholder = make_frame("inst-node", 0.0, 0.0, 0.0, 0.0, vec![]);
    inst_placeholder.kind = NodeKind::Instance;
    inst_placeholder.source_id = Some(SourceId::new_unchecked("btn-src"));

    let mut eff_btn = make_frame("btn-comp", 0.0, 0.0, 0.0, 0.0, vec![]);
    eff_btn.source_id = Some(SourceId::new_unchecked("btn-src"));
    eff_btn.layout_sizing_h = SizingMode::Hug;
    eff_btn.layout_sizing_v = SizingMode::Hug;
    eff_btn.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 0.0,
        padding: Padding::uniform(8.0),
        ..Default::default()
    });
    let eff_icon = make_rect("btn-icon", 0.0, 0.0, 16.0, 16.0);
    let eff_label = make_rect("btn-label", 0.0, 0.0, 60.0, 20.0);

    let occ_inst = OccurrenceId::new("root").child("btn-src");
    let occ_icon = occ_inst.child("icon");
    let occ_label = occ_inst.child("label");

    let mut resolved = ResolvedView::default();
    resolved.instances.insert(
        occ_inst.clone(),
        ExpandedInstance {
            occurrence_id: occ_inst.clone(),
            source_node_id: NodeId::new("inst-node"),
            component_id: Some(NodeId::new("btn-comp")),
            parent: Some(OccurrenceId::new("root")),
            children: vec![occ_icon.clone(), occ_label.clone()],
            effective_node: eff_btn,
        },
    );
    resolved.instances.insert(
        occ_icon.clone(),
        ExpandedInstance {
            occurrence_id: occ_icon.clone(),
            source_node_id: NodeId::new("btn-icon"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_icon,
        },
    );
    resolved.instances.insert(
        occ_label.clone(),
        ExpandedInstance {
            occurrence_id: occ_label.clone(),
            source_node_id: NodeId::new("btn-label"),
            component_id: None,
            parent: Some(occ_inst.clone()),
            children: Vec::new(),
            effective_node: eff_label,
        },
    );
    resolved.bindings.node_values.insert(
        OccurrenceId::new("root").child("inst-node"),
        BTreeMap::from([("gap".to_owned(), VariableValue::Float(24.0))]),
    );

    let doc = make_doc(vec!["root"], vec![root, inst_placeholder]);

    let root_occ =
        resolve_root_occurrence(&doc, &resolved, &NodeId::new("root")).expect("root resolves");
    assert_eq!(
        root_occ.children,
        vec![(occ_inst.clone(), NodeId::new("inst-node"))]
    );
    let resolved_inst = resolve_occurrence(&doc, &resolved, &occ_inst, &NodeId::new("inst-node"))
        .expect("structural instance resolves");
    assert_eq!(resolved_inst.children.len(), 2);
    assert_approx(
        resolved_inst.node.auto_layout.as_ref().unwrap().gap,
        24.0,
        "sibling binding alias merges gap=24",
    );

    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("layout succeeds with structural instance and sibling binding alias");

    assert_approx(map[&occ_icon].x, 8.0, "icon.x");
    assert_approx(map[&occ_icon].y, 8.0, "icon.y");
    assert_approx(map[&occ_label].x, 48.0, "label.x honors merged 24px gap");
    assert_approx(map[&occ_label].y, 8.0, "label.y");
    assert_approx(map[&occ_inst].width, 116.0, "btn.w");
    assert_approx(map[&occ_inst].height, 36.0, "btn.h");
}

#[test]
fn f197_empty_hug_keeps_authored_size_when_unstretched_and_stretches_on_cross_axis() {
    let make_empty_hug = |id: &str, w: f32, h: f32, align_self: Option<Align>| {
        let mut f = make_frame(id, 0.0, 0.0, w, h, vec![]);
        f.layout_sizing_h = SizingMode::Hug;
        f.layout_sizing_v = SizingMode::Hug;
        f.align_self = align_self;
        f.auto_layout = Some(AutoLayout {
            mode: LayoutMode::Vertical,
            ..Default::default()
        });
        f
    };

    let standalone = make_empty_hug("standalone", 100.0, 100.0, None);

    let mut row_start = make_frame(
        "row-start",
        0.0,
        0.0,
        200.0,
        100.0,
        vec!["child-self-stretch"],
    );
    row_start.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Start,
        ..Default::default()
    });
    let child_self_stretch = make_empty_hug("child-self-stretch", 40.0, 20.0, Some(Align::Stretch));

    let mut row_stretch = make_frame(
        "row-stretch",
        0.0,
        0.0,
        200.0,
        100.0,
        vec!["child-row-stretch"],
    );
    row_stretch.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Stretch,
        ..Default::default()
    });
    let child_row_stretch = make_empty_hug("child-row-stretch", 40.0, 20.0, None);

    let mut col_stretch = make_frame(
        "col-stretch",
        0.0,
        0.0,
        120.0,
        200.0,
        vec!["child-col-stretch"],
    );
    col_stretch.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        align_items: Align::Stretch,
        ..Default::default()
    });
    let child_col_stretch = make_empty_hug("child-col-stretch", 40.0, 20.0, None);

    let doc = make_doc(
        vec!["standalone", "row-start", "row-stretch", "col-stretch"],
        vec![
            standalone,
            row_start,
            child_self_stretch,
            row_stretch,
            child_row_stretch,
            col_stretch,
            child_col_stretch,
        ],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("f197 layout succeeds");

    let standalone_box = map[&OccurrenceId::new("standalone")];
    assert_approx(standalone_box.width, 100.0, "unstretched empty hug width");
    assert_approx(standalone_box.height, 100.0, "unstretched empty hug height");

    let self_stretch_box = map[&OccurrenceId::new("child-self-stretch")];
    assert_approx(
        self_stretch_box.width,
        40.0,
        "align_self stretch main width",
    );
    assert_approx(
        self_stretch_box.height,
        100.0,
        "align_self stretch cross height",
    );

    let row_stretch_box = map[&OccurrenceId::new("child-row-stretch")];
    assert_approx(row_stretch_box.width, 40.0, "parent row stretch main width");
    assert_approx(
        row_stretch_box.height,
        100.0,
        "parent row stretch cross height",
    );

    let col_stretch_box = map[&OccurrenceId::new("child-col-stretch")];
    assert_approx(
        col_stretch_box.width,
        120.0,
        "parent col stretch cross width",
    );
    assert_approx(
        col_stretch_box.height,
        20.0,
        "parent col stretch main height",
    );
}

fn make_empty_hug_frame(id: &str, w: f32, h: f32, align_self: Option<Align>) -> NodeRecord {
    let mut f = make_frame(id, 0.0, 0.0, w, h, vec![]);
    f.layout_sizing_h = SizingMode::Hug;
    f.layout_sizing_v = SizingMode::Hug;
    f.align_self = align_self;
    f.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Vertical,
        ..Default::default()
    });
    f
}

fn make_hug_parent(
    id: &str,
    mode: LayoutMode,
    align_items: Align,
    children: Vec<&str>,
) -> NodeRecord {
    let mut f = make_frame(id, 0.0, 0.0, 0.0, 0.0, children);
    f.layout_sizing_h = SizingMode::Hug;
    f.layout_sizing_v = SizingMode::Hug;
    f.auto_layout = Some(AutoLayout {
        mode,
        align_items,
        ..Default::default()
    });
    f
}

#[test]
fn f197_hug_parent_with_single_stretched_empty_hug_child_keeps_authored_cross_size() {
    let row_items = make_hug_parent(
        "row-items",
        LayoutMode::Horizontal,
        Align::Stretch,
        vec!["child-items"],
    );
    let child_items = make_empty_hug_frame("child-items", 40.0, 20.0, None);

    let row_self = make_hug_parent(
        "row-self",
        LayoutMode::Horizontal,
        Align::Start,
        vec!["child-self"],
    );
    let child_self = make_empty_hug_frame("child-self", 40.0, 20.0, Some(Align::Stretch));

    let col_items = make_hug_parent(
        "col-items",
        LayoutMode::Vertical,
        Align::Stretch,
        vec!["child-col"],
    );
    let child_col = make_empty_hug_frame("child-col", 40.0, 20.0, None);

    let doc = make_doc(
        vec!["row-items", "row-self", "col-items"],
        vec![
            row_items,
            child_items,
            row_self,
            child_self,
            col_items,
            child_col,
        ],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("f197 hug parent single stretched empty child layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("row-items")].height,
        20.0,
        "row-items.h",
    );
    assert_approx(
        map[&OccurrenceId::new("child-items")].height,
        20.0,
        "child-items.h",
    );
    assert_approx(
        map[&OccurrenceId::new("child-items")].width,
        40.0,
        "child-items.w",
    );

    assert_approx(
        map[&OccurrenceId::new("row-self")].height,
        20.0,
        "row-self.h",
    );
    assert_approx(
        map[&OccurrenceId::new("child-self")].height,
        20.0,
        "child-self.h",
    );
    assert_approx(
        map[&OccurrenceId::new("child-self")].width,
        40.0,
        "child-self.w",
    );

    assert_approx(
        map[&OccurrenceId::new("col-items")].width,
        40.0,
        "col-items.w",
    );
    assert_approx(
        map[&OccurrenceId::new("child-col")].width,
        40.0,
        "child-col.w",
    );
    assert_approx(
        map[&OccurrenceId::new("child-col")].height,
        20.0,
        "child-col.h",
    );
}

#[test]
fn f197_hug_parent_with_stretched_empty_hug_child_and_taller_sibling_stretches_to_sibling() {
    let row_items = make_hug_parent(
        "row-items",
        LayoutMode::Horizontal,
        Align::Stretch,
        vec!["empty-a", "tall-a"],
    );
    let empty_a = make_empty_hug_frame("empty-a", 40.0, 20.0, None);
    let tall_a = make_rect("tall-a", 0.0, 0.0, 50.0, 100.0);

    let row_self = make_hug_parent(
        "row-self",
        LayoutMode::Horizontal,
        Align::Start,
        vec!["empty-b", "tall-b"],
    );
    let empty_b = make_empty_hug_frame("empty-b", 40.0, 20.0, Some(Align::Stretch));
    let tall_b = make_rect("tall-b", 0.0, 0.0, 50.0, 100.0);

    let doc = make_doc(
        vec!["row-items", "row-self"],
        vec![row_items, empty_a, tall_a, row_self, empty_b, tall_b],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("f197 hug parent with taller sibling layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("row-items")].height,
        100.0,
        "row-items.h",
    );
    assert_approx(
        map[&OccurrenceId::new("empty-a")].height,
        100.0,
        "empty-a.h",
    );
    assert_approx(map[&OccurrenceId::new("empty-a")].width, 40.0, "empty-a.w");

    assert_approx(
        map[&OccurrenceId::new("row-self")].height,
        100.0,
        "row-self.h",
    );
    assert_approx(
        map[&OccurrenceId::new("empty-b")].height,
        100.0,
        "empty-b.h",
    );
    assert_approx(map[&OccurrenceId::new("empty-b")].width, 40.0, "empty-b.w");
}

#[test]
fn f197_fixed_small_parent_with_stretched_empty_hug_child_stretches_to_parent() {
    let mut row_items = make_frame("row-fixed-items", 0.0, 0.0, 200.0, 10.0, vec!["empty-a"]);
    row_items.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Stretch,
        ..Default::default()
    });
    let empty_a = make_empty_hug_frame("empty-a", 40.0, 20.0, None);

    let mut row_self = make_frame("row-fixed-self", 0.0, 0.0, 200.0, 10.0, vec!["empty-b"]);
    row_self.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Start,
        ..Default::default()
    });
    let empty_b = make_empty_hug_frame("empty-b", 40.0, 20.0, Some(Align::Stretch));

    let doc = make_doc(
        vec!["row-fixed-items", "row-fixed-self"],
        vec![row_items, empty_a, row_self, empty_b],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("f197 fixed 10px parent layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("row-fixed-items")].height,
        10.0,
        "fixed-items.h",
    );
    assert_approx(map[&OccurrenceId::new("empty-a")].height, 10.0, "empty-a.h");
    assert_approx(map[&OccurrenceId::new("empty-a")].width, 40.0, "empty-a.w");

    assert_approx(
        map[&OccurrenceId::new("row-fixed-self")].height,
        10.0,
        "fixed-self.h",
    );
    assert_approx(map[&OccurrenceId::new("empty-b")].height, 10.0, "empty-b.h");
    assert_approx(map[&OccurrenceId::new("empty-b")].width, 40.0, "empty-b.w");
}

#[test]
fn f197_fixed_outer_stretching_nested_hug_row_does_not_overflow_empty_child() {
    let mut outer_fixed = make_frame("outer-fixed", 0.0, 0.0, 200.0, 10.0, vec!["mid-hug"]);
    outer_fixed.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        align_items: Align::Stretch,
        ..Default::default()
    });
    let mid_hug = make_hug_parent(
        "mid-hug",
        LayoutMode::Horizontal,
        Align::Stretch,
        vec!["leaf-empty"],
    );
    let leaf_empty = make_empty_hug_frame("leaf-empty", 40.0, 20.0, None);

    let outer_hug = make_hug_parent(
        "outer-hug",
        LayoutMode::Horizontal,
        Align::Stretch,
        vec!["mid-hug-2"],
    );
    let mid_hug_2 = make_hug_parent(
        "mid-hug-2",
        LayoutMode::Horizontal,
        Align::Stretch,
        vec!["leaf-empty-2"],
    );
    let leaf_empty_2 = make_empty_hug_frame("leaf-empty-2", 40.0, 20.0, None);

    let doc = make_doc(
        vec!["outer-fixed", "outer-hug"],
        vec![
            outer_fixed,
            mid_hug,
            leaf_empty,
            outer_hug,
            mid_hug_2,
            leaf_empty_2,
        ],
    );
    let map = TaffyLayoutEngine
        .compute_layout(
            &doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            &MockTextShaper,
        )
        .expect("f197 nested stretched hug row layout succeeds");

    assert_approx(
        map[&OccurrenceId::new("outer-fixed")].height,
        10.0,
        "outer-fixed.h",
    );
    assert_approx(map[&OccurrenceId::new("mid-hug")].height, 10.0, "mid-hug.h");
    assert_approx(
        map[&OccurrenceId::new("leaf-empty")].height,
        10.0,
        "leaf-empty.h",
    );
    assert_approx(
        map[&OccurrenceId::new("leaf-empty")].width,
        40.0,
        "leaf-empty.w",
    );

    assert_approx(
        map[&OccurrenceId::new("outer-hug")].height,
        20.0,
        "outer-hug.h",
    );
    assert_approx(
        map[&OccurrenceId::new("mid-hug-2")].height,
        20.0,
        "mid-hug-2.h",
    );
    assert_approx(
        map[&OccurrenceId::new("leaf-empty-2")].height,
        20.0,
        "leaf-empty-2.h",
    );
}
