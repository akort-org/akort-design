use crate::raster::display_list::{PathData, PathVerb};

/// One contour: its first point, then each segment with its control points and end.
struct Contour {
    start: [f32; 2],
    segments: Vec<(PathVerb, Vec<[f32; 2]>)>,
}

impl Contour {
    /// Twice the signed area of the polygon through all points.
    fn area(&self) -> f32 {
        let [ox, oy] = self.start;
        let points = self.segments.iter().flat_map(|(_, points)| points);
        let mut last = self.start;
        points
            .map(|&[x, y]| {
                let [lx, ly] = std::mem::replace(&mut last, [x, y]);
                (lx - ox) * (y - oy) - (ly - oy) * (x - ox)
            })
            .sum()
    }

    fn reversed(self) -> Self {
        let mut ends = vec![self.start];
        ends.extend(self.segments.iter().filter_map(|(_, points)| points.last()));
        let start = ends.pop().unwrap_or(self.start);
        let segments = self.segments.into_iter().rev().map(|(verb, mut points)| {
            points.pop();
            points.reverse();
            points.extend(ends.pop());
            (verb, points)
        });
        Self {
            start,
            segments: segments.collect(),
        }
    }
}

fn contours(path: &PathData) -> Option<Vec<Contour>> {
    let mut found: Vec<Contour> = Vec::new();
    let mut points = path.points.iter().copied();
    for verb in &path.verbs {
        let count = match verb {
            PathVerb::MoveTo => {
                found.push(Contour {
                    start: points.next()?,
                    segments: Vec::new(),
                });
                continue;
            }
            PathVerb::LineTo => 1,
            PathVerb::QuadTo => 2,
            PathVerb::CubicTo => 3,
            PathVerb::Close => continue,
        };
        let segment = points.by_ref().take(count).collect::<Vec<_>>();
        if segment.len() != count {
            return None;
        }
        found.last_mut()?.segments.push((*verb, segment));
    }
    Some(found)
}

/// The outline of a stroke together with its caps, wound alike so that no overlap cancels out.
///
/// `None` if the outline winds both ways, as around a closed line.
pub(super) fn joined(outline: &PathData, caps: &PathData) -> Option<PathData> {
    let areas = contours(outline)?
        .iter()
        .map(Contour::area)
        .collect::<Vec<_>>();
    let is_positive = areas.iter().sum::<f32>() > 0.0;
    if areas
        .iter()
        .any(|&area| area != 0.0 && (area > 0.0) != is_positive)
    {
        return None;
    }
    let mut joined = outline.clone();
    for cap in contours(caps)? {
        let cap = if (cap.area() > 0.0) == is_positive {
            cap
        } else {
            cap.reversed()
        };
        joined.verbs.push(PathVerb::MoveTo);
        joined.points.push(cap.start);
        for (verb, points) in cap.segments {
            joined.verbs.push(verb);
            joined.points.extend(points);
        }
        joined.verbs.push(PathVerb::Close);
    }
    joined.bounds = PathData::compute_bounds(&joined.points);
    Some(joined)
}
