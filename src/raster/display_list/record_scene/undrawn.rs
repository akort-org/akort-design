//! Reports what a node asks for and no replay draws.

use crate::error::DesignResult;
use crate::ir::{Effect, EffectKind, NodeKind, NodeRecord, StrokeLook};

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

/// A message for each part of the look of the strokes that is left out; they are drawn as even lines.
pub(crate) fn undrawn_stroke_look(node: &NodeRecord) -> impl Iterator<Item = String> {
    let is_stroked = node
        .strokes
        .iter()
        .any(|stroke| is_visible_paint(&stroke.paint));
    let look = node.stroke_look.as_deref().filter(|_| is_stroked);
    let parts = look.into_iter().flat_map(StrokeLook::undrawn_parts);
    parts.map(|part| format!("{part} is not drawn yet; it is an even line"))
}

/// The code of each stroke that shows but that `what` is drawn without, and a message.
pub(crate) fn undrawn_strokes(
    node: &NodeRecord,
    what: &str,
) -> impl Iterator<Item = (&'static str, String)> {
    let is_drawn = |weight: f32| weight.is_finite() && weight > 0.0;
    let strokes = node.strokes.iter().enumerate();
    let shown = strokes.filter(move |(_, s)| is_visible_paint(&s.paint) && is_drawn(s.weight));
    shown.map(move |(at, _)| {
        let message = format!("stroke {} of this {what} is not drawn", at + 1);
        ("UndrawnStroke", message)
    })
}

pub(super) fn report_undrawn(ctx: &mut RecordContext<'_>, node: &NodeRecord) -> DesignResult<()> {
    let id = node.id.as_str();
    for message in undrawn_stroke_look(node) {
        ctx.emit_diag("StrokeLookNotDrawn", id, message)?;
    }
    let what = match node.kind {
        NodeKind::Text | NodeKind::TextPath => "text",
        NodeKind::Icon => "icon",
        _ => return Ok(()),
    };
    if node.kind == NodeKind::Icon {
        for (code, message) in undrawn_strokes(node, what) {
            ctx.emit_diag(code, id, message)?;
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

#[cfg(test)]
mod tests {
    use super::super::super::record_boolean::test_support::{node, record_root, solid};
    use crate::ir::{
        BlendMode, ColorRgba, Effect, EffectKind, NodeId, NodeKind, NodeRecord, ResolvedView,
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
    fn effects_of_a_text_are_reported() {
        let found = reported(vec![with_every_effect(NodeKind::Text)]);
        let effect = line("UndrawnEffect", "root");
        assert_eq!(found, [effect], "its shadows are drawn");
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
    fn an_operand_without_outline_is_reported_unless_it_is_blank() {
        let operands = ["icon", "blank", "text", "rect"];
        let root = node("root", NodeKind::BooleanOperation, BOX, &operands);
        let icon = node("icon", NodeKind::Icon, BOX, &[]);
        let mut blank = node("blank", NodeKind::Text, BOX, &[]);
        blank.text = Some(TextData::default());
        let mut text = blank.clone();
        (text.id, text.text) = (NodeId::new("text"), Some(TextData::default()));
        if let Some(text) = &mut text.text {
            // The shaper of these tests knows no letters.
            text.content = "a".to_owned();
        }
        let rect = node("rect", NodeKind::Rectangle, BOX, &[]);
        let found = reported(vec![root, icon, blank, text, rect]);
        let missing = |id| line("MissingBooleanOperand", id);
        assert_eq!(found, [missing("icon"), missing("text")]);
    }
}
