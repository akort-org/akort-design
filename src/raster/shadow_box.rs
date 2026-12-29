//! The box a shadow may draw in, for everything that crops, skips or keeps commands by where they draw.
//!
//! One that is too large costs time and memory, one that is too small loses pixels.

use crate::ir::Transform2D;
use crate::limits::MAX_AST_DEPTH;
use crate::raster::display_list::{
    BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PathData, PathId,
    PathVerb,
};

/// Eight f32 rounding errors, relative to the largest term of a mapped coordinate.
const F32_SLACK: f64 = 1.0 / 2_097_152.0;

/// Scene-space box of everything some commands touch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Extent {
    /// Nothing is touched at all.
    Empty,
    /// Finite `[min_x, min_y, max_x, max_y]`.
    Known([f64; 4]),
    /// Contagious: a union with it is unknown too.
    Unknown,
}

pub(super) fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

impl Extent {
    pub(super) fn known(bounds: [f64; 4]) -> Self {
        if bounds.iter().all(|v| v.is_finite()) {
            Self::Known(bounds)
        } else {
            Self::Unknown
        }
    }

    /// Box of a node-local rectangle in the scene, widened by what the replay's f32 math may be off.
    pub(crate) fn mapped(ts: &Transform2D, local: [f64; 4]) -> Self {
        Self::placed(ts, local, F32_SLACK)
    }

    /// The same without that, for bounds that are compared with each other.
    pub(crate) fn exact(ts: &Transform2D, local: [f64; 4]) -> Self {
        Self::placed(ts, local, 0.0)
    }

    fn placed(ts: &Transform2D, local: [f64; 4], slack: f64) -> Self {
        if !local.iter().all(|v| v.is_finite()) {
            return Self::Unknown;
        }
        let [x0, y0, x1, y1] = local;
        let axis = |along_x: f32, along_y: f32, shift: f32| {
            let [along_x, along_y, shift] = [along_x, along_y, shift].map(f64::from);
            let ([a, b], [c, d]) = ([along_x * x0, along_x * x1], [along_y * y0, along_y * y1]);
            let largest = a.abs().max(b.abs()) + c.abs().max(d.abs()) + shift.abs();
            let slack = largest * slack;
            let low = a.min(b) + c.min(d) + shift - slack;
            [low, a.max(b) + c.max(d) + shift + slack]
        };
        let [left, right] = axis(ts.m00, ts.m01, ts.m02);
        let [top, bottom] = axis(ts.m10, ts.m11, ts.m12);
        Self::known([left, top, right, bottom])
    }

    pub(crate) fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Empty, extent) | (extent, Self::Empty) => extent,
            (Self::Known(a), Self::Known(b)) => Self::Known(join(a, b)),
        }
    }

    pub(crate) fn grown(self, by: f64) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 - by, y0 - by, x1 + by, y1 + by]),
            Self::Empty | Self::Unknown => self,
        }
    }

    fn shifted(self, [x, y]: [f64; 2]) -> Self {
        match self {
            Self::Known([x0, y0, x1, y1]) => Self::known([x0 + x, y0 + y, x1 + x, y1 + y]),
            Self::Empty | Self::Unknown => self,
        }
    }
}

/// Finds the shapes of a list, finished or not, by their ids.
pub(crate) trait Shapes {
    fn outline(&self, id: PathId) -> Option<&PathData>;
    fn operation(&self, id: BooleanId) -> Option<&BooleanExpr>;
}

impl Shapes for DisplayList {
    fn outline(&self, id: PathId) -> Option<&PathData> {
        self.path(id)
    }

    fn operation(&self, id: BooleanId) -> Option<&BooleanExpr> {
        self.boolean(id)
    }
}

impl Shapes for DisplayListBuilder {
    fn outline(&self, id: PathId) -> Option<&PathData> {
        self.path(id)
    }

    fn operation(&self, id: BooleanId) -> Option<&BooleanExpr> {
        self.boolean(id)
    }
}

/// Directly constructed paths that start without `MoveTo` draw from the implicit `(0, 0)` origin,
/// which is not present in `path.points` / `path.bounds`.
pub(super) fn path_local_bounds(path: &PathData) -> [f64; 4] {
    let mut bounds = path.bounds.map(f64::from);
    if !matches!(path.verbs.first(), Some(PathVerb::MoveTo)) {
        bounds = join(bounds, [0.0; 4]);
    }
    bounds
}

pub(crate) fn path_box(shapes: &impl Shapes, id: PathId, transform: &Transform2D) -> Extent {
    match shapes.outline(id) {
        None => Extent::Unknown,
        Some(path) if path.is_empty() => Extent::Empty,
        Some(path) => Extent::mapped(transform, path_local_bounds(path)),
    }
}

/// Union of all operands, although subtracting and intersecting cover less.
pub(crate) fn boolean_box(shapes: &impl Shapes, id: BooleanId) -> Extent {
    fn operand(shapes: &impl Shapes, expr: &BooleanExpr, depth: usize) -> Extent {
        match expr {
            BooleanExpr::Leaf {
                path, transform, ..
            } => path_box(shapes, *path, transform),
            // The replay rejects deeper expressions.
            BooleanExpr::Combine { .. } if depth > MAX_AST_DEPTH => Extent::Unknown,
            BooleanExpr::Combine { children, .. } => {
                children.iter().fold(Extent::Empty, |all, child| {
                    all.union(operand(shapes, child, depth + 1))
                })
            }
        }
    }
    let expr = shapes.operation(id);
    expr.map_or(Extent::Unknown, |expr| operand(shapes, expr, 0))
}

/// How a shadow leaves what casts it, in scene units.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Throw {
    pub(crate) offset: [f64; 2],
    /// How far the blur reaches; 0 for hard edges.
    pub(crate) blur: f64,
    pub(crate) spread: f64,
}

impl Throw {
    /// Where the shadow of everything in `cast` lies, whose spread is in it already.
    pub(crate) fn of(self, cast: Extent) -> Extent {
        cast.grown(self.blur).shifted(self.offset)
    }

    /// Where the shadow of an outline lies that fills `local` and that the spread may grow before it is turned, or its coverage after that.
    pub(crate) fn of_outline(self, transform: &Transform2D, local: [f64; 4]) -> Extent {
        let by = self.spread.max(0.0);
        let [x0, y0, x1, y1] = local;
        let outline = Extent::exact(transform, [x0 - by, y0 - by, x1 + by, y1 + by]);
        let coverage = Extent::exact(transform, local).grown(by);
        self.of(outline.union(coverage))
    }
}

/// The box of a node, which casts the shadow when nothing spreads.
pub(crate) fn source_box(shapes: &impl Shapes, source: &EffectSource) -> Extent {
    match source {
        EffectSource::Path {
            path, transform, ..
        }
        | EffectSource::RoundRect {
            path, transform, ..
        }
        | EffectSource::SpreadPath {
            path, transform, ..
        } => path_box(shapes, *path, transform),
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
            boolean_box(shapes, *id)
        }
    }
}

/// The box that the shadow of `source` may draw in, whether or not the node hides a part of it.
pub(crate) fn shadow_box(shapes: &impl Shapes, source: &EffectSource, throw: Throw) -> Extent {
    let node = source_box(shapes, source);
    let cast = match source {
        // Its corners are turned with it and reach farther than a box that the spread grows afterwards.
        EffectSource::SpreadPath {
            spread_path,
            transform,
            ..
        } => path_box(shapes, *spread_path, transform),
        EffectSource::SpreadBoolean { cast, .. } => boolean_box(shapes, *cast),
        EffectSource::RoundRect {
            rect, transform, ..
        } if throw.blur > 0.0 => Extent::mapped(transform, rect.map(f64::from)).union(node),
        // A blur has no use for a spread that no outline holds.
        _ if throw.blur > 0.0 => node,
        // Masks grow in the directions of the canvas.
        _ => node.grown(throw.spread.max(0.0)),
    };
    throw.of(cast)
}
