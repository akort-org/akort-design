//! Fading fills (gradients that fade to alpha 0, or images with transparent pixels), by the path they fill.

use super::charge::{ArenaItem, budget_overflow_err, reserve_charged, slot_bytes};
use super::{DisplayList, DisplayListBuilder, PathId, ResolvedPaint};
use crate::error::DesignResult;
use crate::ir::Transform2D;

/// Fading paints of a single node leaf, evaluated in that node's coordinate space (`node_transform`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::raster) struct FadingFill {
    pub(in crate::raster) paints: Vec<(ResolvedPaint, f32)>,
    pub(in crate::raster) node_size: [f32; 2],
    pub(in crate::raster) node_transform: Transform2D,
}

impl FadingFill {
    pub(super) fn compact(&mut self) {
        for (paint, _) in &mut self.paints {
            paint.compact();
        }
        self.paints.shrink_to_fit();
    }

    pub(super) fn owned_heap_bytes(&self) -> Option<usize> {
        let mut total = slot_bytes::<(ResolvedPaint, f32)>(self.paints.capacity())?;
        for (paint, _) in &self.paints {
            total = total.checked_add(paint.owned_heap_bytes()?)?;
        }
        Some(total)
    }
}

fn place(entries: &[(PathId, FadingFill)], path: PathId) -> Result<usize, usize> {
    entries.binary_search_by_key(&path, |(id, _)| *id)
}

impl DisplayList {
    /// What decides where `path` casts a drop shadow without a spread.
    pub(in crate::raster) fn fading_fill(&self, path: PathId) -> Option<&FadingFill> {
        let at = place(&self.fading_fills, path).ok()?;
        self.fading_fills.get(at).map(|(_, fill)| fill)
    }
}

impl DisplayListBuilder {
    /// Does nothing for a path that has its fill already.
    pub(in crate::raster) fn set_fading_fill(
        &mut self,
        path: PathId,
        mut fill: FadingFill,
    ) -> DesignResult<()> {
        let Err(at) = place(&self.fading_fills, path) else {
            return Ok(());
        };
        fill.compact();
        let inner_heap = fill
            .owned_heap_bytes()
            .ok_or_else(|| budget_overflow_err(&self.budget))?;
        reserve_charged(
            &mut self.fading_fills,
            1,
            inner_heap,
            &self.budget,
            &mut self.reservation,
        )?;
        self.fading_fills.insert(at, (path, fill));
        Ok(())
    }

    pub(super) fn has_fading_fill(&self, path: PathId) -> bool {
        place(&self.fading_fills, path).is_ok()
    }
}
