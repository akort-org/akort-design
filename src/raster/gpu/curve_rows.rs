//! How the samples between curves and chords reach the graphics card: one instance per [`CurveRow`], next to the fan of its path.

use super::flatten::FlattenedPath;
use super::pack::ByteWriter;
use super::replay_state::GpuReplaySession;
use super::replay_upload::{UploadKind, UploadSlice};
use crate::error::DesignResult;
use crate::raster::exact::curve::CurveRow;

/// Corners of the quad that `vs_curve_row` draws for each row.
pub const ROW_CORNERS: u32 = 6;

const fn attribute(
    format: wgpu::VertexFormat,
    offset: usize,
    shader_location: u32,
) -> wgpu::VertexAttribute {
    wgpu::VertexAttribute {
        format,
        offset: offset as u64,
        shader_location,
    }
}

/// `CurveRowIn` in stencil.wgsl.
pub const ROW_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: size_of::<CurveRow>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &[
        attribute(wgpu::VertexFormat::Uint16x2, 0, 0),
        attribute(wgpu::VertexFormat::Uint16x4, 4, 1),
        attribute(wgpu::VertexFormat::Uint16x4, 12, 2),
    ],
};

pub fn write_row(row: &CurveRow, out: &mut ByteWriter) -> DesignResult<()> {
    let pair = |low: u16, high: u16| u32::from(low) | u32::from(high) << 16;
    out.write_u32(pair(row.row, row.winding.cast_unsigned()))?;
    for [a, b, c, d] in [row.start, row.end] {
        out.write_u32(pair(a, b))?;
        out.write_u32(pair(c, d))?;
    }
    Ok(())
}

/// The uploaded fans and rows of one path; `None` where it has none.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub fan: Option<UploadSlice>,
    pub rows: Option<UploadSlice>,
}

impl GpuReplaySession<'_> {
    pub(super) fn upload_mesh(&mut self, flat: &FlattenedPath) -> DesignResult<Mesh> {
        self.upload_meshes(std::slice::from_ref(flat))
    }

    /// The fans of all `flats` one after the other, and their rows likewise.
    pub(super) fn upload_meshes(&mut self, flats: &[FlattenedPath]) -> DesignResult<Mesh> {
        let vertices = || flats.iter().flat_map(FlattenedPath::vertices);
        let rows = || flats.iter().flat_map(FlattenedPath::rows);
        let fan = self.upload_all(vertices, |vertex, out| vertex.write(out))?;
        let rows = self.upload_all(rows, write_row)?;
        Ok(Mesh { fan, rows })
    }

    fn upload_all<'i, T: 'i, I: Iterator<Item = &'i T>>(
        &mut self,
        items: impl Fn() -> I,
        write: impl Fn(&T, &mut ByteWriter) -> DesignResult<()>,
    ) -> DesignResult<Option<UploadSlice>> {
        let bytes = items().count() * size_of::<T>();
        if bytes == 0 {
            return Ok(None);
        }
        let align = self.default_alignment(UploadKind::Vertex);
        let slice = self.upload_records(UploadKind::Vertex, align, bytes, |out| {
            items().try_for_each(|item| write(item, out))
        })?;
        Ok(Some(slice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::RequestMemoryBudget;

    #[test]
    fn rows_are_written_as_the_layout_reads_them() {
        let mut out = ByteWriter::new(&RequestMemoryBudget::new(1024)).unwrap();
        let row = CurveRow {
            row: 0x0201,
            winding: -1,
            start: [1, 2, 3, 4],
            end: [5, 6, 7, 0x0908],
        };
        write_row(&row, &mut out).unwrap();
        let expected = [
            1, 2, 0xFF, 0xFF, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 9,
        ];
        assert_eq!(out.as_slice(), expected);
        assert_eq!(ROW_LAYOUT.array_stride, 20);
    }
}
