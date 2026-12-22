//! Token-bound layout property tests.

use std::collections::BTreeMap;

use akort_design::ir::{
    AutoLayout, ColorRgba, CornerRadii, LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId,
    Padding, Paint, PaintKind, ResolvedStyleSnapshot, ResolvedView, TextData, TextStyle,
    VariableValue,
};
use akort_design::layout::{TaffyLayoutEngine, materialize_node_bindings};
use akort_design::traits::LayoutEngine;

use crate::common::{MockTextShaper, assert_approx, make_doc, make_frame, make_rect};

const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const BLUE: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

fn view(id: &str, values: &[(&str, f32)]) -> ResolvedView {
    let mut resolved = ResolvedView::default();
    resolved.bindings.node_values.insert(
        OccurrenceId::new(id),
        values
            .iter()
            .map(|(key, v)| ((*key).to_owned(), VariableValue::Float(*v)))
            .collect(),
    );
    resolved
}

/// Applies `values` to an auto-layout frame whose literals are all distinct from any token value.
fn apply(values: &[(&str, f32)]) -> NodeRecord {
    let mut node = make_frame("box", 0.0, 0.0, 1.0, 2.0, vec![]);
    node.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        ..AutoLayout::default()
    });
    materialize_node_bindings(
        &node,
        &OccurrenceId::new("box"),
        Some(&node.id),
        &view("box", values),
    )
    .into_owned()
}

fn padding(values: &[(&str, f32)]) -> [f32; 4] {
    let p = apply(values).auto_layout.expect("auto layout").padding;
    [p.top, p.right, p.bottom, p.left]
}

fn corners(values: &[(&str, f32)]) -> [f32; 4] {
    let r = apply(values).corner_radii;
    [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
}

#[test]
fn every_padding_alias_drives_its_sides() {
    for (key, expected) in [
        ("padding", [8.0; 4]),
        ("auto_layout.padding", [8.0; 4]),
        ("padding_x", [0.0, 8.0, 0.0, 8.0]),
        ("paddingX", [0.0, 8.0, 0.0, 8.0]),
        ("padding_y", [8.0, 0.0, 8.0, 0.0]),
        ("padding.y", [8.0, 0.0, 8.0, 0.0]),
        ("padding_top", [8.0, 0.0, 0.0, 0.0]),
        ("paddingTop", [8.0, 0.0, 0.0, 0.0]),
        ("padding_right", [0.0, 8.0, 0.0, 0.0]),
        ("padding.right", [0.0, 8.0, 0.0, 0.0]),
        ("padding_bottom", [0.0, 0.0, 8.0, 0.0]),
        ("STACK_PADDING_BOTTOM", [0.0, 0.0, 8.0, 0.0]),
        ("padding_left", [0.0, 0.0, 0.0, 8.0]),
        ("paddingLeft", [0.0, 0.0, 0.0, 8.0]),
    ] {
        assert_eq!(padding(&[(key, 8.0)]), expected, "{key}");
    }
}

#[test]
fn every_radius_alias_drives_its_corners() {
    for key in ["corner_radii", "corner_radius", "cornerRadius", "radius"] {
        assert_eq!(corners(&[(key, 6.0)]), [6.0; 4], "{key}");
    }
    for (corner, keys) in [
        ["top_left_radius", "topLeftRadius", "corner_radius.top_left"],
        [
            "top_right_radius",
            "topRightRadius",
            "corner_radius.top_right",
        ],
        [
            "bottom_right_radius",
            "bottomRightRadius",
            "corner_radius.bottom_right",
        ],
        [
            "bottom_left_radius",
            "bottomLeftRadius",
            "corner_radius.bottom_left",
        ],
    ]
    .into_iter()
    .enumerate()
    {
        let mut expected = [0.0; 4];
        expected[corner] = 6.0;
        for key in keys {
            assert_eq!(corners(&[(key, 6.0)]), expected, "{key}");
        }
    }
}

#[test]
fn specific_keys_beat_shorthands_whatever_the_map_order() {
    // `STACK_PADDING_LEFT` sorts before `padding`, `padding_left` after it.
    for side in ["STACK_PADDING_LEFT", "padding.left", "padding_left"] {
        assert_eq!(
            padding(&[("padding", 4.0), (side, 9.0)]),
            [4.0, 4.0, 4.0, 9.0],
            "{side}"
        );
        assert_eq!(
            padding(&[("padding", 4.0), ("padding_x", 7.0), (side, 9.0)]),
            [4.0, 7.0, 4.0, 9.0],
            "{side}"
        );
    }
    // `bottom_left_radius` sorts before the `corner_radii` shorthand.
    assert_eq!(
        corners(&[("corner_radii", 3.0), ("bottom_left_radius", 5.0)]),
        [3.0, 3.0, 3.0, 5.0]
    );
}

#[test]
fn size_drives_both_axes_unless_one_is_bound() {
    let node = apply(&[("size", 24.0)]);
    assert_eq!((node.width, node.height), (24.0, 24.0));
    let node = apply(&[("size", 24.0), ("width", 40.0)]);
    assert_eq!((node.width, node.height), (40.0, 24.0));
    let node = apply(&[("size", 24.0), ("HEIGHT", 50.0)]);
    assert_eq!((node.width, node.height), (24.0, 50.0));
}

#[test]
fn scalar_aliases_are_applied() {
    let node = apply(&[
        ("WIDTH", 30.0),
        ("height", 20.0),
        ("minWidth", 10.0),
        ("max_width", 90.0),
        ("MIN_HEIGHT", 11.0),
        ("maxHeight", 91.0),
        ("item_spacing", -4.0),
        ("counterAxisSpacing", 5.0),
        ("OPACITY", 0.5),
    ]);
    assert_eq!((node.width, node.height), (30.0, 20.0));
    assert_eq!((node.min_width, node.max_width), (Some(10.0), Some(90.0)));
    assert_eq!((node.min_height, node.max_height), (Some(11.0), Some(91.0)));
    let al = node.auto_layout.expect("auto layout");
    assert_eq!((al.gap, al.counter_axis_spacing), (-4.0, Some(5.0)));
    assert_approx(node.opacity, 0.5, "opacity");
}

#[test]
fn non_finite_values_leave_the_literal_alone() {
    let node = apply(&[("size", f32::NAN), ("corner_radii", f32::INFINITY)]);
    assert_eq!((node.width, node.height), (1.0, 2.0));
    assert_eq!(node.corner_radii, CornerRadii::default());
}

#[test]
fn fallback_values_do_not_revive_a_dropped_size_binding() {
    let mut node = make_rect("src", 0.0, 0.0, 10.0, 12.0);
    let resolved = view("src", &[("size", 99.0), ("opacity", 0.1)]);
    let occ = OccurrenceId::new("root/inst");
    let out = materialize_node_bindings(&node, &occ, Some(&node.id), &resolved).into_owned();
    assert_eq!((out.width, out.height, out.opacity), (10.0, 12.0, 1.0));

    node.variable_bindings
        .fields
        .insert("width".to_owned(), "space.w".to_owned());
    let out = materialize_node_bindings(&node, &occ, Some(&node.id), &resolved).into_owned();
    assert_eq!((out.width, out.height), (99.0, 12.0));
}

#[test]
fn bound_padding_and_size_reach_layout() {
    let mut row = make_frame("row", 0.0, 0.0, 0.0, 0.0, vec!["child"]);
    row.auto_layout = Some(AutoLayout {
        mode: LayoutMode::Horizontal,
        padding: Padding::uniform(0.0),
        ..AutoLayout::default()
    });
    let doc = make_doc(
        vec!["row"],
        vec![row, make_rect("child", 0.0, 0.0, 10.0, 10.0)],
    );
    let resolved = view(
        "row",
        &[("size", 200.0), ("padding", 8.0), ("padding_left", 20.0)],
    );
    let map = TaffyLayoutEngine
        .compute_layout(&doc, &NodeId::new("page-1"), &resolved, &MockTextShaper)
        .expect("layout succeeds");
    let row = map[&OccurrenceId::new("row")];
    assert_approx(row.width, 200.0, "row.w");
    assert_approx(row.height, 200.0, "row.h");
    let child = map[&OccurrenceId::new("child")];
    assert_approx(child.x, 20.0, "child.x honors padding_left");
    assert_approx(child.y, 8.0, "child.y honors padding");
}

fn text_node(style: TextStyle) -> NodeRecord {
    NodeRecord {
        id: NodeId::new("label"),
        kind: NodeKind::Text,
        text: Some(TextData {
            default_style: style,
            ..TextData::default()
        }),
        ..NodeRecord::default()
    }
}

#[test]
fn styles_do_not_replace_an_explicit_text_color() {
    let snapshots = [
        (
            "text",
            ResolvedStyleSnapshot {
                style_kind: "text".to_owned(),
                text_style: Some(TextStyle {
                    color: Some(BLUE),
                    font_size: 22.0,
                    ..TextStyle::default()
                }),
                ..ResolvedStyleSnapshot::default()
            },
        ),
        (
            "fill",
            ResolvedStyleSnapshot {
                style_kind: "paint".to_owned(),
                paints: vec![Paint {
                    kind: PaintKind::Solid {
                        color: BLUE,
                        token_ref: None,
                    },
                    ..Paint::default()
                }],
                ..ResolvedStyleSnapshot::default()
            },
        ),
    ];
    for (slot, snapshot) in snapshots {
        // The same style under the fallback key must not turn its colour into an "explicit" one.
        let mut resolved = ResolvedView::default();
        for key in ["label", "root/label"] {
            resolved.bindings.resolved_styles.insert(
                OccurrenceId::new(key),
                BTreeMap::from([(slot.to_owned(), snapshot.clone())]),
            );
        }
        let color_of = |style: TextStyle| {
            let mut node = text_node(style);
            node.style_refs.insert(slot.to_owned(), "s".to_owned());
            let out = materialize_node_bindings(
                &node,
                &OccurrenceId::new("root/label"),
                Some(&node.id),
                &resolved,
            )
            .into_owned();
            out.text.expect("text").default_style.color
        };
        assert_eq!(color_of(TextStyle::default()), Some(BLUE), "{slot}");
        let explicit = TextStyle {
            color: Some(RED),
            ..TextStyle::default()
        };
        assert_eq!(color_of(explicit), Some(RED), "{slot}");
        let token = TextStyle {
            color_token: Some("brand".to_owned()),
            ..TextStyle::default()
        };
        assert_eq!(color_of(token), None, "{slot}: the token supplies it");
    }
}
