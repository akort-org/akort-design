use super::*;
use crate::engine::resolve_document_view;
use crate::ir::{
    BlendMode, CapabilityDiagnostic, EffectKind, LayerOverride, LayerVisualOverride, PageMeta,
    SharedStyle, SharedStyleKind, UnknownEffectRaw,
};
use crate::limits::DesignLimits;
use crate::text_icons::CosmicTextShaper;

fn glass(visible: bool) -> Effect {
    Effect {
        visible,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::Exotic {
            kind: "GLASS".to_owned(),
            raw: UnknownEffectRaw::default(),
        },
        color_token: None,
    }
}

fn node(id: &str, kind: NodeKind, parent: Option<&str>, children: &[&str]) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        kind,
        parent: parent.map(NodeId::new),
        children: children.iter().map(|id| NodeId::new(*id)).collect(),
        width: 40.0,
        height: 20.0,
        ..NodeRecord::default()
    }
}

fn visual(path: &str, field: VisualField) -> InstanceOverride {
    let layer = LayerOverride {
        visual: Some(Box::new(LayerVisualOverride::new(vec![field]))),
        ..LayerOverride::default()
    };
    InstanceOverride {
        target_path: path.to_owned(),
        value: OverrideValue::Layer(Box::new(layer)),
    }
}

fn effects(path: &str, effects: Vec<Effect>) -> InstanceOverride {
    visual(path, VisualField::Effects(effects.into()))
}

/// Component `c` with the text `label` and the frame `box`; `a` and `b` on the page show it.
fn document(overrides: Vec<InstanceOverride>) -> AkDesignDocument {
    let mut a = node("a", NodeKind::Instance, None, &[]);
    a.component_id = Some(NodeId::new("c"));
    let mut b = a.clone();
    b.id = NodeId::new("b");
    a.instance_overrides = overrides;
    let nodes = [
        node("c", NodeKind::Component, None, &["label", "box"]),
        node("label", NodeKind::Text, Some("c"), &[]),
        node("box", NodeKind::Frame, Some("c"), &[]),
        a,
        b,
    ];
    let style = SharedStyle {
        name: "ice".to_owned(),
        kind: SharedStyleKind::Effect,
        effects: vec![glass(true)],
        ..SharedStyle::default()
    };
    AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("p"),
            root_children: ["c", "a", "b"].map(NodeId::new).into(),
            ..PageMeta::default()
        }],
        nodes: nodes.map(|node| (node.id.clone(), node)).into(),
        styles: [("ice".to_owned(), style)].into(),
        ..AkDesignDocument::default()
    }
}

fn layer<'a>(doc: &'a mut AkDesignDocument, id: &str) -> &'a mut NodeRecord {
    doc.nodes.get_mut(&NodeId::new(id)).expect("layer")
}

fn lines(found: Vec<CapabilityDiagnostic>) -> Vec<(String, bool)> {
    let glass = found.into_iter().filter(|d| d.code == "GlassNotDrawn");
    glass
        .map(|d| {
            (
                d.node_id.unwrap_or_default(),
                d.message.contains("override"),
            )
        })
        .collect()
}

/// What the view reports, which has to agree with what the document alone tells.
fn reported(doc: &AkDesignDocument) -> Vec<(String, bool)> {
    let limits = DesignLimits::default();
    let shaper = CosmicTextShaper::new();
    let view = resolve_document_view(doc, None, None, &shaper, &limits).expect("resolve");
    let found = lines(view.diagnostics);
    assert_eq!(
        found,
        lines(super::super::resolve::ignored_values(doc, None, &limits))
    );
    found
}

fn by_override(id: &str) -> Vec<(String, bool)> {
    vec![(id.to_owned(), true)]
}

fn by_layer(id: &str) -> Vec<(String, bool)> {
    vec![(id.to_owned(), false)]
}

#[test]
fn an_override_that_puts_glass_on_a_text_names_its_instance() {
    let stated = document(vec![effects("label", vec![glass(true)])]);
    assert_eq!(reported(&stated), by_override("a"));
    let styled = VisualField::EffectStyle(Some("ice".into()));
    assert_eq!(
        reported(&document(vec![visual("label", styled)])),
        by_override("a")
    );
}

#[test]
fn an_override_with_hidden_glass_or_for_a_frame_is_not_reported() {
    let hidden = document(vec![effects("label", vec![glass(false)])]);
    assert_eq!(reported(&hidden), []);
    let frame = document(vec![effects("box", vec![glass(true)])]);
    assert_eq!(reported(&frame), []);
    let mut gone = document(vec![effects("label", vec![glass(true)])]);
    layer(&mut gone, "a").visible = false;
    assert_eq!(reported(&gone), []);
}

#[test]
fn glass_of_a_component_is_reported_once_for_all_its_instances() {
    let mut doc = document(Vec::new());
    layer(&mut doc, "label").effects = vec![glass(true)];
    assert_eq!(reported(&doc), by_layer("label"));
    layer(&mut doc, "label").effects.clear();
    let refs = &mut layer(&mut doc, "label").style_refs;
    refs.insert("effect".to_owned(), "ice".to_owned());
    assert_eq!(reported(&doc), by_layer("label"));
}

#[test]
fn every_kind_without_an_outline_is_reported() {
    for kind in [NodeKind::Text, NodeKind::TextPath, NodeKind::Icon] {
        let mut doc = document(Vec::new());
        layer(&mut doc, "label").kind = kind;
        layer(&mut doc, "label").effects = vec![glass(true)];
        assert_eq!(reported(&doc), by_layer("label"), "{kind:?}");
    }
}

#[test]
fn imported_glass_is_counted_without_a_node() {
    let mut doc = document(Vec::new());
    let guid = crate::ir::WireGuid {
        session_id: 1,
        local_id: 2,
    };
    layer(&mut doc, "label").wire_guid = Some(guid);
    layer(&mut doc, "label").effects = vec![glass(true)];
    let found = super::super::resolve::ignored_values(&doc, None, &DesignLimits::default());
    let [found] = found.as_slice() else {
        panic!("{found:#?}");
    };
    assert_eq!(found.node_id, None);
    assert_eq!(
        found.message,
        "1 imported glass effect(s) on a text or an icon are kept for the .fig file, but not drawn, e.g. in label"
    );
}

#[test]
fn a_root_that_cannot_be_expanded_is_reported() {
    let mut doc = document(Vec::new());
    layer(&mut doc, "label").effects = vec![glass(true)];
    let limits = DesignLimits {
        max_expanded_instances: 0,
        ..DesignLimits::default()
    };
    let found = super::super::resolve::ignored_values(&doc, None, &limits);
    let found = found
        .iter()
        .map(|d| (d.code.as_str(), d.node_id.as_deref()));
    let found: Vec<_> = found.collect();
    assert!(found.contains(&("GlassNotChecked", Some("a"))), "{found:?}");
}
