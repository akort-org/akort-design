use tiny_skia::Rect;

use crate::ir::TextDecoration;

/// Rounds an unrotated glyph baseline to a whole node-space pixel, as Figma does.
pub(crate) fn snap_baseline(y: f32) -> f32 {
    (y + 0.5).floor()
}

/// Reaches the first neighbour to the right on the same line, else the glyph's own right ink edge.
pub(super) fn decoration_span(
    [x, y]: [f32; 2],
    neighbours: impl IntoIterator<Item = [f32; 2]>,
    ink_right: f32,
) -> f32 {
    neighbours
        .into_iter()
        .find(|[nx, ny]| (ny - y).abs() <= 1e-2 && *nx > x)
        .map_or(ink_right.max(0.0), |[nx, _]| nx - x)
}

/// Unclamped line top (y-down, relative to the baseline) and thickness in pixels.
pub(crate) fn decoration_metrics(decoration: TextDecoration, font_size: f32) -> Option<(f32, f32)> {
    let top = match decoration {
        TextDecoration::Underline => font_size * 0.198_87,
        TextDecoration::Strikethrough => font_size * -0.327_42,
        TextDecoration::None => return None,
    };
    Some((top, font_size * 0.068_18))
}

pub(super) fn decoration_rect(
    decoration: TextDecoration,
    font_size: f32,
    [x, baseline]: [f32; 2],
    span: f32,
) -> Option<Rect> {
    let (top, thickness) = decoration_metrics(decoration, font_size)?;
    if span <= 0.0 {
        return None;
    }
    Rect::from_xywh(x, baseline + top, span, thickness.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoration_metrics_match_figma_and_stay_unclamped() {
        let (top, thickness) =
            decoration_metrics(TextDecoration::Underline, 16.0).expect("underline");
        assert!((snap_baseline(17.0) + top - 20.18).abs() < 0.005);
        assert!((thickness - 1.09).abs() < 0.005);

        let (top, thickness) =
            decoration_metrics(TextDecoration::Strikethrough, 10.0).expect("strikethrough");
        assert!((top + 3.2742).abs() < 0.005);
        assert!((thickness - 0.6818).abs() < 0.005);
        let rect = decoration_rect(TextDecoration::Strikethrough, 10.0, [0.0, 17.0], 5.0)
            .expect("raster rect");
        assert!((rect.height() - 1.0).abs() < 1e-5, "raster keeps its clamp");

        assert_eq!(decoration_metrics(TextDecoration::None, 16.0), None);
    }
}
