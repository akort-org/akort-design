//! Reports what a node asks for and no replay draws.

use crate::error::DesignResult;
use crate::ir::{Effect, EffectKind, NodeKind, NodeRecord};

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;

/// The name of an effect in messages; `None` for those reported on their own.
pub(super) fn effect_name(kind: &EffectKind) -> Option<&'static str> {
    match kind {
        EffectKind::DropShadow { .. } => Some("drop shadow"),
        EffectKind::InnerShadow { .. } => Some("inner shadow"),
        EffectKind::LayerBlur { .. } => Some("layer blur"),
        EffectKind::BackgroundBlur { .. } => Some("background blur"),
        EffectKind::Exotic { .. } => None,
    }
}

/// Effects that need an outline which the node has not; the shadows of a text come from its letters.
fn lacks_outline(node: &NodeRecord, effect: &Effect) -> bool {
    effect.visible
        && match effect.kind {
            EffectKind::DropShadow { .. } | EffectKind::InnerShadow { .. } => {
                node.kind == NodeKind::Icon
            }
            EffectKind::BackgroundBlur { radius } => radius > 0.0,
            EffectKind::LayerBlur { .. } | EffectKind::Exotic { .. } => false,
        }
}

pub(super) fn report_undrawn(ctx: &mut RecordContext<'_>, node: &NodeRecord) -> DesignResult<()> {
    let id = node.id.as_str();
    let what = match node.kind {
        NodeKind::Text | NodeKind::TextPath => "text",
        NodeKind::Icon => "icon",
        NodeKind::Star | NodeKind::Polygon => return report_corner_radius(ctx, node),
        _ => return Ok(()),
    };
    let is_drawn = |weight: f32| weight.is_finite() && weight > 0.0;
    for (at, stroke) in node.strokes.iter().enumerate() {
        if is_visible_paint(&stroke.paint) && is_drawn(stroke.weight) {
            let message = format!("stroke {} of this {what} is not drawn", at + 1);
            ctx.emit_diag("UndrawnStroke", id, message)?;
        }
    }
    for (at, effect) in node.effects.iter().enumerate() {
        if let Some(name) = effect_name(&effect.kind).filter(|_| lacks_outline(node, effect)) {
            let message = format!("effect {} ({name}) of this {what} is not drawn", at + 1);
            ctx.emit_diag("UndrawnEffect", id, message)?;
        }
    }
    Ok(())
}

fn report_corner_radius(ctx: &mut RecordContext<'_>, node: &NodeRecord) -> DesignResult<()> {
    let radii = node.corner_radii;
    let radii = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    if radii.iter().any(|radius| *radius > 0.0) {
        let message = "the corner radius of this star or polygon is not drawn".to_owned();
        ctx.emit_diag("UndrawnCornerRadius", node.id.as_str(), message)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::super::record_boolean::test_support::{node, record_root, solid};
    use crate::ir::{
        BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, NodeKind, NodeRecord, ResolvedView,
        Stroke, TextData,
    };

    const BOX: [f32; 4] = [0.0, 0.0, 40.0, 30.0];

    fn reported(nodes: Vec<NodeRecord>) -> Vec<(String, String)> {
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let lines = list.diagnostics.into_iter();
        lines
            .map(|d| (d.code, d.node_id.unwrap_or_default()))
            .collect()
    }

    fn line(code: &str, id: &str) -> (String, String) {
        (code.to_owned(), id.to_owned())
    }

    fn with_every_effect(kind: NodeKind) -> NodeRecord {
        let color = ColorRgba::default();
        let mut root = node("root", kind, BOX, &[]);
        root.text = Some(TextData::default());
        root.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 2.0,
            ..Stroke::default()
        }];
        root.effects = [
            EffectKind::DropShadow {
                color,
                offset_x: 1.0,
                offset_y: 1.0,
                radius: 0.0,
                spread: 0.0,
                show_shadow_behind_node: false,
            },
            EffectKind::InnerShadow {
                color,
                offset_x: 1.0,
                offset_y: 1.0,
                radius: 0.0,
                spread: 0.0,
            },
            EffectKind::BackgroundBlur { radius: 4.0 },
        ]
        .into_iter()
        .map(|kind| Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
        })
        .collect();
        root
    }

    #[test]
    fn strokes_and_effects_of_a_text_are_reported() {
        let effect = line("UndrawnEffect", "root");
        let stroke = line("UndrawnStroke", "root");
        let found = reported(vec![with_every_effect(NodeKind::Text)]);
        assert_eq!(found, [stroke, effect], "its shadows are drawn");
    }

    #[test]
    fn what_shows_nothing_is_not_reported() {
        let mut root = with_every_effect(NodeKind::Text);
        root.strokes[0].paint.visible = false;
        for effect in &mut root.effects {
            effect.visible = false;
        }
        assert!(reported(vec![root]).is_empty());
    }

    #[test]
    fn the_corner_radius_of_a_star_is_reported() {
        let mut root = node("root", NodeKind::Star, BOX, &[]);
        assert!(reported(vec![root.clone()]).is_empty());
        root.corner_radii = CornerRadii::uniform(4.0);
        assert_eq!(reported(vec![root]), [line("UndrawnCornerRadius", "root")]);
    }

    #[test]
    fn a_text_in_a_boolean_is_reported() {
        let root = node("root", NodeKind::BooleanOperation, BOX, &["text", "rect"]);
        let mut text = node("text", NodeKind::Text, BOX, &[]);
        text.text = Some(TextData::default());
        let rect = node("rect", NodeKind::Rectangle, BOX, &[]);
        let found = reported(vec![root, text, rect]);
        assert_eq!(found, [line("MissingBooleanOperand", "text")]);
    }
}
