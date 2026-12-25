//! The rounded rects that recorded paths were built from, so that a replay can draw their corners as true circles.

use tiny_skia::{Path, PathBuilder};

use super::charge::reserve_charged;
use super::record_fills::is_plain;
use super::record_scene::is_rect;
use super::record_silhouette::to_scene;
use super::record_strokes::is_rect_like_kind;
use super::{
    BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, PaintCmd, PathData, PathId,
    ResolvedPaint,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CornerRadii, NodeRecord, StrokeAlign, Transform2D};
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
    /// Whether Figma draws the corners as cubics: if the node asks for smooth corners, though none has room for it, and in a fill under a stroke.
    pub has_cubic_corners: bool,
    /// Whether the node has a stroke, with which Figma draws the outline as a path into the picture of a shadow.
    pub is_stroked: bool,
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
            has_cubic_corners: smoothing > 0.0,
            is_stroked: false,
        })
    }

    /// What the fill of a rect is drawn with: under the stroke of a shape its corners are no true circles, under that of a frame they are.
    pub(super) fn of_fill(self, has_stroke: bool) -> Self {
        Self {
            has_cubic_corners: self.has_cubic_corners || has_stroke,
            ..self
        }
    }

    pub(super) fn of(node: &NodeRecord, w: f32, h: f32) -> Option<Self> {
        if is_whole_ellipse(node) && w > 0.0 && h > 0.0 {
            return Some(Self {
                rect: [0.0, 0.0, w, h],
                radii: [w * 0.5; 4],
                radii_down: [h * 0.5; 4],
                has_cubic_corners: false,
                is_stroked: false,
            });
        }
        let is_rect = is_rect_like_kind(node.kind);
        let outline = || Self::new([w, h], node.corner_radii, node.corner_smoothing);
        is_rect.then(outline).flatten()
    }

    /// The outline with cubic corners, as `build_rounded_rect_path` draws it.
    pub(crate) fn path(&self) -> Option<Path> {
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

    /// Whether Figma casts the shadow of a fill with this outline from a box whose corners a shader cuts.
    pub(crate) fn is_primitive(&self) -> bool {
        let mut radii = self.radii.iter().chain(&self.radii_down);
        !self.is_stroked && radii.all(|radius| *radius == self.radii[0])
    }

    /// Whether no side has a straight part, as of an `ELLIPSE` or of a rect that is a circle.
    pub(crate) fn is_ellipse(&self) -> bool {
        let [x0, y0, w, h] = self.rect;
        let halves = ([w * 0.5; 4], [h * 0.5; 4]);
        [x0, y0] == [0.0; 2] && (self.radii, self.radii_down) == halves
    }

    /// The outline that an `ELLIPSE` is recorded with; `None` for a rect with straight sides.
    pub fn ellipse_path(&self) -> Option<Path> {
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
    /// Whether a path is a rect without round corners.
    pub fn is_sharp_rect(&self, path: PathId) -> bool {
        let is_rect = (self.paths.get(path.0 as usize)).is_some_and(is_rect);
        is_rect && self.rounded_rect(path).is_none()
    }

    /// Whether no part of a path lies beside its node, which has the corners 0 and `node_size`.
    pub fn is_in_its_node(&self, path: PathId, node_size: [f32; 2]) -> bool {
        /// Rounding of positions, in units.
        const SLACK: f32 = 1e-3;
        self.paths.get(path.0 as usize).is_some_and(|path| {
            let [x0, y0, x1, y1] = path.bounds;
            let [width, height] = node_size;
            x0.min(y0) >= -SLACK && x1 <= width + SLACK && y1 <= height + SLACK
        })
    }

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

    /// Marks the images between which and the canvas nothing lies, once all commands are recorded.
    pub(super) fn mark_direct_images(&mut self) {
        /// Rounding of positions, in units.
        const SLACK: f32 = 1e-3;
        let paths = &self.paths;
        let box_of = |path: PathId, transform: &Transform2D, grow: f32| {
            let path = paths.get(path.0 as usize)?;
            let [x0, y0, x1, y1] = path.bounds;
            let (x0, y0, x1, y1) = (x0 - grow, y0 - grow, x1 + grow, y1 + grow);
            let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            let corners = corners.map(|corner| to_scene(transform, corner));
            Some(PathData::compute_bounds(&corners))
        };
        let booleans = &self.booleans;
        let box_of_boolean = |id: BooleanId, grow: f32| {
            let mut left: Vec<_> = booleans.get(id.0 as usize).into_iter().collect();
            let mut points = Vec::new();
            while let Some(expr) = left.pop() {
                match expr {
                    BooleanExpr::Leaf {
                        path, transform, ..
                    } => {
                        let [x0, y0, x1, y1] = box_of(*path, transform, grow)?;
                        points.extend([[x0, y0], [x1, y1]]);
                    }
                    BooleanExpr::Combine { children, .. } => left.extend(children),
                }
            }
            (!points.is_empty()).then(|| PathData::compute_bounds(&points))
        };
        let mut layers = 0_usize;
        // The box of each open clip, or `None` for one that is not simply a box.
        let mut clips: Vec<Option<[f32; 4]>> = Vec::new();
        for command in &mut self.commands {
            let (paint, blend_mode, shape) = match command {
                PaintCmd::PushClip {
                    path,
                    transform,
                    inverted,
                    ..
                } => {
                    let is_round = find(&self.rounded_rects, *path).is_some();
                    let is_upright = transform.m01 == 0.0 && transform.m10 == 0.0;
                    let is_box = paths.get(path.0 as usize).is_some_and(is_rect);
                    let is_simple = !*inverted && !is_round && is_upright && is_box;
                    let clip = is_simple.then(|| box_of(*path, transform, 0.0));
                    clips.push(clip.flatten());
                    continue;
                }
                PaintCmd::PopClip => {
                    clips.pop();
                    continue;
                }
                PaintCmd::PushIsolatedLayer { .. }
                | PaintCmd::PushPassThroughLayer { .. }
                | PaintCmd::PushMaskGroup { .. } => {
                    layers += 1;
                    continue;
                }
                PaintCmd::PopIsolatedLayer
                | PaintCmd::PopPassThroughLayer
                | PaintCmd::PopMaskGroup => {
                    layers = layers.saturating_sub(1);
                    continue;
                }
                PaintCmd::FillPath {
                    paint,
                    blend_mode,
                    path,
                    transform,
                    ..
                } => (paint, blend_mode, box_of(*path, transform, 0.0)),
                PaintCmd::StrokePath {
                    paint,
                    blend_mode,
                    path,
                    transform,
                    stroke,
                    ..
                } => {
                    let outside = match stroke.align {
                        StrokeAlign::Inside => 0.0,
                        StrokeAlign::Center => stroke.weight / 2.0,
                        StrokeAlign::Outside => stroke.weight,
                    };
                    (paint, blend_mode, box_of(*path, transform, outside))
                }
                PaintCmd::FillBoolean {
                    paint,
                    blend_mode,
                    bool_id,
                    ..
                } => (paint, blend_mode, box_of_boolean(*bool_id, 0.0)),
                PaintCmd::StrokeBoolean {
                    paint,
                    blend_mode,
                    bool_id,
                    weight,
                    ..
                } => (paint, blend_mode, box_of_boolean(*bool_id, *weight)),
                _ => continue,
            };
            let ResolvedPaint::Image { is_direct, .. } = paint else {
                continue;
            };
            let holds = |clip: &Option<[f32; 4]>| {
                clip.zip(shape).is_some_and(|(clip, shape)| {
                    let starts = (0..2).all(|side: usize| shape[side] >= clip[side] - SLACK);
                    starts && (2..4).all(|side: usize| shape[side] <= clip[side] + SLACK)
                })
            };
            *is_direct = layers == 0 && is_plain(*blend_mode) && clips.iter().all(holds);
        }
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

    /// The outline `path` with cubic corners even where it has circles, for the clip of a stored stroke outline.
    pub(super) fn cubic_path(&mut self, path: PathId) -> DesignResult<PathId> {
        if find(&self.rounded_rects, path).is_none() {
            return Ok(path);
        }
        let outline = self.path(path).cloned().ok_or_else(|| {
            DesignError::Internal(format!("the rounded rect of path {} has no path", path.0))
        })?;
        self.push_path(outline)
    }

    /// The same rounded rect, to be drawn with cubic corners; effects still know it as one.
    pub(super) fn with_cubic_corners(&mut self, path: PathId) -> DesignResult<PathId> {
        let entry = find(&self.rounded_rects, path).filter(|entry| !entry.has_cubic_corners);
        let (Some(entry), Some(outline)) = (entry, self.path(path).cloned()) else {
            return Ok(path);
        };
        let has_cubic_corners = true;
        self.push_rounded_path(
            outline,
            Some(RoundedOutline {
                has_cubic_corners,
                ..entry
            }),
        )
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
