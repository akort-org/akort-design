//! What the windows of one list share, and what each of them passes over.

use std::ops::Range;

use super::super::replay_draw::{report_undrawn, reports_undrawn};
use super::super::replay_effects::{Shadow, report_undrawn_shadow};
use super::super::replay_state::{FrameArea, GpuReplaySession};
use super::super::slices::{Frames, is_draw};
use super::ListReplay;
use super::replay_helpers::malformed;
use crate::error::DesignResult;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{DisplayList, GlyphRun, PaintCmd};

/// The commands that one replay runs, which must be balanced, and what of the canvas they are for.
pub(super) struct ListWindow<'w> {
    pub(super) commands: Range<usize>,
    pub(super) core: FrameArea,
    /// Of `commands` at the session's viewport, if the caller has them.
    pub(super) frames: Option<&'w Frames>,
    /// As in [`ListReplay`].
    pub(super) pyramids: Option<&'w [usize]>,
    /// Whether the commands are the content of a layer blur.
    pub(super) is_blurred: bool,
}

/// Which commands of a list some window has drawn; stays charged until drop.
#[derive(Debug)]
pub(super) struct Drawn {
    commands: Vec<bool>,
    _reservation: MemoryReservation,
}

impl Drawn {
    pub(super) fn nothing(dl: &DisplayList, budget: &RequestMemoryBudget) -> DesignResult<Self> {
        let reservation = budget.try_reserve(dl.commands.len())?;
        Ok(Self {
            commands: vec![false; dl.commands.len()],
            _reservation: reservation,
        })
    }

    pub(super) fn mark(&mut self, commands: Range<usize>) {
        self.commands[commands].fill(true);
    }

    /// Adds what the commands that no window drew would have reported; any frame may be open.
    pub(super) fn report_rest(
        &self,
        session: &mut GpuReplaySession<'_>,
        dl: &DisplayList,
    ) -> DesignResult<()> {
        for (idx, cmd) in dl.commands.iter().enumerate() {
            if self.commands[idx] {
                continue;
            }
            if let Some((shadow, kind)) = Shadow::of(cmd) {
                report_undrawn_shadow(session, &shadow, kind);
            } else if reports_undrawn(cmd) {
                report_undrawn(session, dl, idx, cmd)?;
            }
        }
        Ok(())
    }
}

impl ListReplay<'_, '_, '_> {
    /// The command to go on with if nothing of `cmd`, and of what it draws or clips as a whole, shows in the open frame.
    pub(super) fn passed_over(&self, idx: usize, cmd: &PaintCmd) -> DesignResult<Option<usize>> {
        let is_clip = matches!(cmd, PaintCmd::PushClip { .. });
        if !is_clip && !is_draw(cmd) {
            return Ok(None);
        }
        let run = self.dl.glyph_run_at(idx).map(GlyphRun::commands);
        let unit = run.unwrap_or(idx..idx + 1);
        if (self.session).shows(self.frames.boxes.around(unit.clone()))? {
            return Ok(None);
        }
        let next = if is_clip {
            index_after_clip(self.dl, idx)?
        } else {
            unit.end
        };
        Ok(Some(next))
    }
}

/// Index just past the pop of the clip that opens at `push_idx`.
fn index_after_clip(dl: &DisplayList, push_idx: usize) -> DesignResult<usize> {
    let mut depth = 0_usize;
    for (idx, cmd) in dl.commands.iter().enumerate().skip(push_idx) {
        match cmd {
            PaintCmd::PushClip { .. } => depth += 1,
            PaintCmd::PopClip => depth -= 1,
            _ => continue,
        }
        if depth == 0 {
            return Ok(idx + 1);
        }
    }
    Err(malformed(push_idx, "clip push is never popped"))
}
