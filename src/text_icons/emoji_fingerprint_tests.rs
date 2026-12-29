use std::path::PathBuf;
use std::sync::Arc;

use cosmic_text::fontdb::{Database, FaceInfo, Language, Source, Stretch, Style, Weight};

use super::{EmojiFonts, emoji_fingerprint};
use crate::fixtures::INTER_FONT_TTF;
use crate::ir::EmojiSource;
use crate::limits::RequestMemoryBudget;

fn fonts_of(db: &Database) -> EmojiFonts {
    EmojiFonts::from_database_for_source(db, EmojiSource::Auto)
}

fn file_face_info(family: &str, index: u32, path: PathBuf) -> FaceInfo {
    FaceInfo {
        id: cosmic_text::fontdb::ID::dummy(),
        source: Source::File(path),
        index,
        families: vec![(family.to_owned(), Language::English_UnitedStates)],
        post_script_name: family.to_owned(),
        style: Style::Normal,
        weight: Weight::NORMAL,
        stretch: Stretch::Normal,
        monospaced: false,
    }
}

fn minimal_colr_font_bytes() -> Vec<u8> {
    let mut font = INTER_FONT_TTF.to_vec();
    let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
    assert!(num_tables >= 2);
    let mut has_colr = false;
    let mut has_cpal = false;
    for i in 0..num_tables {
        let off = 12 + i * 16;
        let tag = &font[off..off + 4];
        if tag == b"COLR" {
            has_colr = true;
        } else if tag == b"CPAL" {
            has_cpal = true;
        }
    }
    if !has_colr && !has_cpal {
        let mut out = Vec::with_capacity(font.len() + 32);
        let new_tables = (num_tables + 2) as u16;
        out.extend_from_slice(&font[..4]);
        out.extend_from_slice(&new_tables.to_be_bytes());
        out.extend_from_slice(&font[6..12]);
        let table_dir_end = 12 + num_tables * 16;
        for i in 0..num_tables {
            let off = 12 + i * 16;
            out.extend_from_slice(&font[off..off + 8]);
            let old_offset = u32::from_be_bytes(font[off + 8..off + 12].try_into().unwrap());
            out.extend_from_slice(&(old_offset + 32).to_be_bytes());
            out.extend_from_slice(&font[off + 12..off + 16]);
        }
        let body_start = (font.len() + 32) as u32;
        out.extend_from_slice(b"COLR");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&body_start.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"CPAL");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&body_start.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&font[table_dir_end..]);
        font = out;
    }
    font
}

#[test]
fn unreadable_faces_are_hashed_with_their_reason() {
    let empty = fonts_of(&Database::new());
    assert_eq!(empty.fingerprint.len(), 64);

    let missing_dir = tempfile::tempdir().unwrap();
    let missing = missing_dir.path().join("does-not-exist.ttf");
    let mut db_missing = Database::new();
    db_missing.push_face_info(file_face_info("Broken Emoji", 0, missing));
    let fonts_missing = fonts_of(&db_missing);
    assert!(fonts_missing.faces.is_empty());
    assert_ne!(fonts_missing.fingerprint, empty.fingerprint);

    let is_dir_path = missing_dir.path().to_path_buf();
    let mut db_dir = Database::new();
    db_dir.push_face_info(file_face_info("Broken Emoji", 0, is_dir_path));
    let fonts_dir = fonts_of(&db_dir);
    assert!(fonts_dir.faces.is_empty());
    assert_ne!(fonts_dir.fingerprint, fonts_missing.fingerprint);
    assert_ne!(fonts_dir.fingerprint, empty.fingerprint);
}

#[test]
fn color_face_bytes_are_snapshotted_and_fingerprint_tracks_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("emoji.ttf");
    let original = minimal_colr_font_bytes();
    std::fs::write(&path, &original).unwrap();

    let mut db = Database::new();
    db.push_face_info(file_face_info("Test Emoji", 0, path.clone()));
    let fonts = fonts_of(&db);
    assert_eq!(fonts.faces.len(), 1);
    let fp_original = fonts.fingerprint.clone();

    std::fs::remove_file(&path).unwrap();
    let face = &fonts.faces[0];
    let loaded = face
        .system
        .db()
        .with_face_data(face.id, |data, index| (data.to_vec(), index))
        .expect("snapshotted face bytes remain readable after file removal");
    assert_eq!(loaded.0, original);
    assert_eq!(loaded.1, 0);

    let mut modified = original.clone();
    modified.push(0);
    std::fs::write(&path, &modified).unwrap();
    let mut db_modified = Database::new();
    db_modified.push_face_info(file_face_info("Test Emoji", 0, path));
    let fonts_modified = fonts_of(&db_modified);
    assert_eq!(fonts_modified.faces.len(), 1);
    assert_ne!(fonts_modified.fingerprint, fp_original);

    let mut db_binary = Database::new();
    let mut info = file_face_info("Test Emoji", 0, PathBuf::from("ignored"));
    info.source = Source::Binary(Arc::new(original));
    db_binary.push_face_info(info);
    let fonts_binary = fonts_of(&db_binary);
    assert_eq!(fonts_binary.fingerprint, fp_original);
}

#[test]
fn color_face_index_changes_fingerprint() {
    let font = minimal_colr_font_bytes();
    let make_db = |index| {
        let mut db = Database::new();
        let mut info = file_face_info("Test Emoji", index, PathBuf::from("mem"));
        info.source = Source::Binary(Arc::new(font.clone()));
        db.push_face_info(info);
        db
    };
    let f0 = fonts_of(&make_db(0));
    let f1 = fonts_of(&make_db(1));
    assert_eq!(f0.faces.len(), 1);
    assert_eq!(f1.faces.len(), 0);
    assert_ne!(f0.fingerprint, f1.fingerprint);
}

#[test]
fn equal_ranking_faces_keep_insertion_order_in_both_orders() {
    let dir = tempfile::tempdir().unwrap();
    let z_path = dir.path().join("z_first.ttf");
    let a_path = dir.path().join("a_second.ttf");
    let bytes_z = minimal_colr_font_bytes();
    let mut bytes_a = bytes_z.clone();
    bytes_a.push(0);
    std::fs::write(&z_path, &bytes_z).unwrap();
    std::fs::write(&a_path, &bytes_a).unwrap();

    let face_bytes = |fonts: &EmojiFonts| -> Vec<Vec<u8>> {
        fonts
            .faces
            .iter()
            .map(|face| {
                face.system
                    .db()
                    .with_face_data(face.id, |data, _| data.to_vec())
                    .unwrap()
            })
            .collect()
    };

    let mut db_za = Database::new();
    db_za.push_face_info(file_face_info("Same Emoji", 0, z_path.clone()));
    db_za.push_face_info(file_face_info("Same Emoji", 0, a_path.clone()));
    let fonts_za = fonts_of(&db_za);
    assert_eq!(
        face_bytes(&fonts_za),
        vec![bytes_z.clone(), bytes_a.clone()]
    );

    let mut db_az = Database::new();
    db_az.push_face_info(file_face_info("Same Emoji", 0, a_path));
    db_az.push_face_info(file_face_info("Same Emoji", 0, z_path));
    let fonts_az = fonts_of(&db_az);
    assert_eq!(face_bytes(&fonts_az), vec![bytes_a, bytes_z]);

    assert_ne!(fonts_za.fingerprint, fonts_az.fingerprint);
}

#[test]
fn fingerprint_is_stable_and_tells_sources_and_font_files_apart() {
    let budget = RequestMemoryBudget::default();
    let of =
        |source: &EmojiSource, dirs: &[PathBuf]| emoji_fingerprint(source, dirs, &budget).unwrap();
    let installed = of(&EmojiSource::Auto, &[]);
    assert_eq!(installed.len(), 64);
    assert_eq!(installed, of(&EmojiSource::Auto, &[]));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("emoji.ttf");
    let missing = of(&EmojiSource::FontFile(path.clone()), &[]);
    let font = minimal_colr_font_bytes();
    std::fs::write(&path, &font).unwrap();
    let first = of(&EmojiSource::FontFile(path.clone()), &[]);
    assert_ne!(missing, first);
    let dirs = [dir.path().to_path_buf()];
    let with_dir = of(&EmojiSource::Auto, &dirs);
    assert_ne!(installed, with_dir);

    std::fs::write(&path, [font.as_slice(), &[0]].concat()).unwrap();
    assert_ne!(first, of(&EmojiSource::FontFile(path), &[]));
    assert_ne!(with_dir, of(&EmojiSource::Auto, &dirs));
}
