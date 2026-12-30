//! What the recorder keeps of the page behind an exported node, and what it reports as left out.
use super::super::record_boolean::test_support::{command_tags, node, solid};
use super::super::{RecordInputs, record_node_display_list, record_page_display_list};
use super::*;
use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
use crate::ir::{
    ColorRgba, CornerRadii, Effect, GradientStop, PageMeta, PreservedFigData, RenderFacts,
    SharedPreservedFigData, Stroke, StrokeAlign, UnloadedLayer, WireGuid,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::display_list::DisplayList;
use crate::raster::resolve_standalone_target;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const GREY: ColorRgba = ColorRgba {
    r: 0.96,
    g: 0.96,
    b: 0.96,
    a: 1.0,
};

fn effect(kind: EffectKind) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind,
        color_token: None,
    }
}

fn glass(id: &str, xywh: [f32; 4]) -> NodeRecord {
    let mut glass = node(id, NodeKind::Frame, xywh, &[]);
    glass.effects = vec![effect(EffectKind::BackgroundBlur { radius: 6.0 })];
    glass.fills = vec![solid(1.0)];
    glass
}

fn section(id: &str, red: f32, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
    let mut section = node(id, NodeKind::Section, xywh, children);
    section.fills = vec![solid(red)];
    section
}

/// Two sections far out on the page, the inner one around the glass, which lies at (1000.25, 520).
fn nested() -> Vec<NodeRecord> {
    vec![
        section("outer", 0.1, [900.0, 500.0, 400.0, 300.0], &["inner"]),
        section("inner", 0.2, [50.25, 10.0, 200.0, 100.0], &["glass"]),
        glass("glass", [50.0, 10.0, 40.0, 20.0]),
    ]
}

fn with_doc<T>(
    nodes: Vec<NodeRecord>,
    on_page: &[&str],
    background: Option<ColorRgba>,
    record: impl FnOnce(&AkDesignDocument, RecordInputs<'_>) -> T,
) -> T {
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background,
            background_token: None,
            root_children: on_page.iter().map(|id| NodeId::new(*id)).collect(),
        }],
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let resolved = ResolvedView::default();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(4 * 1024 * 1024),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    record(&doc, inputs)
}

/// Exports `glass` from a page of this colour that holds `on_page`, bottom to top.
fn export(nodes: Vec<NodeRecord>, on_page: &[&str], background: Option<ColorRgba>) -> DisplayList {
    with_doc(nodes, on_page, background, |doc, inputs| {
        let resolved = inputs.resolved;
        let target = resolve_standalone_target(doc, resolved, &NodeId::new("glass")).unwrap();
        record_node_display_list(inputs, &target, None, Some(1.0))
            .unwrap()
            .0
    })
}

fn left_out(list: &DisplayList) -> Vec<&str> {
    let found = list.diagnostics.iter();
    found
        .filter(|diag| diag.code == "BlurBackdropIncomplete")
        .filter_map(|diag| diag.node_id.as_deref())
        .collect()
}

/// Red and position of each solid fill.
fn fills(list: &DisplayList) -> Vec<(f32, [f32; 2])> {
    let commands = list.commands.iter();
    commands
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(color),
                transform,
                opacity: 1.0,
                ..
            } => Some((color.r, [transform.m02, transform.m12])),
            _ => None,
        })
        .collect()
}

#[test]
fn a_glass_in_nested_sections_sees_the_page_and_both_sections() {
    let list = export(nested(), &["outer"], Some(GREY));
    assert_eq!(list.crop_bounds, [0.25, 0.0, 40.0, 20.0]);
    let below = list.underlay.as_deref().unwrap();
    assert_eq!(below.background, Some(GREY));
    assert_eq!(below.crop_bounds, list.crop_bounds);
    let expected = [(0.1, [-100.0, -20.0]), (0.2, [-49.75, -10.0])];
    assert_eq!(fills(below), expected);
    assert_eq!(command_tags(below), ["fill", "fill"]);
    assert!(left_out(&list).is_empty(), "{:?}", list.diagnostics);
}

#[test]
fn a_page_keeps_its_colour_even_if_that_is_clear() {
    let clear = ColorRgba { a: 0.0, ..GREY };
    let veil = ColorRgba { a: 0.5, ..GREY };
    for color in [None, Some(clear), Some(veil)] {
        let list = export(nested(), &["outer"], color);
        let below = list.underlay.as_deref().unwrap();
        assert_eq!(below.background, color);
        assert_eq!(below.commands.len(), 2);
    }
}

#[test]
fn only_an_exported_node_with_a_blur_that_shows_has_an_underlay() {
    let mut hidden = nested();
    hidden[2].effects[0].visible = false;
    let mut flat = nested();
    flat[2].effects = vec![effect(EffectKind::BackgroundBlur { radius: 0.0 })];
    for nodes in [hidden, flat] {
        assert!(export(nodes, &["outer"], Some(GREY)).underlay.is_none());
    }
    let page = with_doc(nested(), &["outer"], Some(GREY), |_, inputs| {
        let roots = [(OccurrenceId::new("outer"), NodeId::new("outer"))];
        let crop = [900.0, 500.0, 400.0, 300.0];
        record_page_display_list(inputs, &roots, crop, Some(GREY)).unwrap()
    });
    assert!(page.0.underlay.is_none());
    assert!(command_tags(&page.0).contains(&"bgblur"));
}

#[test]
fn layers_below_the_export_are_drawn_for_the_blurs_that_meet_them() {
    let below = |id: &str, x: f32| {
        let mut n = node(id, NodeKind::Rectangle, [x, 5.0, 30.0, 30.0], &[]);
        n.fills = vec![solid(1.0)];
        n
    };
    let mut nodes = nested();
    nodes[1].children = ["met", "far", "mask", "gone", "glass", "above"]
        .map(NodeId::new)
        .to_vec();
    nodes.extend([below("met", 60.0), below("far", 90.0), below("above", 60.0)]);
    let (mut mask, mut gone) = (below("mask", 60.0), below("gone", 60.0));
    mask.is_mask = true;
    gone.visible = false;
    nodes.extend([mask, gone]);
    // These two lie under the glass as well, but the fill of the inner section hides them.
    let mut table = section("table", 0.7, [900.0, 500.0, 400.0, 300.0], &[]);
    table.children = Vec::new();
    nodes.push(table);
    let on_page = ["table", "outer"];
    let list = export(nodes.clone(), &on_page, Some(GREY));
    assert!(left_out(&list).is_empty(), "{:?}", list.diagnostics);
    let reds = |list: &DisplayList| {
        let below = fills(list.underlay.as_deref().unwrap()).into_iter();
        below.map(|(red, _)| red).collect::<Vec<_>>()
    };
    assert_eq!(reds(&list), [0.1, 0.2, 1.0]);
    let below = fills(list.underlay.as_deref().unwrap());
    // 60 to the right of the inner section, which lies 50 to the left of the glass.
    assert_eq!(below[2].1, [10.25, -5.0]);
    assert!(!command_tags(&list).contains(&"clip") && !reds(&list).is_empty());

    // Without opaque sections the page shows through.
    for section in &mut nodes[..2] {
        section.fills[0].opacity = 0.5;
    }
    let list = export(nodes.clone(), &on_page, Some(GREY));
    // The filter leaves out the sections, which are no longer opaque.
    assert_eq!(reds(&list), [0.7, 1.0]);

    // One that blurs what lies below itself is not drawn, but named.
    let mut frosted = nodes.clone();
    for n in &mut frosted {
        if n.id.as_str() == "met" {
            n.effects = vec![effect(EffectKind::BackgroundBlur { radius: 3.0 })];
        }
    }
    let list = export(frosted, &on_page, Some(GREY));
    assert_eq!(left_out(&list), ["met"]);
    assert_eq!(reds(&list), [0.7]);

    // A blur over the opaque body of the export itself sees all there is.
    nodes[2].effects.clear();
    nodes[2].fills = vec![solid(0.9)];
    nodes[2].children = vec![NodeId::new("pane")];
    nodes.push(glass("pane", [5.0, 5.0, 10.0, 10.0]));
    let list = export(nodes, &on_page, Some(GREY));
    assert!(list.underlay.is_some());
    assert!(left_out(&list).is_empty(), "{:?}", list.diagnostics);
}

/// The glass ends at x = 90 of the inner section.
#[test]
fn a_shadow_of_a_child_beyond_its_frame_reaches_a_glass() {
    let mut caster = node(
        "caster",
        NodeKind::Frame,
        [150.0, 15.0, 10.0, 10.0],
        &["child"],
    );
    caster.effects = vec![effect(EffectKind::DropShadow {
        color: GREY,
        offset_x: -50.0,
        offset_y: 0.0,
        radius: 0.0,
        spread: 0.0,
        show_shadow_behind_node: false,
    })];
    let mut child = node("child", NodeKind::Rectangle, [-30.0, 0.0, 10.0, 10.0], &[]);
    child.fills = vec![solid(1.0)];
    let mut nodes = nested();
    nodes[1].children = ["caster", "glass"].map(NodeId::new).to_vec();
    nodes.extend([caster, child]);
    let list = export(nodes, &["outer"], Some(GREY));
    let below = command_tags(list.underlay.as_deref().unwrap());
    assert!(below.contains(&"drop"), "{below:?}");
}

#[test]
fn an_opaque_frame_hides_the_page_from_a_glass_that_it_clips() {
    let table = section("table", 0.7, [900.0, 500.0, 400.0, 300.0], &[]);
    let mut phone = node("phone", NodeKind::Frame, [10.0, 0.0, 60.0, 60.0], &["pane"]);
    (phone.fills, phone.clips_content) = (vec![solid(0.9)], true);
    phone.corner_radii = CornerRadii {
        top_left: 20.0,
        top_right: 20.0,
        bottom_right: 20.0,
        bottom_left: 20.0,
    };
    let mut root = node(
        "glass",
        NodeKind::Frame,
        [1000.0, 520.0, 80.0, 60.0],
        &["phone"],
    );
    root.fills.clear();
    // It reaches into the round corners, where only the clip keeps the page out.
    let nodes = vec![table, root, phone, glass("pane", [0.0, 0.0, 60.0, 20.0])];
    let on_page = ["table", "glass"];
    let drawn = |nodes: Vec<NodeRecord>| {
        let list = export(nodes, &on_page, Some(GREY));
        assert!(left_out(&list).is_empty(), "{:?}", list.diagnostics);
        fills(list.underlay.as_deref().unwrap()).len()
    };
    assert_eq!(drawn(nodes.clone()), 0);
    for change in [
        |phone: &mut NodeRecord| phone.fills[0].opacity = 0.5,
        |phone: &mut NodeRecord| phone.clips_content = false,
    ] {
        let mut nodes = nodes.clone();
        change(&mut nodes[2]);
        assert_eq!(drawn(nodes), 1);
    }
}

#[test]
fn an_opaque_box_in_the_export_hides_the_page_from_the_glass_over_it() {
    let frosted = glass("frosted", [900.0, 500.0, 400.0, 300.0]);
    let children = ["sheet", "pane"];
    let mut root = node(
        "glass",
        NodeKind::Frame,
        [1000.0, 520.0, 80.0, 60.0],
        &children,
    );
    (root.clips_content, root.corner_radii.top_left) = (true, 16.0);
    root.fills.clear();
    let mut sheet = node("sheet", NodeKind::Rectangle, [0.0, -20.0, 80.0, 200.0], &[]);
    sheet.fills = vec![solid(1.0)];
    let nodes = vec![frosted, root, sheet, glass("pane", [0.0, 0.0, 80.0, 60.0])];
    let named = |change: fn(&mut NodeRecord)| {
        let mut nodes = nodes.clone();
        change(&mut nodes[2]);
        let list = export(nodes, &["frosted", "glass"], Some(GREY));
        !left_out(&list).is_empty()
    };
    assert!(!named(|_| {}));
    assert!(named(|sheet| sheet.width = 70.0));
    assert!(named(|sheet| sheet.opacity = 0.5));
    assert!(named(|sheet| sheet.corner_radii.top_right = 30.0));
    assert!(named(|sheet| sheet.is_mask = true));
}

#[test]
fn ancestors_count_in_full_cut_what_they_clip_and_hide_all_when_hidden() {
    let mut nodes = nested();
    nodes[0].opacity = 0.5;
    nodes[0].blend_mode = BlendMode::Multiply;
    nodes[0].clips_content = true;
    let list = export(nodes.clone(), &["outer"], Some(GREY));
    let below = list.underlay.as_deref().unwrap();
    assert_eq!(command_tags(below), ["fill", "clip", "fill", "unclip"]);
    assert_eq!(fills(below).len(), 2);
    assert!(left_out(&list).is_empty(), "{:?}", list.diagnostics);

    nodes[1].visible = false;
    let list = export(nodes.clone(), &["outer"], Some(GREY));
    assert_eq!(fills(list.underlay.as_deref().unwrap()).len(), 1);
    nodes[0].opacity = 0.0;
    let list = export(nodes, &["outer"], Some(GREY));
    let below = list.underlay.as_deref().unwrap();
    assert!(below.commands.is_empty() && below.background == Some(GREY));
}

#[test]
fn turned_ancestors_keep_their_place_and_their_paints() {
    let mut nodes = nested();
    let turn = Transform2D {
        m00: 0.0,
        m01: -1.0,
        m02: 1100.0,
        m10: 1.0,
        m11: 0.0,
        m12: 450.0,
    };
    nodes[0].transform = turn;
    let stop = |position, color| GradientStop {
        position,
        color,
        token_ref: None,
    };
    nodes[0].fills[0].kind = PaintKind::GradientLinear {
        stops: vec![stop(0.0, GREY), stop(1.0, ColorRgba::default())],
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    };
    nodes[1].fills[0].blend_mode = BlendMode::Multiply;
    nodes[1].blend_mode = BlendMode::Normal;
    let list = export(nodes, &["outer"], Some(GREY));
    let below = list.underlay.as_deref().unwrap();
    assert_eq!(command_tags(below), ["fill", "iso", "fill", "uniso"]);
    let PaintCmd::FillPath {
        paint: ResolvedPaint::LinearGradient { .. },
        transform,
        ..
    } = &below.commands[0]
    else {
        panic!("{:?}", below.commands[0]);
    };
    assert_eq!((transform.m01, transform.m10), (-1.0, 1.0));
    // The crop starts at x = 1100 - 20 - 20 and y = 450 + 100.25, rounded towards zero.
    assert_eq!((transform.m02, transform.m12), (40.0, -100.0));
}

#[test]
fn an_ancestor_that_draws_more_than_fills_is_named_where_a_blur_reaches_that() {
    let mut nodes = nested();
    nodes[1].strokes = vec![Stroke {
        paint: solid(1.0),
        weight: 4.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    }];
    assert!(left_out(&export(nodes.clone(), &["outer"], None)).is_empty());
    nodes[2].transform.m02 = 3.0;
    assert_eq!(
        left_out(&export(nodes.clone(), &["outer"], None)),
        ["inner"]
    );
    // Then the stroke lies over the children.
    nodes[1].clips_content = true;
    assert!(left_out(&export(nodes, &["outer"], None)).is_empty());
}

#[test]
fn unloaded_page_layers_are_named_in_place_and_a_doubt_is_reported() {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut charge = budget.try_reserve(0).unwrap();
    let mut facts = RenderFacts::default();
    let met = Some([90.0, 90.0, 120.0, 120.0]);
    for (id, order_key, page, bounds, may_be_hidden) in [
        (9, "9", "page", met, false),
        (4, "4", "page", None, false),
        (2, "2", "page", met, true),
        (1, "1", "page", met, false),
        (5, "5", "page", Some([0.0, 0.0, 100.0, 90.0]), false),
        (6, "6", "other", met, false),
    ] {
        let layer = UnloadedLayer {
            page: NodeId::new(page),
            order_key: order_key.to_owned(),
            guid: WireGuid::new(1, id),
            id: NodeId::new(format!("1:{id}")),
            name: format!("Layer {id}"),
            bounds,
            may_be_hidden,
            may_reach_further: id == 5,
        };
        let layers = &mut facts.unloaded_layers;
        layers.push(layer, &budget, &mut charge).unwrap();
    }
    facts.unloaded_layers.sort();
    let builder = RetainedMessageBuilder::new(&budget).unwrap();
    let RetainedMessage {
        mut message,
        mut reservation,
        ..
    } = builder.finish().unwrap();
    message
        .attach_render_facts(facts, charge, &mut reservation)
        .unwrap();
    let mut preserved = PreservedFigData::default();
    preserved.wire_store.render_only = Some(message);

    let placed = |mut node: NodeRecord, id: u32| {
        node.order_key = id.to_string();
        node.wire_guid = Some(WireGuid::new(1, id));
        node
    };
    let mut loaded = node("loaded", NodeKind::Rectangle, [90.0, 90.0, 30.0, 30.0], &[]);
    loaded.fills = vec![solid(1.0)];
    let nodes = vec![
        placed(loaded, 3),
        placed(glass("glass", [100.0, 100.0, 40.0, 20.0]), 8),
    ];
    let list = with_doc(nodes, &["loaded", "glass"], Some(GREY), |doc, inputs| {
        let doc = AkDesignDocument {
            preserved: Some(SharedPreservedFigData::new(preserved)),
            ..doc.clone()
        };
        let inputs = RecordInputs {
            doc: &doc,
            ..inputs
        };
        let target = NodeId::new("glass");
        let target = resolve_standalone_target(&doc, inputs.resolved, &target).unwrap();
        record_node_display_list(inputs, &target, None, Some(1.0))
            .unwrap()
            .0
    });
    assert_eq!(left_out(&list), ["1:1", "1:2", "1:4", "1:5"]);
    let doubts: Vec<_> = list
        .diagnostics
        .iter()
        .filter(|diag| diag.code == "BlurBackdropIncomplete")
        .map(|diag| diag.message.contains(" may meet "))
        .collect();
    assert_eq!(doubts, [false, true, true, true]);
}
