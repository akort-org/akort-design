use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AutoLayout, CodeConnectEntry, CodeConnectLabel, ColorRgba, CornerRadii,
    ExpandedInstance, FontSpec, LayoutBox, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Padding, Paint, PaintKind, ResolvedView, SourceId, Stroke, TextData, TextStyle, VariableValue,
};

pub(crate) fn build_card_fixture() -> (AkDesignDocument, ResolvedView) {
    let mut doc = AkDesignDocument::default();

    let title = NodeRecord {
        id: NodeId::new("card.title"),
        source_id: Some(SourceId::new_unchecked("card.title")),
        parent: Some(NodeId::new("card")),
        kind: NodeKind::Text,
        name: "Title".to_owned(),
        width: 288.0,
        height: 24.0,
        text: Some(TextData {
            content: "Hello World".to_owned(),
            default_style: TextStyle {
                font: FontSpec {
                    family: "Inter".to_owned(),
                    style: "SemiBold".to_owned(),
                    weight: 600,
                    italic: false,
                },
                font_size: 18.0,
                color: Some(ColorRgba::new(0.067, 0.094, 0.153, 1.0)),
                color_token: Some("$text-primary".to_owned()),
                ..TextStyle::default()
            },
            ..TextData::default()
        }),
        ..NodeRecord::default()
    };

    let card = NodeRecord {
        id: NodeId::new("card"),
        source_id: Some(SourceId::new_unchecked("card")),
        children: vec![NodeId::new("card.title")],
        kind: NodeKind::Frame,
        name: "Status Card".to_owned(),
        width: 320.0,
        height: 120.0,
        corner_radii: CornerRadii::uniform(8.0),
        fills: vec![Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::from_hex("#123456").unwrap(),
                token_ref: Some("$bg-card".to_owned()),
            },
            ..Paint::default()
        }],
        strokes: vec![Stroke {
            paint: Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::from_hex("#654321").unwrap(),
                    token_ref: None,
                },
                ..Paint::default()
            },
            weight: 1.0,
            ..Stroke::default()
        }],
        auto_layout: Some(AutoLayout {
            mode: LayoutMode::Vertical,
            gap: 12.0,
            padding: Padding::uniform(16.0),
            ..AutoLayout::default()
        }),
        ..NodeRecord::default()
    };

    doc.nodes.insert(NodeId::new("card"), card.clone());
    doc.nodes.insert(NodeId::new("card.title"), title.clone());

    doc.code_connect.insert(
        "card".to_owned(),
        CodeConnectEntry {
            node_id: "card".to_owned(),
            source: "src/components/status_card.rs".to_owned(),
            component_name: "StatusCard".to_owned(),
            label: CodeConnectLabel::Gpui,
            prop_map: BTreeMap::from([("title".to_owned(), "card.title".to_owned())]),
        },
    );
    doc.code_connect.insert(
        "card.title".to_owned(),
        CodeConnectEntry {
            node_id: "card.title".to_owned(),
            source: "src/components/heading.tsx".to_owned(),
            component_name: "Heading".to_owned(),
            label: CodeConnectLabel::React,
            prop_map: BTreeMap::new(),
        },
    );

    let mut resolved = ResolvedView::default();
    resolved.tokens.values.insert(
        "$bg-card".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#123456").unwrap()),
    );
    resolved.tokens.values.insert(
        "$text-primary".to_owned(),
        VariableValue::Color(ColorRgba::from_hex("#111827").unwrap()),
    );

    let card_occ = OccurrenceId::new("card");
    let title_occ = OccurrenceId::new("card/title");
    resolved.instances.insert(
        card_occ.clone(),
        ExpandedInstance {
            occurrence_id: card_occ.clone(),
            source_node_id: NodeId::new("card"),
            component_id: None,
            parent: None,
            children: vec![title_occ.clone()],
            effective_node: card,
        },
    );
    resolved.instances.insert(
        title_occ.clone(),
        ExpandedInstance {
            occurrence_id: title_occ.clone(),
            source_node_id: NodeId::new("card.title"),
            component_id: None,
            parent: Some(card_occ.clone()),
            children: Vec::new(),
            effective_node: title,
        },
    );
    resolved.layout.insert(
        card_occ,
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 320.0,
            height: 120.0,
            render_x: 10.0,
            render_y: 20.0,
            render_width: 320.0,
            render_height: 120.0,
        },
    );
    resolved.layout.insert(
        title_occ,
        LayoutBox {
            x: 26.0,
            y: 36.0,
            width: 288.0,
            height: 24.0,
            render_x: 26.0,
            render_y: 36.0,
            render_width: 288.0,
            render_height: 24.0,
        },
    );

    (doc, resolved)
}
