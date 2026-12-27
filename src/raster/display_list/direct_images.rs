//! Which images Figma draws straight on the canvas, and so filters in an export.
//!
//! Neither a clip that leaves them whole keeps them from it, round or not, nor a mask of one full shape around
//! them, nor a group of mode Normal in which nothing blends or is cut.

use super::record_fills::is_plain;
use super::record_scene::is_rect;
use super::record_silhouette::to_scene;
use super::rounded_rects::RoundedOutline;
use super::{
    BooleanExpr, BooleanId, DisplayListBuilder, PaintCmd, PathData, PathId, ResolvedPaint,
};
use crate::ir::{BlendMode, MaskKind, StrokeAlign, Transform2D};
use crate::raster::exact::store;

/// Rounding of positions, in units.
const SLACK: f32 = 1e-3;

type Corners = [[f32; 2]; 4];

/// What is open around a command.
enum Open {
    Clip {
        /// `None` for one that may cut anything.
        hole: Option<Hole>,
        /// Whether it cuts through a layer if it cuts at all.
        is_round: bool,
    },
    /// The command that opened it.
    Layer(usize),
}

/// The shape of a clip on the scene, upright.
#[derive(Clone, Copy)]
struct Hole {
    rect: [f32; 4],
    /// Across and down, in the order TL, TR, BR, BL.
    radii: [[f32; 2]; 4],
}

impl Hole {
    fn new(outline: RoundedOutline, transform: &Transform2D) -> Option<Self> {
        let is_upright = transform.m01 == 0.0 && transform.m10 == 0.0;
        // A mirrored one would swap its corners.
        if !is_upright || transform.m00 <= 0.0 || transform.m11 <= 0.0 {
            return None;
        }
        let [x0, y0, x1, y1] = outline.rect;
        let radii = [0, 1, 2, 3].map(|corner: usize| {
            [
                outline.radii[corner] * transform.m00,
                outline.radii_down[corner] * transform.m11,
            ]
        });
        Some(Self {
            rect: [
                x0 * transform.m00 + transform.m02,
                y0 * transform.m11 + transform.m12,
                x1 * transform.m00 + transform.m02,
                y1 * transform.m11 + transform.m12,
            ],
            radii,
        })
    }

    fn holds(&self, corners: &Corners) -> bool {
        corners.iter().all(|corner| self.holds_point(*corner))
    }

    fn holds_point(&self, [x, y]: [f32; 2]) -> bool {
        let [x0, y0, x1, y1] = self.rect;
        // How far the point lies within each side.
        let [left, top, right, bottom] = [x - x0, y - y0, x1 - x, y1 - y];
        if [left, top, right, bottom]
            .iter()
            .any(|within| *within < -SLACK)
        {
            return false;
        }
        let beside = [[left, top], [right, top], [right, bottom], [left, bottom]];
        let mut corners = beside.into_iter().zip(self.radii);
        corners.all(|([across, down], [wide, high])| {
            if across >= wide || down >= high {
                return true;
            }
            let from = [(wide - across) / wide, (high - down) / high];
            from[0].hypot(from[1]) <= 1.0 + SLACK / wide.min(high)
        })
    }
}

impl DisplayListBuilder {
    /// Marks the images between which and the canvas nothing lies, once all commands are recorded.
    pub(super) fn mark_direct_images(&mut self) {
        let has_image = |cmd: &PaintCmd| matches!(paint_of(cmd), Some(ResolvedPaint::Image { .. }));
        if !self.commands.iter().any(has_image) {
            return;
        }
        let draws = self.draws_in_place();
        for (cmd, is_in_place) in self.commands.iter_mut().zip(draws) {
            if let PaintCmd::FillPath { paint, .. }
            | PaintCmd::StrokePath { paint, .. }
            | PaintCmd::FillBoolean { paint, .. }
            | PaintCmd::StrokeBoolean { paint, .. } = cmd
                && let ResolvedPaint::Image { is_direct, .. } = paint
            {
                *is_direct = is_in_place;
            }
        }
    }

    /// For each command whether it draws on the canvas itself, whole and without blending.
    fn draws_in_place(&self) -> Vec<bool> {
        let mut layers = vec![false; self.commands.len()];
        // The layers around a draw, which it may need.
        self.visit_draws(|_, cmd, corners, open| {
            let blends = !is_plain(blend_mode_of(cmd))
                || matches!(
                    cmd,
                    PaintCmd::BackgroundBlur { .. }
                        | PaintCmd::Glass { .. }
                        | PaintCmd::ApplyNoise { .. }
                );
            let mut is_cut = false;
            for open in open.iter().rev() {
                match open {
                    Open::Clip { hole, is_round } => {
                        let holds = hole
                            .zip(corners)
                            .is_some_and(|(hole, own)| hole.holds(&own));
                        is_cut |= *is_round && !holds;
                    }
                    Open::Layer(at) => layers[*at] |= blends || is_cut,
                }
            }
        });
        for (is_layer, cmd) in layers.iter_mut().zip(&self.commands) {
            *is_layer |= opens_layer(cmd) && !may_vanish(cmd);
        }
        let mut in_place = vec![false; self.commands.len()];
        self.visit_draws(|at, cmd, corners, open| {
            in_place[at] = is_plain(blend_mode_of(cmd))
                && open.iter().all(|open| match open {
                    Open::Clip { hole, .. } => hole
                        .zip(corners)
                        .is_some_and(|(hole, own)| hole.holds(&own)),
                    Open::Layer(at) => !layers[*at],
                });
        });
        in_place
    }

    /// Shows every draw with the corners of its box, `None` if that is not known, and what is open around it.
    fn visit_draws(&self, mut see: impl FnMut(usize, &PaintCmd, Option<Corners>, &[Open])) {
        let mut open = Vec::new();
        let mut is_in_mask = false;
        for (at, cmd) in self.commands.iter().enumerate() {
            match cmd {
                PaintCmd::PushClip {
                    path,
                    transform,
                    inverted,
                    ..
                } => {
                    let is_round = self.rounded_rect(*path).is_some();
                    let hole = self.hole(*path, transform).filter(|_| !inverted);
                    open.push(Open::Clip { hole, is_round });
                }
                PaintCmd::PushIsolatedLayer { .. } | PaintCmd::PushPassThroughLayer { .. } => {
                    open.push(Open::Layer(at));
                }
                PaintCmd::PushMaskGroup { .. } => {
                    let hole = self.mask_hole(at);
                    let is_round = true;
                    open.extend([Open::Layer(at), Open::Clip { hole, is_round }]);
                    is_in_mask = true;
                }
                PaintCmd::BeginMaskContent => is_in_mask = false,
                PaintCmd::PopClip | PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer => {
                    open.pop();
                }
                PaintCmd::PopMaskGroup => open.truncate(open.len().saturating_sub(2)),
                PaintCmd::BeginSubtree { .. } | PaintCmd::EndSubtree => {}
                // A mask itself is never seen.
                _ if is_in_mask => {}
                _ => see(at, cmd, self.corners_of(cmd), &open),
            }
        }
    }

    fn hole(&self, path: PathId, transform: &Transform2D) -> Option<Hole> {
        let outline = self.rounded_rect(path).or_else(|| {
            let path = self.path(path).filter(|path| is_rect(path))?;
            Some(RoundedOutline {
                rect: path.bounds,
                radii: [0.0; 4],
                radii_down: [0.0; 4],
                has_cubic_corners: false,
                is_stroked: false,
            })
        });
        Hole::new(outline?, transform)
    }

    /// The shape of the mask that opens at a command, if that is one full shape.
    fn mask_hole(&self, at: usize) -> Option<Hole> {
        let (kind, vector_mask) = match self.commands.get(at)? {
            PaintCmd::PushMaskGroup { kind, vector_mask } => (*kind, vector_mask),
            _ => return None,
        };
        if let Some((path, _, transform)) = vector_mask {
            return self.hole(*path, transform);
        }
        let mask = self.commands[at + 1..].iter();
        let mut mask = mask
            .take_while(|cmd| !matches!(cmd, PaintCmd::BeginMaskContent))
            .filter(|cmd| !matches!(cmd, PaintCmd::BeginSubtree { .. } | PaintCmd::EndSubtree));
        let (Some(only), None) = (mask.next(), mask.next()) else {
            return None;
        };
        match only {
            PaintCmd::FillPath {
                path,
                transform,
                paint: ResolvedPaint::Solid(color),
                blend_mode,
                opacity,
                ..
            } if kind == MaskKind::Alpha
                && is_plain(*blend_mode)
                && store(color.a * opacity) == 255 =>
            {
                self.hole(*path, transform)
            }
            _ => None,
        }
    }

    fn corners_of(&self, cmd: &PaintCmd) -> Option<Corners> {
        match cmd {
            PaintCmd::FillPath {
                path, transform, ..
            } => self.box_of(*path, transform, 0.0),
            PaintCmd::StrokePath {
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
                self.box_of(*path, transform, outside)
            }
            PaintCmd::FillBoolean { bool_id, .. } => self.box_of_boolean(*bool_id, 0.0),
            PaintCmd::StrokeBoolean {
                bool_id, weight, ..
            } => self.box_of_boolean(*bool_id, *weight),
            _ => None,
        }
    }

    /// The upright box around a path on the scene.
    fn box_of(&self, path: PathId, transform: &Transform2D, grow: f32) -> Option<Corners> {
        let [x0, y0, x1, y1] = self.path(path)?.bounds;
        let (x0, y0, x1, y1) = (x0 - grow, y0 - grow, x1 + grow, y1 + grow);
        let corners = corners([x0, y0, x1, y1]).map(|corner| to_scene(transform, corner));
        Some(corners_around(&corners))
    }

    fn box_of_boolean(&self, id: BooleanId, grow: f32) -> Option<Corners> {
        let mut left: Vec<_> = self.boolean(id).into_iter().collect();
        let mut points = Vec::new();
        while let Some(expr) = left.pop() {
            match expr {
                BooleanExpr::Leaf {
                    path, transform, ..
                } => points.extend(self.box_of(*path, transform, grow)?),
                BooleanExpr::Combine { children, .. } => left.extend(children),
            }
        }
        (!points.is_empty()).then(|| corners_around(&points))
    }
}

fn corners([x0, y0, x1, y1]: [f32; 4]) -> Corners {
    [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

fn corners_around(points: &[[f32; 2]]) -> Corners {
    corners(PathData::compute_bounds(points))
}

fn paint_of(cmd: &PaintCmd) -> Option<&ResolvedPaint> {
    match cmd {
        PaintCmd::FillPath { paint, .. }
        | PaintCmd::StrokePath { paint, .. }
        | PaintCmd::FillBoolean { paint, .. }
        | PaintCmd::StrokeBoolean { paint, .. } => Some(paint),
        _ => None,
    }
}

fn blend_mode_of(cmd: &PaintCmd) -> BlendMode {
    match cmd {
        PaintCmd::FillPath { blend_mode, .. }
        | PaintCmd::StrokePath { blend_mode, .. }
        | PaintCmd::FillBoolean { blend_mode, .. }
        | PaintCmd::StrokeBoolean { blend_mode, .. }
        | PaintCmd::DropShadow { blend_mode, .. }
        | PaintCmd::InnerShadow { blend_mode, .. }
        | PaintCmd::DrawInlineImage { blend_mode, .. } => *blend_mode,
        _ => BlendMode::Normal,
    }
}

fn opens_layer(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. }
    )
}

/// Whether a layer changes nothing if nothing in it blends or is cut.
fn may_vanish(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::PushIsolatedLayer {
            opacity,
            blend_mode: BlendMode::Normal,
            layer_blur_radius,
            bg_blurs,
            ..
        } => *opacity >= 1.0 && layer_blur_radius.is_none() && bg_blurs.is_empty(),
        PaintCmd::PushMaskGroup { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "direct_images_tests.rs"]
mod tests;
