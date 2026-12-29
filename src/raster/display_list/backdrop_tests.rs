use super::super::{BgBlurSpec, PathId};
use super::*;
use crate::raster::display_list::RoundedOutline;
use crate::raster::display_list::record_boolean::test_support::command_tags;

const RULE: PathFillRule = PathFillRule::NonZero;
const PAGE: ColorRgba = ColorRgba {
    r: 0.5,
    g: 0.5,
    b: 0.5,
    a: 1.0,
};
const AREA: [f32; 4] = [0.0, 0.0, 50.0, 50.0];

fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut builder = DisplayListBuilder::new([0.0, 0.0, 100.0, 100.0], None, budget).unwrap();
    build(&mut builder);
    builder.finish()
}

fn fill(path: PathId) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [10.0; 2],
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn clip(path: PathId) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        inverted: false,
    }
}

fn layer(radius: Option<f32>, bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.5,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: radius,
        bg_blurs,
        bounds_hint: None,
    }
}

fn blur(path: PathId) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 4.0,
        is_rect: true,
        is_in_round_clip: false,
        clip_shadow: None,
        cut: None,
        ink: None,
    }
}

fn is_in_area(list: &DisplayList, cmd: &PaintCmd) -> bool {
    let PaintCmd::FillPath { path, .. } = cmd else {
        return true;
    };
    list.path(*path).unwrap().bounds[0] < AREA[2]
}

/// The commands of a backdrop behind the page, and the box of each fill.
fn backdrop(list: &DisplayList, end: usize) -> Vec<(&'static str, Option<[f32; 4]>)> {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let found = list.backdrop(
        end,
        AREA,
        Some(PAGE),
        (false, None),
        &budget,
        |list, cmd, _| is_in_area(list, cmd),
    );
    let Backdrop { below, inside, .. } = found.unwrap();
    assert!(inside.is_none());
    let [page, commands @ ..] = below.commands.as_slice() else {
        panic!("nothing was copied");
    };
    let is_page = |cmd: &PaintCmd| matches!(cmd, PaintCmd::FillPath { paint: ResolvedPaint::Solid(color), .. } if *color == PAGE);
    assert!(is_page(page), "{page:?}");
    let named = commands.iter().map(|cmd| match cmd {
        PaintCmd::FillPath { path, .. } => ("fill", Some(below.path(*path).unwrap().bounds)),
        PaintCmd::PushClip { .. } => ("clip", None),
        PaintCmd::PopClip => ("unclip", None),
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => {
            assert!(bg_blurs.is_empty());
            ("layer", None)
        }
        PaintCmd::PopIsolatedLayer => ("unlayer", None),
        PaintCmd::PushPassThroughLayer { .. } => ("fade", None),
        PaintCmd::PopPassThroughLayer => ("unfade", None),
        PaintCmd::PushMaskGroup { .. } => ("mask", None),
        PaintCmd::BeginMaskContent => ("content", None),
        PaintCmd::PopMaskGroup => ("unmask", None),
        other => panic!("unexpected {other:?}"),
    });
    named.collect()
}

fn names(list: &DisplayList, end: usize) -> Vec<&'static str> {
    backdrop(list, end)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn without_a_ground_there_is_only_what_is_copied() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        b.push_cmd(fill(near)).unwrap();
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let below = |end| {
        let found = list.backdrop(end, AREA, None, (false, None), &budget, |_, _, _| true);
        found.unwrap().below.commands.len()
    };
    assert_eq!([below(0), below(1)], [0, 1]);
}

const NEAR: [f32; 4] = [10.0, 10.0, 20.0, 20.0];
const FAR: [f32; 4] = [70.0, 10.0, 80.0, 20.0];

#[test]
fn only_what_touches_the_area_is_copied_and_no_background_blur() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let far = b.push_path(PathData::rect(FAR)).unwrap();
        for cmd in [
            fill(far),
            fill(near),
            PaintCmd::BackgroundBlur {
                spec: blur(near),
                opacity: 1.0,
            },
            layer(None, vec![blur(near)]),
            fill(near),
            PaintCmd::PopIsolatedLayer,
            // Nothing of this one is left.
            layer(None, Vec::new()),
            clip(near),
            fill(far),
            PaintCmd::PopClip,
            PaintCmd::PopIsolatedLayer,
            // What is blurred may reach the area from outside.
            layer(Some(9.0), Vec::new()),
            fill(far),
            PaintCmd::PopIsolatedLayer,
            fill(near),
        ] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let whole = [
        "fill", "layer", "fill", "unlayer", "layer", "fill", "unlayer",
    ];
    assert_eq!(names(&list, 14), whole);
    let found = backdrop(&list, 14);
    assert_eq!((found[0].1, found[5].1), (Some(NEAR), Some(FAR)));
    assert_eq!(names(&list, 2), ["fill"]);
}

#[test]
fn of_what_is_still_open_only_the_opacity_stays() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let mask = PaintCmd::PushMaskGroup {
            kind: crate::ir::MaskKind::Alpha,
            vector_mask: None,
        };
        for cmd in [
            clip(near),
            layer(None, Vec::new()),
            mask,
            fill(near),
            PaintCmd::BeginMaskContent,
            fill(near),
            clip(near),
            fill(near),
            PaintCmd::PopClip,
            fill(near),
        ] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let drawn = ["fade", "fill", "clip", "fill", "unclip", "unfade"];
    assert_eq!(names(&list, 9), drawn);
    // Inside of the source, that is what is drawn.
    assert_eq!(names(&list, 4), ["fade", "fill", "unfade"]);
}

/// Read from the cell `gg-half` of `N4-glass`; the round clip is that of a dialog in such a group.
#[test]
fn what_lies_in_a_faded_group_that_is_still_open_fades() {
    let group = |opacity| PaintCmd::PushPassThroughLayer {
        opacity,
        roi_scene_bounds: None,
    };
    let faded = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let round = push_round(b);
        for cmd in [
            fill(near),
            group(0.5),
            fill(near),
            group(1.0),
            fill(near),
            clip(round),
            group(0.25),
            fill(near),
            group(0.75),
        ] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let layers = |list: &DisplayList| -> Vec<f32> {
        let opacity = |cmd: &PaintCmd| match cmd {
            PaintCmd::PushPassThroughLayer { opacity, .. } => Some(*opacity),
            _ => None,
        };
        list.commands.iter().filter_map(opacity).collect()
    };
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let found = |splits| {
        let found = faded.backdrop(9, AREA, Some(PAGE), (splits, None), &budget, |_, _, _| true);
        found.unwrap()
    };
    let one = found(false);
    assert_eq!(
        command_tags(&one.below)[1..],
        [
            "fill", "pass", "fill", "fill", "pass", "fill", "unpass", "unpass"
        ]
    );
    assert_eq!(layers(&one.below), [0.5, 0.25]);
    assert_eq!(layers(&one.beyond), [0.5, 0.25]);
    // The content of the clip lies in the group as well.
    let two = found(true);
    assert_eq!(layers(&two.below), [0.5]);
    assert_eq!(
        command_tags(two.inside.as_ref().unwrap()),
        ["pass", "pass", "fill", "unpass", "unpass"]
    );
}

fn push_round(b: &mut DisplayListBuilder) -> PathId {
    let radii = crate::ir::CornerRadii::uniform(4.0);
    let outline = RoundedOutline::new([20.0, 20.0], radii, 0.0).unwrap();
    let path = PathData::from_tiny_skia_path(&outline.path().unwrap());
    b.push_rounded_path(path, Some(outline)).unwrap()
}

/// Whether the outline of a fill has round corners, and its box.
fn corners(list: &DisplayList, fill: &PaintCmd) -> (bool, [f32; 4]) {
    let PaintCmd::FillPath { path, .. } = fill else {
        panic!("no fill: {fill:?}");
    };
    let bounds = list.path(*path).unwrap().bounds;
    (list.rounded_rect(*path).is_some(), bounds)
}

const ROUND_BOX: [f32; 4] = [0.0, 0.0, 20.0, 20.0];

#[test]
fn the_fill_of_a_frame_whose_round_clip_is_open_gets_square_corners() {
    let list = list(|b| {
        let round = push_round(b);
        for cmd in [fill(round), clip(round), fill(round), PaintCmd::PopClip] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let first = |end| {
        let found = list.backdrop(end, AREA, Some(PAGE), (false, None), &budget, |_, _, _| {
            true
        });
        let below = found.unwrap().below;
        corners(&below, &below.commands[1])
    };
    assert_eq!(first(2), (false, ROUND_BOX));
    assert_eq!(first(4), (true, ROUND_BOX));
}

#[test]
fn only_the_content_of_the_outermost_round_clip_is_apart() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let round = push_round(b);
        for cmd in [
            fill(near),
            clip(near),
            fill(round),
            clip(round),
            fill(near),
            fill(round),
            clip(round),
            fill(near),
        ] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let split = |end, splits| {
        let found = list.backdrop(end, AREA, Some(PAGE), (splits, None), &budget, |_, _, _| {
            true
        });
        let Backdrop { below, inside, .. } = found.unwrap();
        let fills = |list: &DisplayList| {
            let fills = list.commands.iter().map(|cmd| corners(list, cmd));
            fills.collect::<Vec<_>>()
        };
        (fills(&below), inside.as_ref().map(fills))
    };
    let (page, near, square) = ((false, AREA), (false, NEAR), (false, ROUND_BOX));
    let below = vec![page, near, square];
    // The fills of both frames get square corners, but only that of the outer one lies below.
    assert_eq!(
        split(8, true),
        (below.clone(), Some(vec![near, square, near]))
    );
    assert_eq!(split(4, true), (below, None));
    assert_eq!(split(3, true).1, None);
    assert_eq!(split(8, false).1, None);
}

#[test]
fn beyond_the_box_lies_all_that_reaches_into_it_without_the_page() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let far = b.push_path(PathData::rect(FAR)).unwrap();
        let round = push_round(b);
        for cmd in [fill(round), clip(round), fill(near), fill(far), fill(near)] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let fills = |splits, reaches: fn(&DisplayList, &PaintCmd, Reach) -> bool| {
        let found = list.backdrop(4, AREA, Some(PAGE), (splits, None), &budget, reaches);
        let beyond = found.unwrap().beyond;
        let fills = beyond.commands.iter().map(|cmd| corners(&beyond, cmd));
        fills.collect::<Vec<_>>()
    };
    // The fill of a frame that clips goes on without end.
    let (round, near) = ((false, AREA), (false, NEAR));
    for splits in [false, true] {
        assert_eq!(
            fills(splits, |list, cmd, _| is_in_area(list, cmd)),
            [round, near]
        );
        assert!(fills(splits, |_, _, reach| reach == Reach::Box).is_empty());
    }
}

/// Read from the dialogs of sds, as 315:30280 and 321:9427.
#[test]
fn beyond_a_glass_in_a_round_clip_a_wider_box_cuts_all_but_the_fill_of_the_frame() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let round = push_round(b);
        for cmd in [fill(near), fill(round), clip(round), fill(near)] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let cut = [5.0, 5.0, 45.0, 45.0];
    let beyond = |is_black| {
        let bounds = cut;
        let cut = Some(Cut {
            bounds,
            is_closed: [true; 4],
            is_black,
        });
        let found = list.backdrop(4, AREA, Some(PAGE), (true, cut), &budget, |_, _, _| true);
        found.unwrap().beyond
    };
    let clear = beyond([false; 4]);
    assert_eq!(
        command_tags(&clear),
        ["clip", "fill", "unclip", "fill", "clip", "fill", "unclip"]
    );
    let beyond = beyond([false, true, false, false]);
    assert_eq!(
        command_tags(&beyond),
        [
            "fill", "clip", "fill", "unclip", "fill", "clip", "fill", "unclip"
        ]
    );
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
    assert!(matches!(beyond.commands[0], PaintCmd::FillPath {
        paint: ResolvedPaint::Solid(color), ..
    } if color == black));
    let bounds = |at: usize| match beyond.commands[at] {
        PaintCmd::FillPath { path, .. } | PaintCmd::PushClip { path, .. } => {
            beyond.path(path).unwrap().bounds
        }
        _ => panic!("no path at {at}"),
    };
    assert_eq!(
        [0, 1, 2, 4, 5, 6].map(bounds),
        [[0.0, 0.0, 50.0, 5.0], cut, NEAR, AREA, cut, NEAR]
    );
}

/// Read from the cells `h-base` and `h-shadow` of oracle7.
#[test]
fn a_side_without_a_shadow_leaves_the_content_of_the_clip_whole() {
    let list = list(|b| {
        let near = b.push_path(PathData::rect(NEAR)).unwrap();
        let round = push_round(b);
        for cmd in [fill(near), clip(round), fill(near)] {
            b.push_cmd(cmd).unwrap();
        }
    });
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let seen = [6.0, 6.0, 44.0, 44.0];
    let below = Some([7.0, 7.0, 43.0, 50.0]);
    let cut = Cut::around(seen, [1.0; 2], [true; 4], below, false);
    assert_eq!(cut.is_black, [false, false, false, true]);
    let found = list.backdrop(3, AREA, None, (true, Some(cut)), &budget, |_, _, _| true);
    let beyond = found.unwrap().beyond;
    let clips: Vec<_> = beyond
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::PushClip { path, .. } => Some(beyond.path(*path).unwrap().bounds),
            _ => None,
        })
        .collect();
    let [x0, y0, x1, _] = AREA;
    assert_eq!(clips, [[5.0, 5.0, 45.0, 45.0], [x0, y0, x1, 45.0]]);

    let over_layers = Cut::around(seen, [1.0; 2], [true, true, false, true], None, true);
    assert_eq!(over_layers.is_closed, [false; 4]);
    assert_eq!(over_layers.is_black, [true, true, false, true]);
}

#[test]
fn glass_backdrop_omits_underlay_page_background() {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let underlay_b =
        DisplayListBuilder::new([0.0, 0.0, 100.0, 100.0], Some(PAGE), budget.clone()).unwrap();
    let underlay = underlay_b.finish();
    let mut dl = list(|_| {});
    dl.underlay = Some(Box::new(underlay));
    let backdrop = dl
        .glass_backdrop(0, AREA, None, &budget, |_, _| true)
        .unwrap();
    assert!(
        backdrop.commands.is_empty(),
        "glass over empty transparent frame must not paint page background: {:?}",
        backdrop.commands
    );
}
