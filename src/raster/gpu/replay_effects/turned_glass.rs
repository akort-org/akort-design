//! GPU execution of the two separable rotated passes for a turned background blur.

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::pipelines::MSAA_SAMPLES;
use super::super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::passes::{
    begin_cleared_pass, begin_load_pass, bind_group, covers_weighted_cost, size_of_texture,
    upload_uniform, view_of,
};
use crate::error::{DesignError, DesignResult};
use crate::limits::MemoryReservation;
use crate::raster::exact::lattice::{
    Lattice, PictureAxis, TilePartSpan, TurnedAxes, TurnedPassCoords,
};
use crate::raster::exact::{FigmaRounding, PASS_COUNT};

pub(super) const TURNED_UNIFORM_BYTES: usize = 32;
pub(super) const TURNED_COORD_BYTES: usize = 4 * PASS_COUNT;
pub(super) const TURNED_BOUND_BYTES: usize = 16;
pub(super) const TURNED_TAP_BYTES: usize = 8;

/// Extra per-sample submission weight for the four software `div_exact` calls in `divided()`.
const DIV_EXACT_SUBMIT_OPS: u64 = 16;

const FLAG_BOXED: u32 = 1;
const FLAG_SECOND: u32 = 2;
const FLAG_EXPORT: u32 = 4;

fn reserve_host(
    session: &mut GpuReplaySession<'_>,
    bytes: Option<usize>,
) -> DesignResult<MemoryReservation> {
    let bytes = bytes.ok_or(DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: session.budget.limit_bytes() as u64,
    })?;
    session.with_reclaim(|s| s.budget.try_reserve(bytes))
}

/// Raw memory loads (`texel_loads`) and division-weighted submission ops (`submit_loads`) per sample.
pub(super) fn turned_pass_loads(tap_count: u32, is_boxed: bool) -> (u64, u64) {
    let taps = u64::from(tap_count);
    let texture_loads = 4 * (2 * taps - 1);
    let aux_loads = taps + 2 + if is_boxed { 2 } else { 0 };
    let texel_loads = texture_loads + aux_loads;
    (texel_loads, texel_loads + DIV_EXACT_SUBMIT_OPS)
}

/// Partitions `size` into disjoint scissor strips whose weighted ops each stay within `MAX_DRAW_TEXEL_OPS`.
pub(super) fn turned_strip_areas(
    size: [u32; 2],
    submit_loads: u64,
) -> impl Iterator<Item = FrameArea> {
    let sample_ops = submit_loads.saturating_mul(u64::from(MSAA_SAMPLES)).max(1);
    let max_cols = (MAX_DRAW_TEXEL_OPS / sample_ops).clamp(1, u64::from(size[0].max(1))) as u32;
    let [cols, rows] = size;
    (0..cols).step_by(max_cols as usize).flat_map(move |x0| {
        let x1 = x0.saturating_add(max_cols).min(cols);
        let col_area = FrameArea {
            min: [x0, 0],
            max: [x1, rows],
        };
        let ops_per_row = u64::from(x1 - x0).saturating_mul(sample_ops);
        strip_areas(col_area, ops_per_row, MAX_DRAW_TEXEL_OPS, 1)
    })
}

fn upload_bounds(
    session: &mut GpuReplaySession<'_>,
    cells: [u32; 2],
    parts: [&[TilePartSpan]; 2],
) -> DesignResult<UploadSlice> {
    let _host = reserve_host(session, TurnedAxes::bounds_bytes(cells))?;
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
    let spans_bytes = axes[0]
        .parts
        .len()
        .checked_add(axes[1].parts.len())
        .and_then(|n| n.checked_mul(size_of::<TilePartSpan>()));
    let _spans_res = reserve_host(session, spans_bytes)?;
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
    let taps_res = reserve_host(session, turned.taps_bytes(lattice))?;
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
    drop((taps, taps_res));
    let bounds_buf = upload_bounds(session, size, parts)?;
    let is_export = session.rounding == FigmaRounding::Export;
    let is_boxed = turned.box_uv.is_some();
    let (texel_loads, submit_loads) = turned_pass_loads(tap_count, is_boxed);

    for (pass_idx, dir) in [turned.u_dir, turned.v_dir].into_iter().enumerate() {
        let coords_res = reserve_host(session, turned.coords_bytes(size))?;
        let pass_coords = turned.pass_coords_of(parts, size, lattice, pass_idx);
        let box_len = pass_coords.as_ref().map_or(0.0, |c| c.box_len);
        let coords_buf = match &pass_coords {
            Some(c) => Some(upload_coords(session, c)?),
            None => None,
        };
        drop((pass_coords, coords_res));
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
        let clear = wgpu::Color::TRANSPARENT;
        for (idx, strip) in turned_strip_areas(size, submit_loads).enumerate() {
            session.charge(covers_weighted_cost(
                1,
                texel_loads,
                submit_loads,
                strip.size(),
            ))?;
            let mut pass = if idx == 0 {
                begin_cleared_pass(&mut session.encoder, "blur-turned", &target_view, clear)
            } else {
                begin_load_pass(&mut session.encoder, "blur-turned", &target_view)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::gpu::replay_state::MAX_SUBMIT_TEXEL_OPS;

    #[test]
    fn wide_turned_table_strips_stay_below_submit_cap() {
        let size = [200_000, 16];
        let (texel_loads, submit_loads) = turned_pass_loads(16, true);
        let mut covered = 0_u64;
        let mut strips = 0_usize;
        for strip in turned_strip_areas(size, submit_loads) {
            let cost = covers_weighted_cost(1, texel_loads, submit_loads, strip.size());
            assert!(
                cost.submit_ops <= MAX_DRAW_TEXEL_OPS,
                "strip {strip:?} exceeded draw cap: {}",
                cost.submit_ops
            );
            covered += u64::from(strip.size()[0]) * u64::from(strip.size()[1]);
            strips += 1;
        }
        assert!(strips > 16, "expected horizontal + vertical splitting");
        assert_eq!(covered, u64::from(size[0]) * u64::from(size[1]));
        const { assert!(MAX_DRAW_TEXEL_OPS < MAX_SUBMIT_TEXEL_OPS) };
    }
}
