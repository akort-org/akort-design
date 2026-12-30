use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, InstanceOverride, LayoutBox, NodeId, NodeKind, OccurrenceId, OverrideValue,
    PageMeta, Transform2D,
};
use akort_design::limits::DesignLimits;
use akort_design::scene::{
    ancestors, emit_metadata_xml, emit_metadata_xml_with_limits, expand_scene, expand_subtree,
    find_nodes, subtree_ids,
};

use crate::common::make_node;

#[test]
fn subtree_queries_and_metadata_xml_escaping_and_depth() {
    let mut doc = AkDesignDocument {
        name: "Akort & Co".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("header")],
        }],
        ..AkDesignDocument::default()
    };

    let mut header = make_node("header", NodeKind::Frame, r#"Nav & "Title" <v1> 'ok'"#);
    header.children = vec![NodeId::new("logo"), NodeId::new("title")];
    header.width = 1440.0;
    header.height = 64.0;

    let mut logo = make_node("logo", NodeKind::Icon, "Logo");
    logo.parent = Some(NodeId::new("header"));
    logo.width = 24.0;
    logo.height = 24.0;
    logo.transform = Transform2D {
        m02: 16.0,
        m12: 20.0,
        ..Transform2D::identity()
    };

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("header"));
    title.visible = false;
    title.children = vec![NodeId::new("nested-badge")];

    let mut badge = make_node("nested-badge", NodeKind::Rectangle, "Badge");
    badge.parent = Some(NodeId::new("title"));
    badge.width = 10.5;
    badge.height = 10.0;

    for n in [header, logo, title, badge] {
        doc.nodes.insert(n.id.clone(), n);
    }

    // Subtree / ancestors / find helpers.
    assert_eq!(
        ancestors(&doc, &NodeId::new("nested-badge")).expect("ancestors"),
        vec![NodeId::new("title"), NodeId::new("header")]
    );
    assert_eq!(
        subtree_ids(&doc, &NodeId::new("header")).expect("subtree"),
        vec![
            NodeId::new("header"),
            NodeId::new("logo"),
            NodeId::new("title"),
            NodeId::new("nested-badge"),
        ]
    );
    let icons = find_nodes(&doc, Some(&NodeId::new("header")), |n| {
        n.kind == NodeKind::Icon
    })
    .expect("find icons");
    assert_eq!(icons, vec![NodeId::new("logo")]);

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("header"),
        LayoutBox {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 64.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("header/title"),
        LayoutBox {
            x: 48.0,
            y: 18.5,
            width: 200.0,
            height: 28.0,
            ..LayoutBox::default()
        },
    );

    // Full subtree XML from `header`.
    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), None).expect("emit xml");
    assert!(
        xml.contains(
            r#"<frame id="header" name="Nav &amp; &quot;Title&quot; &lt;v1&gt; &apos;ok&apos;" x="0" y="0" width="1440" height="64">"#
        ),
        "unexpected header xml:\n{xml}"
    );
    assert!(
        !xml.contains("&amp;amp;"),
        "XML must not double-escape entities:\n{xml}"
    );
    assert!(
        xml.contains(r#"<icon id="logo" name="Logo" x="16" y="20" width="24" height="24"/>"#),
        "unexpected logo xml:\n{xml}"
    );
    assert!(
        xml.contains(r#"<text id="title" name="Title" x="48" y="18.5" width="200" height="28" visible="false">"#),
        "unexpected title xml:\n{xml}"
    );
    assert!(
        xml.contains(
            r#"<rect id="nested-badge" name="Badge" x="0" y="0" width="10.5" height="10"/>"#
        ),
        "unexpected badge xml:\n{xml}"
    );

    // Depth-bounded XML (max_depth = 0 emits only root as empty element).
    let xml_d0 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), Some(0))
        .expect("emit xml depth 0");
    assert!(!xml_d0.contains("logo"));
    assert!(!xml_d0.contains("title"));
    assert!(xml_d0.ends_with("/>"));

    // Depth-bounded XML (max_depth = 1 includes immediate children but omits grandchildren).
    let xml_d1 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("header")), Some(1))
        .expect("emit xml depth 1");
    assert!(xml_d1.contains(r#"id="logo""#));
    assert!(xml_d1.contains(r#"id="title""#));
    assert!(!xml_d1.contains("nested-badge"));

    // Document-root XML with escaping on document name.
    let doc_xml = emit_metadata_xml(&doc, &layout, None, Some(2)).expect("emit doc xml");
    assert!(doc_xml.contains(r#"<document name="Akort &amp; Co">"#));
    assert!(doc_xml.contains(r#"<page id="page-1" name="Main">"#));
    assert!(doc_xml.contains(r#"<frame id="header""#));
    assert!(!doc_xml.contains(r#"id="logo""#));

    // Missing root returns NotFound.
    assert!(matches!(
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("does-not-exist")), None),
        Err(DesignError::NotFound(_))
    ));
}

#[test]
fn metadata_xml_strips_invalid_xml10_control_chars() {
    let mut node = make_node(
        "ctrl-node",
        NodeKind::Text,
        "Hello\u{0000}\u{0007}\u{000B}\u{001F}\u{FFFE} World\tOK",
    );
    node.parent = Some(NodeId::new("page-1"));
    let mut doc = AkDesignDocument {
        name: "Doc\u{0000}\u{0007}Title\u{000B}\u{001F}".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Page\u{0001}One".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("ctrl-node")],
        }],
        ..AkDesignDocument::default()
    };
    doc.nodes.insert(node.id.clone(), node);

    let xml = emit_metadata_xml(&doc, &BTreeMap::new(), None, None).expect("emit xml");
    for bad in [
        '\u{0000}', '\u{0001}', '\u{0007}', '\u{000B}', '\u{001F}', '\u{FFFE}',
    ] {
        assert!(!xml.contains(bad), "disallowed XML char {bad:?} in:\n{xml}");
    }
    assert!(xml.contains(r#"<document name="DocTitle">"#), "xml:\n{xml}");
    assert!(
        xml.contains(r#"<page id="page-1" name="PageOne">"#),
        "xml:\n{xml}"
    );
    assert!(
        xml.contains("name=\"Hello World\tOK\""),
        "expected preserved valid chars in:\n{xml}"
    );
    roxmltree::Document::parse(&xml).expect("sanitized XML must be well-formed XML 1.0");
}

#[test]
fn metadata_xml_resolves_nested_selection_occurrence_path() {
    let mut header = make_node("header", NodeKind::Frame, "Header");
    header.parent = Some(NodeId::new("page-1"));
    header.children = vec![NodeId::new("title")];

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("header"));
    title.children = vec![NodeId::new("nested-badge")];

    let mut badge = make_node("nested-badge", NodeKind::Rectangle, "Badge");
    badge.parent = Some(NodeId::new("title"));

    let orphan_leaf = make_node("orphan-leaf", NodeKind::Rectangle, "Orphan");

    let mut doc = AkDesignDocument {
        name: "NestedXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("header")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [header, title, badge, orphan_leaf] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("header/title"),
        LayoutBox {
            x: 48.0,
            y: 18.5,
            width: 200.0,
            height: 28.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("header/title/nested-badge"),
        LayoutBox {
            x: 256.0,
            y: 20.0,
            width: 12.0,
            height: 12.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("expanded-host/orphan-leaf"),
        LayoutBox {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
            ..LayoutBox::default()
        },
    );

    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("title")), None).expect("emit xml");
    assert!(
        xml.contains(r#"<text id="title" name="Title" x="48" y="18.5" width="200" height="28">"#),
        "expected computed layout bounds for nested title:\n{xml}"
    );
    assert!(
        xml.contains(
            r#"<rect id="nested-badge" name="Badge" x="256" y="20" width="12" height="12"/>"#
        ),
        "expected computed layout bounds for nested badge:\n{xml}"
    );

    let orphan_xml = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("orphan-leaf")), None)
        .expect("emit orphan xml");
    assert!(
        orphan_xml.contains(
            r#"<rect id="orphan-leaf" name="Orphan" x="10" y="20" width="30" height="40"/>"#
        ),
        "expected suffix fallback layout bounds:\n{orphan_xml}"
    );
}

#[test]
fn metadata_xml_resolves_nested_slot_fill_and_child_expanded_paths() {
    let mut instance = make_node("instance", NodeKind::Instance, "Instance");
    instance.parent = Some(NodeId::new("page-1"));
    instance.children = vec![NodeId::new("fill")];

    let mut fill = make_node("fill", NodeKind::Frame, "Fill");
    fill.parent = Some(NodeId::new("instance"));
    fill.slot_name = Some("body".to_owned());
    fill.children = vec![NodeId::new("fill-badge")];

    let mut fill_badge = make_node("fill-badge", NodeKind::Rectangle, "FillBadge");
    fill_badge.parent = Some(NodeId::new("fill"));

    let mut doc = AkDesignDocument {
        name: "NestedSlotXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("instance")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [instance, fill, fill_badge] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("other/body/fill"),
        LayoutBox {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("instance/body/fill"),
        LayoutBox {
            x: 24.0,
            y: 60.0,
            width: 280.0,
            height: 96.0,
            ..LayoutBox::default()
        },
    );
    layout.insert(
        OccurrenceId::new("instance/body/fill/fill-badge"),
        LayoutBox {
            x: 40.0,
            y: 72.0,
            width: 16.0,
            height: 16.0,
            ..LayoutBox::default()
        },
    );

    let fill_xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("fill")), None).expect("emit fill xml");
    assert!(
        fill_xml.contains(r#"<frame id="fill" name="Fill" x="24" y="60" width="280" height="96">"#),
        "expected expanded slot fill bounds:\n{fill_xml}"
    );
    assert!(
        fill_xml.contains(
            r#"<rect id="fill-badge" name="FillBadge" x="40" y="72" width="16" height="16"/>"#
        ),
        "expected expanded slot fill child bounds:\n{fill_xml}"
    );

    let inst_xml = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("instance")), None)
        .expect("emit instance xml");
    assert!(
        inst_xml.contains(r#"<frame id="fill" name="Fill" x="24" y="60" width="280" height="96">"#),
        "expected instance subtree fill bounds:\n{inst_xml}"
    );
    assert!(
        inst_xml.contains(
            r#"<rect id="fill-badge" name="FillBadge" x="40" y="72" width="16" height="16"/>"#
        ),
        "expected instance subtree fill-badge bounds:\n{inst_xml}"
    );
}

#[test]
fn untagged_instance_children_are_expanded_and_dangling_children_error() {
    let mut comp = make_node("comp", NodeKind::Component, "Comp");
    comp.children = vec![NodeId::new("comp-title"), NodeId::new("body-wrap")];

    let mut comp_title = make_node("comp-title", NodeKind::Text, "Title");
    comp_title.parent = Some(NodeId::new("comp"));

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("comp"));
    body_wrap.children = vec![NodeId::new("body-def")];

    let mut body_def = make_node("body-def", NodeKind::Text, "DefaultBody");
    body_def.parent = Some(NodeId::new("body-wrap"));
    body_def.slot_name = Some("body".to_owned());

    let mut inst = make_node("inst", NodeKind::Instance, "Inst");
    inst.parent = Some(NodeId::new("page-1"));
    inst.component_id = Some(NodeId::new("comp"));
    inst.children = vec![
        NodeId::new("extra-before"),
        NodeId::new("body-fill"),
        NodeId::new("extra-after"),
        NodeId::new("unconsumed-fill"),
    ];

    let mut extra_before = make_node("extra-before", NodeKind::Rectangle, "ExtraBefore");
    extra_before.parent = Some(NodeId::new("inst"));

    let mut body_fill = make_node("body-fill", NodeKind::Text, "BodyFill");
    body_fill.parent = Some(NodeId::new("inst"));
    body_fill.slot_name = Some("body".to_owned());

    let mut extra_after = make_node("extra-after", NodeKind::Icon, "ExtraAfter");
    extra_after.parent = Some(NodeId::new("inst"));

    let mut unconsumed_fill = make_node("unconsumed-fill", NodeKind::Text, "FooterFill");
    unconsumed_fill.parent = Some(NodeId::new("inst"));
    unconsumed_fill.slot_name = Some("footer".to_owned());

    let mut doc = AkDesignDocument {
        name: "UntaggedInstChildren".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("inst")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        comp,
        comp_title,
        body_wrap,
        body_def,
        inst,
        extra_before,
        body_fill,
        extra_after,
        unconsumed_fill,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let expanded = expand_scene(&doc, &NodeId::new("page-1")).expect("expand scene");
    assert_eq!(
        expanded[&OccurrenceId::new("inst/body-wrap")].children,
        vec![OccurrenceId::new("inst/body-wrap/body-fill")]
    );
    assert_eq!(
        expanded[&OccurrenceId::new("inst")].children,
        vec![
            OccurrenceId::new("inst/comp-title"),
            OccurrenceId::new("inst/body-wrap"),
            OccurrenceId::new("inst/extra-before"),
            OccurrenceId::new("inst/extra-after"),
            OccurrenceId::new("inst/unconsumed-fill"),
        ]
    );

    let mut dangling_doc = doc;
    dangling_doc
        .nodes
        .get_mut(&NodeId::new("inst"))
        .expect("inst")
        .children
        .push(NodeId::new("missing-child"));
    assert!(matches!(
        expand_scene(&dangling_doc, &NodeId::new("page-1")),
        Err(DesignError::NotFound(_))
    ));
    assert!(matches!(
        expand_subtree(&dangling_doc, &NodeId::new("inst")),
        Err(DesignError::NotFound(_))
    ));
}

#[test]
fn metadata_xml_expands_instances_slots_untagged_overrides_and_respects_max_depth() {
    let mut btn_comp = make_node("btn-comp", NodeKind::Component, "Button");
    btn_comp.children = vec![NodeId::new("btn-label")];

    let mut btn_label = make_node("btn-label", NodeKind::Text, "BtnLabel");
    btn_label.parent = Some(NodeId::new("btn-comp"));

    let mut card_comp = make_node("card-comp", NodeKind::Component, "Card");
    card_comp.children = vec![
        NodeId::new("title"),
        NodeId::new("cta-inst"),
        NodeId::new("body-wrap"),
    ];

    let mut title = make_node("title", NodeKind::Text, "Title");
    title.parent = Some(NodeId::new("card-comp"));
    title.transform = Transform2D {
        m02: 5.0,
        m12: 6.0,
        ..Transform2D::identity()
    };
    title.width = 77.0;
    title.height = 19.0;

    let mut cta_inst = make_node("cta-inst", NodeKind::Instance, "CTA");
    cta_inst.parent = Some(NodeId::new("card-comp"));
    cta_inst.component_id = Some(NodeId::new("btn-comp"));

    let mut body_wrap = make_node("body-wrap", NodeKind::Frame, "BodyWrap");
    body_wrap.parent = Some(NodeId::new("card-comp"));
    body_wrap.children = vec![NodeId::new("body-def")];

    let mut body_def = make_node("body-def", NodeKind::Text, "DefaultBody");
    body_def.parent = Some(NodeId::new("body-wrap"));
    body_def.slot_name = Some("body".to_owned());

    let mut screen = make_node("screen", NodeKind::Frame, "Screen");
    screen.parent = Some(NodeId::new("page-1"));
    screen.children = vec![
        NodeId::new("inst-a"),
        NodeId::new("inst-b"),
        NodeId::new("inst-c"),
    ];

    let mut inst_a = make_node("inst-a", NodeKind::Instance, "CardA");
    inst_a.parent = Some(NodeId::new("screen"));
    inst_a.component_id = Some(NodeId::new("card-comp"));
    inst_a.children = vec![NodeId::new("fill-a"), NodeId::new("extra-a")];
    inst_a.instance_overrides = vec![InstanceOverride {
        target_path: "title".to_owned(),
        value: OverrideValue::Visible(false),
    }];

    let mut fill_a = make_node("fill-a", NodeKind::Text, "FillA");
    fill_a.parent = Some(NodeId::new("inst-a"));
    fill_a.slot_name = Some("body".to_owned());

    let mut extra_a = make_node("extra-a", NodeKind::Rectangle, "ExtraA");
    extra_a.parent = Some(NodeId::new("inst-a"));

    let mut inst_b = make_node("inst-b", NodeKind::Instance, "CardB");
    inst_b.parent = Some(NodeId::new("screen"));
    inst_b.component_id = Some(NodeId::new("card-comp"));

    let mut inst_c = make_node("inst-c", NodeKind::Instance, "CardC");
    inst_c.parent = Some(NodeId::new("screen"));
    inst_c.component_id = Some(NodeId::new("card-comp"));

    let mut doc = AkDesignDocument {
        name: "ExpandedXml".to_owned(),
        pages: vec![PageMeta {
            id: NodeId::new("page-1"),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("screen")],
        }],
        ..AkDesignDocument::default()
    };
    for n in [
        btn_comp, btn_label, card_comp, title, cta_inst, body_wrap, body_def, screen, inst_a,
        fill_a, extra_a, inst_b, inst_c,
    ] {
        doc.nodes.insert(n.id.clone(), n);
    }

    let make_box = |x, y, width, height| LayoutBox {
        x,
        y,
        width,
        height,
        ..LayoutBox::default()
    };
    let mut layout = BTreeMap::new();
    layout.insert(
        OccurrenceId::new("screen/inst-a"),
        make_box(10.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/title"),
        make_box(20.0, 30.0, 100.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/cta-inst/btn-label"),
        make_box(25.0, 60.0, 80.0, 18.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/body-wrap/fill-a"),
        make_box(20.0, 85.0, 200.0, 24.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-a/extra-a"),
        make_box(20.0, 110.0, 40.0, 10.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b"),
        make_box(400.0, 20.0, 300.0, 120.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/title"),
        make_box(410.0, 30.0, 120.0, 20.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/cta-inst/btn-label"),
        make_box(415.0, 60.0, 90.0, 18.0),
    );
    layout.insert(
        OccurrenceId::new("screen/inst-b/body-wrap/body-def"),
        make_box(410.0, 85.0, 180.0, 24.0),
    );

    let xml =
        emit_metadata_xml(&doc, &layout, Some(&NodeId::new("screen")), None).expect("emit xml");
    roxmltree::Document::parse(&xml).expect("expanded metadata XML must be well-formed");

    for expected in [
        r#"<instance id="inst-a" name="CardA" x="10" y="20" width="300" height="120">"#,
        r#"<text id="screen/inst-a/title" name="Title" x="20" y="30" width="100" height="20" visible="false"/>"#,
        r#"<text id="screen/inst-a/cta-inst/btn-label" name="BtnLabel" x="25" y="60" width="80" height="18"/>"#,
        r#"<text id="screen/inst-a/body-wrap/fill-a" name="FillA" x="20" y="85" width="200" height="24"/>"#,
        r#"<rect id="screen/inst-a/extra-a" name="ExtraA" x="20" y="110" width="40" height="10"/>"#,
        r#"<instance id="inst-b" name="CardB" x="400" y="20" width="300" height="120">"#,
        r#"<text id="screen/inst-b/title" name="Title" x="410" y="30" width="120" height="20"/>"#,
        r#"<text id="screen/inst-b/cta-inst/btn-label" name="BtnLabel" x="415" y="60" width="90" height="18"/>"#,
        r#"<text id="screen/inst-b/body-wrap/body-def" name="DefaultBody" x="410" y="85" width="180" height="24"/>"#,
        r#"<text id="screen/inst-c/title" name="Title" x="5" y="6" width="77" height="19"/>"#,
    ] {
        assert!(xml.contains(expected), "missing `{expected}` in:\n{xml}");
    }
    assert!(
        !xml.contains("screen/inst-a/body-wrap/body-def"),
        "replaced slot default must not appear in inst-a:\n{xml}"
    );

    let xml_d0 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("inst-a")), Some(0))
        .expect("emit inst-a depth 0");
    assert!(xml_d0.contains(r#"id="inst-a""#), "xml:\n{xml_d0}");
    assert!(xml_d0.ends_with("/>"), "xml:\n{xml_d0}");
    for forbidden in ["title", "cta-inst", "body-wrap", "extra-a"] {
        assert!(
            !xml_d0.contains(forbidden),
            "depth 0 must omit `{forbidden}`:\n{xml_d0}"
        );
    }

    let xml_d1 = emit_metadata_xml(&doc, &layout, Some(&NodeId::new("inst-a")), Some(1))
        .expect("emit inst-a depth 1");
    for expected in [
        r#"id="screen/inst-a/title""#,
        r#"id="screen/inst-a/cta-inst""#,
        r#"id="screen/inst-a/body-wrap""#,
        r#"id="screen/inst-a/extra-a""#,
    ] {
        assert!(
            xml_d1.contains(expected),
            "missing `{expected}` at depth 1:\n{xml_d1}"
        );
    }
    for forbidden in ["btn-label", "fill-a"] {
        assert!(
            !xml_d1.contains(forbidden),
            "depth 1 must omit grandchild `{forbidden}`:\n{xml_d1}"
        );
    }
}

#[test]
fn emit_metadata_xml_with_limits_honors_custom_limits() {
    let page_id = NodeId::new("page-1");
    let mut doc = AkDesignDocument {
        name: "XmlLimits".to_owned(),
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Main".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("root")],
        }],
        ..AkDesignDocument::default()
    };
    let ids = ["root", "n1", "n2", "n3", "leaf"];
    for (i, id) in ids.iter().enumerate() {
        let mut node = make_node(id, NodeKind::Frame, id);
        node.parent = if i == 0 {
            Some(page_id.clone())
        } else {
            Some(NodeId::new(ids[i - 1]))
        };
        if i + 1 < ids.len() {
            node.children = vec![NodeId::new(ids[i + 1])];
        }
        doc.nodes.insert(node.id.clone(), node);
    }

    let tight = DesignLimits {
        max_ast_depth: 2,
        ..DesignLimits::default()
    };
    assert!(matches!(
        emit_metadata_xml_with_limits(&doc, &BTreeMap::new(), None, None, &tight),
        Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            max: 2,
            ..
        })
    ));

    let xml =
        emit_metadata_xml_with_limits(&doc, &BTreeMap::new(), None, None, &DesignLimits::default())
            .expect("default metadata xml");
    roxmltree::Document::parse(&xml).expect("metadata XML must be well-formed");
    assert!(xml.contains(r#"id="leaf""#), "xml:\n{xml}");
}
