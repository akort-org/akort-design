//! Integration tests for `DesignEngine::inspect_at` (lane L13).

mod cache_sources_errors;
mod elements_and_geometry;
mod gpu;
mod hit_rows;
mod review_regressions;
mod scoped_id_roundtrip;
mod unproven_hits;

use std::fs;
use std::io::Cursor;
use std::path::Path;

use akort_design::engine::decode_png_rgba_budgeted;
use akort_design::engine::inspect::{InspectPicture, InspectReport};
use akort_design::ir::RgbaImage;
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use image::{DynamicImage, ImageFormat, Rgba};
use tempfile::TempDir;

pub(crate) fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(full, bytes).expect("write file");
}

pub(crate) fn write_akdesign(src: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "scene.akdesign", src.as_bytes());
    dir
}

pub(crate) fn copy_kitchen_sink() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    fs::copy(&fixture, dir.path().join("kitchen_sink.fig")).expect("copy kitchen_sink.fig");
    dir
}

pub(crate) fn make_png(w: u32, h: u32, mut pixel_fn: impl FnMut(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.put_pixel(x, y, Rgba(pixel_fn(x, y)));
        }
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

pub(crate) fn decode_picture(pic: &InspectPicture) -> RgbaImage {
    let limits = DesignLimits::default();
    let budget = RequestMemoryBudget::default();
    let rgba = decode_png_rgba_budgeted(&pic.png_bytes, &limits, &budget).expect("decode png");
    assert_eq!(
        [rgba.width, rgba.height],
        pic.size,
        "decoded PNG size mismatch"
    );
    rgba
}

pub(crate) fn pixel_at(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
    [
        img.pixels[idx],
        img.pixels[idx + 1],
        img.pixels[idx + 2],
        img.pixels[idx + 3],
    ]
}

pub(crate) fn hit_ids(report: &InspectReport) -> Vec<&str> {
    report.hits.iter().map(|h| h.node_id.as_str()).collect()
}

pub(crate) fn assert_reports_equal_except_cache(
    left: &InspectReport,
    right: &InspectReport,
    label: &str,
) {
    assert_eq!(left.file, right.file, "{label}: file");
    assert_eq!(left.node_id, right.node_id, "{label}: node_id");
    assert_eq!(left.point, right.point, "{label}: point");
    assert_eq!(left.pixel, right.pixel, "{label}: pixel");
    assert_eq!(
        left.picture_size, right.picture_size,
        "{label}: picture_size"
    );
    assert_eq!(
        left.scale_applied, right.scale_applied,
        "{label}: scale_applied"
    );
    assert_eq!(left.rgba, right.rgba, "{label}: rgba");
    assert_eq!(left.hits, right.hits, "{label}: hits");
    assert_eq!(left.has_more, right.has_more, "{label}: has_more");
    assert_eq!(left.context, right.context, "{label}: context");
    assert_eq!(
        left.backend_used, right.backend_used,
        "{label}: backend_used"
    );
    assert_eq!(
        left.artifact.path, right.artifact.path,
        "{label}: artifact.path"
    );
    assert_eq!(
        left.artifact.sha256, right.artifact.sha256,
        "{label}: artifact.sha256"
    );
    assert_eq!(
        left.artifact.bytes_len, right.artifact.bytes_len,
        "{label}: artifact.bytes_len"
    );
    assert_eq!(left.diagnostics, right.diagnostics, "{label}: diagnostics");
}
