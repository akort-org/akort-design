use taffy::geometry::{Line, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, BoxSizing, Dimension, Display, FlexDirection, FlexWrap,
    GridPlacement as TaffyGridPlacement, GridTemplateComponent, JustifyContent, LengthPercentage,
    LengthPercentageAuto, Position, Style,
};
use taffy::style_helpers::{TaffyAuto, auto, flex, length, line, max_content, span};

use super::figma_flex::{authored_padding_border, clamp_insets_to_size};
use super::transforms::{
    PRESERVED_WIDTH_TOLERANCE, clamp_if_allowed, combine_min_opt, hug_text_width, sanitize_coord,
    sanitize_non_neg,
};
use super::{MainSize, NodePlacement, ParentFlexContext, PreservedTextDims};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    Align, AutoLayout, GridTrack, Justify, LayoutMode, NodeKind, NodeRecord, SizingMode, TextData,
    TextGrowth,
};
use crate::traits::TextShaper;

pub(super) fn is_auto_layout(node: &NodeRecord) -> bool {
    node.auto_layout
        .as_ref()
        .is_some_and(|al| al.mode != LayoutMode::None)
}

pub(super) fn effective_text_sizing_h(node: &NodeRecord) -> SizingMode {
    if node.kind == NodeKind::Text
        && let Some(text) = &node.text
        && text.auto_resize.growth() == TextGrowth::WidthAndHeight
    {
        return if node.layout_sizing_h == SizingMode::Fill {
            SizingMode::Fill
        } else {
            SizingMode::Hug
        };
    }
    node.layout_sizing_h
}

pub(super) fn effective_text_sizing_v(node: &NodeRecord) -> SizingMode {
    if node.kind == NodeKind::Text
        && let Some(text) = &node.text
        && matches!(
            text.auto_resize.growth(),
            TextGrowth::WidthAndHeight | TextGrowth::Height
        )
    {
        return if node.layout_sizing_v == SizingMode::Fill {
            SizingMode::Fill
        } else {
            SizingMode::Hug
        };
    }
    node.layout_sizing_v
}

pub(super) fn build_node_style(
    node: &NodeRecord,
    parent_ctx: Option<ParentFlexContext<'_>>,
    root_placement: Option<&NodePlacement>,
) -> DesignResult<Style> {
    let mut style = Style {
        // Taffy 0.16 defaults Position::Static which does not establish a containing block.
        position: Position::Relative,
        box_sizing: BoxSizing::BorderBox,
        ..Style::DEFAULT
    };

    if let Some(al) = node
        .auto_layout
        .as_ref()
        .filter(|al| al.mode != LayoutMode::None)
    {
        apply_container_auto_layout(&mut style, node, al);
    }

    let ignore_min_max = root_placement.is_some_and(|p| p.ignore_min_max);
    let eff_h = effective_text_sizing_h(node);
    let eff_v = effective_text_sizing_v(node);

    let mut fill_h = false;
    let mut fill_v = false;

    match parent_ctx.map(|parent| (parent.layout.mode, parent.main_size)) {
        Some((LayoutMode::Horizontal, main_size)) => {
            let is_fill_main = eff_h == SizingMode::Fill || node.layout_grow > 0.0;
            if is_fill_main {
                fill_h = true;
                style.flex_grow = if node.layout_grow > 0.0 {
                    node.layout_grow
                } else {
                    1.0
                };
                style.flex_shrink = 1.0;
                style.flex_basis = if main_size == MainSize::Content {
                    Dimension::AUTO
                } else {
                    Dimension::length(0.0)
                };
                style.size.width = Dimension::AUTO;
            } else if eff_h == SizingMode::Hug {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.width = Dimension::AUTO;
            } else {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.width = Dimension::length(sanitize_non_neg(node.width));
            }

            if eff_v == SizingMode::Fill || node.align_self == Some(Align::Stretch) {
                fill_v = true;
                if let Some(align) = node.align_self {
                    style.align_self = Some(map_align_items(align));
                    style.size.height = if align == Align::Stretch {
                        Dimension::AUTO
                    } else {
                        Dimension::percent(1.0)
                    };
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                    style.size.height = Dimension::AUTO;
                }
            } else if eff_v == SizingMode::Hug {
                style.size.height = Dimension::AUTO;
                style.align_self = node.align_self.map(map_align_items);
            } else {
                style.size.height = Dimension::length(sanitize_non_neg(node.height));
                style.align_self = node.align_self.map(map_align_items);
            }
        }
        Some((LayoutMode::Vertical, main_size)) => {
            let is_fill_main = eff_v == SizingMode::Fill || node.layout_grow > 0.0;
            if is_fill_main {
                fill_v = true;
                style.flex_grow = if node.layout_grow > 0.0 {
                    node.layout_grow
                } else {
                    1.0
                };
                style.flex_shrink = 1.0;
                style.flex_basis = if main_size == MainSize::Content {
                    Dimension::AUTO
                } else {
                    Dimension::length(0.0)
                };
                style.size.height = Dimension::AUTO;
            } else if eff_v == SizingMode::Hug {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.height = Dimension::AUTO;
            } else {
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.size.height = Dimension::length(sanitize_non_neg(node.height));
            }

            if eff_h == SizingMode::Fill || node.align_self == Some(Align::Stretch) {
                fill_h = true;
                if let Some(align) = node.align_self {
                    style.align_self = Some(map_align_items(align));
                    style.size.width = if align == Align::Stretch {
                        Dimension::AUTO
                    } else {
                        Dimension::percent(1.0)
                    };
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                    style.size.width = Dimension::AUTO;
                }
            } else if eff_h == SizingMode::Hug {
                style.size.width = Dimension::AUTO;
                style.align_self = node.align_self.map(map_align_items);
            } else {
                style.size.width = Dimension::length(sanitize_non_neg(node.width));
                style.align_self = node.align_self.map(map_align_items);
            }
        }
        Some((LayoutMode::Grid, _)) => {
            match eff_h {
                SizingMode::Fixed => {
                    style.size.width = Dimension::length(sanitize_non_neg(node.width));
                }
                SizingMode::Hug => {
                    style.size.width = Dimension::AUTO;
                    style.justify_self = Some(if fills_grid_column(node) {
                        AlignSelf::STRETCH
                    } else {
                        AlignSelf::START
                    });
                }
                SizingMode::Fill => {
                    fill_h = true;
                    style.size.width = Dimension::AUTO;
                    style.justify_self = Some(AlignSelf::STRETCH);
                }
            }
            match eff_v {
                SizingMode::Fixed => {
                    style.size.height = Dimension::length(sanitize_non_neg(node.height));
                    style.align_self = node.align_self.map(map_align_items);
                }
                SizingMode::Hug => {
                    style.size.height = Dimension::AUTO;
                    style.align_self =
                        Some(node.align_self.map_or(AlignSelf::START, map_align_items));
                }
                SizingMode::Fill => {
                    fill_v = true;
                    if let Some(align) = node.align_self {
                        style.align_self = Some(map_align_items(align));
                        style.size.height = Dimension::percent(1.0);
                    } else {
                        style.size.height = Dimension::AUTO;
                        style.align_self = Some(AlignSelf::STRETCH);
                    }
                }
            }
            if let Some(gp) = node.grid_placement {
                style.grid_row = map_grid_placement("row", gp.row, gp.row_span)?;
                style.grid_column = map_grid_placement("column", gp.col, gp.col_span)?;
                if !fills_grid_column(node)
                    && let Some(align) = gp.grid_child_horizontal_align
                {
                    style.justify_self = Some(map_align_items(align));
                }
                if !fill_v && let Some(align) = gp.grid_child_vertical_align {
                    style.align_self = Some(map_align_items(align));
                }
            }
        }
        Some((LayoutMode::None, _)) | None => {
            let forced_w = root_placement.and_then(|p| p.forced_w);
            let forced_h = root_placement.and_then(|p| p.forced_h);
            style.size.width = if let Some(w) = forced_w {
                Dimension::length(sanitize_non_neg(w))
            } else if eff_h == SizingMode::Hug {
                Dimension::AUTO
            } else {
                Dimension::length(sanitize_non_neg(node.width))
            };
            style.size.height = if let Some(h) = forced_h {
                Dimension::length(sanitize_non_neg(h))
            } else if eff_v == SizingMode::Hug {
                Dimension::AUTO
            } else {
                Dimension::length(sanitize_non_neg(node.height))
            };
        }
    }

    let follows_ratio = follow_ratio(&mut style, node, parent_ctx, [fill_h, fill_v]);

    if !ignore_min_max {
        let empty_grow_frame =
            node.kind == NodeKind::Frame && node.children.is_empty() && node.layout_grow > 0.0;
        style.min_size = Size {
            width: match node.min_width.filter(|v| v.is_finite()) {
                Some(v) => LengthPercentageAuto::length(v.max(0.0)),
                None if fill_h => {
                    LengthPercentageAuto::length(if empty_grow_frame && node.width >= 1.0 {
                        1.0
                    } else {
                        0.0
                    })
                }
                None => LengthPercentageAuto::AUTO,
            },
            height: match node.min_height.filter(|v| v.is_finite()) {
                Some(v) => LengthPercentageAuto::length(v.max(0.0)),
                None if fill_v => {
                    LengthPercentageAuto::length(if empty_grow_frame && node.height >= 1.0 {
                        1.0
                    } else {
                        0.0
                    })
                }
                None => LengthPercentageAuto::AUTO,
            },
        };
        style.max_size = Size {
            width: node
                .max_width
                .filter(|v| v.is_finite())
                .map_or(LengthPercentageAuto::AUTO, |v| {
                    LengthPercentageAuto::length(v.max(0.0))
                }),
            height: node
                .max_height
                .filter(|v| v.is_finite())
                .map_or(LengthPercentageAuto::AUTO, |v| {
                    LengthPercentageAuto::length(v.max(0.0))
                }),
        };
    }

    clamp_insets_to_size(&mut style);
    // Figma never widens a hugging parent for a filling child: the child takes only what is left.
    if let Some(parent) = parent_ctx
        && parent.main_size.is_known()
        && !follows_ratio
    {
        match parent.layout.mode {
            LayoutMode::Horizontal if fill_h && eff_h != SizingMode::Hug => {
                style.size.width = Dimension::length(0.0);
            }
            LayoutMode::Vertical if fill_v && eff_v != SizingMode::Hug => {
                style.size.height = Dimension::length(0.0);
            }
            _ => {}
        }
    }
    Ok(style)
}

/// Lets one side of a layer with a ratio follow the side that fills the parent; if both fill, the main axis leads.
///
/// `false` if the ratio changes nothing here: Figma resizes nothing by it while no side fills.
fn follow_ratio(
    style: &mut Style,
    node: &NodeRecord,
    parent: Option<ParentFlexContext<'_>>,
    [fill_h, fill_v]: [bool; 2],
) -> bool {
    let (Some(ratio), Some(parent)) = (node.proportions.ratio, parent) else {
        return false;
    };
    if !(fill_h || fill_v) || node.kind == NodeKind::Text {
        return false;
    }
    let mode = parent.layout.mode;
    let width_leads = if mode == LayoutMode::Vertical {
        !fill_v
    } else {
        fill_h
    };
    style.aspect_ratio = Some(ratio.width / ratio.height);
    // What follows must not be stretched to the parent as well.
    let follows = |own: &mut Option<AlignSelf>, fills: bool| {
        let stretches = own.is_none() && parent.layout.align_items == Align::Stretch;
        if fills || stretches {
            *own = Some(AlignSelf::START);
        }
    };
    if width_leads {
        style.size.height = Dimension::AUTO;
        if mode != LayoutMode::Vertical {
            follows(&mut style.align_self, fill_v);
        }
    } else {
        style.size.width = Dimension::AUTO;
        match mode {
            LayoutMode::Vertical => follows(&mut style.align_self, fill_h),
            LayoutMode::Grid => follows(&mut style.justify_self, fill_h),
            _ => {}
        }
    }
    true
}

// Figma marks a grid child that fills its column with `stackChildPrimaryGrow`.
pub(super) fn fills_grid_column(node: &NodeRecord) -> bool {
    node.layout_sizing_h == SizingMode::Fill || node.layout_grow > 0.0
}

fn apply_container_auto_layout(style: &mut Style, node: &NodeRecord, al: &AutoLayout) {
    let main_gap = sanitize_coord(al.gap);
    let cross_gap = match al.counter_axis_spacing {
        Some(v) if v.is_finite() => v,
        _ => main_gap,
    };

    let (padding, border) = authored_padding_border(node, al);
    style.padding = padding.map(LengthPercentage::length);
    style.border = border.map(LengthPercentage::length);

    let flex_align_content = match al.align_content {
        Some(ac) => map_align_content(ac),
        None if al.wrap && al.align_items == Align::SpaceBetween => AlignContent::SPACE_BETWEEN,
        None if al.wrap => AlignContent::START,
        None => AlignContent::NORMAL,
    };

    // Figma/Yoga SPACE_BETWEEN ignores stored itemSpacing along the main axis.
    let flex_main_gap = if al.justify == Justify::SpaceBetween {
        0.0
    } else {
        main_gap
    };

    match al.mode {
        LayoutMode::Horizontal => {
            style.display = Display::Flex;
            style.flex_direction = FlexDirection::Row;
            style.flex_wrap = if al.wrap {
                FlexWrap::Wrap
            } else {
                FlexWrap::NoWrap
            };
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = flex_align_content;
            style.gap = Size {
                width: length(flex_main_gap),
                height: length(cross_gap),
            };
        }
        LayoutMode::Vertical => {
            style.display = Display::Flex;
            style.flex_direction = FlexDirection::Column;
            style.flex_wrap = if al.wrap {
                FlexWrap::Wrap
            } else {
                FlexWrap::NoWrap
            };
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = flex_align_content;
            style.gap = Size {
                width: length(cross_gap),
                height: length(flex_main_gap),
            };
        }
        LayoutMode::Grid => {
            style.display = Display::Grid;
            style.justify_content = map_justify_content(al.justify);
            style.align_items = map_align_items(al.align_items);
            style.align_content = al
                .align_content
                .map_or(AlignContent::START, map_align_content);
            style.gap = Size {
                width: length(main_gap.max(0.0)),
                height: length(cross_gap.max(0.0)),
            };
            style.grid_template_columns = al
                .grid_columns
                .iter()
                .copied()
                .map(map_grid_track)
                .collect();
            style.grid_template_rows = al.grid_rows.iter().copied().map(map_grid_track).collect();
        }
        LayoutMode::None => {}
    }
}

fn map_align_items(align: Align) -> AlignItems {
    match align {
        Align::Start | Align::SpaceBetween => AlignItems::START,
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::END,
        Align::Stretch => AlignItems::STRETCH,
        Align::Baseline => AlignItems::BASELINE,
    }
}

fn map_align_content(align: Align) -> AlignContent {
    match align {
        Align::Start | Align::Baseline => AlignContent::START,
        Align::Center => AlignContent::CENTER,
        Align::End => AlignContent::END,
        Align::Stretch => AlignContent::STRETCH,
        Align::SpaceBetween => AlignContent::SPACE_BETWEEN,
    }
}

fn map_justify_content(justify: Justify) -> JustifyContent {
    match justify {
        Justify::Start => JustifyContent::START,
        Justify::Center => JustifyContent::CENTER,
        Justify::End => JustifyContent::END,
        Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
    }
}

fn map_grid_track(track: GridTrack) -> GridTemplateComponent<String> {
    match track {
        GridTrack::Fixed(px) => length(sanitize_non_neg(px)),
        GridTrack::Fr(v) => flex(sanitize_non_neg(v)),
        GridTrack::Auto => auto(),
        GridTrack::Hug => max_content(),
    }
}

fn map_grid_placement(
    axis: &str,
    start_line: Option<u32>,
    span_count: u32,
) -> DesignResult<Line<TaffyGridPlacement<String>>> {
    let max_line = i16::MAX as u32;
    if span_count == 0 || span_count > max_line {
        return Err(DesignError::Layout(format!(
            "grid {axis} span {span_count} out of valid range 1..={max_line}"
        )));
    }
    let span_i16 = i16::try_from(span_count).map_err(|_| {
        DesignError::Layout(format!(
            "grid {axis} span {span_count} out of valid range 1..={max_line}"
        ))
    })?;
    let span_u16 = span_count as u16;
    match start_line {
        Some(idx) => {
            if idx == 0 || idx > max_line {
                return Err(DesignError::Layout(format!(
                    "grid {axis} start line {idx} out of valid range 1..={max_line}"
                )));
            }
            let line_i16 = i16::try_from(idx).map_err(|_| {
                DesignError::Layout(format!(
                    "grid {axis} start line {idx} out of valid range 1..={max_line}"
                ))
            })?;
            if line_i16.checked_add(span_i16).is_none() {
                return Err(DesignError::Layout(format!(
                    "grid {axis} placement start {idx} + span {span_count} exceeds {max_line}"
                )));
            }
            Ok(Line {
                start: line(line_i16),
                end: if span_u16 > 1 {
                    span(span_u16)
                } else {
                    TaffyGridPlacement::Auto
                },
            })
        }
        None => Ok(if span_u16 > 1 {
            Line {
                start: span(span_u16),
                end: TaffyGridPlacement::Auto,
            }
        } else {
            Line {
                start: TaffyGridPlacement::Auto,
                end: TaffyGridPlacement::Auto,
            }
        }),
    }
}

pub(super) fn measure_standalone_text(
    node: &NodeRecord,
    text: &TextData,
    base_w: f32,
    base_h: f32,
    placement: NodePlacement,
    preserved_dims: Option<PreservedTextDims>,
    shaper: &dyn TextShaper,
) -> DesignResult<(f32, f32)> {
    let max_w_clamp = if placement.ignore_min_max {
        None
    } else {
        node.max_width.filter(|v| v.is_finite()).map(|v| v.max(0.0))
    };
    let max_h_clamp = if placement.ignore_min_max {
        None
    } else {
        node.max_height
            .filter(|v| v.is_finite())
            .map(|v| v.max(0.0))
    };

    match text.auto_resize.growth() {
        TextGrowth::WidthAndHeight => {
            if let Some(preserved) = preserved_dims
                && max_w_clamp.is_none_or(|mx| mx + PRESERVED_WIDTH_TOLERANCE >= preserved.width)
                && max_h_clamp.is_none_or(|mh| mh + PRESERVED_WIDTH_TOLERANCE >= preserved.height)
            {
                return Ok((
                    placement.forced_w.unwrap_or(preserved.width),
                    placement.forced_h.unwrap_or(preserved.height),
                ));
            }
            let mw = combine_min_opt(placement.forced_w.map(sanitize_non_neg), max_w_clamp);
            let mh = combine_min_opt(placement.forced_h.map(sanitize_non_neg), max_h_clamp);
            let metrics = shaper.measure_text(text, mw, mh)?;
            Ok((
                placement
                    .forced_w
                    .unwrap_or_else(|| hug_text_width(metrics.width, max_w_clamp)),
                placement
                    .forced_h
                    .unwrap_or_else(|| sanitize_non_neg(metrics.height)),
            ))
        }
        TextGrowth::Height => {
            let w = clamp_if_allowed(
                base_w,
                node.min_width,
                node.max_width,
                placement.ignore_min_max,
            );
            if let Some(preserved) = preserved_dims
                && (w - preserved.width).abs() <= PRESERVED_WIDTH_TOLERANCE
            {
                return Ok((w, placement.forced_h.unwrap_or(preserved.height)));
            }
            let mh = combine_min_opt(placement.forced_h.map(sanitize_non_neg), max_h_clamp);
            let metrics = shaper.measure_text(text, Some(w), mh)?;
            Ok((
                w,
                placement
                    .forced_h
                    .unwrap_or_else(|| sanitize_non_neg(metrics.height)),
            ))
        }
        TextGrowth::None => {
            let hug_h = placement.forced_w.is_none() && node.layout_sizing_h == SizingMode::Hug;
            let hug_v = placement.forced_h.is_none() && node.layout_sizing_v == SizingMode::Hug;
            if hug_h || hug_v {
                if let Some(preserved) = preserved_dims {
                    let width_matches = if hug_h {
                        max_w_clamp
                            .is_none_or(|mx| mx + PRESERVED_WIDTH_TOLERANCE >= preserved.width)
                    } else {
                        (base_w - preserved.width).abs() <= PRESERVED_WIDTH_TOLERANCE
                    };
                    if !hug_v || width_matches {
                        return Ok((
                            if hug_h { preserved.width } else { base_w },
                            if hug_v { preserved.height } else { base_h },
                        ));
                    }
                }
                let mw = if hug_h { max_w_clamp } else { Some(base_w) };
                let mh = if hug_v { max_h_clamp } else { Some(base_h) };
                let metrics = shaper.measure_text(text, mw, mh)?;
                Ok((
                    if hug_h {
                        sanitize_non_neg(metrics.width)
                    } else {
                        base_w
                    },
                    if hug_v {
                        sanitize_non_neg(metrics.height)
                    } else {
                        base_h
                    },
                ))
            } else {
                Ok((base_w, base_h))
            }
        }
    }
}
