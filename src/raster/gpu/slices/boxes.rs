//! Where each command of a list may draw, so that a window passes over all that lies elsewhere.

use std::ops::Range;

use super::super::replay_state::FrameArea;
use super::canvas::{Canvas, clip_box, hull};
use crate::error::DesignResult;
use crate::ir::Transform2D;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::layer_bounds::{Extent, Scene};

/// Texels around a box, because some draws lie half a texel beside their outline and others round outwards.
const MARGIN: u32 = 2;

/// Boxes on the canvas; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster::gpu) struct CommandBoxes {
    /// The command of the first box.
    first: usize,
    /// Empty when nothing may be passed over.
    boxes: Vec<FrameArea>,
    _reservation: MemoryReservation,
}

impl CommandBoxes {
    pub(super) fn derive(
        dl: &DisplayList,
        commands: Range<usize>,
        canvas: &Canvas,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let reservation = budget.try_reserve(commands.len() * size_of::<FrameArea>())?;
        let mut boxes = Vec::with_capacity(commands.len());
        let scene = Scene::new(
            dl,
            canvas.viewport_ts,
            (canvas.eff_scale, canvas.kernel),
            canvas.size,
        );
        if let Some(mut scene) = scene {
            let found = dl.commands[commands.clone()].iter();
            boxes.extend(found.map(|cmd| command_box(dl, canvas, &mut scene, cmd)));
        }
        Ok(Self {
            first: commands.start,
            boxes,
            _reservation: reservation,
        })
    }

    /// Lets every command run, for a list that only a full replay can report as malformed.
    pub(super) fn clear(&mut self) {
        self.boxes.clear();
    }

    /// Around all that `commands` may draw or leave visible; `None` when that is not known.
    pub(in crate::raster::gpu) fn around(&self, commands: Range<usize>) -> Option<FrameArea> {
        let first = commands.start.checked_sub(self.first)?;
        let boxes = self.boxes.get(first..commands.end - self.first)?;
        let shown = boxes.iter().copied().filter(|area| !area.is_empty());
        Some(shown.reduce(hull).unwrap_or(FrameArea::full([0; 2])))
    }
}

fn command_box(
    dl: &DisplayList,
    canvas: &Canvas,
    scene: &mut Scene<'_>,
    cmd: &PaintCmd,
) -> FrameArea {
    let whole = FrameArea::full(canvas.size);
    match cmd {
        PaintCmd::PushClip { inverted: true, .. } => whole,
        PaintCmd::PushClip {
            path, transform, ..
        } => clip_box(dl, canvas, Some((*path, *transform))),
        cmd => match scene.touched(cmd) {
            Extent::Empty => FrameArea::full([0; 2]),
            Extent::Unknown => whole,
            Extent::Known(bounds) => {
                canvas.touched(Transform2D::identity(), bounds.map(|v| v as f32), MARGIN)
            }
        },
    }
}

/// Whether a command draws and so neither opens nor closes anything.
pub(in crate::raster::gpu) fn is_draw(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::FillPath { .. }
        | PaintCmd::StrokePath { .. }
        | PaintCmd::BackgroundBlur { .. }
        | PaintCmd::DropShadow { .. }
        | PaintCmd::InnerShadow { .. }
        | PaintCmd::FillBoolean { .. }
        | PaintCmd::StrokeBoolean { .. }
        | PaintCmd::DrawSvgIcon { .. }
        | PaintCmd::DrawInlineImage { .. } => true,
        PaintCmd::BeginSubtree { .. }
        | PaintCmd::EndSubtree
        | PaintCmd::PushClip { .. }
        | PaintCmd::PopClip
        | PaintCmd::PushIsolatedLayer { .. }
        | PaintCmd::PopIsolatedLayer
        | PaintCmd::PushPassThroughLayer { .. }
        | PaintCmd::PopPassThroughLayer
        | PaintCmd::PushMaskGroup { .. }
        | PaintCmd::BeginMaskContent
        | PaintCmd::PopMaskGroup => false,
    }
}
