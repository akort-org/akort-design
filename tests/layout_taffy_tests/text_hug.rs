//! Hug-sized text layout tests.

use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, AutoLayout, DerivedTextData, DerivedTextGlyph, FontFaceData, LayoutBox,
    LayoutMode, NodeId, NodeKind, NodeRecord, OccurrenceId, PreservedFigData, ResolvedView,
    SavedLayoutGeometry, ShapedText, SizingMode, TextAutoResize, TextData, TextMetrics, TextStyle,
    WireGuid,
};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::split_io::populate_baseline_digests;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{LayoutEngine, TextShaper};

use super::common::{MockTextShaper, assert_approx, make_doc, make_frame};

const SCRIPTED_HEIGHT: f32 = 17.3;

const SAMPLES: [&str; 6] = [
    "Sign in",
    "Create with friends",
    "The quick brown fox jumps over the lazy dog",
    "Total: 1,146 / 1,146",
    "WAVE AV To. fi ffl",
    "a b c d e f g h",
];

/// Reports the width written in the text content, so exact float advances can be scripted.
struct ScriptedWidthShaper;

impl TextShaper for ScriptedWidthShaper {
    fn measure_text(
        &self,
        text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<TextMetrics> {
        let width = text
            .content
            .parse::<f32>()
            .map_err(|e| DesignError::Layout(format!("scripted width: {e}")))?;
        Ok(TextMetrics {
            width,
            height: SCRIPTED_HEIGHT,
            baseline: 12.0,
            line_count: 1,
        })
    }

    fn shape_text(
        &self,
        _text: &TextData,
        _max_width: Option<f32>,
        _max_height: Option<f32>,
    ) -> DesignResult<ShapedText> {
        Err(DesignError::Layout("layout must only measure".to_owned()))
    }

    fn font_face(&self, _face_id: &str) -> Option<FontFaceData> {
        None
    }

    fn available_fonts(&self) -> Vec<String> {
        Vec::new()
    }
}

fn hug_text(id: &str, content: &str, font_size: f32) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Text,
        layout_sizing_h: SizingMode::Hug,
        layout_sizing_v: SizingMode::Hug,
        text: Some(TextData {
            content: content.to_owned(),
            default_style: TextStyle {
                font_size,
                ..Default::default()
            },
            auto_resize: TextAutoResize::WidthAndHeight,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn hug_stack(id: &str, mode: LayoutMode, gap: f32, children: Vec<&str>) -> NodeRecord {
    let mut stack = make_frame(id, 0.0, 0.0, 0.0, 0.0, children);
    stack.layout_sizing_h = SizingMode::Hug;
    stack.layout_sizing_v = SizingMode::Hug;
    stack.auto_layout = Some(AutoLayout {
        mode,
        gap,
        ..Default::default()
    });
    stack
}

fn layout_box(doc: &AkDesignDocument, shaper: &dyn TextShaper, id: &str) -> LayoutBox {
    let map = TaffyLayoutEngine
        .compute_layout(
            doc,
            &NodeId::new("page-1"),
            &ResolvedView::default(),
            shaper,
        )
        .expect("text layout succeeds");
    map[&OccurrenceId::new(id)]
}

/// Lays the same text out through both measurement paths: page root and auto-layout leaf.
fn standalone_and_flow(
    text: &NodeRecord,
    shaper: &dyn TextShaper,
) -> [(&'static str, LayoutBox); 2] {
    let named = |id: &str| NodeRecord {
        id: NodeId::new(id),
        ..text.clone()
    };
    let doc = make_doc(
        vec!["solo", "card"],
        vec![
            named("solo"),
            hug_stack("card", LayoutMode::Vertical, 0.0, vec!["flow"]),
            named("flow"),
        ],
    );
    ["solo", "flow"].map(|id| (id, layout_box(&doc, shaper, id)))
}

fn text_of(node: &NodeRecord) -> &TextData {
    node.text.as_ref().expect("text node")
}

#[test]
fn hugged_width_is_ceiled_with_epsilon_on_both_measure_paths() {
    let cases = [
        ("0", 0.0),
        ("0.0005", 0.0),
        ("0.4", 1.0),
        ("57.3", 58.0),
        ("119.2", 120.0),
        ("119.9996", 120.0),
        ("120", 120.0),
        ("120.0004", 120.0),
        ("120.002", 121.0),
        ("120.5", 121.0),
    ];
    for (measured, expected) in cases {
        for (path, bounds) in
            standalone_and_flow(&hug_text("t", measured, 16.0), &ScriptedWidthShaper)
        {
            assert_eq!(bounds.width, expected, "{path} width for {measured}");
            assert_approx(bounds.height, SCRIPTED_HEIGHT, "height stays unrounded");
        }
    }
}

#[test]
fn hugged_width_is_ceiled_before_max_width_clamp() {
    let cases = [
        ("57.3", 100.0, 58.0),
        ("57.3", 58.0, 58.0),
        ("57.3", 57.6, 57.6),
        ("200.4", 150.0, 150.0),
        ("200.4", 150.5, 150.5),
        ("120.0004", 120.0, 120.0),
        ("57.3", 0.0, 0.0),
    ];
    for (measured, max_w, expected) in cases {
        let mut text = hug_text("t", measured, 16.0);
        text.max_width = Some(max_w);
        for (path, bounds) in standalone_and_flow(&text, &ScriptedWidthShaper) {
            assert_approx(
                bounds.width,
                expected,
                &format!("{path} width for {measured} with max {max_w}"),
            );
        }
    }
}

#[test]
fn hug_parent_and_siblings_follow_integer_text_widths() {
    let doc = make_doc(
        vec!["row"],
        vec![
            hug_stack("row", LayoutMode::Horizontal, 8.0, vec!["a", "b"]),
            hug_text("a", "57.3", 16.0),
            hug_text("b", "20.1", 16.0),
        ],
    );
    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "a").width, 58.0);
    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "b").x, 66.0);
    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "b").width, 21.0);
    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "row").width, 87.0);
}

#[test]
fn fill_width_text_keeps_fractional_container_width() {
    let mut card = hug_stack("card", LayoutMode::Vertical, 0.0, vec!["t"]);
    card.layout_sizing_h = SizingMode::Fixed;
    card.width = 100.5;
    let mut text = hug_text("t", "57.3", 16.0);
    text.layout_sizing_h = SizingMode::Fill;
    let doc = make_doc(vec!["card"], vec![card, text]);
    assert_approx(
        layout_box(&doc, &ScriptedWidthShaper, "t").width,
        100.5,
        "fill width",
    );
}

#[test]
fn real_font_hug_widths_are_integers_that_contain_the_glyphs() {
    let shaper = CosmicTextShaper::new();
    for content in SAMPLES {
        for font_size in [11.0, 12.5, 14.0, 16.0, 24.0, 33.3] {
            let node = hug_text("t", content, font_size);
            let raw = shaper
                .measure_text(text_of(&node), None, None)
                .expect("measure");
            for (path, bounds) in standalone_and_flow(&node, &shaper) {
                let label = format!("{path} {content:?} at {font_size}px");
                assert_eq!(bounds.width.fract(), 0.0, "{label}: {}", bounds.width);
                assert!(
                    bounds.width + 2e-3 >= raw.width && bounds.width < raw.width + 1.0,
                    "{label}: box {} vs glyphs {}",
                    bounds.width,
                    raw.width
                );
                let reshaped = shaper
                    .shape_text(text_of(&node), Some(bounds.width), Some(bounds.height))
                    .expect("reshape");
                assert_eq!(reshaped.metrics.line_count, 1, "{label}");
                assert!(!reshaped.truncated, "{label}");
            }
        }
    }
}

#[test]
fn wrapping_reshape_at_hug_width_stays_on_one_line() {
    let cosmic = CosmicTextShaper::new();
    let shapers: [(&str, &dyn TextShaper, &[f32]); 2] = [
        (
            "mock",
            &MockTextShaper,
            &[10.0, 11.5, 13.0, 16.0, 17.3, 32.0],
        ),
        ("cosmic", &cosmic, &[10.0, 11.0, 12.5, 13.0, 14.0]),
    ];
    for (name, shaper, sizes) in shapers {
        for content in SAMPLES {
            for &font_size in sizes {
                let node = hug_text("t", content, font_size);
                let wrapping = TextData {
                    auto_resize: TextAutoResize::Height,
                    ..text_of(&node).clone()
                };
                for (path, bounds) in standalone_and_flow(&node, shaper) {
                    let metrics = shaper
                        .measure_text(&wrapping, Some(bounds.width), None)
                        .expect("wrap-enabled measure");
                    assert_eq!(
                        metrics.line_count, 1,
                        "{name} {path} {content:?} at {font_size}px wrapped in {}",
                        bounds.width
                    );
                }
            }
        }
    }
}

#[test]
fn preserved_fig_text_keeps_its_fractional_wire_width_until_edited() {
    let guid = WireGuid::new(1, 2);
    let mut text = hug_text("t", "200.4", 16.0);
    text.wire_guid = Some(guid);
    let mut doc = make_doc(vec!["t"], vec![text]);

    let mut preserved = PreservedFigData::default();
    preserved.saved_geometry.insert(
        guid,
        SavedLayoutGeometry {
            size_x: 57.34,
            size_y: 19.0,
            ..Default::default()
        },
    );
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                font_size: 16.0,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    populate_baseline_digests(&mut preserved, &doc);
    doc.preserved = Some(preserved.into());

    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "t").width, 57.34);

    doc.nodes
        .get_mut(&NodeId::new("t"))
        .and_then(|n| n.text.as_mut())
        .expect("text node")
        .content = "210.2".to_owned();
    assert_eq!(layout_box(&doc, &ScriptedWidthShaper, "t").width, 211.0);
}
