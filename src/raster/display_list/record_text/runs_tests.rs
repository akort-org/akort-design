use std::collections::BTreeMap;

use super::super::tests::{
    glyph, record_node, stored_doc, stored_view, text_node, two_glyphs, underlined,
};
use super::*;
use crate::ir::{
    AkDesignDocument, ColorRgba, DecorationRect, DerivedTextGlyph, GradientStop, NodeId,
    NodeRecord, OccurrenceId, Paint, PaintKind, ResolvedView, StoredStyleColor, TextData,
    TextDecoration, TextRun, TextStyle, Transform2D, WireGuid,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::record_boolean::test_support::{command_tags, record_doc, solid};
use crate::raster::display_list::record_scene::record_children_with_masks;
use crate::raster::display_list::{InlineImage, PathId, StopRange};

const GUID: WireGuid = WireGuid {
    session_id: 1,
    local_id: 2,
};
const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 0.5,
};

fn plain(content: &str) -> TextData {
    let mut text = underlined(content, 14.0);
    text.default_style.decoration = TextDecoration::None;
    text
}

/// First command of each run and the one after its last.
fn ranges(list: &DisplayList) -> Vec<(usize, usize)> {
    let runs = list.glyph_runs().iter().map(|run| run.commands());
    runs.map(|run| (run.start, run.end)).collect()
}

/// The runs of `node` with these saved glyphs, and how many commands it takes.
fn recorded(node: &NodeRecord, glyphs: Vec<DerivedTextGlyph>) -> (Vec<(usize, usize)>, usize) {
    let doc = stored_doc(node.text.as_ref().unwrap(), glyphs, &[]);
    let list = record_node(&doc, &ResolvedView::default(), node, "t1");
    (ranges(&list), list.commands.len())
}

#[test]
fn text_of_one_colour_is_one_run_with_its_lines() {
    for (decoration, commands) in [
        (TextDecoration::None, 2),
        (TextDecoration::Underline, 3),
        (TextDecoration::Strikethrough, 3),
    ] {
        let mut text = plain("ll");
        text.default_style.decoration = decoration;
        let node = text_node(&text);
        assert_eq!(
            recorded(&node, two_glyphs()),
            (vec![(0, commands)], commands)
        );
    }

    let text = underlined("ll", 14.0);
    let line = DecorationRect {
        style_id: 0,
        rect: [1.25, 20.344, 9.0, 0.7],
    };
    let doc = stored_doc(&text, two_glyphs(), &[(&[GUID], &[line])]);
    let list = record_node(&doc, &stored_view("t1"), &text_node(&text), "t1");
    assert_eq!((ranges(&list), list.commands.len()), (vec![(0, 3)], 3));
}

#[test]
fn shaped_text_with_an_arrow_and_overlapping_letters_are_one_run() {
    let doc = AkDesignDocument::default();
    let node = text_node(&underlined("a\u{2192}b", 14.0));
    let list = record_node(&doc, &ResolvedView::default(), &node, "t1");
    assert_eq!((ranges(&list), list.commands.len()), (vec![(0, 4)], 4));

    let node = text_node(&plain("ll"));
    let overlapping = vec![glyph(1.0, 15.0, 14.0, 0), glyph(3.0, 15.0, 14.0, 1)];
    assert_eq!(recorded(&node, overlapping), (vec![(0, 2)], 2));
}

#[test]
fn a_second_colour_and_an_emoji_end_a_run() {
    let mut text = plain("llll");
    text.runs.push(TextRun {
        start: 2,
        end: 4,
        style: TextStyle {
            color: Some(RED),
            ..text.default_style.clone()
        },
    });
    let at = |x: f32, first| glyph(x, 15.0, 14.0, first);
    let glyphs = vec![at(1.0, 0), at(9.0, 1), at(17.0, 2), at(25.0, 3)];
    assert_eq!(
        recorded(&text_node(&text), glyphs),
        (vec![(0, 2), (2, 4)], 4)
    );

    let mut glyphs = vec![at(1.0, 0), at(9.0, 1), at(25.0, 2)];
    glyphs[1].emoji_code_points = vec![0x1F600];
    let node = text_node(&plain("lll"));
    assert_eq!(recorded(&node, glyphs), (vec![(0, 1), (2, 3)], 3));
}

/// From half red to `last`.
fn ramp(last: ColorRgba) -> Paint {
    let stop = |position, color| GradientStop {
        position,
        color,
        token_ref: None,
    };
    Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![stop(0.0, RED), stop(1.0, last)],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        ..solid(0.0)
    }
}

/// The commands of the text at half opacity, without its subtree marks, and its runs.
fn faded(
    text: &TextData,
    fills: Vec<Paint>,
    glyphs: Vec<DerivedTextGlyph>,
) -> (Vec<&'static str>, Vec<(usize, usize)>, Vec<f32>) {
    let mut doc = stored_doc(text, glyphs, &[]);
    let id = NodeId::new("t1");
    let node = doc.nodes.get_mut(&id).unwrap();
    (node.opacity, node.fills) = (0.5, fills);
    let roots = [(OccurrenceId::new("t1"), id)];
    let list = record_doc(&doc, &ResolvedView::default(), |ctx| {
        record_children_with_masks(ctx, &roots, Transform2D::identity(), None)
    });
    let mut tags = command_tags(&list);
    tags.retain(|tag| !matches!(*tag, "begin" | "end"));
    let opacities = list.commands.iter().filter_map(|cmd| match cmd {
        PaintCmd::FillPath { opacity, .. } => Some(*opacity),
        _ => None,
    });
    (tags, ranges(&list), opacities.collect())
}

#[test]
fn faded_text_is_drawn_directly_only_as_one_run() {
    let one = plain("ll");
    let direct = (vec!["fill"; 2], vec![(1, 3)], vec![0.5; 2]);
    assert_eq!(faded(&one, Vec::new(), two_glyphs()), direct);
    assert_eq!(faded(&one, vec![solid(1.0)], two_glyphs()), direct);

    let layer = vec!["pass", "fill", "fill", "unpass"];
    let half = || Paint {
        opacity: 0.5,
        ..solid(1.0)
    };
    let half_ramp = || ramp(RED);
    let two_paints = faded(&one, vec![half(), half()], two_glyphs());
    let four = vec!["pass", "fill", "fill", "fill", "fill", "unpass"];
    assert_eq!(two_paints, (four, vec![(2, 4), (4, 6)], vec![0.5; 4]));
    let folded = faded(&one, vec![half(), half_ramp()], two_glyphs());
    assert_eq!(folded, (layer.clone(), vec![(2, 4)], vec![1.0; 2]));
    let shaded = vec![ramp(ColorRgba { a: 1.0, ..RED })];
    let shaded = faded(&one, shaded, two_glyphs());
    assert_eq!(shaded, (layer.clone(), vec![], vec![1.0; 2]));

    let mut two_colours = plain("ll");
    two_colours.runs.push(TextRun {
        start: 1,
        end: 2,
        style: TextStyle {
            color: Some(RED),
            ..two_colours.default_style.clone()
        },
    });
    let two_colours = faded(&two_colours, Vec::new(), two_glyphs());
    assert_eq!(two_colours, (layer, vec![(2, 3), (3, 4)], vec![1.0; 2]));

    let mut glyphs = two_glyphs();
    glyphs[1].emoji_code_points = vec![0x1F600];
    let (tags, runs, _) = faded(&one, Vec::new(), glyphs);
    assert_eq!(tags, ["pass", "fill", "inline", "unpass"]);
    assert_eq!(runs, [(2, 3)]);
}

#[test]
fn every_constant_fill_is_a_run_and_a_constant_gradient_joins_the_solid_below_it() {
    let gradient = ramp(ColorRgba { a: 1.0, ..RED });
    let multiplied = Paint {
        blend_mode: BlendMode::Multiply,
        opacity: 0.5,
        ..solid(1.0)
    };
    let equal = Paint {
        opacity: 0.5,
        ..solid(1.0)
    };
    for (fills, runs, commands) in [
        (vec![gradient.clone()], vec![], 2),
        (vec![ramp(RED)], vec![(0, 2)], 2),
        (vec![equal.clone(), ramp(RED)], vec![(0, 2)], 2),
        (vec![equal.clone(), equal.clone()], vec![(0, 2), (2, 4)], 4),
        (vec![equal.clone(), gradient.clone()], vec![(0, 2)], 4),
        (
            vec![equal.clone(), gradient, multiplied.clone()],
            vec![(0, 2), (4, 6)],
            6,
        ),
        (vec![equal], vec![(0, 2)], 2),
        (vec![multiplied], vec![(0, 2)], 2),
    ] {
        let mut text = plain("ll");
        text.default_style.color = None;
        let mut node = text_node(&text);
        node.fills = fills;
        assert_eq!(recorded(&node, two_glyphs()), (runs, commands));
    }
}

#[test]
fn each_of_several_fills_covers_all_letters_before_the_next() {
    let half = |v: f32| Paint {
        opacity: 0.5,
        ..solid(v)
    };
    let opaque = |red: f32| ResolvedPaint::Solid(ColorRgba::new(red, 0.0, 0.0, 1.0));
    let mut text = plain("llll");
    text.default_style.color = None;
    // The third letter has a colour of its own.
    text.runs.push(TextRun {
        start: 2,
        end: 3,
        style: TextStyle {
            color: Some(RED),
            ..text.default_style.clone()
        },
    });
    let mut node = text_node(&text);
    node.fills = vec![half(0.0), half(1.0)];
    let at = |x: f32, first| glyph(x, 15.0, 14.0, first);
    let glyphs = vec![at(1.0, 0), at(3.0, 1), at(5.0, 2), at(7.0, 3)];
    let doc = stored_doc(&text, glyphs, &[]);
    let list = record_node(&doc, &stored_view("t1"), &node, "t1");
    let paints: Vec<_> = list
        .commands
        .iter()
        .map(|cmd| match cmd {
            PaintCmd::FillPath { paint, .. } => paint.clone(),
            other => panic!("{other:?} is no fill"),
        })
        .collect();
    let [low, high, own] = [opaque(0.0), opaque(1.0), ResolvedPaint::Solid(RED)];
    let expected = [&low, &low, &high, &high, &own, &low, &high];
    assert_eq!(paints.iter().collect::<Vec<_>>(), expected);
    assert_eq!(ranges(&list), [(0, 2), (2, 4), (4, 5), (5, 6), (6, 7)]);
}

fn builder() -> DisplayListBuilder {
    DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(1024 * 1024)).unwrap()
}

fn fill(fill_rule: PathFillRule, paint: ResolvedPaint, opacity: f32) -> PaintCmd {
    PaintCmd::FillPath {
        path: PathId(0),
        fill_rule,
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint,
        blend_mode: BlendMode::Normal,
        opacity,
    }
}

fn red() -> PaintCmd {
    fill(PathFillRule::NonZero, ResolvedPaint::Solid(RED), 1.0)
}

#[test]
fn neighbouring_texts_and_commands_nobody_marks_stay_apart() {
    let mut b = builder();
    for (text_start, count) in [(0, 2), (2, 3)] {
        for _ in 0..count {
            b.push_cmd(red()).unwrap();
            b.mark_glyph(text_start).unwrap();
        }
    }
    // A stroke baked into an outline is an ordinary fill of the same colour.
    b.push_cmd(red()).unwrap();
    b.push_cmd(red()).unwrap();
    b.mark_glyph(5).unwrap();
    let list = b.finish();
    assert_eq!(ranges(&list), [(0, 2), (2, 5), (6, 7)]);
    let starts: Vec<_> = (0..8)
        .filter(|&at| list.glyph_run_at(at).is_some())
        .collect();
    assert_eq!(starts, [0, 2, 6]);
}

#[test]
fn even_odd_paths_other_paints_and_other_commands_never_join() {
    let gradient = ResolvedPaint::LinearGradient {
        stops: StopRange { start: 0, len: 0 },
        transform: Transform2D::identity(),
    };
    let image = PaintCmd::DrawInlineImage {
        image: InlineImage::new(1, 1, vec![0; 4]).unwrap(),
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    };
    let solid = ResolvedPaint::Solid(RED);
    for between in [
        fill(PathFillRule::EvenOdd, solid.clone(), 1.0),
        fill(PathFillRule::NonZero, gradient, 1.0),
        image,
        PaintCmd::PopClip,
    ] {
        let mut b = builder();
        for cmd in [red(), between, red()] {
            b.push_cmd(cmd).unwrap();
            b.mark_glyph(0).unwrap();
        }
        assert_eq!(ranges(&b.finish()), [(0, 1), (2, 3)]);
    }
    let mut b = builder();
    for cmd in [red(), fill(PathFillRule::NonZero, solid, 0.5), red()] {
        b.push_cmd(cmd).unwrap();
        b.mark_glyph(0).unwrap();
    }
    assert_eq!(ranges(&b.finish()), [(0, 1), (1, 2), (2, 3)]);
}

#[test]
fn truncating_the_commands_leaves_the_runs_of_what_remains() {
    /// Marks the commands of two texts with one plain fill between them, up to `len` commands.
    fn up_to(len: usize) -> DisplayListBuilder {
        let mut b = builder();
        for at in 0..len {
            b.push_cmd(red()).unwrap();
            if at != 3 {
                b.mark_glyph(if at < 3 { 0 } else { 4 }).unwrap();
            }
        }
        b
    }
    for len in 0..=8 {
        let mut b = up_to(8);
        b.truncate_commands(len);
        assert!(b.glyph_runs_fit());
        // What is recorded next must not join a run that was cut.
        let mut fresh = up_to(len);
        for b in [&mut b, &mut fresh] {
            b.push_cmd(red()).unwrap();
            b.mark_glyph(len).unwrap();
        }
        assert_eq!(ranges(&b.finish()), ranges(&fresh.finish()), "{len}");
    }
}

#[test]
fn the_check_finds_runs_that_lost_their_commands() {
    let run = |start, end| GlyphRun { start, end };
    let commands = [red(), red(), PaintCmd::PopClip, red()];
    assert!(runs_fit(&[run(0, 2), run(3, 4)], &commands));
    for broken in [
        vec![run(0, 3)],
        vec![run(2, 3)],
        vec![run(3, 5)],
        vec![run(1, 1)],
        vec![run(0, 2), run(1, 2)],
        vec![run(3, 4), run(0, 1)],
    ] {
        assert!(!runs_fit(&broken, &commands), "{broken:?}");
    }
}

#[test]
fn stored_list_marker_takes_color_from_its_lines_first_character() {
    let blue = ColorRgba {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };
    let mut text = plain("aA\n b\n \nc");
    text.runs.push(TextRun {
        start: 0,
        end: 1,
        style: TextStyle {
            color: Some(RED),
            ..text.default_style.clone()
        },
    });
    text.runs.push(TextRun {
        start: 3,
        end: 4,
        style: TextStyle {
            color: Some(blue),
            ..text.default_style.clone()
        },
    });
    text.runs.push(TextRun {
        start: 6,
        end: 7,
        style: TextStyle {
            color: Some(RED),
            ..text.default_style.clone()
        },
    });
    let marker = |x: f32, y: f32, style_id: Option<u32>| DerivedTextGlyph {
        commands_blob: 7,
        position_x: Some(x),
        position_y: Some(y),
        font_size: 14.0,
        first_character: None,
        style_id,
        ..DerivedTextGlyph::default()
    };
    let glyphs = vec![
        marker(2.0, 15.0, Some(1)),
        glyph(24.0, 15.0, 14.0, 0),
        glyph(32.0, 15.0, 14.0, 1),
        marker(2.0, 35.0, Some(2)),
        // Leading space at index 3 has no glyph; char 4 ('b') is on the same line.
        glyph(28.0, 35.0, 14.0, 4),
        // Whitespace-only item at index 6 has no character glyph on y=55.0.
        marker(2.0, 55.0, Some(1)),
        // Absent style_id stays default black (as in older projects).
        marker(2.0, 75.0, None),
        glyph(24.0, 75.0, 14.0, 8),
    ];
    let node = text_node(&text);
    let mut doc = stored_doc(&text, glyphs, &[]);
    let overrides = BTreeMap::from([
        (
            1,
            StoredStyleColor {
                color: Some(RED),
                color_token: None,
            },
        ),
        (
            2,
            StoredStyleColor {
                color: Some(blue),
                color_token: None,
            },
        ),
    ]);
    let preserved = doc.preserved.as_mut().unwrap();
    preserved
        .derived_text
        .get_mut(&GUID)
        .unwrap()
        .style_overrides = overrides;
    let list = record_node(&doc, &stored_view("t1"), &node, "t1");
    let colors: Vec<_> = list
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(c),
                ..
            } => Some(*c),
            _ => None,
        })
        .collect();
    let black = ColorRgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    assert_eq!(
        colors,
        [RED, RED, black, blue, black, RED, black, black],
        "{colors:?}"
    );
    assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
}

#[test]
fn stored_list_markers_resolve_style_id_on_competing_baselines() {
    let blue = ColorRgba {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };
    let green = ColorRgba {
        r: 0.0,
        g: 1.0,
        b: 0.0,
        a: 1.0,
    };
    let black = ColorRgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let mut text = plain("a\nb");
    text.runs.push(TextRun {
        start: 0,
        end: 1,
        style: TextStyle {
            color: Some(RED),
            ..text.default_style.clone()
        },
    });
    text.runs.push(TextRun {
        start: 2,
        end: 3,
        style: TextStyle {
            color: Some(blue),
            ..text.default_style.clone()
        },
    });
    let marker = |x: f32, y: f32, style_id: Option<u32>| DerivedTextGlyph {
        commands_blob: 7,
        position_x: Some(x),
        position_y: Some(y),
        font_size: 14.0,
        first_character: None,
        style_id,
        ..DerivedTextGlyph::default()
    };
    // Two markers with different style ids share baseline y=15.0, plus one old marker without an id.
    let glyphs = vec![
        marker(2.0, 15.0, Some(1)),
        glyph(24.0, 15.0, 14.0, 0),
        marker(50.0, 15.0, Some(2)),
        glyph(72.0, 15.0, 14.0, 2),
        marker(2.0, 35.0, None),
        marker(50.0, 35.0, Some(3)),
        marker(90.0, 35.0, Some(99)),
        marker(110.0, 35.0, Some(99)),
    ];
    let mut node = text_node(&text);
    let mut doc = stored_doc(&text, glyphs, &[]);
    let overrides = BTreeMap::from([
        (
            1,
            StoredStyleColor {
                color: Some(RED),
                color_token: None,
            },
        ),
        (
            2,
            StoredStyleColor {
                color: Some(blue),
                color_token: None,
            },
        ),
        // Row 3 states no paint override, so it inherits the node's paint without a diagnostic.
        (3, StoredStyleColor::default()),
    ]);
    let preserved = doc.preserved.as_mut().unwrap();
    preserved
        .derived_text
        .get_mut(&GUID)
        .unwrap()
        .style_overrides = overrides;
    let list = record_node(&doc, &stored_view("t1"), &node, "t1");
    let colors: Vec<_> = list
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(c),
                ..
            } => Some(*c),
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        [RED, RED, blue, blue, black, black, black, black],
        "{colors:?}"
    );
    let missing: Vec<_> = list
        .diagnostics
        .iter()
        .filter(|d| d.code == "StoredListMarkerStyleMissing")
        .collect();
    assert_eq!(missing.len(), 1, "{missing:?}");

    // An instance-overridden table shadows the master's stored override table.
    node.text_style_overrides = Some(Box::new(BTreeMap::from([
        (
            1,
            StoredStyleColor {
                color: Some(green),
                color_token: None,
            },
        ),
        (
            2,
            StoredStyleColor {
                color: Some(RED),
                color_token: None,
            },
        ),
        (3, StoredStyleColor::default()),
    ])));
    let overridden = record_node(&doc, &stored_view("t1"), &node, "t1");
    let colors: Vec<_> = overridden
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(c),
                ..
            } => Some(*c),
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        [green, RED, RED, blue, black, black, black, black],
        "{colors:?}"
    );
}

#[test]
fn many_unknown_marker_style_ids_emit_one_summary_in_linear_time() {
    const COUNT: u32 = 50_000;
    let text = plain("a");
    let glyphs: Vec<_> = (1..=COUNT)
        .map(|id| DerivedTextGlyph {
            commands_blob: 7,
            position_x: Some(2.0),
            position_y: Some(15.0),
            font_size: 14.0,
            first_character: None,
            style_id: Some(id),
            ..DerivedTextGlyph::default()
        })
        .collect();
    let node = text_node(&text);
    let doc = stored_doc(&text, glyphs, &[]);
    let started = std::time::Instant::now();
    let list = record_node(&doc, &stored_view("t1"), &node, "t1");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "took {elapsed:?}"
    );
    let missing: Vec<_> = list
        .diagnostics
        .iter()
        .filter(|d| d.code == "StoredListMarkerStyleMissing")
        .collect();
    assert_eq!(missing.len(), 1, "got {} diagnostics", missing.len());
    let msg = &missing[0].message;
    assert!(msg.contains("50000"), "{msg}");
    assert!(msg.contains("1, 2, 3, 4, 5, 6, 7, 8, ..."), "{msg}");
}
