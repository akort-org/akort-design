//! The side of a layer that fills its parent leads, and the other follows by the ratio.

use akort_design::ir::{
    Align, AspectRatio, AutoLayout, GridTrack, LayoutMode, NodeRecord, SizingMode,
};

use crate::common::{make_frame, make_rect};
use crate::figma_flex_rules::{assert_box, layout_plain};

/// The first card of material3 58973:3143, as wide as its component.
fn card(ratio: bool) -> NodeRecord {
    let mut card = make_frame("card", 0.0, 0.0, 364.0, 205.0, vec![]);
    card.proportions.ratio = AspectRatio::new(364.0, 205.0).filter(|_| ratio);
    card
}

fn auto_frame(id: &str, w: f32, h: f32, mode: LayoutMode, children: Vec<&str>) -> NodeRecord {
    let layout = AutoLayout {
        mode,
        ..AutoLayout::default()
    };
    crate::figma_flex_rules::auto_frame(id, w, h, layout, children)
}

fn root(mode: LayoutMode, w: f32, h: f32) -> NodeRecord {
    auto_frame("root", w, h, mode, vec!["card"])
}

#[test]
fn the_width_follows_a_stretched_height() {
    let mut own = card(true);
    own.align_self = Some(Align::Stretch);
    let map = layout_plain(vec![root(LayoutMode::Horizontal, 412.0, 204.0), own]);
    // Stored by Figma: 362.2244.
    assert_box(&map, "card", (0.0, 0.0, 204.0 * 364.0 / 205.0, 204.0));
}

#[test]
fn the_height_follows_a_stretched_width() {
    let mut own = card(true);
    own.align_self = Some(Align::Stretch);
    let map = layout_plain(vec![root(LayoutMode::Vertical, 182.0, 400.0), own]);
    assert_box(&map, "card", (0.0, 0.0, 182.0, 102.5));
}

#[test]
fn the_other_side_follows_a_growing_one() {
    for (mode, expected) in [
        (LayoutMode::Horizontal, (0.0, 0.0, 182.0, 102.5)),
        (LayoutMode::Vertical, (0.0, 0.0, 728.0, 410.0)),
    ] {
        let mut own = card(true);
        own.layout_grow = 1.0;
        let (w, h) = if mode == LayoutMode::Horizontal {
            (182.0, 400.0)
        } else {
            (900.0, 410.0)
        };
        let map = layout_plain(vec![root(mode, w, h), own]);
        assert_box(&map, "card", expected);
    }
}

#[test]
fn the_main_axis_leads_if_both_sides_fill() {
    let mut own = card(true);
    own.layout_sizing_h = SizingMode::Fill;
    own.layout_sizing_v = SizingMode::Fill;
    let map = layout_plain(vec![root(LayoutMode::Horizontal, 182.0, 400.0), own]);
    assert_box(&map, "card", (0.0, 0.0, 182.0, 102.5));
}

#[test]
fn the_height_follows_the_column_of_a_grid() {
    let mut own = card(true);
    own.layout_sizing_h = SizingMode::Fill;
    let mut root = root(LayoutMode::Grid, 182.0, 400.0);
    let layout = root.auto_layout.as_mut().expect("layout");
    layout.grid_columns = vec![GridTrack::Fr(1.0)];
    layout.grid_rows = vec![GridTrack::Fr(1.0)];
    let map = layout_plain(vec![root, own]);
    assert_box(&map, "card", (0.0, 0.0, 182.0, 102.5));
}

#[test]
fn a_ratio_changes_no_fixed_size_and_a_lock_changes_none_at_all() {
    let mut fixed = card(true);
    fixed.width = 300.0;
    let map = layout_plain(vec![root(LayoutMode::Horizontal, 412.0, 204.0), fixed]);
    assert_box(&map, "card", (0.0, 0.0, 300.0, 205.0));
    let mut locked = card(false);
    locked.proportions.locked = true;
    locked.align_self = Some(Align::Stretch);
    let map = layout_plain(vec![root(LayoutMode::Horizontal, 412.0, 204.0), locked]);
    assert_box(&map, "card", (0.0, 0.0, 364.0, 204.0));
}

#[test]
fn a_hugging_parent_takes_the_side_that_follows() {
    let mut own = card(true);
    own.align_self = Some(Align::Stretch);
    let mut row = auto_frame("row", 0.0, 0.0, LayoutMode::Vertical, vec!["card"]);
    row.layout_sizing_h = SizingMode::Fixed;
    row.width = 182.0;
    row.layout_sizing_v = SizingMode::Hug;
    let mut root = auto_frame(
        "root",
        182.0,
        500.0,
        LayoutMode::Vertical,
        vec!["row", "after"],
    );
    root.layout_sizing_v = SizingMode::Fixed;
    let after = make_rect("after", 0.0, 0.0, 10.0, 10.0);
    let map = layout_plain(vec![root, row, own, after]);
    assert_box(&map, "row", (0.0, 0.0, 182.0, 102.5));
    assert_box(&map, "after", (0.0, 102.5, 10.0, 10.0));
}
