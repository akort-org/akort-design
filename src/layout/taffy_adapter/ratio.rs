//! Taffy gives a growing item with a ratio the cross size of its content; here that side follows the size it grew to.

use taffy::TaffyTree;
use taffy::prelude::{Dimension, FlexDirection};

use crate::error::DesignResult;

use super::figma_flex::layout_error;
use super::{LeafContext, TaffyNodeId};

/// Sizes this close are equal.
const SETTLED: f32 = 1e-3;

/// Sets the side that follows of every growing item with a ratio; `true` if one moved, so the layout has to run again.
pub(super) fn settle_growing_ratios(
    taffy: &mut TaffyTree<LeafContext>,
    root: TaffyNodeId,
) -> DesignResult<bool> {
    let mut moved = false;
    let mut open = vec![root];
    while let Some(parent) = open.pop() {
        let is_row = {
            let style = taffy.style(parent).map_err(layout_error)?;
            style.flex_direction == FlexDirection::Row
        };
        for item in taffy.children(parent).map_err(layout_error)? {
            open.push(item);
            let style = taffy.style(item).map_err(layout_error)?;
            let Some(ratio) = style.aspect_ratio.filter(|_| style.flex_grow > 0.0) else {
                continue;
            };
            let size = taffy.layout(item).map_err(layout_error)?.size;
            let (own, wanted) = if is_row {
                (size.height, size.width / ratio)
            } else {
                (size.width, size.height * ratio)
            };
            if (own - wanted).abs() <= SETTLED {
                continue;
            }
            let mut style = style.clone();
            let follows = if is_row {
                &mut style.size.height
            } else {
                &mut style.size.width
            };
            let wanted = Dimension::length(wanted);
            // A limit of the layer keeps this side where it is.
            if *follows == wanted {
                continue;
            }
            *follows = wanted;
            taffy.set_style(item, style).map_err(layout_error)?;
            moved = true;
        }
    }
    Ok(moved)
}
