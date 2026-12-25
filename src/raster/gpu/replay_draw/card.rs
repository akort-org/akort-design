//! The places on an image that `CardQuad` gives for each tile of the canvas, as a table for one cover.

use super::{FrameArea, GpuReplaySession};
use crate::error::DesignResult;
use crate::raster::exact::gradient::GradientTable;
use crate::raster::exact::image_levels::{CardQuad, TILE_TEXELS};
use crate::raster::gpu::replay_state::{UploadKind, UploadSlice};

/// Tiles along each side of what one cover may paint; it fills the binding of a gradient table, which an image does not use.
const TILES: i32 = 8;

/// The parts of `area`, texels of a frame that begins at the canvas texel `origin`, whose tiles have room in one table.
pub(super) fn parts(area: FrameArea, origin: [i32; 2]) -> impl Iterator<Item = FrameArea> {
    let block = i64::from(TILES * TILE_TEXELS);
    let cuts = [0, 1].map(|axis: usize| {
        let start = i64::from(origin[axis]);
        let (from, to) = (area.min[axis], area.max[axis]);
        let first = (start + i64::from(from)).div_euclid(block);
        (first..)
            .map(move |index| {
                let edge = |index: i64| {
                    (index * block - start).clamp(i64::from(from), i64::from(to)) as u32
                };
                [edge(index), edge(index + 1)]
            })
            .take_while(move |[from, _]| *from < to)
    });
    let [columns, rows] = cuts;
    rows.flat_map(move |[top, bottom]| {
        columns.clone().map(move |[left, right]| FrameArea {
            min: [left, top],
            max: [right, bottom],
        })
    })
}

/// The first tile of a part, and the places in the order of `card_start` in paint_eval.wgsl.
pub(super) fn table(
    session: &mut GpuReplaySession<'_>,
    card: &CardQuad,
    part: FrameArea,
    origin: [i32; 2],
) -> DesignResult<([i32; 2], UploadSlice)> {
    let tile = |texel: [u32; 2]| {
        [0, 1].map(|axis: usize| {
            origin[axis]
                .saturating_add_unsigned(texel[axis])
                .div_euclid(TILE_TEXELS)
        })
    };
    let (first, last) = (
        tile(part.min),
        tile(part.max.map(|end| end.saturating_sub(1))),
    );
    let align = session.default_alignment(UploadKind::Storage);
    let bytes = GradientTable::STORAGE_BYTES;
    let slice = session.upload_records(UploadKind::Storage, align, bytes, |writer| {
        for index in 0..TILES * TILES {
            let tile = [first[0] + index % TILES, first[1] + index / TILES];
            let is_read = tile[0] <= last[0] && tile[1] <= last[1];
            let starts = if is_read {
                card.starts(tile)
            } else {
                Default::default()
            };
            for start in starts.into_iter().flatten().flatten() {
                writer.write_u32(start as u32)?;
                writer.write_u32((start >> 32) as u32)?;
            }
        }
        Ok(())
    })?;
    Ok((first, slice))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_end_where_eight_tiles_do_and_cover_the_area_once() {
        let area = FrameArea {
            min: [10, 0],
            max: [5000, 4096],
        };
        let found: Vec<_> = parts(area, [-100, 4000]).collect();
        let part = |min, max| FrameArea { min, max };
        let expected = [
            part([10, 0], [100, 96]),
            part([100, 0], [4196, 96]),
            part([4196, 0], [5000, 96]),
            part([10, 96], [100, 4096]),
            part([100, 96], [4196, 4096]),
            part([4196, 96], [5000, 4096]),
        ];
        assert_eq!(found, expected);
        let small = part([3, 4], [5, 6]);
        assert_eq!(parts(small, [0, 0]).collect::<Vec<_>>(), [small]);
    }
}
