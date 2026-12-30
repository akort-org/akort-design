//! Which children hide the shadow of their parent where they paint nothing.

use crate::error::DesignResult;
use crate::ir::{NodeKind, Transform2D};
use crate::layout::ResolvedOccurrence;

use super::super::record_ctx::RecordContext;
use super::super::record_silhouette::Convex;
use super::super::record_strokes::is_rect_like_kind;
use super::super::{PathFillRule, PathId};
use super::child_boxes::{child_frame, scene_box, shown_children, shows_children};
use super::closed_form::visible_strokes;
use super::shadows::{ShadowBody, has_visible_fill, hides_shadow, is_frame};
use super::{NodeFrame, ShapePath};

/// More clips than this around one shadow are not worth their cost.
const MAX_CUTOUTS: usize = 16;

/// An outline that a drop shadow is not drawn in.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cutout {
    pub(super) path: PathId,
    pub(super) fill_rule: PathFillRule,
    pub(super) transform: Transform2D,
}

/// The outlines of descendants that hide more of the shadow of a node than they paint, as far as its own fill does not.
///
/// Read from the ends of the pills in material3 58027:76453, which have a notch at each slot that clips and at no other, and from Figma's cell `ck-strokeonly`.
pub(super) fn child_cutouts(
    ctx: &mut RecordContext<'_>,
    occ: &ResolvedOccurrence<'_>,
    frame: NodeFrame,
    body: ShadowBody,
    shape: &mut ShapePath,
) -> DesignResult<Vec<Cutout>> {
    let node = occ.node.as_ref();
    // What sticks out of a frame that clips is not there.
    if body == ShadowBody::Shape || node.clips_content || !hides_shadow(node) {
        return Ok(Vec::new());
    }
    let mut found = Found::default();
    if body == ShadowBody::ShapeAndContent
        && let Some((path, rule)) = shape.recorded(ctx)?
    {
        found.hide(ctx, path, rule, frame.world_ts);
    }
    found.collect(ctx, occ, frame)?;
    if found.is_cut_short {
        let message =
            format!("only the first {MAX_CUTOUTS} clips and rings in this frame hide its shadow");
        ctx.emit_diag("ShadowCutoutsLimited", node.id.as_str(), message)?;
    }
    Ok(found.cutouts)
}

#[derive(Default)]
struct Found {
    cutouts: Vec<Cutout>,
    /// Shapes in which the shadow is hidden anyway.
    covers: Vec<Convex>,
    is_cut_short: bool,
}

impl Found {
    fn hide(&mut self, ctx: &RecordContext<'_>, path: PathId, rule: PathFillRule, ts: Transform2D) {
        let data = ctx.builder.path(path);
        self.covers
            .extend(data.and_then(|data| Convex::of(data, rule, &ts)));
    }

    fn collect(
        &mut self,
        ctx: &mut RecordContext<'_>,
        parent: &ResolvedOccurrence<'_>,
        frame: NodeFrame,
    ) -> DesignResult<()> {
        let children: Vec<_> = shown_children(ctx, parent).collect();
        for child in &children {
            let node = child.node.as_ref();
            if node.is_mask {
                continue;
            }
            let frame = child_frame(ctx, frame, child);
            if cuts_with_its_outline(ctx, child) {
                let bounds = scene_box(&frame.world_ts, frame.w, frame.h);
                if !self.covers.iter().any(|cover| cover.holds(bounds)) {
                    if self.cutouts.len() == MAX_CUTOUTS {
                        self.is_cut_short = true;
                        return Ok(());
                    }
                    let mut shape = ShapePath::build(ctx, node, frame.w, frame.h)?;
                    if let Some((path, fill_rule)) = shape.recorded(ctx)? {
                        self.hide(ctx, path, fill_rule, frame.world_ts);
                        self.cutouts.push(Cutout {
                            path,
                            fill_rule,
                            transform: frame.world_ts,
                        });
                    }
                }
            }
            if !node.clips_content {
                self.collect(ctx, child, frame)?;
            }
        }
        Ok(())
    }
}

/// A frame that clips does so even where its content leaves it empty, and a ring in its hole.
fn cuts_with_its_outline(ctx: &RecordContext<'_>, child: &ResolvedOccurrence<'_>) -> bool {
    let node = child.node.as_ref();
    if has_visible_fill(node) {
        return false;
    }
    if is_frame(node) && node.clips_content {
        return shows_children(ctx, child);
    }
    // Open: no golden shows a ring of another shape.
    let is_box = is_rect_like_kind(node.kind) || node.kind == NodeKind::Ellipse;
    is_box && !is_frame(node) && visible_strokes(node).next().is_some()
}

#[cfg(test)]
mod tests {
    use super::super::super::record_boolean::test_support::{node, record_root, solid};
    use super::*;
    use crate::ir::{ColorRgba, CornerRadii, Effect, EffectKind, NodeRecord, Stroke, StrokeAlign};
    use crate::raster::ResolvedView;
    use crate::raster::display_list::PaintCmd;

    /// The boxes that are clipped out of the shadow of the first node.
    fn cut(nodes: Vec<NodeRecord>) -> Vec<[f32; 4]> {
        let list = record_root(nodes, &ResolvedView::default(), "root");
        let shadow = |cmd: &PaintCmd| matches!(cmd, PaintCmd::DropShadow { .. });
        let at = list.commands.iter().position(shadow).unwrap();
        let clips = list.commands[..at].iter().filter_map(|cmd| match cmd {
            PaintCmd::PushClip {
                path,
                transform,
                inverted: true,
                ..
            } => {
                let [x0, y0, x1, y1] = list.path(*path).unwrap().bounds;
                let (x, y) = (transform.m02, transform.m12);
                Some([x0 + x, y0 + y, x1 + x, y1 + y])
            }
            _ => None,
        });
        clips.collect()
    }

    fn pill(show_shadow_behind_node: bool) -> NodeRecord {
        let mut pill = node(
            "root",
            NodeKind::Frame,
            [0.0, 0.0, 64.0, 168.0],
            &["content"],
        );
        pill.fills = vec![solid(0.5)];
        pill.corner_radii = CornerRadii::uniform(32.0);
        pill.clips_content = false;
        pill.effects = vec![Effect {
            visible: true,
            blend_mode: crate::ir::BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::default(),
                offset_x: 0.0,
                offset_y: 1.0,
                radius: 3.0,
                spread: 0.0,
                show_shadow_behind_node,
            },
            color_token: None,
        }];
        pill
    }

    /// As in material3 58027:76453: a layout frame around slots.
    #[test]
    fn a_slot_that_clips_cuts_the_shadow_and_one_that_does_not_cuts_nothing() {
        let mut content = node(
            "content",
            NodeKind::Frame,
            [8.0, 8.0, 48.0, 152.0],
            &["slot"],
        );
        content.clips_content = false;
        let mut slot = node("slot", NodeKind::Frame, [0.0, 0.0, 48.0, 48.0], &["icon"]);
        slot.clips_content = true;
        let mut icon = node("icon", NodeKind::Rectangle, [12.0, 12.0, 24.0, 24.0], &[]);
        icon.fills = vec![solid(0.1)];
        let nodes = |slot: &NodeRecord, behind| {
            vec![pill(behind), content.clone(), slot.clone(), icon.clone()]
        };
        assert_eq!(cut(nodes(&slot, false)), [[8.0, 8.0, 56.0, 56.0]]);
        assert!(cut(nodes(&slot, true)).is_empty(), "drawn behind the node");
        slot.clips_content = false;
        assert!(cut(nodes(&slot, false)).is_empty());
    }

    /// As in Figma's cell `ck-strokeonly`.
    #[test]
    fn a_ring_cuts_the_shadow_in_its_hole_too() {
        let mut root = pill(false);
        root.fills.clear();
        let mut ring = node("content", NodeKind::Rectangle, [8.0, 8.0, 56.0, 48.0], &[]);
        ring.strokes = vec![Stroke {
            paint: solid(1.0),
            weight: 6.0,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        }];
        assert_eq!(
            cut(vec![root.clone(), ring.clone()]),
            [[8.0, 8.0, 64.0, 56.0]]
        );
        ring.fills = vec![solid(0.2)];
        assert!(cut(vec![root, ring]).is_empty(), "the fill casts and hides");
    }
}
