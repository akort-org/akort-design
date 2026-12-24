//! The rounded rects that recorded paths were built from, so that a replay can draw their corners as true circles.

use tiny_skia::{Path, PathBuilder};

use super::charge::reserve_charged;
use super::record_strokes::is_rect_like_kind;
use super::{DisplayList, DisplayListBuilder, PaintCmd, PathData, PathId};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CornerRadii, NodeRecord};
use crate::raster::corner_radii::{
    MIN_RADIUS, RoundedBox, clamp_corner_radii, radii_arr, stays_smooth,
};
use crate::raster::geometry::{build_ellipse_path, is_whole_ellipse};

/// Least and largest distance of a fill under an opaque inside stroke from the outline of its node.
const FILL_INSET: [f32; 2] = [0.25, 0.5];

/// A rounded rect in the space of its path, whatever transform draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedOutline {
    /// `[x0, y0, x1, y1]`
    pub rect: [f32; 4],
    /// In the order TL, TR, BR, BL, limited by `clamp_corner_radii`; 0 for a square corner.
    pub radii: [f32; 4],
    /// The same downwards; other than `radii` only for an uneven ellipse, whose rect has no straight sides.
    pub radii_down: [f32; 4],
    /// Whether the node asks for smooth corners; none of them has room for it.
    pub is_smoothed: bool,
}

impl RoundedOutline {
    /// `None` if no corner is round, or if one has room for its smoothing and so is no arc.
    pub fn new([w, h]: [f32; 2], radii: CornerRadii, smoothing: f32) -> Option<Self> {
        let has_area = w > 0.0 && h > 0.0;
        if !has_area || stays_smooth([w, h], radii, smoothing) {
            return None;
        }
        let drawn = |r: f32| if r <= MIN_RADIUS { 0.0 } else { r };
        let radii = radii_arr(clamp_corner_radii(w, h, radii)).map(drawn);
        radii.iter().any(|r| *r > 0.0).then_some(Self {
            rect: [0.0, 0.0, w, h],
            radii,
            radii_down: radii,
            is_smoothed: smoothing > 0.0,
        })
    }

    pub(super) fn of(node: &NodeRecord, w: f32, h: f32) -> Option<Self> {
        if is_whole_ellipse(node) && w > 0.0 && h > 0.0 {
            return Some(Self {
                rect: [0.0, 0.0, w, h],
                radii: [w * 0.5; 4],
                radii_down: [h * 0.5; 4],
                is_smoothed: false,
            });
        }
        let is_rect = is_rect_like_kind(node.kind);
        let outline = || Self::new([w, h], node.corner_radii, node.corner_smoothing);
        is_rect.then(outline).flatten()
    }

    /// The outline with cubic corners, as `build_rounded_rect_path` draws it.
    pub(super) fn path(&self) -> Option<Path> {
        let [x0, y0, x1, y1] = self.rect;
        let outline = RoundedBox {
            rect: [x0, y0, x1 - x0, y1 - y0],
            rx: self.radii,
            ry: self.radii_down,
            smoothing: [0.0; 4],
        };
        let mut pb = PathBuilder::new();
        outline.push_to(&mut pb);
        pb.finish()
    }

    /// Whether no side has a straight part, as of an `ELLIPSE` or of a rect that is a circle.
    pub(crate) fn is_ellipse(&self) -> bool {
        let [x0, y0, w, h] = self.rect;
        let halves = ([w * 0.5; 4], [h * 0.5; 4]);
        [x0, y0] == [0.0; 2] && (self.radii, self.radii_down) == halves
    }

    /// The outline that an `ELLIPSE` is recorded with; `None` for a rect with straight sides.
    pub(super) fn ellipse_path(&self) -> Option<Path> {
        let [.., w, h] = self.rect;
        let path = || build_ellipse_path(w, h, None);
        self.is_ellipse().then(path).flatten()
    }

    /// Whether `path` is this outline, or the fill inset within it under an opaque inside stroke.
    fn fits(&self, path: &PathData) -> bool {
        let is_path = |own: Path| PathData::from_tiny_skia_path(&own) == *path;
        // Rounding can put the bounds of an oval beside its rect.
        if self.ellipse_path().is_some_and(is_path) {
            return true;
        }
        if path.bounds == self.rect {
            return self.path().is_some_and(is_path);
        }
        let ([x0, y0, x1, y1], [left, top, right, bottom]) = (self.rect, path.bounds);
        let gaps = [left - x0, top - y0, x1 - right, y1 - bottom];
        // What rounding may move a side by.
        let slack = 1e-2_f32.max(x1.max(y1) * 1e-6);
        let (least, most) = gaps
            .into_iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), gap| {
                (a.min(gap), b.max(gap))
            });
        let [low, high] = FILL_INSET;
        most - least <= slack && least >= low - slack && most <= high + slack
    }
}

fn find(entries: &[(PathId, RoundedOutline)], path: PathId) -> Option<RoundedOutline> {
    let found = entries.binary_search_by_key(&path, |(id, _)| *id);
    found
        .ok()
        .and_then(|at| entries.get(at))
        .map(|entry| entry.1)
}

impl DisplayList {
    /// What `path` was built from, for fills, clips and masks; the ring and the clip of a `StrokePath` stay cubic.
    pub fn rounded_rect(&self, path: PathId) -> Option<RoundedOutline> {
        find(&self.rounded_rects, path)
    }

    /// Every path that has a rounded rect, in the order of the paths.
    pub fn rounded_rects(&self) -> &[(PathId, RoundedOutline)] {
        &self.rounded_rects
    }
}

impl DisplayListBuilder {
    /// Like [`DisplayList::rounded_rect`].
    pub(super) fn rounded_rect(&self, path: PathId) -> Option<RoundedOutline> {
        find(&self.rounded_rects, path)
    }

    /// Records `path`, which is `rounded` with cubic corners or the fill inset within it.
    pub fn push_rounded_path(
        &mut self,
        path: PathData,
        rounded: Option<RoundedOutline>,
    ) -> DesignResult<PathId> {
        let Some(rounded) = rounded else {
            return self.push_path(path);
        };
        reserve_charged(
            &mut self.rounded_rects,
            1,
            0,
            &self.budget,
            &mut self.reservation,
        )?;
        let id = self.push_path(path)?;
        self.rounded_rects.push((id, rounded));
        Ok(id)
    }

    /// Whether what is recorded next is cut to round corners.
    pub(super) fn has_open_round_clip(&self) -> bool {
        let mut open = Vec::new();
        for command in &self.commands {
            match command {
                PaintCmd::PushClip { path, inverted, .. } => {
                    open.push(!inverted && find(&self.rounded_rects, *path).is_some());
                }
                PaintCmd::PopClip => {
                    open.pop();
                }
                _ => {}
            }
        }
        open.contains(&true)
    }

    /// The outline `path` for the clip of a stored stroke outline, whose corners are cubic even where `path` has circles.
    pub(super) fn stroke_clip_path(&mut self, path: PathId) -> DesignResult<PathId> {
        if find(&self.rounded_rects, path).is_none() {
            return Ok(path);
        }
        let outline = self.path(path).cloned().ok_or_else(|| {
            DesignError::Internal(format!("the rounded rect of path {} has no path", path.0))
        })?;
        self.push_path(outline)
    }

    /// Whether the entries are in order and each belongs to its path.
    pub(super) fn rounded_rects_fit(&self) -> bool {
        let is_ordered = self.rounded_rects.windows(2).all(|two| two[0].0 < two[1].0);
        let mut entries = self.rounded_rects.iter();
        is_ordered && entries.all(|(id, rounded)| self.path(*id).is_some_and(|p| rounded.fits(p)))
    }
}

#[cfg(test)]
#[path = "rounded_rects_tests.rs"]
mod tests;
