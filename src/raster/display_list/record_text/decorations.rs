use tiny_skia::{PathBuilder, Rect};

use crate::error::DesignResult;
use crate::ir::{
    ColorRgba, DecorationLook, DecorationRect, DecorationStyle, NodeRecord, TextDecoration,
    TextStyle,
};

use super::super::PathData;
use super::super::record_ctx::RecordContext;
use super::line_styles::{is_too_long, line_path};
use super::{NodeTextPaint, TextDraw, push_node_space_path};

/// Stored rectangles of one line this close to each other are one; float rounding leaves such gaps.
const JOIN_GAP: f32 = 1e-2;

/// The style of a line, and its color if that differs from the node paint.
pub(super) type LineLook = (DecorationStyle, Option<ColorRgba>);

/// Where a glyph with a character style of its own sits, and how its line looks.
#[derive(Debug, Clone, Copy)]
pub(super) struct StyledGlyph {
    pub(super) position: [f32; 2],
    pub(super) decoration: TextDecoration,
    pub(super) line: LineLook,
}

/// Rounds an unrotated glyph baseline to a whole node-space pixel, as Figma does.
pub(crate) fn snap_baseline(y: f32) -> f32 {
    (y + 0.5).floor()
}

/// Reaches the first neighbour to the right on the same line, else as far as the last glyph, `last`: its advance, as in Figma, or its ink where that is all the file keeps.
pub(super) fn decoration_span(
    [x, y]: [f32; 2],
    neighbours: impl IntoIterator<Item = [f32; 2]>,
    last: f32,
) -> f32 {
    neighbours
        .into_iter()
        .find(|[nx, ny]| (ny - y).abs() <= 1e-2 && *nx > x)
        .map_or(last.max(0.0), |[nx, _]| nx - x)
}

/// Unclamped line top (y-down, relative to the baseline) and thickness in pixels.
///
/// Measured where the style leaves both to Figma. An offset of its own counts like in CSS, from the baseline to the
/// top of the line.
pub(crate) fn decoration_metrics(style: &TextStyle, font_size: f32) -> Option<(f32, f32)> {
    let DecorationLook {
        thickness, offset, ..
    } = style.decoration_look;
    let top = match style.decoration {
        TextDecoration::Underline if offset.is_some() => offset?.in_pixels(font_size),
        TextDecoration::Underline => font_size * 0.198_87,
        TextDecoration::Strikethrough => font_size * -0.327_42,
        TextDecoration::None => return None,
    };
    let thickness = thickness.map(|length| length.in_pixels(font_size).max(0.0));
    Some((top, thickness.unwrap_or(font_size * 0.068_18)))
}

pub(super) fn decoration_rect(
    style: &TextStyle,
    font_size: f32,
    [x, baseline]: [f32; 2],
    span: f32,
) -> Option<[f32; 4]> {
    let (top, thickness) = decoration_metrics(style, font_size)?;
    (span > 0.0 && thickness > 0.0).then_some([x, baseline + top, span, thickness])
}

/// Reports a line that is drawn whole although its style asks for gaps around descenders.
pub(super) fn report_undrawn_line(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    style: &TextStyle,
) -> DesignResult<()> {
    let look = style.decoration_look;
    let skips = look.skip_ink == Some(true) && style.decoration == TextDecoration::Underline;
    if !skips {
        return Ok(());
    }
    let message = "the line under this text is drawn whole; it should have gaps around descenders";
    ctx.emit_diag(
        "TextDecorationApproximated",
        node.id.as_str(),
        message.to_owned(),
    )
}

/// Collects the rectangles a file stores into behind-glyph (underline) and above-glyph (strikethrough) layers.
pub(super) fn collect_stored_decorations(
    ctx: &mut RecordContext<'_>,
    draw: &TextDraw<'_>,
    stored: &[DecorationRect],
    styled: &[StyledGlyph],
) -> DesignResult<DecorationLayers> {
    let node_id = draw.node.id.as_str();
    let text = draw.node.text.as_ref();
    let own_dec = text.map_or(TextDecoration::Underline, |t| t.default_style.decoration);
    let own = text.map(|text| text.default_style.decoration_look);
    let own = own.map_or_else(Default::default, |look| (look.style, look.color));
    let mut layers = DecorationLayers::default();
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
        let (decoration, line) = match (item.style_id, line_at(styled, item.rect)) {
            (0, _) => (own_dec, own),
            (_, Some((decoration, line))) => (decoration, line),
            (style_id, None) => {
                let message = format!(
                    "no glyph has text style {style_id} of a stored decoration; painted like the node"
                );
                ctx.emit_diag("StoredDecorationColorFallback", node_id, message)?;
                (own_dec, (own.0, None))
            }
        };
        layers.push(decoration, line, item.rect);
    }
    Ok(layers)
}

/// Underlines draw behind glyphs; strikethroughs draw on top of them.
#[derive(Debug, Default)]
pub(super) struct DecorationLayers {
    pub(super) behind: DecorationLines,
    pub(super) above: DecorationLines,
}

impl DecorationLayers {
    pub(super) fn is_empty(&self) -> bool {
        self.behind.is_empty() && self.above.is_empty()
    }

    pub(super) fn push(&mut self, decoration: TextDecoration, look: LineLook, rect: [f32; 4]) {
        if decoration == TextDecoration::Strikethrough {
            self.above.push(look, rect);
        } else {
            self.behind.push(look, rect);
        }
    }

    /// Records underlines, then `glyphs`, then strikethroughs, flushing each combined batch in order.
    pub(super) fn record_around(
        self,
        ctx: &mut RecordContext<'_>,
        draw: &TextDraw<'_>,
        paint: &NodeTextPaint,
        glyphs: impl FnOnce(&mut RecordContext<'_>) -> DesignResult<()>,
    ) -> DesignResult<()> {
        self.behind.record(ctx, draw, paint)?;
        paint.flush(ctx, draw)?;
        glyphs(ctx)?;
        paint.flush(ctx, draw)?;
        self.above.record(ctx, draw, paint)?;
        paint.flush(ctx, draw)
    }
}

/// The pieces of the lines of a text by look. Drawn one by one, they would show a seam between any two letters.
#[derive(Debug, Default)]
pub(super) struct DecorationLines(Vec<(LineLook, Vec<[f32; 4]>)>);

impl DecorationLines {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn push(&mut self, look: LineLook, rect: [f32; 4]) {
        match self.0.iter_mut().find(|(known, _)| *known == look) {
            Some((_, rects)) => rects.push(rect),
            None => self.0.push((look, vec![rect])),
        }
    }

    pub(super) fn record(
        self,
        ctx: &mut RecordContext<'_>,
        draw: &TextDraw<'_>,
        paint: &NodeTextPaint,
    ) -> DesignResult<()> {
        for ((style, color), rects) in self.0 {
            let mut path = PathBuilder::new();
            for rect in union_rects(rects) {
                if is_too_long(style, rect) {
                    let message = "a dotted or wavy line is too thin for its length; drawn solid";
                    let node_id = draw.node.id.as_str();
                    ctx.emit_diag("TextDecorationApproximated", node_id, message.to_owned())?;
                }
                if let Some(line) = line_path(style, rect, &ctx.budget)? {
                    path.push_path(&line);
                }
            }
            if let Some(path) = path.finish() {
                let path = ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(&path))?;
                push_node_space_path(ctx, draw, path, color, paint)?;
            }
        }
        Ok(())
    }
}

/// The look of the styled glyph on the line of a rectangle that is nearest to it.
fn line_at(styled: &[StyledGlyph], [x, y, w, _]: [f32; 4]) -> Option<(TextDecoration, LineLook)> {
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
    nearest.map(|glyph| (glyph.decoration, glyph.line))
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
    use crate::ir::DecorationLength;

    fn lined(decoration: TextDecoration) -> TextStyle {
        TextStyle {
            decoration,
            ..TextStyle::default()
        }
    }

    #[test]
    fn a_line_takes_its_own_thickness_and_offset() {
        let mut style = lined(TextDecoration::Underline);
        style.decoration_look.thickness = Some(DecorationLength::Pixels(4.0));
        style.decoration_look.offset = Some(DecorationLength::Percent(25.0));
        assert_eq!(decoration_metrics(&style, 16.0), Some((4.0, 4.0)));
        style.decoration = TextDecoration::Strikethrough;
        let (top, thickness) = decoration_metrics(&style, 16.0).expect("line");
        assert_eq!((top < 0.0, thickness), (true, 4.0));
    }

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
            decoration: TextDecoration::Underline,
            line: (
                DecorationStyle::Solid,
                Some(ColorRgba::new(r, 0.0, 0.0, 1.0)),
            ),
        };
        let styled = [
            glyph(0.0, 20.0, 0.1),
            glyph(12.0, 20.0, 0.2),
            glyph(12.0, 40.0, 0.3),
            glyph(20.0, 40.0, 0.4),
        ];
        let red = |rect| line_at(&styled, rect).and_then(|(_, (_, color))| Some(color?.r));
        assert_eq!(red([0.0, 22.0, 12.0, 1.0]), Some(0.1));
        assert_eq!(red([12.0, 22.0, 30.0, 1.0]), Some(0.2));
        assert_eq!(red([22.0, 42.0, 3.0, 1.0]), Some(0.4));
        assert_eq!(line_at(&[], [0.0, 0.0, 1.0, 1.0]), None);
    }

    #[test]
    fn decoration_metrics_match_figma_and_stay_unclamped() {
        let (top, thickness) =
            decoration_metrics(&lined(TextDecoration::Underline), 16.0).expect("underline");
        assert!((snap_baseline(17.0) + top - 20.18).abs() < 0.005);
        assert!((thickness - 1.09).abs() < 0.005);

        let (top, thickness) =
            decoration_metrics(&lined(TextDecoration::Strikethrough), 10.0).expect("strikethrough");
        assert!((top + 3.2742).abs() < 0.005);
        assert!((thickness - 0.6818).abs() < 0.005);
        let rect = decoration_rect(
            &lined(TextDecoration::Strikethrough),
            10.0,
            [0.0, 17.0],
            5.0,
        )
        .expect("rect");
        assert!(
            (rect[3] - 0.6818).abs() < 0.005,
            "as thin as Figma draws it"
        );

        assert_eq!(decoration_metrics(&lined(TextDecoration::None), 16.0), None);
    }

    #[test]
    fn an_image_filled_text_draws_underlines_then_letters_then_strikethroughs() {
        use super::super::tests::{
            GUID, glyph, record_node, stored_doc, stored_view, text_node, underlined,
        };
        use crate::ir::{BlendMode, ImageScaleMode, Paint, PaintKind, ResolvedView, TextRun};
        use crate::raster::display_list::{DisplayList, PaintCmd, ResolvedPaint};

        let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
        let mut text = underlined("abc", 14.0);
        text.default_style.color = None;
        text.runs.push(TextRun {
            start: 0,
            end: 1,
            style: TextStyle {
                color: Some(red),
                ..text.default_style.clone()
            },
        });
        text.runs.push(TextRun {
            start: 2,
            end: 3,
            style: TextStyle {
                decoration: TextDecoration::Strikethrough,
                ..text.default_style.clone()
            },
        });

        let mut node = text_node(&text);
        node.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Image {
                asset_hash: "photo".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
                rotation: 0.0,
            },
        });

        let glyphs = vec![
            glyph(1.0, 15.4, 14.0, 0),
            glyph(9.0, 15.4, 14.0, 1),
            glyph(17.0, 15.4, 14.0, 2),
        ];
        let stored_rects = [
            DecorationRect {
                style_id: 0,
                rect: [1.0, 18.0, 15.0, 1.0],
            },
            DecorationRect {
                style_id: 2,
                rect: [17.0, 10.0, 7.0, 1.0],
            },
        ];
        let doc = stored_doc(&text, glyphs, &[(&[GUID], &stored_rects)]);

        let inspect = |list: &DisplayList| -> Vec<(&'static str, [f32; 4])> {
            list.commands
                .iter()
                .filter_map(|cmd| match cmd {
                    PaintCmd::FillPath { path, paint, .. } => {
                        let kind = match paint {
                            ResolvedPaint::Solid(_) => "solid",
                            ResolvedPaint::Image { .. } => "image",
                            _ => "other",
                        };
                        Some((kind, list.path(*path).unwrap().bounds))
                    }
                    _ => None,
                })
                .collect()
        };

        let stored = inspect(&record_node(&doc, &stored_view("t1"), &node, "t1"));
        assert_eq!(
            stored.len(),
            4,
            "underline, red glyph, image glyphs, strike: {stored:?}"
        );
        assert_eq!(
            stored[0].0, "image",
            "default underline comes first: {stored:?}"
        );
        assert!(
            (stored[0].1[1] - 18.0).abs() < 1e-3,
            "underline y: {stored:?}"
        );
        assert_eq!(
            stored[1].0, "solid",
            "red letter after underline: {stored:?}"
        );
        assert_eq!(
            stored[2].0, "image",
            "image letters after underline: {stored:?}"
        );
        assert!(
            (stored[2].1[3] - 15.0).abs() < 1e-3,
            "letters bottom: {stored:?}"
        );
        assert_eq!(stored[3].0, "image", "strikethrough last: {stored:?}");
        assert!((stored[3].1[1] - 10.0).abs() < 1e-3, "strike y: {stored:?}");

        let shaped = inspect(&record_node(&doc, &ResolvedView::default(), &node, "t1"));
        assert_eq!(
            shaped.len(),
            5,
            "red underline, image underline, red letter, image letters, image strike: {shaped:?}"
        );
        let first_letter = shaped
            .iter()
            .position(|(kind, b)| *kind == "solid" && b[3] - b[1] > 3.0)
            .expect("red letter");
        let last_underline = shaped
            .iter()
            .rposition(|(_, b)| b[3] - b[1] < 2.0 && b[1] > 14.0)
            .expect("underline");
        let first_strike = shaped
            .iter()
            .position(|(_, b)| b[3] - b[1] < 2.0 && b[1] < 14.0)
            .expect("strike");
        let last_letter = shaped
            .iter()
            .rposition(|(_, b)| b[3] - b[1] > 3.0)
            .expect("last letter");
        assert!(
            last_underline < first_letter,
            "all underlines before all letters: {shaped:?}"
        );
        assert!(
            last_letter < first_strike,
            "all letters before strikethroughs: {shaped:?}"
        );
    }
}
