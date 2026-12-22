//! Strict full-input encoding of path commands into Kiwi commands blobs (Slice E).
//!
//! Canonical whitespace-separated absolute `M L Q C Z` strings are encoded token by token so
//! imported wire geometry stays bit-exact. Every other string must be complete, well-formed SVG
//! path data; a malformed string is an error, never a valid prefix.

use svgtypes::{PathParser, PathSegment as SvgPathSegment};
use tiny_skia::{Path, PathSegment, Point};

use crate::error::{DesignError, DesignResult};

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
