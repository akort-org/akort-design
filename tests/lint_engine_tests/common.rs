use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AutoLayout, BlendMode, ColorRgba, CornerRadii, ExpandedInstance, FontSpec,
    LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, Padding, PageMeta, Paint,
    PaintKind, ResolvedView, TextData, TextStyle, VariableCollection, VariableDef, VariableMode,
    VariableType, VariableValue,
};
use akort_design::lint::{
    LintConfig, OPENPENCIL_RULE_IDS, RULE_NO_DUPLICATE_SUBTREE, RULE_PREFER_EXISTING_COMPONENT,
};

pub(crate) fn solid_paint(color: ColorRgba) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    }
}

pub(crate) fn white() -> ColorRgba {
    ColorRgba::new(1.0, 1.0, 1.0, 1.0)
}

pub(crate) fn black() -> ColorRgba {
    ColorRgba::new(0.0, 0.0, 0.0, 1.0)
}

pub(crate) fn make_text_node(
    id: &str,
    name: &str,
    content: &str,
    font_size: f32,
    weight: u16,
    color: ColorRgba,
) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: name.to_owned(),
        kind: NodeKind::Text,
        width: 120.0,
        height: 24.0,
        text: Some(TextData {
            content: content.to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: if weight >= 700 { "Bold" } else { "Regular" }.to_owned(),
                    weight,
                    italic: false,
                },
                font_size,
                color: Some(color),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    }
}

pub(crate) fn insert_node(
    doc: &mut AkDesignDocument,
    resolved: &mut ResolvedView,
    node: NodeRecord,
    parent: Option<&str>,
    layout: Option<LayoutBox>,
) {
    let id = node.id.clone();
    let occ = OccurrenceId::new(id.as_str());
    let mut stored = node.clone();
    stored.parent = parent.map(NodeId::new);
    if let Some(pid) = parent {
        let pnode = doc.nodes.get_mut(&NodeId::new(pid)).expect("parent in doc");
        pnode.children.push(id.clone());
        let pocc = OccurrenceId::new(pid);
        let pinst = resolved
            .instances
            .get_mut(&pocc)
            .expect("parent in resolved");
        pinst.children.push(occ.clone());
    }
    let inst = ExpandedInstance {
        occurrence_id: occ.clone(),
        source_node_id: id.clone(),
        component_id: stored.component_id.clone(),
        parent: parent.map(OccurrenceId::new),
        children: Vec::new(),
        effective_node: stored.clone(),
    };
    doc.nodes.insert(id, stored);
    resolved.instances.insert(occ.clone(), inst);
    if let Some(bx) = layout {
        resolved.layout.insert(occ, bx);
    }
}

pub(crate) fn make_doc_with_page(bg: Option<ColorRgba>) -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument {
        name: "test".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: bg,
            background_token: None,
            root_children: Vec::new(),
        }],
        ..AkDesignDocument::default()
    };
    let mut resolved = ResolvedView::default();
    let page_node = NodeRecord {
        id: NodeId::new("page-1"),
        name: "Main".to_owned(),
        kind: NodeKind::Canvas,
        ..NodeRecord::default()
    };
    insert_node(&mut doc, &mut resolved, page_node, None, None);
    (doc, resolved)
}

pub(crate) fn config_only(rule_id: &str) -> LintConfig {
    let mut cfg = LintConfig::default();
    for &id in OPENPENCIL_RULE_IDS {
        if id != rule_id {
            cfg.disabled_rules.insert(id.to_owned());
        }
    }
    cfg.disabled_rules
        .insert(RULE_PREFER_EXISTING_COMPONENT.to_owned());
    cfg.disabled_rules
        .insert(RULE_NO_DUPLICATE_SUBTREE.to_owned());
    cfg
}

pub(crate) fn build_pill_subtree_in_doc(
    doc: &mut AkDesignDocument,
    prefix: &str,
    name: &str,
    kind: NodeKind,
    fill_color: ColorRgba,
    label: &str,
    icon: &str,
) -> NodeId {
    let root_id = NodeId::new(prefix);
    let icon_id = NodeId::new(format!("{prefix}-icon"));
    let text_id = NodeId::new(format!("{prefix}-label"));
    let dot_id = NodeId::new(format!("{prefix}-dot"));

    let auto = AutoLayout {
        mode: LayoutMode::Horizontal,
        gap: 4.0,
        padding: Padding::uniform(8.0),
        ..AutoLayout::default()
    };

    let root = NodeRecord {
        id: root_id.clone(),
        name: name.to_owned(),
        kind,
        children: vec![icon_id.clone(), text_id.clone(), dot_id.clone()],
        auto_layout: Some(auto),
        corner_radii: CornerRadii::uniform(8.0),
        fills: vec![solid_paint(fill_color)],
        width: 96.0,
        height: 28.0,
        ..NodeRecord::default()
    };
    let icon_node = NodeRecord {
        id: icon_id.clone(),
        parent: Some(root_id.clone()),
        name: "Icon".to_owned(),
        kind: NodeKind::Icon,
        icon_name: Some(icon.to_owned()),
        width: 12.0,
        height: 12.0,
        ..NodeRecord::default()
    };
    let mut text_node = make_text_node(text_id.as_str(), "Label", label, 12.0, 500, black());
    text_node.parent = Some(root_id.clone());
    let dot_node = NodeRecord {
        id: dot_id.clone(),
        parent: Some(root_id.clone()),
        name: "Dot".to_owned(),
        kind: NodeKind::Ellipse,
        fills: vec![solid_paint(black())],
        width: 6.0,
        height: 6.0,
        ..NodeRecord::default()
    };

    doc.nodes.insert(root_id.clone(), root);
    doc.nodes.insert(icon_id, icon_node);
    doc.nodes.insert(text_id, text_node);
    doc.nodes.insert(dot_id, dot_node);
    root_id
}

pub(crate) fn mirror_subtree_into_resolved(
    doc: &AkDesignDocument,
    resolved: &mut ResolvedView,
    root_id: &NodeId,
    parent_occ: Option<&OccurrenceId>,
) {
    let mut stack = vec![(root_id.clone(), parent_occ.cloned())];
    while let Some((nid, pocc)) = stack.pop() {
        let Some(node) = doc.nodes.get(&nid) else {
            continue;
        };
        let occ = OccurrenceId::new(nid.as_str());
        let children: Vec<OccurrenceId> = node
            .children
            .iter()
            .map(|c| OccurrenceId::new(c.as_str()))
            .collect();
        if let Some(ref p) = pocc
            && let Some(pinst) = resolved.instances.get_mut(p)
            && !pinst.children.contains(&occ)
        {
            pinst.children.push(occ.clone());
        }
        resolved.instances.insert(
            occ.clone(),
            ExpandedInstance {
                occurrence_id: occ.clone(),
                source_node_id: nid.clone(),
                component_id: node.component_id.clone(),
                parent: pocc,
                children,
                effective_node: node.clone(),
            },
        );
        for child_id in node.children.iter().rev() {
            stack.push((child_id.clone(), Some(occ.clone())));
        }
    }
}

pub(crate) fn build_five_node_card(
    doc: &mut AkDesignDocument,
    resolved: &mut ResolvedView,
    prefix: &str,
    name: &str,
    title: &str,
    subtitle: &str,
    accent: ColorRgba,
) -> NodeId {
    let parent = "page-1";
    let card_id = format!("{prefix}-root");
    let header_id = format!("{prefix}-header");
    let icon_id = format!("{prefix}-icon");
    let title_id = format!("{prefix}-title");
    let sub_id = format!("{prefix}-sub");

    let card = NodeRecord {
        id: NodeId::new(&card_id),
        name: name.to_owned(),
        kind: NodeKind::Frame,
        fills: vec![solid_paint(white())],
        corner_radii: CornerRadii::uniform(12.0),
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 8.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        width: 240.0,
        height: 120.0,
        ..NodeRecord::default()
    };
    let header = NodeRecord {
        id: NodeId::new(&header_id),
        name: "Header".to_owned(),
        kind: NodeKind::Frame,
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Horizontal,
            gap: 8.0,
            ..AutoLayout::default()
        }),
        width: 208.0,
        height: 24.0,
        ..NodeRecord::default()
    };
    let icon = NodeRecord {
        id: NodeId::new(&icon_id),
        name: "BadgeIcon".to_owned(),
        kind: NodeKind::Icon,
        icon_name: Some("star".to_owned()),
        fills: vec![solid_paint(accent)],
        width: 16.0,
        height: 16.0,
        ..NodeRecord::default()
    };
    let title_node = make_text_node(&title_id, "Title", title, 16.0, 600, black());
    let sub_node = make_text_node(&sub_id, "Subtitle", subtitle, 12.0, 400, black());

    insert_node(doc, resolved, card, Some(parent), None);
    insert_node(doc, resolved, header, Some(&card_id), None);
    insert_node(doc, resolved, icon, Some(&header_id), None);
    insert_node(doc, resolved, title_node, Some(&header_id), None);
    insert_node(doc, resolved, sub_node, Some(&card_id), None);
    NodeId::new(card_id)
}

pub(crate) fn make_color_collection(
    name: &str,
    var_name: &str,
    color: ColorRgba,
) -> VariableCollection {
    let mut vars = BTreeMap::new();
    vars.insert(
        var_name.to_owned(),
        VariableDef {
            name: var_name.to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Color(color))]),
            description: None,
            semantic: None,
            usage: None,
        },
    );
    VariableCollection {
        name: name.to_owned(),
        default_mode: "default".to_owned(),
        modes: vec![VariableMode {
            id: "default".to_owned(),
            name: "default".to_owned(),
        }],
        variables: vars,
    }
}

pub(crate) fn config_dedup_only() -> LintConfig {
    let mut cfg = LintConfig::default();
    for &id in OPENPENCIL_RULE_IDS {
        cfg.disabled_rules.insert(id.to_owned());
    }
    cfg
}
