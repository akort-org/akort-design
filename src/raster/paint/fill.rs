//! Fills the samples of a shape with one stored colour each.

use tiny_skia::{Mask, Pixmap, Transform};

use crate::error::DesignResult;
use crate::ir::{BlendMode, FigmaRounding};
use crate::raster::coverage::{Passes, Shape};
use crate::raster::exact::blend;
use crate::raster::exact::gradient::GradientTable;
use crate::raster::outline::CanvasTransform;

pub(crate) struct FillTarget<'a> {
    pub(crate) pixmap: &'a mut Pixmap,
    pub(crate) shape: Shape<'a>,
    pub(crate) passes: Passes,
    /// Whether the shape is a rect with four sharp corners.
    pub(crate) is_sharp_rect: bool,
    /// Where the node of the paint lies.
    pub(crate) place: CanvasTransform,
    /// The same as tiny-skia has it, from the node to the pixels of the target.
    pub(crate) transform: Transform,
    pub(crate) node_size: [f32; 2],
    pub(crate) clip_mask: Option<&'a Mask>,
    /// The only target rows that must be exact; `None` means every row.
    pub(crate) rows: Option<(u32, u32)>,
    /// Required by gradients alone.
    pub(crate) gradient: Option<&'a GradientTable>,
    pub(crate) rounding: FigmaRounding,
    /// Whether gradients carry Figma's noise.
    pub(crate) dither: bool,
}

/// Coverage under another one.
pub(crate) fn covered_by(coverage: u8, other: u8) -> u8 {
    ((u16::from(coverage) * u16::from(other) + 127) / 255) as u8
}

/// What a pixel becomes that is covered so far with `result`.
#[inline]
pub(crate) fn mixed(result: [u8; 4], below: [u8; 4], covered: u8) -> [u8; 4] {
    match covered {
        0 => return below,
        255 => return result,
        _ => {}
    }
    let covered = u32::from(covered);
    std::array::from_fn(|c| {
        let sum = u32::from(result[c]) * covered + u32::from(below[c]) * (255 - covered);
        ((sum + 127) / 255) as u8
    })
}

impl FillTarget<'_> {
    pub(super) fn size(&self) -> [u32; 2] {
        [self.pixmap.width(), self.pixmap.height()]
    }

    /// Blends what `source` gives for a covered pixel, `None` leaving it as it is.
    pub(super) fn fill_with(
        &mut self,
        mode: BlendMode,
        mut source: impl FnMut([u32; 2]) -> Option<[u8; 4]>,
    ) -> DesignResult<()> {
        let size = self.size();
        let clip = matching(self.clip_mask, size);
        let pixels = self.pixmap.data_mut().as_chunks_mut::<4>().0;
        let (passes, rows, rounding) = (self.passes, self.rows, self.rounding);
        self.shape
            .spans(passes, size, rows, |row, columns, coverage| {
                let first = row as usize * size[0] as usize;
                for column in columns {
                    let at = first + column as usize;
                    let covered = clip.map_or(coverage, |clip| covered_by(coverage, clip[at]));
                    if covered == 0 {
                        continue;
                    }
                    if let Some(source) = source([column, row]) {
                        let below = pixels[at];
                        pixels[at] = mixed(blend(mode, source, below, rounding), below, covered);
                    }
                }
            })
    }

    /// Fills with a stored colour that is the same everywhere.
    pub(crate) fn fill_solid(&mut self, mode: BlendMode, color: [u8; 4]) -> DesignResult<()> {
        let is_plain = matches!(mode, BlendMode::Normal | BlendMode::PassThrough);
        if !is_plain || color[3] < 255 {
            return self.fill_with(mode, |_| Some(color));
        }
        let size = self.size();
        let clip = matching(self.clip_mask, size);
        let pixels = self.pixmap.data_mut().as_chunks_mut::<4>().0;
        let (passes, rows) = (self.passes, self.rows);
        self.shape
            .spans(passes, size, rows, |row, columns, coverage| {
                let first = row as usize * size[0] as usize;
                let run = first + columns.start as usize..first + columns.end as usize;
                match clip {
                    None if coverage == 255 => pixels[run].fill(color),
                    None => {
                        for pixel in &mut pixels[run] {
                            *pixel = mixed(color, *pixel, coverage);
                        }
                    }
                    Some(clip) => {
                        for (pixel, clip) in pixels[run.clone()].iter_mut().zip(&clip[run]) {
                            *pixel = mixed(color, *pixel, covered_by(coverage, *clip));
                        }
                    }
                }
            })
    }
}

/// The coverage of a clip that belongs to a surface of `size`.
fn matching(clip: Option<&Mask>, size: [u32; 2]) -> Option<&[u8]> {
    clip.filter(|clip| [clip.width(), clip.height()] == size)
        .map(Mask::data)
}
