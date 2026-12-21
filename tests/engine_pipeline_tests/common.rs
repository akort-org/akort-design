use std::collections::BTreeMap;
use std::io::Cursor;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{FilePrecondition, NodeId, NodeRecord};
use akort_design::linker::sha256_hex;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage as ImageRgbaBuffer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FsEntrySnapshot {
    pub(crate) is_dir: bool,
    pub(crate) len: u64,
    pub(crate) mtime_secs: i64,
    pub(crate) mtime_nsec: i64,
    pub(crate) sha256: Option<String>,
}

pub(crate) fn write_workspace_file(root: &Path, rel_path: &str, bytes: &[u8]) {
    let full = root.join(rel_path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&full, bytes).expect("write workspace file");
}

pub(crate) fn precondition_for(fs: &JailedFs, rel_path: &str) -> FilePrecondition {
    let digest = fs.stat_digest(rel_path).expect("stat existing file");
    FilePrecondition::from_digest(&digest)
}

pub(crate) fn dir_entry_names(dir: &Path) -> Vec<String> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

pub(crate) fn snapshot_tree(root: &Path) -> BTreeMap<String, FsEntrySnapshot> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir for snapshot")
            .map(|res| res.expect("dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("strip root prefix")
                .to_string_lossy()
                .into_owned();
            let meta = std::fs::symlink_metadata(&path).expect("symlink_metadata");
            let is_dir = meta.is_dir();
            let sha256 = if meta.is_file() {
                let bytes = std::fs::read(&path).expect("read file for snapshot");
                Some(sha256_hex(&bytes))
            } else {
                None
            };
            out.insert(
                rel,
                FsEntrySnapshot {
                    is_dir,
                    len: meta.len(),
                    mtime_secs: meta.mtime(),
                    mtime_nsec: meta.mtime_nsec(),
                    sha256,
                },
            );
            if is_dir {
                stack.push(path);
            }
        }
    }
    out
}

pub(crate) fn expect_pending_tx_id<T: std::fmt::Debug>(res: Result<T, DesignError>) -> String {
    match res {
        Err(DesignError::InterruptedTransactionPending { tx_id }) => tx_id,
        other => panic!("expected InterruptedTransactionPending, got {other:?}"),
    }
}

pub(crate) fn make_pattern_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = ImageRgbaBuffer::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 7 + y * 3) % 256) as u8;
            let g = ((x * 5 + y * 11) % 256) as u8;
            let b = ((x * 13 + y * 2) % 256) as u8;
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode PNG");
    buf
}

pub(crate) fn invert_png_rgb(png_bytes: &[u8]) -> Vec<u8> {
    let mut rgba = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .expect("decode PNG for inversion")
        .into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel[0] = 255 - pixel[0];
        pixel[1] = 255 - pixel[1];
        pixel[2] = 255 - pixel[2];
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgba8(rgba)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode inverted PNG");
    buf
}

pub(crate) fn find_node_id_by_name(nodes: &BTreeMap<NodeId, NodeRecord>, name: &str) -> NodeId {
    nodes
        .iter()
        .find(|(_, node)| node.name == name)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| panic!("expected node named `{name}`"))
}
