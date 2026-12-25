//! Figma flex layout rules.

use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, Dimension, Display, FlexDirection, FlexWrap, JustifyContent,
    LengthPercentage, LengthPercentageAuto, Style,
};
use taffy::{Layout, NodeId as TaffyNodeId, TaffyError, TaffyTree};

use super::style_map::fills_grid_column;
use super::transforms::{combine_min_opt, sanitize_coord, sanitize_non_neg};
use super::{LeafContext, MainSize, NodePlacement, ParentFlexContext, TaffyNodeMeta};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Align, AutoLayout, GridTrack, LayoutMode, NodeKind, NodeRecord, SizingMode};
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

pub(super) fn layout_error(err: TaffyError) -> DesignError {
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
    style.padding.map(px).sum_axes() + style.border.map(px).sum_axes()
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

// Taffy floors each zero basis at its own insets; Figma shares padding but adds each child's own border.
pub(super) fn equalize_grow_basis(
    taffy: &mut TaffyTree<LeafContext>,
    mode: LayoutMode,
    children: &[TaffyNodeId],
) -> DesignResult<()> {
    let main = |size: Size<f32>| match mode {
        LayoutMode::Horizontal => Some(size.width),
        LayoutMode::Vertical => Some(size.height),
        LayoutMode::Grid | LayoutMode::None => None,
    };
    let mut growing = Vec::new();
    for &id in children {
        let style = taffy.style(id).map_err(layout_error)?;
        if style.flex_grow > 0.0
            && let Some(padding) = main(style.padding.map(px).sum_axes())
            && let Some(border) = main(style.border.map(px).sum_axes())
        {
            growing.push((id, padding, border));
        }
    }
    let shared = growing.iter().map(|&(_, pad, _)| pad).fold(0.0, f32::max);
    if growing.iter().all(|&(_, pad, _)| pad == shared) {
        return Ok(());
    }
    for (id, _, border) in growing {
        let mut style = taffy.style(id).map_err(layout_error)?.clone();
        style.flex_basis = Dimension::length(shared + border);
        taffy.set_style(id, style).map_err(layout_error)?;
    }
    Ok(())
}

fn tracks_settled(tracks: &[GridTrack], container: bool) -> bool {
    !tracks.is_empty()
        && tracks.iter().all(|track| match track {
            GridTrack::Fixed(_) => true,
            GridTrack::Fr(_) => container,
            GridTrack::Auto | GridTrack::Hug => false,
        })
}

// An axis is settled when its length comes from the node itself or from outside, not from its content.
pub(super) fn settled_axes(
    node: &NodeRecord,
    parent: Option<ParentFlexContext<'_>>,
    root: Option<&NodePlacement>,
) -> Size<bool> {
    let own = Size {
        width: node.layout_sizing_h != SizingMode::Hug,
        height: node.layout_sizing_v != SizingMode::Hug,
    };
    let fills = Size {
        width: node.layout_sizing_h == SizingMode::Fill,
        height: node.layout_sizing_v == SizingMode::Fill,
    };
    let Some(ParentFlexContext {
        layout,
        main_size,
        settled,
    }) = parent
    else {
        return Size {
            width: own.width || root.is_some_and(|p| p.forced_w.is_some()),
            height: own.height || root.is_some_and(|p| p.forced_h.is_some()),
        };
    };
    let grows = node.layout_grow > 0.0;
    let stretches = node.align_self == Some(Align::Stretch);
    let hug_stretches =
        stretches || (node.align_self.is_none() && layout.align_items == Align::Stretch);
    let main = |own: bool, fill: bool| {
        if fill || grows {
            main_size.is_known()
        } else {
            own
        }
    };
    let cross = |own: bool, fill: bool, outside: bool| {
        if fill || stretches || (!own && hug_stretches) {
            outside && !layout.wrap
        } else {
            own
        }
    };
    match layout.mode {
        LayoutMode::Horizontal => Size {
            width: main(own.width, fills.width),
            height: cross(own.height, fills.height, settled.height),
        },
        LayoutMode::Vertical => Size {
            width: cross(own.width, fills.width, settled.width),
            height: main(own.height, fills.height),
        },
        LayoutMode::Grid => Size {
            width: if fills_grid_column(node) {
                tracks_settled(&layout.grid_columns, settled.width)
            } else {
                own.width
            },
            height: if fills.height || stretches {
                tracks_settled(&layout.grid_rows, settled.height)
            } else {
                own.height
            },
        },
        LayoutMode::None => own,
    }
}

pub(super) fn resolve_main_size(
    node: &NodeRecord,
    mode: LayoutMode,
    settled: Size<bool>,
) -> MainSize {
    let (settled, sizing, stored) = match mode {
        LayoutMode::Horizontal => (settled.width, node.layout_sizing_h, node.width),
        LayoutMode::Vertical => (settled.height, node.layout_sizing_v, node.height),
        LayoutMode::Grid | LayoutMode::None => return MainSize::Settled,
    };
    if settled {
        MainSize::Settled
    } else if sizing != SizingMode::Hug {
        MainSize::Stretched
    } else if stored.is_finite() && stored > 0.0 {
        MainSize::Implicit(stored)
    } else {
        MainSize::Content
    }
}

// Figma keeps the stored size of a hugging parent while a visible child grows inside it.
pub(super) fn keep_implicit_size(
    taffy: &TaffyTree<LeafContext>,
    mode: LayoutMode,
    children: &[TaffyNodeId],
    stored: f32,
    style: &mut Style,
) -> DesignResult<()> {
    let mut grows = false;
    for &id in children {
        grows |= taffy.style(id).map_err(layout_error)?.flex_grow > 0.0;
    }
    if !grows {
        return Ok(());
    }
    let (min, max) = if mode == LayoutMode::Horizontal {
        (&mut style.min_size.width, style.max_size.width)
    } else {
        (&mut style.min_size.height, style.max_size.height)
    };
    let kept = combine_min_opt(Some(stored), auto_px(max)).unwrap_or(stored);
    *min = LengthPercentageAuto::length(auto_px(*min).map_or(kept, |min| min.max(kept)));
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
