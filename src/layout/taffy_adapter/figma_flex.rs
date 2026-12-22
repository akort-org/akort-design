//! Figma flex layout rules.

use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, Dimension, Display, FlexDirection, FlexWrap, JustifyContent,
    LengthPercentage, LengthPercentageAuto, Style,
};
use taffy::{Layout, NodeId as TaffyNodeId, TaffyError, TaffyTree};

use super::transforms::{combine_min_opt, sanitize_coord, sanitize_non_neg};
use super::{LeafContext, TaffyNodeMeta};
use crate::error::{DesignError, DesignResult};
use crate::ir::{AutoLayout, LayoutMode, NodeKind, NodeRecord};
use crate::layout::bounds::layout_border_weights;

#[derive(Clone, Copy)]
enum Anchor {
    Start,
    Center,
    End,
}

impl Anchor {
    // Taffy places every other keyword at the start once the content overflows.
    fn from_content(align: AlignContent) -> Self {
        if align == AlignContent::CENTER {
            Self::Center
        } else if align == AlignContent::END {
            Self::End
        } else {
            Self::Start
        }
    }

    fn from_item(align: AlignItems) -> Self {
        if align == AlignItems::CENTER {
            Self::Center
        } else if align == AlignItems::END {
            Self::End
        } else {
            Self::Start
        }
    }

    fn shift(self, real: Line<f32>, used: Line<f32>) -> f32 {
        let start = real.start - used.start;
        let end = used.end - real.end;
        match self {
            Self::Start => start,
            Self::Center => (start + end) * 0.5,
            Self::End => end,
        }
    }
}

fn layout_error(err: TaffyError) -> DesignError {
    DesignError::Layout(err.to_string())
}

fn px(value: LengthPercentage) -> f32 {
    value.into_raw().value()
}

fn auto_px(value: LengthPercentageAuto) -> Option<f32> {
    (!value.is_auto()).then(|| value.into_raw().value())
}

pub(super) fn authored_padding_border(
    node: &NodeRecord,
    al: &AutoLayout,
) -> (Rect<f32>, Rect<f32>) {
    let padding = Rect {
        left: sanitize_non_neg(al.padding.left),
        right: sanitize_non_neg(al.padding.right),
        top: sanitize_non_neg(al.padding.top),
        bottom: sanitize_non_neg(al.padding.bottom),
    };
    let (top, right, bottom, left) = if al.strokes_included_in_layout {
        layout_border_weights(node)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    let border = Rect {
        left,
        right,
        top,
        bottom,
    };
    (padding, border)
}

pub(super) fn style_inset_sums(style: &Style) -> Size<f32> {
    let padding = style.padding.map(px);
    let border = style.border.map(px);
    Size {
        width: padding.left + padding.right + border.left + border.right,
        height: padding.top + padding.bottom + border.top + border.bottom,
    }
}

fn axis_limit(
    size: Dimension,
    min: LengthPercentageAuto,
    max: LengthPercentageAuto,
) -> Option<f32> {
    let limit = combine_min_opt(size.into_option(), auto_px(max))?;
    Some(auto_px(min).map_or(limit, |min| limit.max(min)))
}

// Taffy grows a box to its padding+border sum; Figma keeps the size and lets the insets overlap.
pub(super) fn clamp_insets_to_size(style: &mut Style) {
    let sums = style_inset_sums(style);
    if let Some(limit) = axis_limit(style.size.width, style.min_size.width, style.max_size.width)
        && sums.width > limit
    {
        let start = (px(style.padding.left) + px(style.border.left)).min(limit);
        style.padding.left = LengthPercentage::length(start);
        style.padding.right = LengthPercentage::length(limit - start);
        style.border.left = LengthPercentage::length(0.0);
        style.border.right = LengthPercentage::length(0.0);
    }
    if let Some(limit) = axis_limit(
        style.size.height,
        style.min_size.height,
        style.max_size.height,
    ) && sums.height > limit
    {
        let start = (px(style.padding.top) + px(style.border.top)).min(limit);
        style.padding.top = LengthPercentage::length(start);
        style.padding.bottom = LengthPercentage::length(limit - start);
        style.border.top = LengthPercentage::length(0.0);
        style.border.bottom = LengthPercentage::length(0.0);
    }
}

// Taffy floors each zero basis at its own padding, so growing siblings need one shared basis.
pub(super) fn equalize_grow_basis(
    taffy: &mut TaffyTree<LeafContext>,
    mode: LayoutMode,
    children: &[TaffyNodeId],
) -> DesignResult<()> {
    let mut growing = Vec::new();
    for &id in children {
        let style = taffy.style(id).map_err(layout_error)?;
        if style.flex_grow > 0.0 {
            let sums = style_inset_sums(style);
            let main = match mode {
                LayoutMode::Horizontal => sums.width,
                LayoutMode::Vertical => sums.height,
                LayoutMode::Grid | LayoutMode::None => return Ok(()),
            };
            growing.push((id, main));
        }
    }
    let basis = growing.iter().map(|&(_, sum)| sum).fold(0.0, f32::max);
    if growing.iter().all(|&(_, sum)| sum == basis) {
        return Ok(());
    }
    for (id, _) in growing {
        let mut style = taffy.style(id).map_err(layout_error)?.clone();
        style.flex_basis = Dimension::length(basis);
        taffy.set_style(id, style).map_err(layout_error)?;
    }
    Ok(())
}

// A growing child without content would collapse to zero in a parent that hugs its main axis.
pub(super) fn keep_stored_main_size(
    taffy: &mut TaffyTree<LeafContext>,
    mode: LayoutMode,
    child: &NodeRecord,
    meta: &TaffyNodeMeta,
) -> DesignResult<()> {
    if child.kind == NodeKind::Text || !meta.in_flow_children.is_empty() {
        return Ok(());
    }
    let style = taffy.style(meta.taffy_id).map_err(layout_error)?;
    if style.flex_grow <= 0.0 {
        return Ok(());
    }
    let stored = match mode {
        LayoutMode::Horizontal => child.width,
        LayoutMode::Vertical => child.height,
        LayoutMode::Grid | LayoutMode::None => return Ok(()),
    };
    if !stored.is_finite() || stored <= 0.0 {
        return Ok(());
    }
    let mut style = style.clone();
    if mode == LayoutMode::Horizontal {
        style.size.width = Dimension::length(stored);
    } else {
        style.size.height = Dimension::length(stored);
    }
    clamp_insets_to_size(&mut style);
    taffy.set_style(meta.taffy_id, style).map_err(layout_error)
}

fn by_axis(is_row: bool, x: f32, y: f32) -> f32 {
    if is_row { x } else { y }
}

pub(super) fn in_flow_child_positions(
    taffy: &TaffyTree<LeafContext>,
    node: &NodeRecord,
    meta: &TaffyNodeMeta,
) -> DesignResult<Vec<(f32, f32)>> {
    if meta.in_flow_children.is_empty() {
        return Ok(Vec::new());
    }
    let style = taffy.style(meta.taffy_id).map_err(layout_error)?;
    let container = taffy.layout(meta.taffy_id).map_err(layout_error)?;
    let used = container.padding + container.border;
    let real = node.auto_layout.as_ref().map_or(used, |al| {
        let (padding, border) = authored_padding_border(node, al);
        padding + border
    });

    let children: Vec<(&Layout, AlignItems)> = meta
        .in_flow_children
        .iter()
        .map(|child| {
            let align = taffy.style(child.taffy_id)?.align_self;
            let layout = taffy.layout(child.taffy_id)?;
            Ok((layout, align.unwrap_or(style.align_items)))
        })
        .collect::<Result<_, TaffyError>>()
        .map_err(layout_error)?;

    // Grid keeps the default row direction: justify moves columns and align_content moves rows.
    let is_row = style.flex_direction == FlexDirection::Row;
    let single_line = style.display == Display::Flex && style.flex_wrap == FlexWrap::NoWrap;
    let (real_x, real_y) = (real.horizontal_components(), real.vertical_components());
    let (used_x, used_y) = (used.horizontal_components(), used.vertical_components());
    let (real_main, real_cross, used_main, used_cross) = if is_row {
        (real_x, real_y, used_x, used_y)
    } else {
        (real_y, real_x, used_y, used_x)
    };

    let overlap_gap = if single_line
        && style.justify_content == JustifyContent::SPACE_BETWEEN
        && children.len() >= 2
    {
        let inner = by_axis(is_row, container.size.width, container.size.height)
            - real_main.start
            - real_main.end;
        let sum: f32 = children
            .iter()
            .map(|(child, _)| by_axis(is_row, child.size.width, child.size.height))
            .sum();
        let free = inner - sum;
        (free < 0.0).then(|| free / (children.len() - 1) as f32)
    } else {
        None
    };

    let main_shift = Anchor::from_content(style.justify_content).shift(real_main, used_main);
    let line_shift = Anchor::from_content(style.align_content).shift(real_cross, used_cross);
    let mut cursor = real_main.start;
    let positions = children
        .into_iter()
        .map(|(child, align)| {
            let main = match overlap_gap {
                Some(gap) => {
                    let start = cursor;
                    cursor += by_axis(is_row, child.size.width, child.size.height) + gap;
                    start
                }
                None => by_axis(is_row, child.location.x, child.location.y) + main_shift,
            };
            let cross_shift = if single_line {
                Anchor::from_item(align).shift(real_cross, used_cross)
            } else {
                line_shift
            };
            let cross = by_axis(is_row, child.location.y, child.location.x) + cross_shift;
            let (x, y) = if is_row { (main, cross) } else { (cross, main) };
            (sanitize_coord(x), sanitize_coord(y))
        })
        .collect();
    Ok(positions)
}
