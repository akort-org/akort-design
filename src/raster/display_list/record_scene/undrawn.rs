//! Reports what a node asks for and no replay draws, or not as Figma does.

use crate::error::DesignResult;
use crate::ir::{BlendMode, Effect, EffectKind, NodeKind, NodeRecord, StrokeLook};

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_strokes::is_rect_like_kind;
use super::closed_form::visible_strokes;
use super::has_visible_fill;
use super::shadows::is_container;
use crate::raster::corner_radii::{radii_arr, stays_smooth};
use crate::raster::geometry::is_whole_ellipse;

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

/// The code and a message for each effect of a shape or a frame that is left out or drawn otherwise than by Figma.
fn differing_effects(node: &NodeRecord) -> impl Iterator<Item = (&'static str, String)> + '_ {
    let has_fill = has_visible_fill(node);
    let has_strokes = visible_strokes(node).next().is_some();
    let is_part = node.kind == NodeKind::Ellipse && !is_whole_ellipse(node);
    let shown = node.effects.iter().enumerate().filter(|(_, e)| e.visible);
    shown.filter_map(move |(at, effect)| {
        let at = at + 1;
        match effect.kind {
            EffectKind::BackgroundBlur { radius } if radius > 0.0 && !has_fill => {
                let shows_something = has_strokes || !node.children.is_empty();
                let message = format!(
                    "effect {at} (background blur) of this layer without a fill is not drawn under its strokes and children"
                );
                shows_something.then_some(("UndrawnEffect", message))
            }
            EffectKind::BackgroundBlur { radius } if radius > 0.0 => {
                let is_plain = matches!(node.blend_mode, BlendMode::Normal | BlendMode::PassThrough);
                let message = format!(
                    "effect {at} (background blur) of a layer with a blend mode is blended otherwise than in Figma"
                );
                (!is_plain).then_some(("BackgroundBlurModeApproximated", message))
            }
            EffectKind::InnerShadow { .. }
                if !has_fill && has_strokes && !is_container(node) =>
            {
                let message = format!(
                    "effect {at} (inner shadow) falls into the outline of this layer, not into its strokes"
                );
                Some(("InnerShadowApproximated", message))
            }
            EffectKind::DropShadow { spread, .. } | EffectKind::InnerShadow { spread, .. }
                if spread != 0.0 && is_part =>
            {
                let message = format!(
                    "the spread of effect {at} on a part of an ellipse is drawn otherwise than in Figma"
                );
                Some(("ShadowSpreadApproximated", message))
            }
            _ => None,
        }
    })
}

/// Figma lets neighbours of other radii share a side otherwise when they are smooth.
fn has_uneven_smooth_corners(node: &NodeRecord, size: [f32; 2]) -> bool {
    let [first, others @ ..] = radii_arr(node.corner_radii);
    others.iter().any(|radius| *radius != first)
        && stays_smooth(size, node.corner_radii, node.corner_smoothing)
}

pub(super) fn report_undrawn(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    size: [f32; 2],
) -> DesignResult<()> {
    let id = node.id.as_str();
    if is_rect_like_kind(node.kind) && has_uneven_smooth_corners(node, size) {
        let message = "smooth corners of different radii only come close to Figma's".to_owned();
        ctx.emit_diag("CornerSmoothingApproximated", id, message)?;
    }
    for message in undrawn_stroke_look(node) {
        ctx.emit_diag("StrokeLookNotDrawn", id, message)?;
    }
    let what = match node.kind {
        NodeKind::Text | NodeKind::TextPath => "text",
        NodeKind::Icon => "icon",
        _ => {
            for (code, message) in differing_effects(node) {
                ctx.emit_diag(code, id, message)?;
            }
            return Ok(());
        }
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
        BlendMode, ColorRgba, CornerRadii, Effect, EffectKind, EllipseArc, NodeId, NodeKind,
        NodeRecord, ResolvedView, Stroke, TextData,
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

    fn codes(root: NodeRecord) -> Vec<String> {
        let child = node("child", NodeKind::Rectangle, BOX, &[]);
        let found = reported(vec![root, child])
            .into_iter()
            .map(|(code, _)| code);
        // About the kernel of any blur of this radius.
        found
            .filter(|code| code != "BlurKernelApproximation")
            .collect()
    }

    #[test]
    fn effects_that_differ_from_figma_are_reported() {
        let effect = |kind| Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
        };
        let blur = || vec![effect(EffectKind::BackgroundBlur { radius: 4.0 })];
        let inner = |spread| {
            vec![effect(EffectKind::InnerShadow {
                color: ColorRgba::default(),
                offset_x: 1.0,
                offset_y: 1.0,
                radius: 0.0,
                spread,
            })]
        };
        let stroke = Stroke {
            paint: solid(1.0),
            weight: 2.0,
            ..Stroke::default()
        };

        let mut frame = node("root", NodeKind::Frame, BOX, &[]);
        frame.effects = blur();
        assert!(codes(frame.clone()).is_empty(), "nothing shows");
        frame.children = vec![NodeId::new("child")];
        assert_eq!(codes(frame.clone()), ["UndrawnEffect"]);
        frame.children.clear();
        frame.strokes = vec![stroke.clone()];
        assert_eq!(codes(frame.clone()), ["UndrawnEffect"]);
        frame.fills = vec![solid(0.5)];
        assert!(codes(frame.clone()).is_empty());
        frame.blend_mode = BlendMode::Overlay;
        assert_eq!(codes(frame), ["BackgroundBlurModeApproximated"]);

        let mut ring = node("root", NodeKind::Rectangle, BOX, &[]);
        ring.strokes = vec![stroke];
        ring.effects = inner(0.0);
        assert_eq!(codes(ring.clone()), ["InnerShadowApproximated"]);
        ring.fills = vec![solid(0.5)];
        assert!(codes(ring).is_empty());

        let mut arc = node("root", NodeKind::Ellipse, BOX, &[]);
        arc.fills = vec![solid(0.5)];
        arc.effects = inner(3.0);
        assert!(codes(arc.clone()).is_empty());
        arc.ellipse_arc = Some(EllipseArc {
            start_angle: 0.0,
            end_angle: 2.0,
            inner_radius: 0.5,
        });
        assert_eq!(codes(arc), ["ShadowSpreadApproximated"]);
    }

    #[test]
    fn uneven_smooth_corners_are_reported() {
        let mut root = node("root", NodeKind::Rectangle, BOX, &[]);
        root.fills = vec![solid(0.5)];
        root.corner_smoothing = 0.6;
        root.corner_radii = CornerRadii::uniform(6.0);
        assert!(codes(root.clone()).is_empty());
        root.corner_radii.top_left = 2.0;
        assert_eq!(codes(root.clone()), ["CornerSmoothingApproximated"]);
        root.corner_smoothing = 0.0;
        assert!(codes(root).is_empty());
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
