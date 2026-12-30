//! The one walk over the token references that the modules of a split project qualify, route and check.

use crate::ir::{
    Effect, LayerVisualOverride, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind,
    SharedStyle, VisualField, map_ref_base,
};
use crate::vcs::token_refs::layer_effects;

fn push_paint<'a>(paint: &'a Paint, out: &mut Vec<&'a str>) {
    if let PaintKind::Solid { token_ref, .. } = &paint.kind {
        out.extend(token_ref.as_deref());
    }
    let stops = paint.kind.stops().iter();
    out.extend(stops.filter_map(|stop| stop.token_ref.as_deref()));
}

fn push_effects<'a>(effects: impl IntoIterator<Item = &'a Effect>, out: &mut Vec<&'a str>) {
    out.extend(
        effects
            .into_iter()
            .filter_map(|own| own.color_token.as_deref()),
    );
}

/// Every token reference of `node` except those of its layout guides.
pub(crate) fn node_token_refs(node: &NodeRecord) -> Vec<&str> {
    let bindings = node.variable_bindings.fields.values();
    let mut out: Vec<&str> = bindings.map(String::as_str).collect();
    for paint in &node.fills {
        push_paint(paint, &mut out);
    }
    for stroke in &node.strokes {
        push_paint(&stroke.paint, &mut out);
    }
    push_effects(&node.effects, &mut out);
    if let Some(text) = &node.text {
        out.extend(text.default_style.color_token.as_deref());
        let runs = text.runs.iter();
        out.extend(runs.filter_map(|run| run.style.color_token.as_deref()));
    }
    for own in &node.instance_overrides {
        match &own.value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                for paint in paints {
                    push_paint(paint, &mut out);
                }
            }
            OverrideValue::Layer(layer) => push_effects(layer_effects(layer), &mut out),
            OverrideValue::Text(_)
            | OverrideValue::Icon(_)
            | OverrideValue::ImageAsset(_)
            | OverrideValue::Visible(_)
            | OverrideValue::Property(_)
            | OverrideValue::ComponentSwap(_)
            | OverrideValue::Opacity(_)
            | OverrideValue::Size { .. } => {}
        }
    }
    out
}

/// Every token reference of `style` except those of its layout guides.
pub(crate) fn style_token_refs(style: &SharedStyle) -> Vec<&str> {
    let mut out = Vec::new();
    for paint in &style.paints {
        push_paint(paint, &mut out);
    }
    push_effects(&style.effects, &mut out);
    let text = style.text_style.as_ref();
    out.extend(text.and_then(|own| own.color_token.as_deref()));
    out
}

pub(crate) fn page_token_refs<'a>(
    pages: impl IntoIterator<Item = &'a PageMeta>,
) -> impl Iterator<Item = &'a str> {
    let pages = pages.into_iter();
    pages.filter_map(|page| page.background_token.as_deref())
}

fn edit_paint(paint: &mut Paint, edit: &mut impl FnMut(&mut String)) {
    if let PaintKind::Solid {
        token_ref: Some(token),
        ..
    } = &mut paint.kind
    {
        edit(token);
    }
    for stop in paint.kind.stops_mut() {
        stop.token_ref.iter_mut().for_each(&mut *edit);
    }
}

/// Edits every effect with a token, on the node itself and on the layers that it overrides.
fn edit_bound_effects(node: &mut NodeRecord, edit: &mut impl FnMut(&mut Effect)) {
    let is_bound = |own: &&mut Effect| own.color_token.is_some();
    node.effects
        .iter_mut()
        .filter(is_bound)
        .for_each(&mut *edit);
    for own in &mut node.instance_overrides {
        if let OverrideValue::Layer(layer) = &mut own.value
            && layer_effects(layer).any(|own| own.color_token.is_some())
            && let Some(visual) = &mut layer.visual
        {
            let mut fields = visual.fields().to_vec();
            for field in &mut fields {
                if let VisualField::Effects(effects) = field {
                    effects.iter_mut().filter(is_bound).for_each(&mut *edit);
                }
            }
            **visual = LayerVisualOverride::new(fields);
        }
    }
}

/// Takes the tokens of all shadows of `node` away; whether it had any.
pub(super) fn unbind_node_shadows(node: &mut NodeRecord) -> bool {
    let mut had_any = false;
    edit_bound_effects(node, &mut |own| {
        own.color_token = None;
        had_any = true;
    });
    had_any
}

/// Edits what [`node_token_refs`] lists.
pub(crate) fn edit_node_token_refs(node: &mut NodeRecord, edit: &mut impl FnMut(&mut String)) {
    node.variable_bindings
        .fields
        .values_mut()
        .for_each(&mut *edit);
    for paint in &mut node.fills {
        edit_paint(paint, edit);
    }
    for stroke in &mut node.strokes {
        edit_paint(&mut stroke.paint, edit);
    }
    edit_bound_effects(node, &mut |own| {
        own.color_token.iter_mut().for_each(&mut *edit);
    });
    if let Some(text) = &mut node.text {
        text.default_style
            .color_token
            .iter_mut()
            .for_each(&mut *edit);
        for run in &mut text.runs {
            run.style.color_token.iter_mut().for_each(&mut *edit);
        }
    }
    for own in &mut node.instance_overrides {
        match &mut own.value {
            OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                for paint in paints {
                    edit_paint(paint, edit);
                }
            }
            OverrideValue::Layer(_)
            | OverrideValue::Text(_)
            | OverrideValue::Icon(_)
            | OverrideValue::ImageAsset(_)
            | OverrideValue::Visible(_)
            | OverrideValue::Property(_)
            | OverrideValue::ComponentSwap(_)
            | OverrideValue::Opacity(_)
            | OverrideValue::Size { .. } => {}
        }
    }
}

/// Edits what [`style_token_refs`] lists.
pub(crate) fn edit_style_token_refs(style: &mut SharedStyle, edit: &mut impl FnMut(&mut String)) {
    for paint in &mut style.paints {
        edit_paint(paint, edit);
    }
    for own in &mut style.effects {
        own.color_token.iter_mut().for_each(&mut *edit);
    }
    if let Some(text) = &mut style.text_style {
        text.color_token.iter_mut().for_each(&mut *edit);
    }
}

/// Edits what [`page_token_refs`] lists.
pub(crate) fn edit_page_token_refs(pages: &mut [PageMeta], edit: &mut impl FnMut(&mut String)) {
    for page in pages {
        page.background_token.iter_mut().for_each(&mut *edit);
    }
}

/// Replaces the base of `token` and keeps its alpha; a malformed reference stays, and validation rejects it.
pub(crate) fn edit_ref_base(token: &mut String, map: impl FnOnce(&str) -> String) {
    if let Ok(mapped) = map_ref_base(token, map) {
        *token = mapped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{
        GradientStop, InstanceOverride, LayerOverride, Stroke, TextData, TextRun, TextStyle,
        TokenAlpha, encode_ref,
    };

    fn token(name: &str) -> Option<String> {
        let alpha = TokenAlpha::parse_modifier("12.5%").unwrap();
        Some(encode_ref(&format!("t.{name}"), alpha))
    }

    fn solid(name: &str) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color: Default::default(),
                token_ref: token(name),
            },
            ..Paint::default()
        }
    }

    fn shadow(name: &str) -> Effect {
        Effect {
            visible: true,
            blend_mode: Default::default(),
            kind: crate::ir::EffectKind::LayerBlur { radius: 1.0 },
            color_token: token(name),
        }
    }

    fn style(name: &str) -> TextStyle {
        TextStyle {
            color_token: token(name),
            ..TextStyle::default()
        }
    }

    #[test]
    fn reading_and_editing_reach_the_same_references() {
        let mut node = NodeRecord::default();
        let fields = &mut node.variable_bindings.fields;
        fields.insert("fill".to_owned(), token("bound").unwrap());
        let gradient = PaintKind::GradientLinear {
            stops: vec![GradientStop {
                position: 0.0,
                color: Default::default(),
                token_ref: token("stop"),
            }],
            transform: Default::default(),
            interpolation: Default::default(),
        };
        node.fills = vec![
            solid("fill"),
            Paint {
                kind: gradient,
                ..Paint::default()
            },
        ];
        node.strokes = vec![Stroke {
            paint: solid("stroke"),
            ..Stroke::default()
        }];
        node.effects = vec![shadow("shadow")];
        node.text = Some(TextData {
            default_style: style("text"),
            runs: vec![TextRun {
                start: 0,
                end: 1,
                style: style("run"),
            }],
            ..TextData::default()
        });
        let visual =
            LayerVisualOverride::new(vec![VisualField::Effects([shadow("layer-shadow")].into())]);
        let layer = LayerOverride {
            visual: Some(Box::new(visual)),
            ..LayerOverride::default()
        };
        let values = [
            OverrideValue::Fills(vec![solid("layer-fill")]),
            OverrideValue::StrokePaints(vec![solid("layer-stroke")]),
            OverrideValue::Layer(Box::new(layer)),
        ];
        node.instance_overrides = values
            .map(|value| InstanceOverride {
                target_path: "a".to_owned(),
                value,
            })
            .into();

        let names = "bound fill stop stroke shadow text run layer-fill layer-stroke layer-shadow";
        let expect = |prefix: &str| -> Vec<String> {
            let names = names.split(' ');
            names
                .map(|name| format!("{prefix}t.{name}{{12.5%}}"))
                .collect()
        };
        assert_eq!(node_token_refs(&node), expect(""));
        edit_node_token_refs(&mut node, &mut |token| {
            edit_ref_base(token, |base| format!("x.{base}"));
        });
        assert_eq!(node_token_refs(&node), expect("x."));

        let mut shared = SharedStyle {
            paints: vec![solid("fill")],
            effects: vec![shadow("shadow")],
            text_style: Some(style("text")),
            ..SharedStyle::default()
        };
        edit_style_token_refs(&mut shared, &mut |token| token.insert_str(0, "x."));
        assert_eq!(
            style_token_refs(&shared),
            ["x.t.fill{12.5%}", "x.t.shadow{12.5%}", "x.t.text{12.5%}"]
        );
    }
}
