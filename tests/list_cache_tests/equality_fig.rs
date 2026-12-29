//! Cold-vs-warm equality for `.fig` sources, deflated members, thumbnails and missing images.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use akort_design::engine::RenderRequest;
use akort_design::ir::AssetStore;
use akort_design::kiwi::{
    ZipWriteEntry, compile_fig, import_fig, read_zip_archive, write_zip_archive,
};
use akort_design::linker::sha256_hex;
use image::ImageFormat;
use tempfile::TempDir;

use crate::common::{Tally, engine, picture, write_file};
use crate::designs::{FEATURES, emoji_fig, features_workspace};

const TARGETS: [&str; 5] = ["Images", "Patterns", "Lens", "GlassLens", "Tile"];

/// Rewrites an archive with every member deflated, leaving out the members whose bytes are in `drop`.
fn rezip(fig: &[u8], drop: &[&[u8]]) -> (Vec<u8>, usize) {
    let mut removed = 0;
    let entries: BTreeMap<String, ZipWriteEntry> = read_zip_archive(fig)
        .expect("read archive")
        .into_iter()
        .filter(|(_, data)| {
            let is_dropped = drop.contains(&data.as_slice());
            removed += usize::from(is_dropped);
            !is_dropped
        })
        .map(|(name, data)| {
            (
                name,
                ZipWriteEntry {
                    data,
                    deflate: true,
                },
            )
        })
        .collect();
    (write_zip_archive(&entries).expect("write archive"), removed)
}

fn ids_by_name(fig: &[u8]) -> BTreeMap<String, String> {
    let (doc, _) = import_fig(fig).expect("import");
    doc.nodes
        .values()
        .map(|node| (node.name.clone(), node.id.as_str().to_owned()))
        .collect()
}

fn cases(tally: &mut Tally, label: &str, root: &Path, file: &str) {
    let ids = ids_by_name(&fs::read(root.join(file)).expect("read fig"));
    tally.case(
        &format!("{label} page"),
        root,
        file,
        None,
        &RenderRequest::default(),
    );
    for name in TARGETS {
        let Some(id) = ids.get(name) else {
            tally.fail(format!("{label}: no node `{name}` in the built fig"));
            continue;
        };
        tally.case(
            &format!("{label} {name}"),
            root,
            file,
            Some(id),
            &RenderRequest::default(),
        );
    }
}

fn built_fig() -> Vec<u8> {
    let (dir, _) = features_workspace();
    let artifact = engine(dir.path())
        .compile_to_fig(FEATURES, None, None)
        .expect("compile");
    fs::read(dir.path().join(artifact.path)).expect("read compiled")
}

#[test]
fn equal_bundled_fixtures_stored_and_deflated() {
    let dir = TempDir::new().expect("tempdir");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut tally = Tally::default();
    for name in ["kitchen_sink", "openpencil_golden", "mode_override_ref"] {
        let bytes = fs::read(fixtures.join(format!("{name}.fig"))).expect("fixture");
        write_file(dir.path(), &format!("{name}.fig"), &bytes);
        let (deflated, _) = rezip(&bytes, &[]);
        write_file(dir.path(), &format!("{name}_deflated.fig"), &deflated);
        for file in [format!("{name}.fig"), format!("{name}_deflated.fig")] {
            tally.case(&file, dir.path(), &file, None, &RenderRequest::default());
        }
    }
    for file in ["kitchen_sink.fig", "kitchen_sink_deflated.fig"] {
        for target in ["100:30", "100:7"] {
            tally.case(
                &format!("{file} {target}"),
                dir.path(),
                file,
                Some(target),
                &RenderRequest::default(),
            );
        }
    }
    tally.finish("fixtures");
}

#[test]
fn equal_fig_with_images_deflated_and_missing() {
    let fig = built_fig();
    let dir = TempDir::new().expect("tempdir");
    let png = picture(48, 32, 1, ImageFormat::Png);
    let tile = picture(12, 12, 4, ImageFormat::Png);
    let (plain, _) = rezip(&fig, &[]);
    let (missing, removed) = rezip(&fig, &[&png, &tile]);
    write_file(dir.path(), "stored.fig", &fig);
    write_file(dir.path(), "deflated.fig", &plain);
    write_file(dir.path(), "missing.fig", &missing);
    let mut tally = Tally::default();
    if removed != 2 {
        tally.fail(format!("expected to remove 2 images, removed {removed}"));
    }
    for name in ["stored.fig", "deflated.fig", "missing.fig"] {
        cases(&mut tally, name, dir.path(), name);
    }
    tally.finish("fig images");
}

#[test]
fn equal_fig_with_thumbnails_and_missing_primaries() {
    let (mut doc, imported) = import_fig(&built_fig()).expect("import");
    // A fresh store: the import registers each small image as its own reduced image, and the first one holds.
    let mut assets = AssetStore::new();
    for (hash, bytes) in &imported.blobs {
        assets.insert(hash.clone(), bytes.to_vec(), Default::default());
    }
    // Preserved paints are written back as they are, without a new reduced image.
    doc.preserved = None;
    let primaries = [
        picture(48, 32, 1, ImageFormat::Png),
        picture(12, 12, 4, ImageFormat::Png),
    ];
    let thumbs = [
        picture(6, 4, 7, ImageFormat::Png),
        picture(3, 3, 8, ImageFormat::Png),
    ];
    for (primary, thumb) in primaries.iter().zip(&thumbs) {
        let hash = sha256_hex(thumb);
        assets.insert(hash.clone(), thumb.clone(), Default::default());
        assets.register_thumbnail(sha256_hex(primary), hash);
    }
    let fig = compile_fig(&doc, &assets, None).expect("compile with thumbnails");
    let dir = TempDir::new().expect("tempdir");
    let (present, _) = rezip(&fig, &[]);
    let (missing, removed) = rezip(&fig, &[&primaries[0], &primaries[1]]);
    let (both, _) = rezip(
        &fig,
        &[&primaries[0], &primaries[1], &thumbs[0], &thumbs[1]],
    );
    write_file(dir.path(), "thumb.fig", &present);
    write_file(dir.path(), "thumb_only.fig", &missing);
    write_file(dir.path(), "neither.fig", &both);

    let mut tally = Tally::default();
    if removed != 2 {
        tally.fail(format!("expected to remove 2 primaries, removed {removed}"));
    }
    for name in ["thumb.fig", "thumb_only.fig", "neither.fig"] {
        cases(&mut tally, name, dir.path(), name);
    }
    let uncached = |file: &str| {
        engine(dir.path())
            .render(file, None, &crate::common::off(&RenderRequest::default()))
            .expect("render")
            .output
            .png_sha256
    };
    if uncached("thumb_only.fig") == uncached("neither.fig") {
        tally.fail("the case is not exercised: the thumbnail is never drawn".to_owned());
    }
    tally.finish("fig thumbnails");
}

#[test]
fn equal_fig_with_a_colour_emoji() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "emoji.fig", &emoji_fig());
    let mut tally = Tally::default();
    let result = tally.case(
        "emoji",
        dir.path(),
        "emoji.fig",
        None,
        &RenderRequest::default(),
    );
    if let Some(result) = result {
        let coloured = result
            .output
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) > 40)
            .count();
        if coloured < 40 {
            tally.fail(format!(
                "the case is not exercised: {coloured} coloured pixels, {:?}",
                crate::common::brief(&result.output.diagnostics)
            ));
        }
    }
    tally.finish("emoji");
}
