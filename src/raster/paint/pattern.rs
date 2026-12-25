//! Fills a shape with the picture of a pattern's cell.

use super::fill::FillTarget;
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::display_list::InlineImage;
use crate::raster::exact::pattern::CellSpace;
use crate::raster::exact::store;

pub(crate) fn fill_with_cells(
    target: &mut FillTarget<'_>,
    picture: &InlineImage,
    space: &CellSpace,
    opacity: f32,
    blend_mode: BlendMode,
) -> DesignResult<()> {
    let texels = picture.rgba().as_chunks::<4>().0;
    let load = |x: u32, y: u32| texels[y as usize * space.size[0] as usize + x as usize];
    let (passes, rounding) = (target.passes, target.rounding);
    target.fill_with(blend_mode, |at| {
        let at = at.map(u32::cast_signed);
        Some(passes.mean(|pass| {
            let color = space.color((at, pass), rounding, load);
            color.map(|channel| store(channel * opacity))
        }))
    })
}
