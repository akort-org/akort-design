#![forbid(unsafe_code)]

mod color_emoji;
mod fallback;
mod figma_inter;
mod shaping;
mod truncation;

use akort_design::ir::{FontSpec, TextData, TextStyle};

fn text_with_font(content: &str, family: &str, weight: u16, font_size: f32) -> TextData {
    TextData {
        content: content.to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: family.to_owned(),
                style: "Regular".to_owned(),
                weight,
                italic: false,
            },
            font_size,
            ..TextStyle::default()
        },
        ..TextData::default()
    }
}

fn build_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let header_len = 12 + 4 * fonts.len();
    let mut out = Vec::with_capacity(header_len + fonts.iter().map(|f| f.len() + 4).sum::<usize>());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    out.resize(header_len, 0);

    for (face_idx, font) in fonts.iter().enumerate() {
        assert!(font.len() >= 12);
        let pad = (4 - (out.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);

        let base_offset = out.len();
        let entry_pos = 12 + 4 * face_idx;
        out[entry_pos..entry_pos + 4].copy_from_slice(&(base_offset as u32).to_be_bytes());
        out.extend_from_slice(font);

        let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
        for table_idx in 0..num_tables {
            let off_pos = base_offset + 12 + table_idx * 16 + 8;
            let orig = u32::from_be_bytes([
                out[off_pos],
                out[off_pos + 1],
                out[off_pos + 2],
                out[off_pos + 3],
            ]);
            out[off_pos..off_pos + 4].copy_from_slice(&(orig + base_offset as u32).to_be_bytes());
        }
    }

    out
}
