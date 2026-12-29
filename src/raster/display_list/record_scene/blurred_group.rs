//! The layer of a pass-through node with a layer blur, which Figma draws apart from what lies below the node.

use crate::error::DesignResult;
use crate::ir::{BlendMode, NodeRecord};

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_plain;
use super::super::{BgBlurSpec, PaintCmd, ProgressiveBlurSpec};
use super::progressive::mark_layer_bg_blurs;

pub(super) struct BlurredGroup {
    pub(super) opacity: f32,
    pub(super) radius: f32,
    pub(super) progressive: Option<ProgressiveBlurSpec>,
    pub(super) bg_blurs: Vec<BgBlurSpec>,
    pub(super) bg_blur_progs: Vec<Option<ProgressiveBlurSpec>>,
    /// Of all that the node draws, before the blur.
    pub(super) page_bounds: Option<[f32; 4]>,
    /// What leads from the scene to the page.
    pub(super) page_shift: [f32; 2],
}

impl BlurredGroup {
    /// Returns the index of the first command in the layer.
    pub(super) fn open(self, ctx: &mut RecordContext<'_>) -> DesignResult<usize> {
        let [x, y] = self.page_shift;
        let cmd = ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: self.opacity,
            blend_mode: BlendMode::PassThrough,
            layer_blur_radius: Some(self.radius),
            bg_blurs: self.bg_blurs,
            bounds_hint: (self.page_bounds)
                .map(|[x0, y0, x1, y1]| [x0 - x, y0 - y, x1 - x, y1 - y]),
        })?;
        if let Some(prog) = self.progressive {
            ctx.builder.mark_progressive_layer_blur(cmd, prog)?;
        }
        mark_layer_bg_blurs(ctx, cmd, &self.bg_blur_progs)?;
        Ok(ctx.builder.commands.len())
    }
}

/// Closes the layer whose content starts at `start` and reports content that would blend with what lies below the node: the layer starts empty like every other blurred one, so that finds nothing.
///
/// Read from groups with plain content (`lb8-group`); no golden shows any other.
pub(super) fn close_blurred_group(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    (start, effect): (usize, usize),
) -> DesignResult<()> {
    if needs_backdrop(&ctx.builder.commands[start..]) {
        let message = format!(
            "effect {} (layer blur) is on a pass-through layer with content that blends with what lies below it; that content is blended within the layer alone",
            effect + 1
        );
        ctx.emit_diag("BlurredGroupIsolated", node.id.as_str(), message)?;
    }
    ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
    Ok(())
}

/// Whether a command blends with what lies below the first one, or blurs it.
pub(super) fn needs_backdrop(commands: &[PaintCmd]) -> bool {
    // Layers that start empty.
    let mut open = 0_usize;
    commands.iter().any(|cmd| {
        let mode = match cmd {
            PaintCmd::PushIsolatedLayer {
                blend_mode,
                bg_blurs,
                ..
            } => {
                open += 1;
                return open == 1 && (!is_plain(*blend_mode) || !bg_blurs.is_empty());
            }
            PaintCmd::PushMaskGroup { .. } => {
                open += 1;
                return false;
            }
            PaintCmd::PopIsolatedLayer | PaintCmd::PopMaskGroup => {
                open = open.saturating_sub(1);
                return false;
            }
            PaintCmd::BackgroundBlur { .. } | PaintCmd::Glass { .. } => return open == 0,
            PaintCmd::FillPath { blend_mode, .. }
            | PaintCmd::StrokePath { blend_mode, .. }
            | PaintCmd::FillBoolean { blend_mode, .. }
            | PaintCmd::StrokeBoolean { blend_mode, .. }
            | PaintCmd::DropShadow { blend_mode, .. }
            | PaintCmd::InnerShadow { blend_mode, .. }
            | PaintCmd::DrawInlineImage { blend_mode, .. } => *blend_mode,
            PaintCmd::BeginSubtree { .. }
            | PaintCmd::EndSubtree
            | PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer
            | PaintCmd::BeginMaskContent
            | PaintCmd::ApplyNoise { .. }
            | PaintCmd::DrawSvgIcon { .. } => return false,
        };
        open == 0 && !is_plain(mode)
    })
}
