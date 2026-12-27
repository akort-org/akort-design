//! Dotted and wavy lines, in the thickness `t` of the line; measured on two exports of Figma's, of 1.64 and 4 pixels.

use tiny_skia::{LineCap, Path, PathBuilder, Rect, Stroke};

use crate::error::DesignResult;
use crate::ir::DecorationStyle;
use crate::limits::RequestMemoryBudget;
use crate::raster::paint::stroke_outline;

/// A line that is longer than so many times its thickness is drawn solid.
const MAX_LENGTH: f32 = 32_768.0;
/// Fraction of a half wave that must fit inside the line width for it to be drawn (open in 0.666..=0.880).
const WAVE_LAST_HALF_FIT: f32 = 0.75;

/// Circles as wide as the line is thick, two thicknesses apart, from the left end on; none is cut and none is moved to
/// meet the right end. Both exports also fit a last dot whose centre alone is inside.
fn dots([x, y, width, thickness]: [f32; 4]) -> Option<Path> {
    let radius = thickness * 0.5;
    let count = ((width - thickness) / (2.0 * thickness) + 1e-3).floor();
    let count = if count >= 0.0 { count as usize + 1 } else { 0 };
    let mut path = PathBuilder::new();
    for at in 0..count {
        let left = 2.0 * thickness * at as f32;
        path.push_circle(x + left + radius, y + radius, radius);
    }
    path.finish()
}

/// A stroke of two thirds of a thickness that starts at its lowest point and swings half a thickness up and down around
/// the middle of the line, with 3.5 thicknesses from wave to wave. Each half wave is one cubic with flat ends,
/// and the last one that fits ends the line.
fn wave(
    [x, y, width, thickness]: [f32; 4],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Path>> {
    let half = 1.75 * thickness;
    let (top, bottom) = (y, y + thickness);
    let count = (width / half + (1.0 - WAVE_LAST_HALF_FIT)).max(0.0) as usize;
    if count == 0 {
        return Ok(None);
    }
    let mut path = PathBuilder::new();
    path.move_to(x, bottom);
    for at in 0..count {
        let (left, right) = (x + half * at as f32, x + half * (at + 1) as f32);
        let (from, to) = if at % 2 == 0 {
            (bottom, top)
        } else {
            (top, bottom)
        };
        let middle = (left + right) * 0.5;
        path.cubic_to(middle, from, middle, to, right, to);
    }
    let Some(centerline) = path.finish() else {
        return Ok(None);
    };
    let stroke = Stroke {
        width: thickness * 2.0 / 3.0,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    Ok(stroke_outline(&centerline, &stroke, budget)?.map(|(outline, _)| outline))
}

/// True for a dotted or wavy line with too many marks to draw.
pub(super) fn is_too_long(style: DecorationStyle, [_, _, width, thickness]: [f32; 4]) -> bool {
    style != DecorationStyle::Solid && width > thickness * MAX_LENGTH
}

/// The outline of the line that fills `rect` in a solid style; `None` if there is nothing to draw.
pub(super) fn line_path(
    style: DecorationStyle,
    rect: [f32; 4],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Path>> {
    let [x, y, w, h] = rect;
    match style {
        _ if is_too_long(style, rect) => line_path(DecorationStyle::Solid, rect, budget),
        DecorationStyle::Solid => Ok(Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect)),
        DecorationStyle::Dotted => Ok(dots(rect)),
        DecorationStyle::Wavy => wave(rect, budget),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dotted cell `under-all`: 18 circles of 4 pixels, 8 apart, the last one ending at 140.
    #[test]
    fn dots_keep_their_distance_and_none_is_cut() {
        let budget = RequestMemoryBudget::default();
        let path = dots([10.0, 29.0, 140.489, 4.0]).expect("dots");
        let bounds = path.bounds();
        assert!((bounds.left() - 10.0).abs() < 1e-3, "{bounds:?}");
        assert!((bounds.right() - 150.0).abs() < 1e-3, "{bounds:?}");
        assert!((bounds.top() - 29.0).abs() < 1e-3 && (bounds.bottom() - 33.0).abs() < 1e-3);
        let starts = path
            .segments()
            .filter(|s| matches!(s, tiny_skia::PathSegment::MoveTo(_)));
        assert_eq!(starts.count(), 18);
        assert!(dots([0.0, 0.0, 3.0, 4.0]).is_none());

        let hair = [0.0, 0.0, 100.0, 0.001];
        assert!(is_too_long(DecorationStyle::Dotted, hair));
        let solid = line_path(DecorationStyle::Dotted, hair, &budget)
            .expect("line")
            .expect("solid");
        assert_eq!(solid.len(), 5, "one rectangle");
    }

    #[test]
    fn a_wave_swings_by_half_a_thickness_and_keeps_only_whole_halves() {
        let budget = RequestMemoryBudget::default();
        let bounds = wave([10.0, 20.0, 50.0, 3.0], &budget)
            .expect("ok")
            .expect("wave")
            .bounds();
        for (found, expected) in [
            (bounds.left(), 9.0),
            (bounds.right(), 10.0 + 9.0 * 5.25 + 1.0),
            (bounds.top(), 19.0),
            (bounds.bottom(), 24.0),
        ] {
            assert!((found - expected).abs() < 0.05, "{bounds:?}");
        }
    }

    #[test]
    fn a_wave_adds_the_last_half_when_three_quarters_of_it_fit() {
        let budget = RequestMemoryBudget::default();
        let halves = |width: f32, thickness: f32| {
            let right = wave([0.0, 27.7727, width, thickness], &budget)
                .expect("ok")
                .expect("wave")
                .bounds()
                .right();
            ((right - thickness / 3.0) / (1.75 * thickness)).round() as usize
        };
        assert_eq!(halves(60.662_643, 4.0), 8, "un-wavy-3 (8.67 halves)");
        assert_eq!(halves(62.162_643, 4.0), 9, "un-wavy-4 (8.88 halves)");
        assert_eq!(
            halves(140.488_63, 1.636_362),
            49,
            "under-wavy2 (49.06 halves)"
        );
        assert!(
            wave([0.0, 0.0, 4.0, 4.0], &budget).expect("ok").is_none(),
            "0.57 halves draws nothing"
        );
    }

    #[test]
    fn a_thin_wave_keeps_its_true_cubic_offset_outline() {
        let budget = RequestMemoryBudget::default();
        let (y, t) = (27.772_728_f32, 1.636_362_f32);
        let path = wave([0.0, y, 140.488_63, t], &budget)
            .expect("ok")
            .expect("wave");
        let tight = path.compute_tight_bounds().expect("tight");
        let r = t / 3.0;
        assert!((tight.top() - (y - r)).abs() < 0.002, "{tight:?}");
        assert!((tight.bottom() - (y + t + r)).abs() < 0.002, "{tight:?}");
        let has_cubics = path
            .segments()
            .any(|seg| matches!(seg, tiny_skia::PathSegment::CubicTo(..)));
        assert!(has_cubics, "wave outline should use cubic offset curves");
    }
}
