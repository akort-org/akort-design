use tiny_skia::{PathBuilder, Rect};

use crate::error::DesignResult;
use crate::ir::{ColorRgba, DecorationRect, TextDecoration};

use super::super::PathData;
use super::super::record_ctx::RecordContext;
use super::{NodeTextPaint, TextDraw, push_node_space_path};

/// Stored rectangles of one line this close to each other are one; float rounding leaves such gaps.
const JOIN_GAP: f32 = 1e-2;

/// Where a glyph with a character style of its own sits, and its color if that differs from the node paint.
#[derive(Debug, Clone, Copy)]
pub(super) struct StyledGlyph {
    pub(super) position: [f32; 2],
    pub(super) color: Option<ColorRgba>,
}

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

/// Fills the rectangles a file stores, neither snapped nor clamped; overlaps of one color are painted once.
pub(super) fn record_stored_decorations(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    stored: &[DecorationRect],
    styled: &[StyledGlyph],
    paint: &NodeTextPaint,
) -> DesignResult<()> {
    let node_id = draw.node.id.as_str();
    let mut by_color: Vec<(Option<ColorRgba>, Vec<[f32; 4]>)> = Vec::new();
    for item in stored {
        let [x, y, w, h] = item.rect;
        if Rect::from_xywh(x, y, w, h).is_none() {
            let message = format!(
                "a stored text decoration has no usable box: {:?}",
                item.rect
            );
            ctx.emit_diag("InvalidStoredDecoration", node_id, message)?;
            continue;
        }
        let color = match (item.style_id, color_at(styled, item.rect)) {
            (0, _) => None,
            (_, Some(color)) => color,
            (style_id, None) => {
                let message = format!(
                    "no glyph has text style {style_id} of a stored decoration; painted like the node"
                );
                ctx.emit_diag("StoredDecorationColorFallback", node_id, message)?;
                None
            }
        };
        match by_color.iter_mut().find(|(known, _)| *known == color) {
            Some((_, rects)) => rects.push(item.rect),
            None => by_color.push((color, vec![item.rect])),
        }
    }
    for (color, rects) in by_color {
        let mut path = PathBuilder::new();
        for [x, y, w, h] in union_rects(rects) {
            if let Some(rect) = Rect::from_xywh(x, y, w, h) {
                path.push_rect(rect);
            }
        }
        if let Some(path) = path.finish() {
            let path = ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&path))?;
            push_node_space_path(ctx, draw, path, color, paint)?;
        }
    }
    Ok(())
}

/// The color of the styled glyph on the line of a rectangle that is nearest to it.
fn color_at(styled: &[StyledGlyph], [x, y, w, _]: [f32; 4]) -> Option<Option<ColorRgba>> {
    let distance = |glyph: &StyledGlyph| {
        let [glyph_x, glyph_y] = glyph.position;
        let beside = (x - glyph_x).max(glyph_x - (x + w)).max(0.0);
        [(glyph_y - y).abs(), beside, glyph_x]
    };
    let nearest = styled.iter().min_by(|a, b| {
        let ([line_a, beside_a, x_a], [line_b, beside_b, x_b]) = (distance(a), distance(b));
        line_a
            .total_cmp(&line_b)
            .then(beside_a.total_cmp(&beside_b))
            .then(x_a.total_cmp(&x_b))
    });
    nearest.map(|glyph| glyph.color)
}

/// Joins rectangles of equal top and height that overlap or touch.
fn union_rects(mut rects: Vec<[f32; 4]>) -> Vec<[f32; 4]> {
    rects.sort_by(|a, b| {
        a[1].total_cmp(&b[1])
            .then(a[3].total_cmp(&b[3]))
            .then(a[0].total_cmp(&b[0]))
    });
    let mut out: Vec<[f32; 4]> = Vec::with_capacity(rects.len());
    for [x, y, w, h] in rects {
        match out.last_mut() {
            Some([last_x, last_y, last_w, last_h])
                if *last_y == y && *last_h == h && x <= *last_x + *last_w + JOIN_GAP =>
            {
                *last_w = f32::max(*last_w, x + w - *last_x);
            }
            _ => out.push([x, y, w, h]),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_joins_only_overlapping_or_touching_rects_of_one_line() {
        let rects = vec![
            [30.0, 5.344, 10.0, 0.7],
            [0.5, 5.344, 10.0, 0.7],
            [8.0, 5.344, 12.0, 0.7],
            [20.005, 5.344, 2.0, 0.7],
            [9.0, 5.344, 1.0, 0.7],
            [0.5, 25.344, 4.0, 0.7],
            [0.5, 5.344, 10.0, 1.4],
        ];
        let united = union_rects(rects);
        assert_eq!(united.len(), 4, "{united:?}");
        assert!((united[0][2] - 21.505).abs() < 1e-4, "{united:?}");
        assert_eq!(united[1], [30.0, 5.344, 10.0, 0.7]);
        assert_eq!(united[2], [0.5, 5.344, 10.0, 1.4]);
        assert_eq!(united[3], [0.5, 25.344, 4.0, 0.7]);
    }

    #[test]
    fn a_rect_takes_the_color_of_the_nearest_glyph_on_its_own_line() {
        let glyph = |x, y, r| StyledGlyph {
            position: [x, y],
            color: Some(ColorRgba::new(r, 0.0, 0.0, 1.0)),
        };
        let styled = [
            glyph(0.0, 20.0, 0.1),
            glyph(12.0, 20.0, 0.2),
            glyph(12.0, 40.0, 0.3),
            glyph(20.0, 40.0, 0.4),
        ];
        let red = |rect| color_at(&styled, rect).flatten().map(|color| color.r);
        assert_eq!(red([0.0, 22.0, 12.0, 1.0]), Some(0.1));
        assert_eq!(red([12.0, 22.0, 30.0, 1.0]), Some(0.2));
        assert_eq!(red([22.0, 42.0, 3.0, 1.0]), Some(0.4));
        assert_eq!(color_at(&[], [0.0, 0.0, 1.0, 1.0]), None);
    }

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
