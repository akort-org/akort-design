use std::sync::atomic::{AtomicUsize, Ordering};

use akort_design::error::DesignResult;
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{AkDesignDocument, NodeId, NodeKind, NodeRecord, PageMeta};
use crc32fast::hash as crc32_hash;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder};

pub(crate) fn encode_png_rgba(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![120_u8; (width * height * 4) as usize];
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&pixels, width, height, ExtendedColorType::Rgba8)
        .expect("encode png");
    out
}

pub(crate) fn encode_png_rgba16(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0x80_u8; (width * height * 8) as usize];
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&pixels, width, height, ExtendedColorType::Rgba16)
        .expect("encode rgba16 png");
    out
}

pub(crate) fn encode_png_rgb16_with_trns(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0x80_u8; (width * height * 6) as usize];
    let mut encoded = Vec::new();
    PngEncoder::new(&mut encoded)
        .write_image(&pixels, width, height, ExtendedColorType::Rgb16)
        .expect("encode rgb16 png");

    let mut idat_offset = None;
    let mut pos = 8usize;
    while pos + 8 <= encoded.len() {
        let chunk_len = u32::from_be_bytes([
            encoded[pos],
            encoded[pos + 1],
            encoded[pos + 2],
            encoded[pos + 3],
        ]) as usize;
        if &encoded[pos + 4..pos + 8] == b"IDAT" {
            idat_offset = Some(pos);
            break;
        }
        pos += 8 + chunk_len + 4;
    }
    let insert_at = idat_offset.expect("encoded PNG must contain IDAT chunk");

    let mut trns_chunk = Vec::with_capacity(18);
    trns_chunk.extend_from_slice(&6_u32.to_be_bytes());
    let trns_body = [b't', b'R', b'N', b'S', 0, 0, 0, 0, 0, 0];
    trns_chunk.extend_from_slice(&trns_body);
    trns_chunk.extend_from_slice(&crc32_hash(&trns_body).to_be_bytes());

    let mut out = Vec::with_capacity(encoded.len() + trns_chunk.len());
    out.extend_from_slice(&encoded[..insert_at]);
    out.extend_from_slice(&trns_chunk);
    out.extend_from_slice(&encoded[insert_at..]);
    out
}

pub(crate) fn encode_jpeg_rgb(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![180_u8; (width * height * 3) as usize];
    let mut out = Vec::new();
    JpegEncoder::new(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

pub(crate) fn encode_webp_rgba(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![200_u8; (width * height * 4) as usize];
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgba8)
        .expect("encode webp");
    out
}

pub(crate) fn encode_webp_rgb(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![160_u8; (width * height * 3) as usize];
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgb8)
        .expect("encode opaque webp");
    out
}

/// Crafts a signature + IHDR header-only PNG to prove oversized dimensions fail before decoding.
pub(crate) fn crafted_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace

    let mut chunk_data = Vec::with_capacity(4 + ihdr.len());
    chunk_data.extend_from_slice(b"IHDR");
    chunk_data.extend_from_slice(&ihdr);

    out.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
    out.extend_from_slice(&chunk_data);
    out.extend_from_slice(&crc32_hash(&chunk_data).to_be_bytes());
    out
}

pub(crate) fn node(id: &str, name: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: name.to_owned(),
        kind,
        width: 100.0,
        height: 100.0,
        ..NodeRecord::default()
    }
}

pub(crate) fn simple_doc(nodes: Vec<NodeRecord>, root_ids: Vec<&str>) -> AkDesignDocument {
    let mut doc = AkDesignDocument {
        name: "demo".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    let page = PageMeta {
        id: NodeId::new("page.main"),
        name: "Main".to_owned(),
        background: None,
        background_token: None,
        root_children: root_ids.into_iter().map(NodeId::new).collect(),
    };
    doc.pages.push(page);
    for n in nodes {
        doc.nodes.insert(n.id.clone(), n);
    }
    doc
}

pub(crate) struct CountingFs<'a> {
    inner: &'a JailedFs,
    read_calls: AtomicUsize,
}

impl<'a> CountingFs<'a> {
    pub(crate) fn new(inner: &'a JailedFs) -> Self {
        Self {
            inner,
            read_calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn read_calls(&self) -> usize {
        self.read_calls.load(Ordering::SeqCst)
    }
}

impl WorkspaceFs for CountingFs<'_> {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.read_bytes(rel_path, max_bytes)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        self.inner.read_to_string(rel_path, max_bytes)
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        self.inner.exists(rel_path)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir(rel_path)
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.inner.write_atomic(rel_path, contents)
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.inner.stat_digest(rel_path)
    }
}

pub(crate) fn crafted_progressive_jpeg_header(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xC2];
    out.extend_from_slice(&17_u16.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.push(3);
    out.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out
}

pub(crate) fn crafted_vp8x_alpha_webp_header(
    width: u32,
    height: u32,
    set_alpha_flag: bool,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"VP8X");
    body.extend_from_slice(&10_u32.to_le_bytes());
    let flags: u8 = if set_alpha_flag { 0x10 } else { 0x00 };
    body.extend_from_slice(&[flags, 0, 0, 0]);
    let w_minus_1 = (width - 1).to_le_bytes();
    let h_minus_1 = (height - 1).to_le_bytes();
    body.extend_from_slice(&w_minus_1[..3]);
    body.extend_from_slice(&h_minus_1[..3]);
    body.extend_from_slice(b"ALPH");
    body.extend_from_slice(&4_u32.to_le_bytes());
    body.extend_from_slice(&[0, 0, 0, 0]);
    body.extend_from_slice(b"VP8 ");
    body.extend_from_slice(&10_u32.to_le_bytes());
    body.extend_from_slice(&[0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a]);
    body.extend_from_slice(&(width as u16).to_le_bytes());
    body.extend_from_slice(&(height as u16).to_le_bytes());

    let riff_size = (4 + body.len()) as u32;
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    out
}
