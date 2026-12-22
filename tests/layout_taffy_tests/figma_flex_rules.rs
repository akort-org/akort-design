use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, Align, AutoLayout, ConstraintAxis, Constraints, DerivedSymbolText,
    DerivedTextGlyph, GridPlacement, GridTrack, Justify, LayoutBox, LayoutMode, NodeId, NodeKind,
    NodeRecord, OccurrenceId, Padding, PreservedFigData, ResolvedView, SizingMode, TextAutoResize,
    TextData, WireGuid,
};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::scene::expand_scene;
use akort_design::split_io::compute_baseline_digests;
use akort_design::traits::LayoutEngine;

use crate::common::{MockTextShaper, assert_approx, make_doc, make_frame, make_rect};

pub(crate) type Boxes = BTreeMap<OccurrenceId, LayoutBox>;

fn layout(doc: &AkDesignDocument, resolved: &ResolvedView) -> Boxes {
    TaffyLayoutEngine
        .compute_layout(doc, &NodeId::new("page-1"), resolved, &MockTextShaper)
        .expect("layout succeeds")
}

pub(crate) fn layout_plain(nodes: Vec<NodeRecord>) -> Boxes {
    layout(&make_doc(vec!["root"], nodes), &ResolvedView::default())
}

pub(crate) fn layout_expanded(doc: &AkDesignDocument) -> Boxes {
    let instances = expand_scene(doc, &NodeId::new("page-1")).expect("expand scene succeeds");
    let resolved = ResolvedView {
        instances,
        ..Default::default()
    };
    layout(doc, &resolved)
}

pub(crate) fn occ(path: &str) -> OccurrenceId {
    OccurrenceId::new(path)
}

pub(crate) fn assert_box(map: &Boxes, path: &str, expected: (f32, f32, f32, f32)) {
    let bx = map[&occ(path)];
    assert_approx(bx.x, expected.0, &format!("{path}.x"));
    assert_approx(bx.y, expected.1, &format!("{path}.y"));
    assert_approx(bx.width, expected.2, &format!("{path}.width"));
    assert_approx(bx.height, expected.3, &format!("{path}.height"));
}

pub(crate) fn padding(top: f32, right: f32, bottom: f32, left: f32) -> Padding {
    Padding {
        top,
        right,
        bottom,
        left,
    }
}

pub(crate) fn auto_frame(
    id: &str,
    w: f32,
    h: f32,
    al: AutoLayout,
    children: Vec<&str>,
) -> NodeRecord {
    let mut frame = make_frame(id, 0.0, 0.0, w, h, children);
    frame.auto_layout = Some(al);
    frame
}

pub(crate) fn horizontal(justify: Justify, pad: Padding) -> AutoLayout {
    AutoLayout {
        mode: LayoutMode::Horizontal,
        justify,
        padding: pad,
        ..Default::default()
    }
}

#[test]
fn padding_larger_than_fixed_container_keeps_size_and_aligns_child() {
    let pad = padding(0.0, 60.0, 0.0, 80.0);
    for (justify, x) in [
        (Justify::Start, 80.0),
        (Justify::Center, 50.0),
        (Justify::End, 20.0),
    ] {
        let root = auto_frame("root", 100.0, 40.0, horizontal(justify, pad), vec!["c"]);
        let map = layout_plain(vec![root, make_rect("c", 0.0, 0.0, 20.0, 20.0)]);
        assert_box(&map, "root", (0.0, 0.0, 100.0, 40.0));
        assert_box(&map, "c", (x, 0.0, 20.0, 20.0));
    }
}

#[test]
fn padding_larger_than_fixed_container_vertical_main_axis() {
    let pad = padding(80.0, 0.0, 60.0, 0.0);
    for (justify, y) in [
        (Justify::Start, 80.0),
        (Justify::Center, 50.0),
        (Justify::End, 20.0),
    ] {
        let al = AutoLayout {
            mode: LayoutMode::Vertical,
            justify,
            padding: pad,
            ..Default::default()
        };
        let root = auto_frame("root", 40.0, 100.0, al, vec!["c"]);
        let map = layout_plain(vec![root, make_rect("c", 0.0, 0.0, 20.0, 20.0)]);
        assert_box(&map, "root", (0.0, 0.0, 40.0, 100.0));
        assert_box(&map, "c", (0.0, y, 20.0, 20.0));
    }
}

#[test]
fn padding_larger_than_fixed_container_cross_axis_center() {
    let al = AutoLayout {
        mode: LayoutMode::Vertical,
        align_items: Align::Center,
        padding: padding(0.0, 60.0, 0.0, 80.0),
        ..Default::default()
    };
    let root = auto_frame("root", 100.0, 40.0, al, vec!["c"]);
    let map = layout_plain(vec![root, make_rect("c", 0.0, 0.0, 20.0, 20.0)]);
    assert_box(&map, "root", (0.0, 0.0, 100.0, 40.0));
    assert_box(&map, "c", (50.0, 0.0, 20.0, 20.0));
}

fn space_between_row(widths: &[f32]) -> Boxes {
    let ids = ["a", "b", "c"];
    let pad = Padding::uniform(10.0);
    let root = auto_frame(
        "root",
        200.0,
        60.0,
        horizontal(Justify::SpaceBetween, pad),
        ids[..widths.len()].to_vec(),
    );
    let mut nodes = vec![root];
    for (id, w) in ids.iter().zip(widths) {
        nodes.push(make_rect(id, 0.0, 0.0, *w, 20.0));
    }
    layout_plain(nodes)
}

#[test]
fn overflowing_space_between_overlaps_evenly() {
    let map = space_between_row(&[80.0, 80.0, 80.0]);
    assert_box(&map, "a", (10.0, 10.0, 80.0, 20.0));
    assert_box(&map, "b", (60.0, 10.0, 80.0, 20.0));
    assert_box(&map, "c", (110.0, 10.0, 80.0, 20.0));
}

#[test]
fn single_overflowing_space_between_child_stays_at_start() {
    let map = space_between_row(&[240.0]);
    assert_box(&map, "a", (10.0, 10.0, 240.0, 20.0));
}

#[test]
fn space_between_without_overflow_is_unchanged() {
    let map = space_between_row(&[40.0, 40.0, 40.0]);
    assert_box(&map, "a", (10.0, 10.0, 40.0, 20.0));
    assert_box(&map, "b", (80.0, 10.0, 40.0, 20.0));
    assert_box(&map, "c", (150.0, 10.0, 40.0, 20.0));
}

#[test]
fn growing_siblings_with_different_padding_get_equal_width() {
    let root = auto_frame(
        "root",
        300.0,
        50.0,
        horizontal(Justify::Start, Padding::default()),
        vec!["a", "b"],
    );
    let grower = |id: &str, pad: Padding, child: &'static str| {
        let mut frame = auto_frame(id, 50.0, 50.0, horizontal(Justify::Start, pad), vec![child]);
        frame.layout_grow = 1.0;
        frame.layout_sizing_h = SizingMode::Fill;
        frame
    };
    let map = layout_plain(vec![
        root,
        grower("a", padding(0.0, 20.0, 0.0, 20.0), "ac"),
        grower("b", Padding::default(), "bc"),
        make_rect("ac", 0.0, 0.0, 10.0, 10.0),
        make_rect("bc", 0.0, 0.0, 10.0, 10.0),
    ]);
    assert_box(&map, "a", (0.0, 0.0, 150.0, 50.0));
    assert_box(&map, "b", (150.0, 0.0, 150.0, 50.0));
}

fn hug_grow(mode: LayoutMode, grow_size: (f32, f32)) -> Boxes {
    let al = AutoLayout {
        mode,
        gap: 8.0,
        ..Default::default()
    };
    let mut root = auto_frame("root", 0.0, 0.0, al, vec!["g", "f"]);
    root.layout_sizing_h = SizingMode::Hug;
    root.layout_sizing_v = SizingMode::Hug;
    let mut grow = make_rect("g", 0.0, 0.0, grow_size.0, grow_size.1);
    grow.layout_grow = 1.0;
    if mode == LayoutMode::Horizontal {
        grow.layout_sizing_h = SizingMode::Fill;
    } else {
        grow.layout_sizing_v = SizingMode::Fill;
    }
    layout_plain(vec![root, grow, make_rect("f", 0.0, 0.0, 40.0, 40.0)])
}

#[test]
fn horizontal_hug_parent_uses_stored_size_of_growing_child() {
    let map = hug_grow(LayoutMode::Horizontal, (120.0, 40.0));
    assert_box(&map, "root", (0.0, 0.0, 168.0, 40.0));
    assert_box(&map, "g", (0.0, 0.0, 120.0, 40.0));
    assert_box(&map, "f", (128.0, 0.0, 40.0, 40.0));
}

#[test]
fn vertical_hug_parent_uses_stored_size_of_growing_child() {
    let map = hug_grow(LayoutMode::Vertical, (40.0, 120.0));
    assert_box(&map, "root", (0.0, 0.0, 40.0, 168.0));
    assert_box(&map, "g", (0.0, 0.0, 40.0, 120.0));
    assert_box(&map, "f", (0.0, 128.0, 40.0, 40.0));
}

#[test]
fn grid_child_alignment_positions_fixed_child_in_cell() {
    for (align, x, y) in [
        (Some(Align::Center), 30.0, 20.0),
        (Some(Align::End), 60.0, 40.0),
        (None, 0.0, 0.0),
    ] {
        let al = AutoLayout {
            mode: LayoutMode::Grid,
            grid_columns: vec![GridTrack::Fixed(100.0)],
            grid_rows: vec![GridTrack::Fixed(60.0)],
            ..Default::default()
        };
        let root = auto_frame("root", 100.0, 60.0, al, vec!["c"]);
        let mut child = make_rect("c", 0.0, 0.0, 40.0, 20.0);
        child.grid_placement = Some(GridPlacement {
            grid_child_horizontal_align: align,
            grid_child_vertical_align: align,
            ..GridPlacement::default()
        });
        let map = layout_plain(vec![root, child]);
        assert_box(&map, "c", (x, y, 40.0, 20.0));
    }
}

#[test]
fn space_evenly_and_space_between_place_children_differently() {
    for (justify, first, second) in [
        (Justify::SpaceEvenly, 60.0, 180.0),
        (Justify::SpaceBetween, 0.0, 240.0),
    ] {
        let al = horizontal(justify, Padding::default());
        let root = auto_frame("root", 300.0, 20.0, al, vec!["a", "b"]);
        let map = layout_plain(vec![
            root,
            make_rect("a", 0.0, 0.0, 60.0, 20.0),
            make_rect("b", 0.0, 0.0, 60.0, 20.0),
        ]);
        assert_box(&map, "a", (first, 0.0, 60.0, 20.0));
        assert_box(&map, "b", (second, 0.0, 60.0, 20.0));
    }
}

pub(crate) fn instance_of_comp(x: f32, y: f32, w: f32, h: f32) -> NodeRecord {
    let mut inst = make_frame("inst", x, y, w, h, vec![]);
    inst.kind = NodeKind::Instance;
    inst.component_id = Some(NodeId::new("comp"));
    inst
}

fn scale_pass_through_layout(second_leaf: ConstraintAxis) -> Boxes {
    let mut comp = make_frame("comp", 0.0, 0.0, 24.0, 24.0, vec!["grp"]);
    comp.kind = NodeKind::Component;
    let mut group = make_frame("grp", 4.0, 4.0, 16.0, 16.0, vec!["bool"]);
    group.kind = NodeKind::Group;
    let mut boolean = make_frame("bool", 0.0, 0.0, 16.0, 16.0, vec!["l1", "l2"]);
    boolean.kind = NodeKind::BooleanOperation;
    let leaf = |id: &str, pos: f32, axis: ConstraintAxis| {
        let mut rect = make_rect(id, pos, pos, 8.0, 8.0);
        rect.constraints = Constraints {
            horizontal: axis,
            vertical: axis,
        };
        rect
    };
    layout_expanded(&make_doc(
        vec!["inst"],
        vec![
            instance_of_comp(0.0, 0.0, 48.0, 48.0),
            comp,
            group,
            boolean,
            leaf("l1", 0.0, ConstraintAxis::Scale),
            leaf("l2", 8.0, second_leaf),
        ],
    ))
}

#[test]
fn scale_leaves_pass_through_nested_group_and_boolean() {
    let map = scale_pass_through_layout(ConstraintAxis::Scale);
    assert_box(&map, "inst/grp", (8.0, 8.0, 32.0, 32.0));
    assert_box(&map, "inst/grp/bool", (8.0, 8.0, 32.0, 32.0));
}

#[test]
fn one_min_leaf_stops_group_from_scaling() {
    let map = scale_pass_through_layout(ConstraintAxis::Min);
    assert_box(&map, "inst/grp", (4.0, 4.0, 16.0, 16.0));
}

fn instance_text_layout(transform_offset: Option<[f32; 2]>) -> Boxes {
    let mut comp = make_frame("comp", 0.0, 0.0, 100.0, 40.0, vec!["label"]);
    comp.kind = NodeKind::Component;
    let mut label = make_rect("label", 2.0, 3.0, 30.0, 12.0);
    label.kind = NodeKind::Text;
    label.wire_guid = Some(WireGuid::new(1, 11));
    label.text = Some(TextData {
        content: "Hello".to_owned(),
        auto_resize: TextAutoResize::WidthAndHeight,
        ..TextData::default()
    });
    let mut inst = instance_of_comp(10.0, 20.0, 100.0, 40.0);
    inst.wire_guid = Some(WireGuid::new(1, 20));
    let mut doc = make_doc(vec!["inst"], vec![inst, comp, label]);

    let mut preserved = PreservedFigData::default();
    preserved.derived_symbol_text.insert(
        "1:20/1:11".to_owned(),
        DerivedSymbolText {
            layout_width: Some(70.0),
            layout_height: Some(14.0),
            glyphs: vec![DerivedTextGlyph::default()],
            transform_offset,
            ..DerivedSymbolText::default()
        },
    );
    doc.preserved = Some(preserved.clone().into());
    preserved.baseline_node_digests = compute_baseline_digests(&doc).nodes;
    doc.preserved = Some(preserved.into());
    layout_expanded(&doc)
}

#[test]
fn instance_auto_width_text_uses_preserved_offset_and_size() {
    let map = instance_text_layout(Some([40.0, 8.0]));
    assert_box(&map, "inst/label", (50.0, 28.0, 70.0, 14.0));
}

#[test]
fn instance_auto_width_text_without_offset_keeps_stored_position() {
    let map = instance_text_layout(None);
    assert_box(&map, "inst/label", (12.0, 23.0, 70.0, 14.0));
}
