//! Gradients that fade to nothing, by the path that they fill, for the shadow that this path casts.

use super::charge::reserve_charged;
use super::{DisplayList, DisplayListBuilder, PathId, ResolvedPaint};
use crate::error::DesignResult;

/// The one fill of a node, a gradient with a translucent stop.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::raster) struct FadingFill {
    pub(in crate::raster) gradient: ResolvedPaint,
    pub(in crate::raster) node_size: [f32; 2],
    pub(in crate::raster) opacity: f32,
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
    pub(super) fn set_fading_fill(&mut self, path: PathId, fill: FadingFill) -> DesignResult<()> {
        let Err(at) = place(&self.fading_fills, path) else {
            return Ok(());
        };
        reserve_charged(
            &mut self.fading_fills,
            1,
            0,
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
