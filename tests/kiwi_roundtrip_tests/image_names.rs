//! Images as Figma accepts them: one with a wrong name makes it refuse the whole file.

use std::collections::BTreeMap;
use std::io::Cursor;

use akort_design::assets::figma_image_name;
use akort_design::engine::DesignEngine;
use akort_design::ir::{
    AkDesignDocument, AssetSnapshot, AssetStore, ImageScaleMode, NodeId, NodeKind, NodeRecord,
    PageMeta, Paint, PaintKind, PreservedFigData, Stroke,
};
use akort_design::kiwi::{
    KiwiValue, compile_fig, decode_binary_schema, decode_fig_container, decode_message, import_fig,
    read_zip_archive,
};
use image::{DynamicImage, ImageFormat, RgbaImage};
use tempfile::TempDir;

use crate::common::sha256_hex;

const SIZES: [[u32; 2]; 2] = [[3, 5], [40, 7]];

fn png([width, height]: [u32; 2]) -> Vec<u8> {
    let pixels = RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([(x * 6) as u8, (y * 30) as u8, 90, 255])
    });
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(pixels)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn image_paint(hash: String, scale_mode: ImageScaleMode) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        kind: PaintKind::Image {
            asset_hash: hash,
            scale_mode,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
        ..Paint::default()
    }
}

/// One rectangle with an image as fill, another as stroke.
fn document() -> (AkDesignDocument, AssetStore) {
    let mut assets = AssetStore::new();
    let hashes = SIZES.map(|size| {
        let bytes = png(size);
        let hash = sha256_hex(&bytes);
        assets.insert(hash.clone(), bytes, AssetSnapshot::default());
        hash
    });
    let [fill, stroke] = hashes;
    let node = NodeRecord {
        id: NodeId::new("photo"),
        name: "Photo".to_owned(),
        kind: NodeKind::Rectangle,
        width: 60.0,
        height: 40.0,
        fills: vec![image_paint(fill, ImageScaleMode::Fill)],
        strokes: vec![Stroke {
            paint: image_paint(stroke, ImageScaleMode::Crop),
            weight: 4.0,
            ..Stroke::default()
        }],
        ..NodeRecord::default()
    };
    let page = PageMeta {
        id: NodeId::new("page"),
        name: "Page".to_owned(),
        background_token: None,
        root_children: vec![node.id.clone()],
        ..PageMeta::default()
    };
    let doc = AkDesignDocument {
        name: "Images".to_owned(),
        version: 1,
        pages: vec![page],
        nodes: [(node.id.clone(), node)].into(),
        ..AkDesignDocument::default()
    };
    (doc, assets)
}

/// Every object below `value` that a paint stores as `image` or `imageThumbnail`.
fn collect<'v>(value: &'v KiwiValue, found: &mut Vec<(&'v KiwiValue, &'v KiwiValue)>) {
    match value {
        KiwiValue::Array(items) => items.iter().for_each(|item| collect(item, found)),
        KiwiValue::Object(fields) => {
            for (name, field) in fields {
                if matches!(name.as_str(), "image" | "imageThumbnail") {
                    found.push((value, field));
                }
                collect(field, found);
            }
        }
        _ => {}
    }
}

/// Checks each image of a file as Figma does, and gives the paint fields and the archive entry of each.
fn assert_figma_accepts(fig: &[u8]) -> Vec<(BTreeMap<String, KiwiValue>, Vec<u8>)> {
    let entries = read_zip_archive(fig).unwrap();
    for (name, bytes) in &entries {
        if let Some(name) = name.strip_prefix("images/") {
            assert_eq!(name, figma_image_name(bytes));
        }
    }
    let container = decode_fig_container(&entries["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let mut found = Vec::new();
    collect(&message, &mut found);
    let images = found.into_iter().map(|(paint, image)| {
        let hash = image.field("hash").and_then(KiwiValue::as_bytes).unwrap();
        assert_eq!(hash.len(), 20, "{image:?}");
        assert_eq!(image.field("name").and_then(KiwiValue::as_str), Some(""));
        let entry = &entries[&format!("images/{}", hex::encode(hash))];
        (paint.as_object().unwrap().clone(), entry.clone())
    });
    images.collect()
}

#[test]
fn a_new_image_is_named_and_described_as_in_a_file_of_figma() {
    let (doc, assets) = document();
    let fig = compile_fig(&doc, &assets, None).unwrap();
    let images = assert_figma_accepts(&fig);
    assert_eq!(images.len(), 4, "two paints with an image and a thumbnail");
    for (paint, bytes) in &images {
        let size = ["originalImageWidth", "originalImageHeight"]
            .map(|field| paint[field].as_u32().unwrap());
        assert!(SIZES.contains(&size) && *bytes == png(size), "{size:?}");
        assert_eq!(paint["scale"].as_f32(), Some(1.0));
        assert_eq!(paint["rotation"].as_f32(), Some(0.0));
        for field in [
            "transform",
            "animationFrame",
            "imageShouldColorManage",
            "thumbHash",
            "altText",
        ] {
            assert!(paint.contains_key(field), "{field}");
        }
    }
}

#[test]
fn an_image_comes_back_under_its_sha256_and_keeps_its_name() {
    let (doc, assets) = document();
    let fig = compile_fig(&doc, &assets, None).unwrap();
    let (imported, images) = import_fig(&fig).unwrap();
    let paints = |doc: &AkDesignDocument| {
        let node = doc
            .nodes
            .values()
            .find(|node| node.name == "Photo")
            .unwrap();
        (node.fills.clone(), node.strokes[0].paint.clone())
    };
    assert_eq!(paints(&imported), paints(&doc));
    assert!(images.blobs.keys().eq(assets.blobs.keys()));

    let again = compile_fig(&imported, &images, None).unwrap();
    assert_eq!(assert_figma_accepts(&again), assert_figma_accepts(&fig));
}

#[test]
fn an_image_that_is_not_among_the_assets_fails_the_build() {
    let (doc, _) = document();
    let error = compile_fig(&doc, &AssetStore::new(), None).unwrap_err();
    let PaintKind::Image { asset_hash, .. } = &doc.nodes[&NodeId::new("photo")].fills[0].kind
    else {
        panic!("expected an image");
    };
    assert!(error.to_string().contains(asset_hash.as_str()), "{error}");
}

/// Files that we wrote before name an image by its SHA-256, in nodes that are otherwise kept as they are.
#[test]
fn an_old_file_of_ours_gets_names_that_figma_accepts() {
    let (doc, assets) = document();
    let (mut imported, images) = import_fig(&compile_fig(&doc, &assets, None).unwrap()).unwrap();
    let mut preserved = PreservedFigData::clone(imported.preserved.as_ref().unwrap());
    let new_names = std::mem::take(&mut preserved.asset_wire_to_sha256);
    let old = new_names
        .into_values()
        .map(|sha256| (sha256.clone(), sha256));
    preserved.asset_wire_to_sha256 = old.collect();
    imported.preserved = Some(preserved.into());
    let again = compile_fig(&imported, &images, None).unwrap();
    assert_eq!(assert_figma_accepts(&again).len(), 4);
}

/// The reduced image that Figma keeps beside a large one is named by the paint alone.
#[test]
fn the_reduced_image_of_a_paint_survives_a_project_as_text() {
    let (doc, mut assets) = document();
    let reduced = png([2, 2]);
    let hash = sha256_hex(&reduced);
    assets.insert(hash.clone(), reduced.clone(), AssetSnapshot::default());
    assets.register_thumbnail(sha256_hex(&png(SIZES[1])), hash);
    let fig = compile_fig(&doc, &assets, None).unwrap();
    let source = assert_figma_accepts(&fig);
    assert!(source.iter().any(|(_, bytes)| *bytes == reduced));
    for split in [false, true] {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("in.fig"), &fig).unwrap();
        let engine = DesignEngine::new(dir.path()).unwrap();
        let (report, entry) = if split {
            (engine.split_import("in.fig"), "akdesign.toml")
        } else {
            (engine.import("in.fig", "doc"), "doc.akd")
        };
        report.unwrap();
        let path = engine
            .compile_to_fig_reported(entry, None, None)
            .unwrap()
            .0
            .path;
        let built = std::fs::read(dir.path().join(path)).unwrap();
        assert_eq!(assert_figma_accepts(&built), source, "split: {split}");
    }
}

/// The envelope of an older version does not say which image is the reduced one of which.
#[test]
fn a_project_imported_without_its_reduced_images_says_so() {
    let build = |has_thumbnail: bool, is_old: bool| {
        let (doc, mut assets) = document();
        let reduced = png([2, 2]);
        let hash = sha256_hex(&reduced);
        // Without a paint that names it, the file holds an image that nothing uses.
        assets.insert(hash.clone(), reduced, AssetSnapshot::default());
        if has_thumbnail {
            assets.register_thumbnail(sha256_hex(&png(SIZES[1])), hash);
        }
        let dir = TempDir::new().unwrap();
        let path = |name: &str| dir.path().join(name);
        std::fs::write(path("in.fig"), compile_fig(&doc, &assets, None).unwrap()).unwrap();
        let engine = DesignEngine::new(dir.path()).unwrap();
        engine.import("in.fig", "doc").unwrap();
        if is_old {
            let envelope = path("doc.akd.fig-envelope.json");
            let text = std::fs::read_to_string(&envelope).unwrap();
            let start = text.find("\"image_thumbnails\"").unwrap();
            let end = start + text[start..].find("},").unwrap() + 2;
            std::fs::write(&envelope, [&text[..start], &text[end..]].concat()).unwrap();
        }
        let found = engine.compile_to_fig_reported("doc.akd", None, None);
        let found = found.unwrap().1.into_iter();
        let mut found = found.filter(|found| found.code == "ReducedImagesNotImported");
        found.next().map(|found| found.message)
    };
    let message = build(true, true).expect("a warning");
    assert!(message.contains("without 1 reduced image(s)"), "{message}");
    assert!(message.contains("import the .fig file again"), "{message}");
    assert_eq!(build(true, false), None);
    assert_eq!(build(false, true), None);
}
