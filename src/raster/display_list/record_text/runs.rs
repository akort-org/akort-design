//! Ranges of text commands that blend once, overlaps included.

use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::BlendMode;
use crate::raster::display_list::charge::reserve_charged;
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathFillRule, ResolvedPaint,
};

/// Consecutive fills of one text node, glyphs and decorations alike, that share one constant paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRun {
    start: u32,
    end: u32,
}

impl GlyphRun {
    pub fn commands(self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// The paint of a command that may belong to a run.
fn run_paint(cmd: &PaintCmd) -> Option<(&ResolvedPaint, BlendMode, f32)> {
    match cmd {
        PaintCmd::FillPath {
            fill_rule: PathFillRule::NonZero,
            paint: paint @ (ResolvedPaint::Solid(_) | ResolvedPaint::Constant(_)),
            blend_mode,
            opacity,
            ..
        } => Some((paint, *blend_mode, *opacity)),
        _ => None,
    }
}

/// Whether the runs are in order, apart from each other, and hold only fills of one paint each.
fn runs_fit(runs: &[GlyphRun], commands: &[PaintCmd]) -> bool {
    let mut free_from = 0;
    runs.iter().all(|run| {
        let range = run.commands();
        let is_apart = range.start >= free_from && !range.is_empty();
        free_from = range.end;
        let Some([first, rest @ ..]) = commands.get(range).filter(|_| is_apart) else {
            return false;
        };
        let paint = run_paint(first);
        paint.is_some() && rest.iter().all(|cmd| run_paint(cmd) == paint)
    })
}

impl DisplayList {
    /// In the order of their commands. A text that fills its glyphs more than once has no runs.
    pub fn glyph_runs(&self) -> &[GlyphRun] {
        &self.glyph_runs
    }

    /// The run whose first command is `idx`.
    pub(crate) fn glyph_run_at(&self, idx: usize) -> Option<GlyphRun> {
        let found = self
            .glyph_runs
            .binary_search_by_key(&idx, |run| run.commands().start);
        found.ok().and_then(|at| self.glyph_runs.get(at)).copied()
    }
}

impl DisplayListBuilder {
    /// Marks the last command as the only fill of a glyph of the text whose commands begin at `text_start`.
    pub fn mark_glyph(&mut self, text_start: usize) -> DesignResult<()> {
        let Some(last) = self.commands.len().checked_sub(1) else {
            return Ok(());
        };
        let Some(paint) = self.commands.get(last).and_then(run_paint) else {
            return Ok(());
        };
        let too_many = || DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: self.commands.len() as u64,
            max: u64::from(u32::MAX),
        };
        let end = u32::try_from(self.commands.len()).map_err(|_| too_many())?;
        let start = end.saturating_sub(1);
        if let Some(run) = self.glyph_runs.last_mut()
            && run.end == start
            && run.commands().start >= text_start
            && self.commands.get(run.commands().start).and_then(run_paint) == Some(paint)
        {
            run.end = end;
            return Ok(());
        }
        reserve_charged(
            &mut self.glyph_runs,
            1,
            0,
            &self.budget,
            &mut self.reservation,
        )?;
        self.glyph_runs.push(GlyphRun { start, end });
        Ok(())
    }

    /// Whether the commands of `range` are one run and nothing else.
    pub(in crate::raster::display_list) fn is_one_run(&self, range: Range<usize>) -> bool {
        let mut runs = self.glyph_runs.iter().rev();
        runs.any(|run| run.commands() == range)
    }

    /// Puts `open` before the commands from `start` on, which must be balanced, and `close` behind them.
    pub(in crate::raster::display_list) fn enclose_commands(
        &mut self,
        start: usize,
        open: PaintCmd,
        close: PaintCmd,
    ) -> DesignResult<()> {
        self.push_cmd(open)?;
        self.push_cmd(close)?;
        let last = self.commands.len() - 1;
        let Some(moved) = self.commands.get_mut(start..last) else {
            return Err(DesignError::Internal(format!(
                "no commands from {start} on to enclose"
            )));
        };
        moved.rotate_right(1);
        for cmd in moved {
            if let PaintCmd::BeginSubtree { end_index, .. } = cmd {
                *end_index += 1;
            }
        }
        for run in self.glyph_runs.iter_mut().rev() {
            if run.commands().start < start {
                break;
            }
            run.start += 1;
            run.end += 1;
        }
        Ok(())
    }

    /// Drops the commands from `len` on, which must be balanced, and what the runs hold of them.
    pub(in crate::raster::display_list) fn truncate_commands(&mut self, len: usize) {
        self.commands.truncate(len);
        while let Some(run) = self.glyph_runs.last_mut() {
            if run.commands().start < len {
                run.end = run.end.min(u32::try_from(len).unwrap_or(u32::MAX));
                break;
            }
            self.glyph_runs.pop();
        }
    }

    pub(in crate::raster::display_list) fn glyph_runs_fit(&self) -> bool {
        runs_fit(&self.glyph_runs, &self.commands)
    }
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
