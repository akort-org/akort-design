//! The layer of a pass-through node with a layer blur, which Figma draws apart from what lies below the node.

use crate::error::DesignResult;
use crate::ir::BlendMode;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_plain;
use super::super::{BgBlurSpec, PaintCmd};

pub(super) struct BlurredGroup {
    pub(super) opacity: f32,
    pub(super) radius: f32,
    pub(super) bg_blurs: Vec<BgBlurSpec>,
    /// Of all that the node draws, before the blur.
    pub(super) page_bounds: Option<[f32; 4]>,
    /// What leads from the scene to the page.
    pub(super) page_shift: [f32; 2],
}

impl BlurredGroup {
    /// Returns where the layer opens.
    pub(super) fn open(&self, ctx: &mut RecordContext<'_>) -> DesignResult<usize> {
        let start = ctx.builder.commands.len();
        let [x, y] = self.page_shift;
        ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: self.opacity,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(self.radius),
            bg_blurs: self.bg_blurs.clone(),
            bounds_hint: (self.page_bounds)
                .map(|[x0, y0, x1, y1]| [x0 - x, y0 - y, x1 - x, y1 - y]),
        })?;
        Ok(start)
    }

    /// `false` if the content needs what lies below the node, which only comes close: unless the node has a background blur, the layer starts with that instead, and what it changes is blurred.
    pub(super) fn close(self, ctx: &mut RecordContext<'_>, start: usize) -> DesignResult<bool> {
        let commands = &mut ctx.builder.commands;
        let is_apart = !needs_backdrop(&commands[start + 1..]);
        if is_apart || !self.bg_blurs.is_empty() {
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
            return Ok(is_apart);
        }
        commands[start] = PaintCmd::PushPassThroughLayer {
            opacity: self.opacity,
            layer_blur_radius: Some(self.radius),
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: self.page_bounds,
        };
        ctx.builder.push_cmd(PaintCmd::PopPassThroughLayer)?;
        Ok(false)
    }
}

/// Whether a command blends with what lies below the first one, or blurs it.
fn needs_backdrop(commands: &[PaintCmd]) -> bool {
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
            PaintCmd::BackgroundBlur { .. } => return open == 0,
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
            | PaintCmd::DrawSvgIcon { .. } => return false,
        };
        open == 0 && !is_plain(mode)
    })
}
