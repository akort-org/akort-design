use tiny_skia::{FillRule, Path, PathBuilder, PathSegment, Transform};

use crate::ir::{BlendMode, CornerRadii, NodeKind, NodeRecord, PaintKind, StrokeAlign};
use crate::raster::geometry::build_rounded_rect_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PathId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BooleanId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PathFillRule {
    #[default]
    NonZero,
    EvenOdd,
}

impl PathFillRule {
    pub fn from_skia(rule: FillRule) -> Self {
        match rule {
            FillRule::Winding => Self::NonZero,
            FillRule::EvenOdd => Self::EvenOdd,
        }
    }

    pub fn to_skia(self) -> FillRule {
        match self {
            Self::NonZero => FillRule::Winding,
            Self::EvenOdd => FillRule::EvenOdd,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathVerb {
    MoveTo,
    LineTo,
    QuadTo,
    CubicTo,
    Close,
}

/// Where the CPU puts the points of a path; the GPU path always takes the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Placement {
    /// The nearest 1/256 pixel, as in Figma.
    #[default]
    Grid,
    /// As resvg does, for icons that must look the same with and without it.
    Resvg,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathData {
    pub verbs: Vec<PathVerb>,
    pub points: Vec<[f32; 2]>,
    pub bounds: [f32; 4],
    pub placement: Placement,
}

impl PathData {
    pub fn empty() -> Self {
        Self {
            verbs: Vec::new(),
            points: Vec::new(),
            bounds: [0.0; 4],
            placement: Placement::Grid,
        }
    }

    /// The outline of `[x0, y0, x1, y1]`.
    pub fn rect(bounds: [f32; 4]) -> Self {
        let [x0, y0, x1, y1] = bounds;
        let sides = [PathVerb::LineTo; 3];
        Self {
            verbs: [PathVerb::MoveTo]
                .into_iter()
                .chain(sides)
                .chain([PathVerb::Close])
                .collect(),
            points: vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            bounds,
            placement: Placement::Grid,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    pub fn estimated_bytes(&self) -> usize {
        self.verbs
            .len()
            .saturating_mul(std::mem::size_of::<PathVerb>())
            .saturating_add(
                self.points
                    .len()
                    .saturating_mul(std::mem::size_of::<[f32; 2]>()),
            )
    }

    /// Allocated heap by capacity; `None` on overflow.
    pub fn heap_bytes(&self) -> Option<usize> {
        let verbs = self
            .verbs
            .capacity()
            .checked_mul(std::mem::size_of::<PathVerb>())?;
        let points = self
            .points
            .capacity()
            .checked_mul(std::mem::size_of::<[f32; 2]>())?;
        verbs.checked_add(points)
    }

    pub fn compute_bounds(points: &[[f32; 2]]) -> [f32; 4] {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut found = false;
        for &[x, y] in points {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                found = true;
            }
        }
        if found {
            [min_x, min_y, max_x, max_y]
        } else {
            [0.0; 4]
        }
    }

    pub fn from_tiny_skia_path(path: &Path) -> Self {
        let mut verbs = Vec::new();
        let mut points = Vec::new();
        for seg in path.segments() {
            match seg {
                PathSegment::MoveTo(p) => {
                    verbs.push(PathVerb::MoveTo);
                    points.push([p.x, p.y]);
                }
                PathSegment::LineTo(p) => {
                    verbs.push(PathVerb::LineTo);
                    points.push([p.x, p.y]);
                }
                PathSegment::QuadTo(p0, p1) => {
                    verbs.push(PathVerb::QuadTo);
                    points.push([p0.x, p0.y]);
                    points.push([p1.x, p1.y]);
                }
                PathSegment::CubicTo(p0, p1, p2) => {
                    verbs.push(PathVerb::CubicTo);
                    points.push([p0.x, p0.y]);
                    points.push([p1.x, p1.y]);
                    points.push([p2.x, p2.y]);
                }
                PathSegment::Close => {
                    verbs.push(PathVerb::Close);
                }
            }
        }
        let bounds = Self::compute_bounds(&points);
        Self {
            verbs,
            points,
            bounds,
            placement: Placement::Grid,
        }
    }

    pub fn to_tiny_skia_path(&self) -> Option<Path> {
        let mut pb = PathBuilder::new();
        let mut cursor = 0_usize;
        for verb in &self.verbs {
            match verb {
                PathVerb::MoveTo => {
                    let &[x, y] = self.points.get(cursor)?;
                    cursor = cursor.checked_add(1)?;
                    pb.move_to(x, y);
                }
                PathVerb::LineTo => {
                    let &[x, y] = self.points.get(cursor)?;
                    cursor = cursor.checked_add(1)?;
                    pb.line_to(x, y);
                }
                PathVerb::QuadTo => {
                    let &[x1, y1] = self.points.get(cursor)?;
                    let &[x, y] = self.points.get(cursor.checked_add(1)?)?;
                    cursor = cursor.checked_add(2)?;
                    pb.quad_to(x1, y1, x, y);
                }
                PathVerb::CubicTo => {
                    let &[x1, y1] = self.points.get(cursor)?;
                    let &[x2, y2] = self.points.get(cursor.checked_add(1)?)?;
                    let &[x, y] = self.points.get(cursor.checked_add(2)?)?;
                    cursor = cursor.checked_add(3)?;
                    pb.cubic_to(x1, y1, x2, y2, x, y);
                }
                PathVerb::Close => pb.close(),
            }
        }
        pb.finish()
    }
}

// Inset rect fills inside opaque inside strokes to prevent SrcOver corner bleed.
pub fn inset_fill_path_for_opaque_inside_stroke(node: &NodeRecord, w: f32, h: f32) -> Option<Path> {
    if !matches!(
        node.kind,
        NodeKind::Frame
            | NodeKind::Rectangle
            | NodeKind::RoundedRectangle
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
    ) || !w.is_finite()
        || !h.is_finite()
    {
        return None;
    }
    let min_weight = node
        .strokes
        .iter()
        .filter(|stroke| {
            stroke.align == StrokeAlign::Inside
                && stroke.paint.visible
                && stroke.dash_pattern.is_empty()
                && matches!(
                    stroke.paint.blend_mode,
                    BlendMode::Normal | BlendMode::PassThrough
                )
                && matches!(
                    stroke.paint.kind,
                    PaintKind::Solid { color, .. } if color.a * stroke.paint.opacity >= 0.999
                )
        })
        .filter_map(|stroke| {
            let mw = match node.stroke_weights {
                Some(sw)
                    if sw.top.is_finite()
                        && sw.right.is_finite()
                        && sw.bottom.is_finite()
                        && sw.left.is_finite() =>
                {
                    sw.top.min(sw.right).min(sw.bottom).min(sw.left)
                }
                Some(_) => return None,
                None => stroke.weight,
            };
            (mw.is_finite() && mw >= 0.5).then_some(mw)
        })
        .fold(0.0_f32, f32::max);
    if min_weight < 0.5 {
        return None;
    }
    let inset = (min_weight * 0.5).min(0.5);
    if w <= 2.0 * inset || h <= 2.0 * inset {
        return None;
    }
    let r = node.corner_radii;
    let inset_radii = CornerRadii {
        top_left: (r.top_left - inset).max(0.0),
        top_right: (r.top_right - inset).max(0.0),
        bottom_right: (r.bottom_right - inset).max(0.0),
        bottom_left: (r.bottom_left - inset).max(0.0),
    };
    build_rounded_rect_path(
        w - 2.0 * inset,
        h - 2.0 * inset,
        inset_radii,
        node.corner_smoothing,
    )
    .and_then(|p| p.transform(Transform::from_translate(inset, inset)))
}

pub fn inset_fill_path_data_for_opaque_inside_stroke(
    node: &NodeRecord,
    w: f32,
    h: f32,
) -> Option<PathData> {
    inset_fill_path_for_opaque_inside_stroke(node, w, h).map(|p| PathData::from_tiny_skia_path(&p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{ColorRgba, Paint, Stroke, StrokeWeights};

    #[test]
    fn path_fill_rule_round_trips() {
        assert_eq!(
            PathFillRule::from_skia(FillRule::Winding),
            PathFillRule::NonZero
        );
        assert_eq!(
            PathFillRule::from_skia(FillRule::EvenOdd),
            PathFillRule::EvenOdd
        );
        assert_eq!(PathFillRule::NonZero.to_skia(), FillRule::Winding);
        assert_eq!(PathFillRule::EvenOdd.to_skia(), FillRule::EvenOdd);
    }

    #[test]
    fn path_data_empty_and_compute_bounds() {
        let empty = PathData::empty();
        assert!(empty.is_empty());
        assert_eq!(empty.bounds, [0.0; 4]);
        assert_eq!(empty.estimated_bytes(), 0);
        assert!(empty.to_tiny_skia_path().is_none());

        assert_eq!(PathData::compute_bounds(&[]), [0.0; 4]);
        assert_eq!(
            PathData::compute_bounds(&[[f32::NAN, 1.0], [f32::INFINITY, 2.0]]),
            [0.0; 4]
        );
        assert_eq!(
            PathData::compute_bounds(&[[f32::NAN, 99.0], [-3.0, 4.0], [10.0, -2.5], [2.0, 8.0],]),
            [-3.0, -2.5, 10.0, 8.0]
        );
    }

    #[test]
    fn path_data_round_trips_all_verbs() {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.line_to(10.0, 0.0);
        pb.quad_to(15.0, 5.0, 10.0, 10.0);
        pb.cubic_to(8.0, 14.0, 2.0, 14.0, 0.0, 10.0);
        pb.close();
        let original = pb.finish().unwrap();

        let data = PathData::from_tiny_skia_path(&original);
        assert!(!data.is_empty());
        assert_eq!(
            data.verbs,
            vec![
                PathVerb::MoveTo,
                PathVerb::LineTo,
                PathVerb::QuadTo,
                PathVerb::CubicTo,
                PathVerb::Close,
            ]
        );
        assert_eq!(data.points.len(), 7);
        assert_eq!(data.bounds, [0.0, 0.0, 15.0, 14.0]);
        assert_eq!(
            data.estimated_bytes(),
            5 * std::mem::size_of::<PathVerb>() + 7 * std::mem::size_of::<[f32; 2]>()
        );

        let rebuilt = data.to_tiny_skia_path().unwrap();
        let rebuilt_data = PathData::from_tiny_skia_path(&rebuilt);
        assert_eq!(rebuilt_data, data);
    }

    #[test]
    fn path_data_truncated_points_returns_none() {
        let truncated = PathData {
            verbs: vec![PathVerb::MoveTo, PathVerb::CubicTo],
            points: vec![[0.0, 0.0], [1.0, 1.0]],
            bounds: [0.0, 0.0, 1.0, 1.0],
            placement: Placement::Grid,
        };
        assert!(truncated.to_tiny_skia_path().is_none());
    }

    #[test]
    fn inset_fill_path_for_opaque_inside_stroke_matches_constraints() {
        let mut node = NodeRecord {
            kind: NodeKind::Rectangle,
            corner_radii: CornerRadii::uniform(4.0),
            ..NodeRecord::default()
        };
        assert!(inset_fill_path_for_opaque_inside_stroke(&node, 20.0, 20.0).is_none());

        node.strokes.push(Stroke {
            paint: Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
            },
            weight: 2.0,
            align: StrokeAlign::Inside,
            ..Stroke::default()
        });

        let inset_path = inset_fill_path_for_opaque_inside_stroke(&node, 20.0, 10.0).unwrap();
        let inset_data = inset_fill_path_data_for_opaque_inside_stroke(&node, 20.0, 10.0).unwrap();
        assert_eq!(inset_data, PathData::from_tiny_skia_path(&inset_path));
        assert_eq!(inset_data.bounds, [0.5, 0.5, 19.5, 9.5]);

        assert!(inset_fill_path_for_opaque_inside_stroke(&node, 1.0, 10.0).is_none());

        node.stroke_weights = Some(StrokeWeights {
            top: 2.0,
            right: 2.0,
            bottom: 0.25,
            left: 2.0,
        });
        assert!(inset_fill_path_for_opaque_inside_stroke(&node, 20.0, 10.0).is_none());

        node.stroke_weights = None;
        node.kind = NodeKind::Ellipse;
        assert!(inset_fill_path_for_opaque_inside_stroke(&node, 20.0, 10.0).is_none());
    }
}
