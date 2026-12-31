use super::*;
use crate::ir::{
    AutoLayout, CornerRadii, ExpandedInstance, LayoutBox, LayoutMode, NodeKind, OccurrenceId,
    Padding, PageMeta, VariableValue,
};
use crate::layout::materialize_node_bindings;
use crate::lint::lint_view;

#[test]
fn layout_binding_fixes_use_canonical_materializer_keys_and_are_idempotent() {
    let mut doc = AkDesignDocument {
        name: "autofix-canonical-keys".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("card")],
        }],
        ..AkDesignDocument::default()
    };
    let mut res = ResolvedView::default();
    res.tokens
        .values
        .insert("radius.md".to_owned(), VariableValue::Float(8.0));
    res.tokens
        .values
        .insert("space.gap".to_owned(), VariableValue::Float(7.0));
    res.tokens
        .values
        .insert("space.pad".to_owned(), VariableValue::Float(10.0));
    res.tokens
        .values
        .insert("space.row".to_owned(), VariableValue::Float(6.0));

    let page_id = NodeId::new("page-1");
    let page_occ = OccurrenceId::new("page-1");
    let page = NodeRecord {
        id: page_id.clone(),
        name: "Main".to_owned(),
        kind: NodeKind::Canvas,
        children: vec![NodeId::new("card")],
        ..NodeRecord::default()
    };
    res.instances.insert(
        page_occ.clone(),
        ExpandedInstance {
            occurrence_id: page_occ.clone(),
            source_node_id: page_id.clone(),
            component_id: None,
            parent: None,
            children: vec![OccurrenceId::new("card")],
            effective_node: page.clone(),
        },
    );
    doc.nodes.insert(page_id.clone(), page);

    let card_id = NodeId::new("card");
    let card_occ = OccurrenceId::new("card");
    let card = NodeRecord {
        id: card_id.clone(),
        name: "Card".to_owned(),
        kind: NodeKind::Frame,
        parent: Some(page_id),
        width: 120.0,
        height: 80.0,
        corner_radii: CornerRadii::uniform(8.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 7.0,
            counter_axis_spacing: Some(6.0),
            padding: Padding::uniform(10.0),
            ..AutoLayout::default()
        }),
        ..NodeRecord::default()
    };
    res.instances.insert(
        card_occ.clone(),
        ExpandedInstance {
            occurrence_id: card_occ.clone(),
            source_node_id: card_id.clone(),
            component_id: None,
            parent: Some(page_occ),
            children: Vec::new(),
            effective_node: card.clone(),
        },
    );
    res.layout.insert(
        card_occ.clone(),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            height: 80.0,
            ..LayoutBox::default()
        },
    );
    doc.nodes.insert(card_id.clone(), card);

    let cfg = LintConfig::default();
    let issues_1 = lint_view(&doc, &res, None, &cfg).issues;
    let plan = generate_fix_plan(&doc, &res, &issues_1);
    let applied = apply_fix_plan(&mut doc, &plan);
    assert_eq!(applied, 10);

    let updated = doc.nodes.get(&card_id).expect("card");
    let expected_keys = [
        ("corner_radius.top_left", "radius.md"),
        ("corner_radius.top_right", "radius.md"),
        ("corner_radius.bottom_right", "radius.md"),
        ("corner_radius.bottom_left", "radius.md"),
        ("gap", "space.gap"),
        ("padding.top", "space.pad"),
        ("padding.right", "space.pad"),
        ("padding.bottom", "space.pad"),
        ("padding.left", "space.pad"),
        ("counter_axis_spacing", "space.row"),
    ];
    for (key, tok) in expected_keys {
        assert_eq!(
            updated
                .variable_bindings
                .fields
                .get(key)
                .map(String::as_str),
            Some(tok),
            "expected binding {key} -> {tok}"
        );
    }
    assert!(
        updated
            .variable_bindings
            .fields
            .keys()
            .all(|k| !k.starts_with("corner_radii.") && !k.starts_with("auto_layout."))
    );

    let mut bound_vals = BTreeMap::new();
    for (key, tok) in &updated.variable_bindings.fields {
        if let Some(val) = res.tokens.values.get(tok) {
            bound_vals.insert(key.clone(), val.clone());
        }
    }
    res.bindings
        .node_values
        .insert(card_occ.clone(), bound_vals);
    let probe = NodeRecord {
        id: card_id.clone(),
        name: "Card".to_owned(),
        kind: NodeKind::Frame,
        corner_radii: CornerRadii::uniform(0.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 0.0,
            counter_axis_spacing: Some(0.0),
            padding: Padding::uniform(0.0),
            ..AutoLayout::default()
        }),
        ..NodeRecord::default()
    };
    let materialized = materialize_node_bindings(&probe, &card_occ, Some(&card_id), &res);
    assert_eq!(materialized.corner_radii, CornerRadii::uniform(8.0));
    let mat_al = materialized.auto_layout.as_ref().expect("auto_layout");
    assert!((mat_al.gap - 7.0).abs() < 1e-4);
    assert_eq!(mat_al.padding, Padding::uniform(10.0));
    assert_eq!(mat_al.counter_axis_spacing, Some(6.0));

    res.instances
        .get_mut(&card_occ)
        .expect("inst")
        .effective_node = updated.clone();
    let issues_2 = lint_view(&doc, &res, None, &cfg).issues;
    let plan_2 = generate_fix_plan(&doc, &res, &issues_2);
    assert!(
        plan_2.ops.is_empty(),
        "expected 0 ops, got {:?}",
        plan_2.ops
    );
}

#[test]
fn a_fix_on_an_instance_is_a_statement_of_it() {
    let source = r#"design "D" version=1 {
  component "C" id="c" w=40 h=40 radius=12 opacity=0.5
  artboard "S" id="s" w=90 h=90 {
    instance "c" id="own" radius=7 opacity=3
    instance "c" id="free"
  }
}
"#;
    let parse = |text: &str| {
        let parsed = crate::lang::parse_source(text, None, crate::ir::ParseMode::Strict);
        parsed.expect("parse").document
    };
    let mut doc = parse(source);
    let op = |id: &str, property: &str, value: f32| LintFixOp {
        node_id: NodeId::new(id),
        property: property.to_owned(),
        replacement: FixReplacement::from(value),
    };
    let corners = ["top_left", "top_right", "bottom_right", "bottom_left"];
    let corners = corners.map(|corner| format!("corner_radii.{corner}"));
    let mut ops = vec![op("own", "opacity", 1.0)];
    ops.extend(corners.iter().map(|corner| op("own", corner, 0.0)));
    ops.extend(corners.iter().map(|corner| op("free", corner, 8.0)));
    let plan = LintFixPlan {
        ops,
        ..LintFixPlan::default()
    };
    assert_eq!(apply_fix_plan(&mut doc, &plan), 5);

    let text = crate::traits::DesignFormatter::format(&crate::lang::AkDesignFormatter::new(), &doc);
    let again = parse(&text);
    let own = &again.nodes[&NodeId::new("own")];
    assert!(own.states_opacity() && own.states_corner_radii(), "{text}");
    assert_eq!(
        (own.opacity, own.corner_radii),
        (1.0, CornerRadii::default())
    );
    let free = &again.nodes[&NodeId::new("free")];
    assert!(
        !free.states_opacity() && !free.states_corner_radii(),
        "{text}"
    );
    assert_eq!(free.corner_radii, CornerRadii::default());
}
