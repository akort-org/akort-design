//! Images of a stored frame against those of an import.

use std::ops::Range;
use std::path::{Path, PathBuf};

use super::super::import_fig_source_with_budget_and_limits;
use super::*;

const FIXTURE_WITH_IMAGES: &str = "kitchen_sink.fig";

fn fixture(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    root.join("tests/fixtures").join(name)
}

fn import(file: &FileSection) -> AssetStore {
    let budget = RequestMemoryBudget::default();
    let source = FigImportSource::File(file);
    import_fig_source_with_budget_and_limits(source, &budget, &DesignLimits::default())
        .unwrap()
        .1
}

fn stored_images(assets: &AssetStore) -> Vec<StoredImage> {
    let sources = assets.lazy_sources.iter();
    sources
        .map(|(key, source)| StoredImage {
            key: key.clone(),
            entry: source.archive_entry().unwrap(),
            thumbnail: assets.thumbnail_of(key).map(str::to_owned),
        })
        .collect()
}

fn ranges_of(images: &[StoredImage]) -> Vec<Range<u64>> {
    let entries = images.iter().filter_map(|image| image.entry.as_ref());
    entries.map(|entry| entry.bytes.clone()).collect()
}

fn read_all(assets: &AssetStore) -> BTreeMap<String, Vec<u8>> {
    let keys = assets.lazy_sources.keys();
    keys.map(|key| {
        let mut stream = assets.open(key).unwrap().expect("known asset");
        let mut bytes = Vec::new();
        stream.reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(stream.byte_len, bytes.len() as u64);
        (key.clone(), bytes)
    })
    .collect()
}

#[test]
fn stored_images_equal_those_of_the_import() {
    let mut compared = 0;
    for entry in std::fs::read_dir(fixture("")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "fig") {
            continue;
        }
        let file = FileSection::open_external(&path).unwrap();
        let imported = import(&file);
        let images = stored_images(&imported);
        let copies = RequestMemoryBudget::new(MAX_VERIFIED_IMAGE_BYTES);
        let (digest, copy) = file.digest_and_copy(&ranges_of(&images), &copies).unwrap();
        assert_eq!(digest, file.digest().unwrap());
        let budget = RequestMemoryBudget::default();
        let stored = open_stored_images(&copy, &images, &budget).unwrap();

        assert_eq!(stored.meta, imported.meta);
        assert_eq!(read_all(&stored), read_all(&imported));
        for (key, bytes) in read_all(&stored) {
            assert_eq!(key, sha256_hex(&bytes));
        }
        compared += images.len();
        drop((stored, copy));
        assert_eq!((budget.current_bytes(), copies.current_bytes()), (0, 0));
    }
    assert_eq!(compared, 3);
}

#[test]
fn a_file_that_is_rewritten_in_place_still_gives_the_hashed_images() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.fig");
    std::fs::copy(fixture(FIXTURE_WITH_IMAGES), &path).unwrap();
    let before = std::fs::metadata(&path).unwrap();
    let file = FileSection::open_external(&path).unwrap();
    let imported = import(&file);
    let expected = read_all(&imported);
    let images = stored_images(&imported);
    let budget = RequestMemoryBudget::default();
    let (_, copy) = file.digest_and_copy(&ranges_of(&images), &budget).unwrap();

    let writer = std::fs::File::options().write(true).open(&path).unwrap();
    std::io::Write::write_all(&mut &writer, &vec![0xee; before.len() as usize]).unwrap();
    writer.set_modified(before.modified().unwrap()).unwrap();
    file.verify_unchanged().unwrap();

    let stored = open_stored_images(&copy, &images, &budget).unwrap();
    assert_eq!(read_all(&stored), expected);
    let key = expected.keys().next().unwrap();
    assert!(imported.open(key).is_err(), "the file itself has changed");
}

#[test]
fn thumbnails_do_not_need_their_image() {
    let file = FileSection::open_external(&fixture(FIXTURE_WITH_IMAGES)).unwrap();
    let present = stored_images(&import(&file)).remove(0);
    let thumbnail = present.key.clone();
    let images = [
        StoredImage {
            key: "absent".to_owned(),
            entry: None,
            thumbnail: Some(thumbnail.clone()),
        },
        StoredImage {
            key: "nothing".to_owned(),
            entry: None,
            thumbnail: None,
        },
        present,
    ];
    let budget = RequestMemoryBudget::default();
    let (_, copy) = file.digest_and_copy(&ranges_of(&images), &budget).unwrap();
    let stored = open_stored_images(&copy, &images, &budget).unwrap();
    assert_eq!(stored.thumbnail_of("absent"), Some(thumbnail.as_str()));
    assert!(stored.open("absent").unwrap().is_none());
    assert!(stored.open(&thumbnail).unwrap().is_some());
    assert_eq!(stored.thumbnail_of(&thumbnail), None);
    assert!(!stored.contains("nothing") && stored.thumbnail_of("nothing").is_none());
}

#[test]
fn entries_that_are_no_images_or_were_not_copied_are_refused() {
    let file = FileSection::open_external(&fixture(FIXTURE_WITH_IMAGES)).unwrap();
    let budget = RequestMemoryBudget::default();
    let directory = ZipDirectory::open(&file, &budget, &DesignLimits::default()).unwrap();
    let canvas = find_canvas_entry(directory.entries()).unwrap();
    let row = |entry| StoredImage {
        key: "key".to_owned(),
        entry: Some(entry),
        thumbnail: None,
    };
    let canvas = [row(canvas.archive_entry().unwrap())];
    let (_, copy) = file.digest_and_copy(&ranges_of(&canvas), &budget).unwrap();
    let err = open_stored_images(&copy, &canvas, &budget).unwrap_err();
    assert!(
        matches!(&err, DesignError::Codec(msg) if msg.contains("is not an image")),
        "{err:?}"
    );
    let image = &stored_images(&import(&file))[..1];
    let err = open_stored_images(&copy, image, &budget).unwrap_err();
    assert!(
        matches!(&err, DesignError::InvalidParams(msg) if msg.contains("was not copied")),
        "{err:?}"
    );
}
