use super::*;
use crate::ir::layer_visual::VisualField;
use crate::ir::layout::Padding;
use crate::ir::text::TextRun;
use crate::ir::text_list::ListStyle;

const ARC: EllipseArc = EllipseArc {
    start_angle: 0.5,
    end_angle: 2.0,
    inner_radius: 0.25,
};

fn node() -> NodeRecord {
    NodeRecord {
        strokes: vec![Stroke::default(), Stroke::default()],
        stroke_weights: Some(StrokeWeights {
            top: 1.0,
            right: 2.0,
            bottom: 3.0,
            left: 4.0,
        }),
        auto_layout: Some(AutoLayout {
            gap: 5.0,
            counter_axis_spacing: Some(6.0),
            padding: Padding::uniform(7.0),
            ..AutoLayout::default()
        }),
        text: Some(TextData {
            content: "ab".to_owned(),
            runs: vec![TextRun {
                start: 0,
                end: 1,
                style: TextStyle::default(),
            }],
            ..TextData::default()
        }),
        ..NodeRecord::default()
    }
}

fn visual(fields: Vec<VisualField>) -> Box<LayerVisualOverride> {
    Box::new(LayerVisualOverride::new(fields))
}

fn full_layer(v: f32) -> LayerOverride {
    LayerOverride {
        name: Some("layer".into()),
        locked: Some(true),
        proportions: Some(crate::ir::ProportionsOverride {
            locked: Some(true),
            ratio: None,
        }),
        clears_guides: true,
        exports: Some(Vec::new()),
        arc_data: Some(EllipseArc {
            start_angle: v,
            end_angle: v,
            inner_radius: v,
        }),
        stroke_weight: Some(v),
        padding: Some(LayerPaddingOverride {
            top: Some(v),
            right: Some(v),
            bottom: Some(v),
            left: Some(v),
        }),
        spacing: Some(LayerSpacingOverride {
            gap: Some(v),
            counter_axis: Some(v),
        }),
        sizing: Some(LayerSizingOverride {
            horizontal: Some(SizingMode::Hug),
            vertical: Some(SizingMode::Fill),
        }),
        font: Some(LayerFontOverride {
            family: Some("Roboto".to_owned()),
            style: Some("Bold Italic".to_owned()),
            weight: Some(700),
            italic: Some(true),
            size: Some(v),
            line_height: Some(LineHeight::Pixels(v)),
            letter_spacing: Some(LetterSpacing::Percent(v)),
        }),
        text_box: Some(LayerTextBoxOverride {
            growth: Some(TextGrowth::Height),
            truncates: Some(true),
            max_lines: Some(2),
            align: Some(TextAlign::Right),
            align_vertical: Some(TextAlignVertical::Bottom),
            list: Some(vec![LineList {
                style: ListStyle::Ordered,
                level: 2,
            }]),
        }),
        link: Some(LinkOverride::None),
        visual: Some(visual(vec![VisualField::corner_radii(
            Some(true),
            None,
            [Some(v); 4],
        )])),
    }
}

#[test]
fn layer_arc_applies() {
    let mut actual = node();
    LayerOverride {
        arc_data: Some(ARC),
        ..LayerOverride::default()
    }
    .apply_to(&mut actual);
    let expected = NodeRecord {
        ellipse_arc: Some(ARC),
        ..node()
    };
    assert_eq!(actual, expected);
}

#[test]
fn layer_stroke_weight_replaces_every_weight() {
    let mut actual = node();
    LayerOverride {
        stroke_weight: Some(9.0),
        ..LayerOverride::default()
    }
    .apply_to(&mut actual);
    assert!(actual.strokes.iter().all(|s| s.weight == 9.0));
    assert_eq!(actual.strokes.len(), 2);
    assert_eq!(actual.stroke_weights, None);
}

#[test]
fn layer_padding_and_spacing_change_only_stated_fields() {
    let mut actual = node();
    LayerOverride {
        padding: Some(LayerPaddingOverride {
            left: Some(0.0),
            ..LayerPaddingOverride::default()
        }),
        spacing: Some(LayerSpacingOverride {
            counter_axis: Some(11.0),
            ..LayerSpacingOverride::default()
        }),
        ..LayerOverride::default()
    }
    .apply_to(&mut actual);
    let mut expected = node();
    let layout = expected.auto_layout.as_mut().expect("auto layout");
    layout.padding.left = 0.0;
    layout.counter_axis_spacing = Some(11.0);
    assert_eq!(actual, expected);
}

#[test]
fn layer_padding_and_spacing_without_auto_layout_do_nothing() {
    let mut actual = NodeRecord::default();
    let full = full_layer(3.0);
    LayerOverride {
        padding: full.padding,
        spacing: full.spacing,
        ..LayerOverride::default()
    }
    .apply_to(&mut actual);
    assert_eq!(actual, NodeRecord::default());
}

#[test]
fn layer_sizing_applies_per_axis() {
    let mut actual = node();
    LayerOverride {
        sizing: Some(LayerSizingOverride {
            horizontal: None,
            vertical: Some(SizingMode::Hug),
        }),
        ..LayerOverride::default()
    }
    .apply_to(&mut actual);
    let expected = NodeRecord {
        layout_sizing_v: SizingMode::Hug,
        ..node()
    };
    assert_eq!(actual, expected);
}

#[test]
fn layer_font_applies_to_default_style_and_runs() {
    let mut actual = node();
    full_layer(20.0).apply_to(&mut actual);
    let text = actual.text.expect("text");
    for style in [&text.default_style, &text.runs[0].style] {
        assert_eq!(style.font.family, "Roboto");
        assert_eq!(style.font.style, "Bold Italic");
        assert_eq!(style.font.weight, 700);
        assert!(style.font.italic);
        assert_eq!(style.font_size, 20.0);
        assert_eq!(style.line_height, LineHeight::Pixels(20.0));
        assert_eq!(style.letter_spacing, LetterSpacing::Percent(20.0));
    }
}

#[test]
fn layer_visual_applies_and_counts() {
    let layer = LayerOverride {
        visual: Some(visual(vec![VisualField::BlendMode(BlendMode::Multiply)])),
        ..LayerOverride::default()
    };
    assert!(!layer.is_empty());
    let own = layer.visual.as_ref().map_or(0, |v| v.heap_bytes());
    assert_eq!(
        layer.heap_bytes(),
        LayerOverride::default().heap_bytes() + own
    );
    let mut actual = node();
    layer.apply_to(&mut actual);
    let expected = NodeRecord {
        blend_mode: BlendMode::Multiply,
        ..node()
    };
    assert_eq!(actual, expected);
}

#[test]
fn unset_layer_is_empty_and_leaves_the_node_untouched() {
    let nested = LayerOverride {
        padding: Some(LayerPaddingOverride::default()),
        spacing: Some(LayerSpacingOverride::default()),
        sizing: Some(LayerSizingOverride::default()),
        font: Some(LayerFontOverride::default()),
        visual: Some(Box::default()),
        ..LayerOverride::default()
    };
    for layer in [LayerOverride::default(), nested] {
        assert!(layer.is_empty());
        assert_eq!(layer.float_values().count(), 0);
        let mut actual = node();
        layer.apply_to(&mut actual);
        assert_eq!(actual, node());
    }
    let stated = LayerOverride {
        padding: Some(LayerPaddingOverride {
            top: Some(0.0),
            ..LayerPaddingOverride::default()
        }),
        ..LayerOverride::default()
    };
    assert!(!stated.is_empty());
}

#[test]
fn layer_normalize_and_float_values_reach_nested_floats() {
    let floats = full_layer(1.5).float_values().collect::<Vec<_>>();
    assert_eq!(floats, [1.5; 17]);
    let mut value = OverrideValue::Layer(Box::new(full_layer(-0.0)));
    value.normalize();
    let OverrideValue::Layer(layer) = value else {
        panic!("normalize changed the variant");
    };
    assert!(layer.float_values().all(f32::is_sign_positive));
}

#[test]
fn layer_serde_skips_unset_fields() {
    let empty = serde_json::to_string(&LayerOverride::default()).expect("serialize");
    assert_eq!(empty, "{}");
    let full = full_layer(2.0);
    let text = serde_json::to_string(&full).expect("serialize");
    let back: LayerOverride = serde_json::from_str(&text).expect("deserialize");
    assert_eq!(back, full);
}

#[test]
fn unpainted_stroke_style_normalizes_and_serializes_only_when_set() {
    let mut record = NodeRecord::default();
    let plain = serde_json::to_string(&record).expect("serialize");
    assert!(!plain.contains("unpainted_stroke_style"));
    record.unpainted_stroke_style = Some(Box::new(UnpaintedStrokeStyle {
        weight: -0.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::Round,
        join: StrokeJoin::Bevel,
        miter_limit: -0.0,
        dash_pattern: vec![-0.0, 2.0],
    }));
    record.normalize();
    let style = record.unpainted_stroke_style.as_ref().expect("style");
    let floats = [style.weight, style.miter_limit, style.dash_pattern[0]];
    assert!(floats.iter().all(|v| v.is_sign_positive()));
    let text = serde_json::to_string(&record).expect("serialize");
    let back: NodeRecord = serde_json::from_str(&text).expect("deserialize");
    assert_eq!(back, record);
    assert_eq!(
        size_of_val(&record.unpainted_stroke_style),
        size_of::<usize>()
    );
}

#[test]
fn layer_heap_bytes_count_font_strings() {
    let base = LayerOverride::default().heap_bytes();
    assert_eq!(base, std::mem::size_of::<LayerOverride>());
    assert!(full_layer(1.0).heap_bytes() >= base + "RobotoBold Italic".len());
}

#[test]
fn layer_text_box_changes_only_what_it_states() {
    let mut start = node();
    let text = start.text.as_mut().expect("text");
    text.auto_resize = TextAutoResize::WidthAndHeight;
    text.max_lines = Some(3);
    let apply = |text_box: LayerTextBoxOverride| {
        let mut actual = start.clone();
        let layer = LayerOverride {
            text_box: Some(text_box),
            ..LayerOverride::default()
        };
        layer.apply_to(&mut actual);
        actual.text.expect("text")
    };
    let grown = apply(LayerTextBoxOverride {
        growth: Some(TextGrowth::Height),
        ..LayerTextBoxOverride::default()
    });
    assert_eq!(grown.auto_resize, TextAutoResize::Height);
    assert_eq!(grown.max_lines, Some(3));
    let cut = apply(LayerTextBoxOverride {
        truncates: Some(true),
        max_lines: Some(0),
        align: Some(TextAlign::Center),
        ..LayerTextBoxOverride::default()
    });
    assert_eq!(cut.auto_resize, TextAutoResize::TruncateWidthAndHeight);
    assert_eq!((cut.max_lines, cut.align), (None, TextAlign::Center));
    assert_eq!(cut.align_vertical, TextAlignVertical::Top);
}
