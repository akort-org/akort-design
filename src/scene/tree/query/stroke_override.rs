//! Paint and stroke overrides: which style survives them, and which stroke geometry their paints get.

use crate::ir::{
    LayerOverride, LayerVisualOverride, NodeRecord, Paint, PaintKind, Stroke, UnpaintedStrokeStyle,
    VisualField,
};
use crate::scene::tree::{is_fill_binding_field, is_stroke_binding_field};

use super::replace_text_color_with_fills;

/// Whether the shared style outlives an override that states `paints`.
///
/// In a complete Figma record a paint next to a style only caches it: a style goes when the row unsets its id, which
/// arrives as a visual field, or when the row empties the paint list. An authored paint always replaces the style.
pub(super) fn keeps_paint_style(complete_record: bool, paints: &[Paint]) -> bool {
    complete_record && !paints.is_empty()
}

/// Repaints the strokes of `node`, which keep their weight, alignment, caps, joins and dashes.
pub(super) fn override_stroke_paints(
    node: &mut NodeRecord,
    paints: &[Paint],
    complete_record: bool,
) {
    if paints.is_empty() {
        if complete_record && let Some(last) = node.strokes.last() {
            // The geometry belongs to the layer, so a later paint or style still finds it.
            node.unpainted_stroke_style = UnpaintedStrokeStyle::unless_default(last);
        }
        node.strokes.clear();
        return;
    }
    let existing = std::mem::take(&mut node.strokes);
    let template = match existing.last() {
        Some(last) => last.clone(),
        None => take_unpainted_stroke(node, Paint::default()),
    };
    node.strokes = paints
        .iter()
        .enumerate()
        .map(|(i, paint)| Stroke {
            paint: paint.clone(),
            ..existing.get(i).unwrap_or(&template).clone()
        })
        .collect();
}

/// A stroke of `paint` with the geometry `node` states without a paint, which it no longer needs to hold.
fn take_unpainted_stroke(node: &mut NodeRecord, paint: Paint) -> Stroke {
    match node.unpainted_stroke_style.take() {
        Some(style) => style.to_stroke(paint),
        None => Stroke {
            paint,
            ..Stroke::default()
        },
    }
}

/// Records the stroke geometry that `layer` states for a `node` without strokes, where `apply_to` has none to change.
pub(super) fn restate_unpainted_geometry(node: &mut NodeRecord, layer: &LayerOverride) {
    if !node.strokes.is_empty() {
        return;
    }
    let mut stroke = take_unpainted_stroke(node, Paint::default());
    if let Some(weight) = layer.stroke_weight {
        stroke.weight = weight;
    }
    for field in layer.visual.iter().flat_map(|visual| visual.fields()) {
        match field {
            VisualField::StrokeAlign(align) => stroke.align = *align,
            VisualField::StrokeCap(cap) => stroke.cap = *cap,
            VisualField::DashPattern(dashes) => stroke.dash_pattern = dashes.to_vec(),
            _ => {}
        }
    }
    node.unpainted_stroke_style = UnpaintedStrokeStyle::unless_default(&stroke);
}

pub(super) fn hidden_paint() -> Paint {
    Paint {
        visible: false,
        ..Paint::default()
    }
}

fn clear_paint_tokens(paint: &mut Paint) {
    match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => *token_ref = None,
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                stop.token_ref = None;
            }
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

/// Removes the tokens and colours that would outrank a paint style `visual` is about to set.
pub(super) fn prepare_visual(node: &mut NodeRecord, visual: &LayerVisualOverride) {
    for field in visual.fields() {
        match field {
            VisualField::FillStyle(Some(_)) => {
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_fill_binding_field(k));
                node.fills.iter_mut().for_each(clear_paint_tokens);
                replace_text_color_with_fills(node);
            }
            VisualField::StrokeStyle(Some(_)) => {
                node.variable_bindings
                    .fields
                    .retain(|k, _| !is_stroke_binding_field(k));
                for stroke in &mut node.strokes {
                    clear_paint_tokens(&mut stroke.paint);
                }
                if node.strokes.is_empty() {
                    // The stated weight, alignment and style need a stroke to land on.
                    let stroke = take_unpainted_stroke(node, hidden_paint());
                    node.strokes.push(stroke);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{apply, bound_node, pairs, visual};
    use super::super::{ScopedOverride, apply_matching_overrides};
    use super::*;
    use crate::ir::{
        ColorRgba, GradientStop, NodeId, OverrideValue, StrokeAlign, StrokeCap, StrokeJoin,
        TextData, TextRun, Transform2D, WireGuid,
    };

    fn unpainted() -> UnpaintedStrokeStyle {
        UnpaintedStrokeStyle {
            weight: 2.0,
            align: StrokeAlign::Outside,
            cap: StrokeCap::Round,
            join: StrokeJoin::Bevel,
            miter_limit: 8.0,
            dash_pattern: vec![10.0, 5.0],
        }
    }

    fn unpainted_node() -> NodeRecord {
        NodeRecord {
            unpainted_stroke_style: Some(Box::new(unpainted())),
            ..bare_node()
        }
    }

    fn bare_node() -> NodeRecord {
        NodeRecord {
            id: NodeId::new("n"),
            ..NodeRecord::default()
        }
    }

    fn tinted(opacity: f32) -> Paint {
        Paint {
            opacity,
            ..Paint::default()
        }
    }

    fn apply_values(node: &mut NodeRecord, complete_record: bool, values: Vec<OverrideValue>) {
        let overrides: Vec<ScopedOverride> = values
            .into_iter()
            .map(|value| ScopedOverride {
                target_path: "n".to_owned(),
                value,
                origin: None,
            })
            .collect();
        apply_matching_overrides(node, "n", "n", "n", complete_record, &overrides);
    }

    #[test]
    fn stroke_paints_take_the_geometry_of_an_unpainted_layer() {
        let paints = vec![tinted(0.25), tinted(0.5)];
        let mut node = unpainted_node();
        let values = vec![OverrideValue::StrokePaints(paints.clone())];
        apply_values(&mut node, true, values.clone());
        let expected: Vec<Stroke> = paints
            .iter()
            .cloned()
            .map(|p| unpainted().to_stroke(p))
            .collect();
        assert_eq!(node.strokes, expected);
        assert_eq!(node.unpainted_stroke_style, None);

        let mut plain = bare_node();
        apply_values(&mut plain, true, values);
        assert!(
            plain
                .strokes
                .iter()
                .all(|s| s.weight == 1.0 && s.dash_pattern.is_empty())
        );
    }

    #[test]
    fn a_cleared_stroke_gives_its_geometry_to_a_later_paint() {
        let painted = || NodeRecord {
            strokes: vec![unpainted().to_stroke(tinted(0.5))],
            ..bare_node()
        };
        let clear = || OverrideValue::StrokePaints(Vec::new());
        let mut node = painted();
        apply_values(&mut node, true, vec![clear()]);
        assert!(node.strokes.is_empty());
        assert_eq!(node.unpainted_stroke_style.as_deref(), Some(&unpainted()));
        let paint = OverrideValue::StrokePaints(vec![tinted(0.25)]);
        apply_values(&mut node, true, vec![paint]);
        assert_eq!(node.strokes, [unpainted().to_stroke(tinted(0.25))]);

        let mut authored = painted();
        apply_values(&mut authored, false, vec![clear()]);
        assert!(authored.strokes.is_empty());
        assert_eq!(authored.unpainted_stroke_style, None);
    }

    #[test]
    fn a_layer_row_changes_the_geometry_of_an_unpainted_layer() {
        let layer = || {
            OverrideValue::Layer(Box::new(LayerOverride {
                stroke_weight: Some(3.0),
                ..visual(vec![
                    VisualField::StrokeAlign(StrokeAlign::Center),
                    VisualField::StrokeCap(StrokeCap::Square),
                    VisualField::DashPattern(Box::new([4.0])),
                ])
            }))
        };
        let expected = UnpaintedStrokeStyle {
            weight: 3.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Square,
            dash_pattern: vec![4.0],
            ..unpainted()
        };
        let mut node = unpainted_node();
        apply_values(&mut node, true, vec![layer()]);
        assert!(node.strokes.is_empty(), "no stroke stands in for the paint");
        assert_eq!(node.unpainted_stroke_style.as_deref(), Some(&expected));

        let mut authored = bare_node();
        apply_values(&mut authored, false, vec![layer()]);
        assert_eq!(authored.unpainted_stroke_style, None);
    }

    #[test]
    fn a_stroke_style_takes_the_geometry_of_an_unpainted_layer() {
        let mut node = unpainted_node();
        let style = visual(vec![VisualField::StrokeStyle(Some("line".into()))]);
        apply_values(&mut node, true, vec![OverrideValue::Layer(Box::new(style))]);
        assert_eq!(node.strokes, [unpainted().to_stroke(hidden_paint())]);
        assert_eq!(node.unpainted_stroke_style, None);
    }

    #[test]
    fn only_a_paint_of_a_complete_record_keeps_the_style() {
        let style = |slot: &str| (slot.to_owned(), "ink".to_owned());
        for (complete_record, paints, kept) in [
            (true, vec![tinted(0.5)], true),
            (true, Vec::new(), false),
            (false, vec![tinted(0.5)], false),
            (false, Vec::new(), false),
        ] {
            let mut node = NodeRecord {
                style_refs: [style("fill"), style("stroke")].into(),
                ..bare_node()
            };
            let values = vec![
                OverrideValue::Fills(paints.clone()),
                OverrideValue::StrokePaints(paints.clone()),
            ];
            apply_values(&mut node, complete_record, values);
            let label = format!("complete {complete_record}, {} paints", paints.len());
            for slot in ["fill", "stroke"] {
                assert_eq!(node.style_refs.contains_key(slot), kept, "{slot}: {label}");
            }
            assert_eq!(node.fills, paints, "{label}");
        }
    }

    #[test]
    fn fill_style_clears_text_colour_and_tokens() {
        let solid = Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::default(),
                token_ref: Some("t.solid".to_owned()),
            },
            ..Paint::default()
        };
        let stop = GradientStop {
            position: 0.0,
            color: ColorRgba::default(),
            token_ref: Some("t.stop".to_owned()),
        };
        let gradient = Paint {
            kind: PaintKind::GradientLinear {
                stops: vec![stop],
                transform: Transform2D::default(),
                interpolation: Default::default(),
            },
            ..Paint::default()
        };
        let mut text = TextData::default();
        text.default_style.color = Some(ColorRgba::default());
        text.default_style.color_token = Some("t.ink".to_owned());
        let plain = TextRun {
            start: 0,
            end: 1,
            style: text.default_style.clone(),
        };
        let mut accent = plain.clone();
        accent.style.color_token = Some("t.accent".to_owned());
        text.runs = vec![plain, accent.clone()];

        let mut node = bound_node(&["fill", "fills[1].stops[0].color", "gap", "text.color"]);
        node.wire_guid = Some(WireGuid::new(1, 2));
        node.fills = vec![solid, gradient];
        node.text = Some(text);
        let style = VisualField::FillStyle(Some("ink".into()));
        let left = apply(&mut node, visual(vec![style.clone()]));
        assert_eq!(left, pairs(&[("gap", "t.gap")]));
        assert_eq!(node.style_refs.get("fill").map(String::as_str), Some("ink"));
        for paint in &node.fills {
            let mut cleared = paint.clone();
            clear_paint_tokens(&mut cleared);
            assert_eq!(*paint, cleared);
        }
        let text = node.text.take().expect("text");
        for style in [&text.default_style, &text.runs[0].style] {
            assert_eq!((style.color, style.color_token.as_deref()), (None, None));
        }
        assert_eq!(text.runs[1], accent, "a run keeps a colour of its own");

        let mut unfilled = bound_node(&[]);
        unfilled.text = Some(text);
        apply(&mut unfilled, visual(vec![style]));
        assert_eq!(unfilled.fills, [hidden_paint()]);
    }

    #[test]
    fn stroke_style_gives_a_strokeless_layer_a_stroke() {
        let mut node = bound_node(&["gap", "stroke"]);
        node.strokes.clear();
        let fields = vec![
            VisualField::StrokeStyle(Some("line".into())),
            VisualField::StrokeAlign(StrokeAlign::Center),
        ];
        let layer = LayerOverride {
            stroke_weight: Some(3.0),
            ..visual(fields)
        };
        assert_eq!(apply(&mut node, layer), pairs(&[("gap", "t.gap")]));
        let expected = Stroke {
            paint: hidden_paint(),
            weight: 3.0,
            align: StrokeAlign::Center,
            ..Stroke::default()
        };
        assert_eq!(node.strokes, [expected]);
        let style = node.style_refs.get("stroke").map(String::as_str);
        assert_eq!(style, Some("line"));

        let detach = visual(vec![VisualField::StrokeStyle(None)]);
        let mut plain = NodeRecord {
            id: NodeId::new("n"),
            ..NodeRecord::default()
        };
        apply(&mut plain, detach);
        assert!(plain.strokes.is_empty());
    }
}
