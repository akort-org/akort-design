//! Strict full-input encoding of path commands into Kiwi commands and vector network blobs.
//!
//! Canonical whitespace-separated absolute `M L Q C Z` strings are encoded token by token so
//! imported wire geometry stays bit-exact. Every other string must be complete, well-formed SVG
//! path data; a malformed string is an error, never a valid prefix.

use std::ops::Range;

use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{Path, PathSegment, Point};

use crate::error::{DesignError, DesignResult};
use crate::limits::RequestMemoryBudget;

const ERROR_SNIPPET_CHARS: usize = 80;

pub(super) fn encode_commands_blob(path: &str) -> DesignResult<Vec<u8>> {
    let mut out = match encode_canonical(path) {
        Some(bytes) => bytes,
        None => {
            let mut bytes = Vec::new();
            if let Some(parsed) = parse_svg_path_strict(path)? {
                push_path_segments(&mut bytes, &parsed);
            }
            bytes
        }
    };
    if out.is_empty() {
        out.push(0);
    }
    Ok(out)
}

/// Parses the whole of `path`, or fails.
///
/// `Ok(None)` means the path is well formed but draws nothing: empty, only close commands (the
/// decoded form of an empty wire blob), or only moves.
pub(super) fn parse_svg_path_strict(path: &str) -> DesignResult<Option<Path>> {
    if path
        .bytes()
        .all(|b| b.is_ascii_whitespace() || matches!(b, b'Z' | b'z'))
    {
        return Ok(None);
    }
    check_comma_placement(path)?;
    let mut draws = false;
    for segment in PathParser::from(path) {
        let segment = segment.map_err(|e| malformed(path, &e.to_string()))?;
        if !segment_is_finite(&segment) {
            return Err(malformed(path, "coordinate is out of the f32 range"));
        }
        draws |= !matches!(
            segment,
            SvgPathSegment::MoveTo { .. } | SvgPathSegment::ClosePath { .. }
        );
    }
    if !draws {
        return Ok(None);
    }
    // The rasterizer's builder uses the same parser, so after the check above it reads all input.
    // It yields no path only when resolved (e.g. relative) points leave the finite f32 range.
    crate::raster::build_vector_path(&[path.to_owned()])
        .map(Some)
        .ok_or_else(|| malformed(path, "resolved geometry is not finite"))
}

pub(super) fn push_path_segments(out: &mut Vec<u8>, path: &Path) {
    let mut push = |cmd: u8, points: &[Point]| {
        out.push(cmd);
        for p in points {
            out.extend_from_slice(&p.x.to_le_bytes());
            out.extend_from_slice(&p.y.to_le_bytes());
        }
    };
    for segment in path.segments() {
        match segment {
            PathSegment::Close => push(0, &[]),
            PathSegment::MoveTo(p) => push(1, &[p]),
            PathSegment::LineTo(p) => push(2, &[p]),
            PathSegment::QuadTo(c, p) => push(3, &[c, p]),
            PathSegment::CubicTo(c1, c2, p) => push(4, &[c1, c2, p]),
        }
    }
}

/// Encodes paths, each with its winding rule, as Figma's little-endian `vectorNetworkBlob`.
///
/// Layout: `u32` vertex, segment and region counts, then
/// `vertex { styleID, x, y }`, `segment { styleID, start, tx, ty, end, tx, ty }` with tangents as
/// offsets from their vertex, and `region { winding, loops, { n, segment[n] }* }`.
///
/// Each path with closed subpaths becomes one region with a loop per closed subpath. An open
/// subpath that returns to its start keeps two vertices there, so that it stays open.
/// `vertex_styles` has the number and the `styleID` of vertices that are not plain, in their order.
/// `Ok(None)` means nothing is drawn.
pub(super) fn encode_vector_network_blob(
    paths: &[(&Path, &str)],
    vertex_styles: &[(u32, u32)],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Vec<u8>>> {
    // One path segment adds at most a vertex (12), a network segment (28) and a loop entry (8),
    // held once as tables and once as output.
    let commands: usize = paths.iter().map(|(p, _)| p.segments().count()).sum();
    let _scratch_res = budget.try_reserve(commands.saturating_mul(96))?;
    let mut net = NetworkBuilder::default();
    for (path, winding) in paths {
        net.add_path(path, winding)?;
    }
    if net.segments.is_empty() {
        return Ok(None);
    }
    if let Some((vertex, _)) = vertex_styles.last()
        && *vertex as usize >= net.vertices.len()
    {
        return Err(DesignError::Validation(format!(
            "a vector has {} vertices, but vertex {vertex} is styled",
            net.vertices.len()
        )));
    }
    net.into_bytes(vertex_styles).map(Some)
}

struct NetworkSegment {
    start: u32,
    start_tangent: Point,
    end: u32,
    end_tangent: Point,
}

#[derive(Default)]
struct NetworkBuilder {
    vertices: Vec<Point>,
    segments: Vec<NetworkSegment>,
    /// Winding code and the loops, as ranges of consecutive segments.
    regions: Vec<(u32, Vec<Range<u32>>)>,
}

/// The subpath being drawn: its first vertex and segment, and the vertex the pen is at.
struct OpenSubpath {
    first_vertex: u32,
    first_segment: u32,
    pen: u32,
}

impl NetworkBuilder {
    fn add_path(&mut self, path: &Path, winding: &str) -> DesignResult<()> {
        let mut loops = Vec::new();
        let mut origin = Point::zero();
        let mut subpath: Option<OpenSubpath> = None;
        for segment in path.segments() {
            match segment {
                PathSegment::MoveTo(p) => {
                    origin = p;
                    subpath = None;
                }
                PathSegment::Close => {
                    if let Some(done) = subpath.take() {
                        loops.push(self.close(done)?);
                    }
                }
                PathSegment::LineTo(p) => {
                    self.draw(&mut subpath, origin, p, |_| (Point::zero(), Point::zero()))?;
                }
                PathSegment::QuadTo(c, p) => {
                    self.draw(&mut subpath, origin, p, |from| {
                        (toward(from, c), toward(p, c))
                    })?;
                }
                PathSegment::CubicTo(c1, c2, p) => {
                    self.draw(&mut subpath, origin, p, |from| (c1 - from, c2 - p))?;
                }
            }
        }
        if !loops.is_empty() {
            let code = u32::from(!winding.eq_ignore_ascii_case("ODD"));
            self.regions.push((code, loops));
        }
        Ok(())
    }

    /// Adds a segment from the pen to `to`, starting a subpath at `origin` when none is open.
    fn draw(
        &mut self,
        subpath: &mut Option<OpenSubpath>,
        origin: Point,
        to: Point,
        tangents: impl FnOnce(Point) -> (Point, Point),
    ) -> DesignResult<()> {
        let mut sub = match subpath.take() {
            Some(sub) => sub,
            None => {
                let first_vertex = self.push_vertex(origin)?;
                OpenSubpath {
                    first_vertex,
                    first_segment: network_u32(self.segments.len())?,
                    pen: first_vertex,
                }
            }
        };
        let (start_tangent, end_tangent) = tangents(self.vertices[sub.pen as usize]);
        // `Point::is_finite` multiplies its coordinates, which overflows for large finite ones.
        if [start_tangent, end_tangent]
            .iter()
            .any(|t| !t.x.is_finite() || !t.y.is_finite())
        {
            return Err(DesignError::Validation(
                "vector network tangent is out of the f32 range".to_owned(),
            ));
        }
        let end = self.push_vertex(to)?;
        self.segments.push(NetworkSegment {
            start: sub.pen,
            start_tangent,
            end,
            end_tangent,
        });
        sub.pen = end;
        *subpath = Some(sub);
        Ok(())
    }

    /// Joins the last vertex to the first one, with a line when they are apart.
    fn close(&mut self, sub: OpenSubpath) -> DesignResult<Range<u32>> {
        let first = self.vertices[sub.first_vertex as usize];
        if self.vertices[sub.pen as usize] == first {
            if let Some(last) = self.segments.last_mut() {
                last.end = sub.first_vertex;
                self.vertices.pop();
            }
        } else {
            self.segments.push(NetworkSegment {
                start: sub.pen,
                start_tangent: Point::zero(),
                end: sub.first_vertex,
                end_tangent: Point::zero(),
            });
        }
        Ok(sub.first_segment..network_u32(self.segments.len())?)
    }

    fn push_vertex(&mut self, p: Point) -> DesignResult<u32> {
        let idx = network_u32(self.vertices.len())?;
        self.vertices.push(p);
        Ok(idx)
    }

    fn into_bytes(self, vertex_styles: &[(u32, u32)]) -> DesignResult<Vec<u8>> {
        let mut out = Vec::with_capacity(12 + self.vertices.len() * 12 + self.segments.len() * 28);
        let push_u32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        let push_point = |out: &mut Vec<u8>, p: Point| {
            out.extend_from_slice(&p.x.to_le_bytes());
            out.extend_from_slice(&p.y.to_le_bytes());
        };
        for count in [self.vertices.len(), self.segments.len(), self.regions.len()] {
            push_u32(&mut out, network_u32(count)?);
        }
        let mut styled = vertex_styles.iter().peekable();
        for (index, v) in self.vertices.iter().enumerate() {
            let style = styled.next_if(|(vertex, _)| *vertex as usize == index);
            push_u32(&mut out, style.map_or(0, |(_, id)| *id));
            push_point(&mut out, *v);
        }
        for s in &self.segments {
            push_u32(&mut out, 0);
            push_u32(&mut out, s.start);
            push_point(&mut out, s.start_tangent);
            push_u32(&mut out, s.end);
            push_point(&mut out, s.end_tangent);
        }
        for (winding, loops) in &self.regions {
            push_u32(&mut out, *winding);
            push_u32(&mut out, network_u32(loops.len())?);
            for segments in loops {
                push_u32(&mut out, segments.end - segments.start);
                for idx in segments.clone() {
                    push_u32(&mut out, idx);
                }
            }
        }
        Ok(out)
    }
}

/// Cubic tangent at `end` equivalent to the quadratic control point `control`.
fn toward(end: Point, control: Point) -> Point {
    let k = 2.0 / 3.0;
    Point::from_xy((control.x - end.x) * k, (control.y - end.y) * k)
}

fn network_u32(n: usize) -> DesignResult<u32> {
    u32::try_from(n).map_err(|_| DesignError::LimitExceeded {
        limit: "VECTOR_NETWORK_INDEX",
        actual: n as u64,
        max: u64::from(u32::MAX),
    })
}

/// Returns `None` when `path` is not strictly canonical, leaving the verdict to the SVG parser.
fn encode_canonical(path: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut has_move = false;
    let mut tokens = path.split_ascii_whitespace();
    while let Some(token) = tokens.next() {
        let (cmd, floats) = match token {
            "Z" | "z" => (0_u8, 0_usize),
            "M" => (1, 2),
            "L" => (2, 2),
            "Q" => (3, 4),
            "C" => (4, 6),
            _ => return None,
        };
        has_move |= cmd == 1;
        if floats > 0 && !has_move {
            return None;
        }
        out.push(cmd);
        for _ in 0..floats {
            let value = tokens.next()?.parse::<f32>().ok()?;
            if !value.is_finite() {
                return None;
            }
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    Some(out)
}

/// `svgtypes` drops a comma after any number; SVG only allows one between two numbers.
fn check_comma_placement(path: &str) -> DesignResult<()> {
    let bytes = path.as_bytes();
    for (i, _) in bytes.iter().enumerate().filter(|&(_, &b)| b == b',') {
        let before = bytes[..i].iter().rfind(|b| !b.is_ascii_whitespace());
        let after = bytes[i + 1..].iter().find(|b| !b.is_ascii_whitespace());
        let separates_numbers = before.is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            && after.is_some_and(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'));
        if !separates_numbers {
            return Err(malformed(path, "comma does not separate two numbers"));
        }
    }
    Ok(())
}

fn segment_is_finite(segment: &SvgPathSegment) -> bool {
    let finite = |values: &[f64]| values.iter().all(|v| (*v as f32).is_finite());
    match *segment {
        SvgPathSegment::MoveTo { x, y, .. }
        | SvgPathSegment::LineTo { x, y, .. }
        | SvgPathSegment::SmoothQuadratic { x, y, .. } => finite(&[x, y]),
        SvgPathSegment::HorizontalLineTo { x, .. } => finite(&[x]),
        SvgPathSegment::VerticalLineTo { y, .. } => finite(&[y]),
        SvgPathSegment::CurveTo {
            x1,
            y1,
            x2,
            y2,
            x,
            y,
            ..
        } => finite(&[x1, y1, x2, y2, x, y]),
        SvgPathSegment::SmoothCurveTo { x2, y2, x, y, .. } => finite(&[x2, y2, x, y]),
        SvgPathSegment::Quadratic { x1, y1, x, y, .. } => finite(&[x1, y1, x, y]),
        SvgPathSegment::EllipticalArc {
            rx,
            ry,
            x_axis_rotation,
            x,
            y,
            ..
        } => finite(&[rx, ry, x_axis_rotation, x, y]),
        SvgPathSegment::ClosePath { .. } => true,
    }
}

fn malformed(path: &str, reason: &str) -> DesignError {
    let mut snippet: String = path.chars().take(ERROR_SNIPPET_CHARS).collect();
    if snippet.len() < path.len() {
        snippet.push_str("...");
    }
    DesignError::Validation(format!("malformed SVG path data {snippet:?}: {reason}"))
}
