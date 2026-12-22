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

pub(super) fn decoration_rect(
    decoration: TextDecoration,
    font_size: f32,
    [x, baseline]: [f32; 2],
    span: f32,
) -> Option<Rect> {
    let y = match decoration {
        TextDecoration::Underline => baseline + font_size * 0.198_87,
        TextDecoration::Strikethrough => baseline - font_size * 0.327_42,
        TextDecoration::None => return None,
    };
    if span <= 0.0 {
        return None;
    }
    Rect::from_xywh(x, y, span, (font_size * 0.068_18).max(1.0))
}
