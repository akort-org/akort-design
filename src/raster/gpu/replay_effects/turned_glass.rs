//! GPU execution of the two separable rotated passes for a turned background blur.

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::passes::{
    begin_cleared_pass, begin_load_pass, bind_group, covers_cost, size_of_texture, upload_uniform,
    view_of,
};
use crate::error::DesignResult;
use crate::raster::exact::lattice::{
    Lattice, PictureAxis, TilePartSpan, TurnedAxes, TurnedPassCoords,
};
use crate::raster::exact::{FigmaRounding, PASS_COUNT};

pub(super) const TURNED_UNIFORM_BYTES: usize = 32;
pub(super) const TURNED_COORD_BYTES: usize = 4 * PASS_COUNT;
pub(super) const TURNED_BOUND_BYTES: usize = 16;
pub(super) const TURNED_TAP_BYTES: usize = 8;

const FLAG_BOXED: u32 = 1;
const FLAG_SECOND: u32 = 2;
const FLAG_EXPORT: u32 = 4;

fn upload_bounds(
    session: &mut GpuReplaySession<'_>,
    cells: [u32; 2],
    parts: [&[TilePartSpan]; 2],
) -> DesignResult<UploadSlice> {
    let bx = TurnedAxes::part_bounds_of(cells[0], parts[0]);
    let by = TurnedAxes::part_bounds_of(cells[1], parts[1]);
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let bytes = (bx.len() + by.len()) * TURNED_BOUND_BYTES;
    session.upload_records(kind, align, bytes, |out| {
        for &[lo, hi, offset, pad] in bx.iter().chain(&by) {
            out.write_i32(lo)?;
            out.write_i32(hi)?;
            out.write_i32(offset)?;
            out.write_i32(pad)?;
        }
        Ok(())
    })
}

fn upload_coords(
    session: &mut GpuReplaySession<'_>,
    coords: &TurnedPassCoords,
) -> DesignResult<UploadSlice> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let bytes = (coords.columns.len() + coords.rows.len()) * TURNED_COORD_BYTES;
    session.upload_records(kind, align, bytes, |out| {
        for rec in coords.columns.iter().chain(&coords.rows) {
            for &v in rec {
                out.write_f32(v)?;
            }
        }
        Ok(())
    })
}

/// Blurs `cells` with two separable rotated passes along `turned.u_dir` then `turned.v_dir`.
pub(super) fn blur_turned(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    axes: &[PictureAxis; 2],
    source: PooledTexture,
    turned: &TurnedAxes,
) -> DesignResult<PooledTexture> {
    let spans = axes.each_ref().map(|axis| {
        axis.parts
            .iter()
            .map(|p| TilePartSpan {
                tile: p.tile(),
                offset: p.offset,
                table: p.table(),
            })
            .collect::<Vec<_>>()
    });
    blur_turned_spans(session, lattice, [&spans[0], &spans[1]], source, turned)
}

/// Same as [`blur_turned`], taking generic tile spans (`PictureAxis` or `CanvasAxis`).
pub(super) fn blur_turned_spans(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    parts: [&[TilePartSpan]; 2],
    mut source: PooledTexture,
    turned: &TurnedAxes,
) -> DesignResult<PooledTexture> {
    let size = size_of_texture(&source);
    let taps = turned.taps(lattice);
    let tap_count = taps.len() as u32;
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let taps_buf = session.upload_records(kind, align, taps.len() * TURNED_TAP_BYTES, |out| {
        for tap in &taps {
            out.write_f32(tap.weight)?;
            out.write_f32(tap.dist)?;
        }
        Ok(())
    })?;
    let bounds_buf = upload_bounds(session, size, parts)?;
    let is_export = session.rounding == FigmaRounding::Export;
    let loads = u64::from(4 * (2 * tap_count - 1));

    for (pass_idx, dir) in [turned.u_dir, turned.v_dir].into_iter().enumerate() {
        let pass_coords = turned.pass_coords_of(parts, size, lattice, pass_idx);
        let is_boxed = pass_coords.is_some();
        let box_len = pass_coords.as_ref().map_or(0.0, |c| c.box_len);
        let coords_buf = match &pass_coords {
            Some(c) => Some(upload_coords(session, c)?),
            None => None,
        };
        let mut flags = 0_u32;
        if is_boxed {
            flags |= FLAG_BOXED;
        }
        if pass_idx == 1 {
            flags |= FLAG_SECOND;
        }
        if is_export {
            flags |= FLAG_EXPORT;
        }
        let uniform = upload_uniform(session, TURNED_UNIFORM_BYTES, |out| {
            out.write_vec4_u32([size[0], size[1], tap_count, flags])?;
            out.write_f32(dir[0] as f32)?;
            out.write_f32(dir[1] as f32)?;
            out.write_f32(box_len)?;
            out.write_u32(0)
        })?;
        let target = session.acquire_frame_color(size)?;
        let target_view = view_of(&target);
        let from = view_of(&source);
        let pipes = session.pipes;
        let coords_binding = match &coords_buf {
            Some(buf) => buf.binding(),
            None => pipes.dummies.dummy_storage.as_entire_binding(),
        };
        let inputs = [
            uniform.binding(),
            coords_binding,
            bounds_buf.binding(),
            taps_buf.binding(),
            View(&from),
        ];
        let inputs = bind_group(session, &pipes.glass.turned_layout, &inputs);
        let ops_per_row = covers_cost(1, loads, [size[0], 1]).texels;
        let clear = wgpu::Color::TRANSPARENT;
        for (idx, strip) in
            strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1).enumerate()
        {
            session.charge(covers_cost(1, loads, strip.size()))?;
            let mut pass = if idx == 0 {
                begin_cleared_pass(&mut session.encoder, &target_view, clear)
            } else {
                begin_load_pass(&mut session.encoder, &target_view)
            };
            let ([x, y], [w, h]) = (strip.min, strip.size());
            pass.set_scissor_rect(x, y, w, h);
            pass.set_pipeline(&pipes.glass.turned);
            pass.set_bind_group(0, &inputs, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
        }
        drop(target_view);
        source = target;
    }
    Ok(source)
}
