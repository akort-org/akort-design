//! Color faces of the emoji fonts, with their bytes and a digest over all of them.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cosmic_text::fontdb::{Database, FaceInfo, Source};
use sha2::{Digest as _, Sha256};

use super::emoji::{FIGMA_EMOJI_FAMILY, NOTO_EMOJI_FAMILY, family_name, has_color_glyphs};
use crate::ir::EmojiSource;

/// Figma's own preference: its default emoji set is Apple's, then Noto.
const PREFERRED_FAMILIES: [&str; 2] = [FIGMA_EMOJI_FAMILY, NOTO_EMOJI_FAMILY];

pub(super) type SharedFontData = Arc<dyn AsRef<[u8]> + Sync + Send>;

#[derive(Clone)]
struct CachedBytes {
    bytes: SharedFontData,
    digest: [u8; 32],
    len: usize,
}

impl CachedBytes {
    fn new(bytes: SharedFontData) -> Self {
        let slice = (*bytes).as_ref();
        let (digest, len) = (Sha256::digest(slice).into(), slice.len());
        Self { bytes, digest, len }
    }
}

/// A color face whose bytes are held, so that a changed file cannot change what is drawn.
pub(super) struct LoadedColorFace {
    pub(super) info: FaceInfo,
    pub(super) bytes: SharedFontData,
    digest: [u8; 32],
    len: usize,
    /// Of the directory it lies in; earlier ones win.
    rank: usize,
}

struct UnreadableFace {
    family: String,
    index: u32,
    reason: String,
}

/// The faces that an [`EmojiSource`] may draw with, and those that could not be read.
#[derive(Default)]
pub(super) struct ColorFaces {
    pub(super) faces: Vec<LoadedColorFace>,
    unreadable: Vec<UnreadableFace>,
    files: HashMap<PathBuf, Result<CachedBytes, String>>,
}

impl ColorFaces {
    /// Adds the matching color faces of `db`, a directory of this `rank`.
    pub(super) fn collect(&mut self, db: &Database, source: &EmojiSource, rank: usize) {
        for info in db.faces().filter(|face| matches_source(face, source)) {
            match db.with_face_data(info.id, has_color_glyphs) {
                Some(false) => continue,
                None => {
                    self.note_unreadable(info, unreadable_reason(info));
                    continue;
                }
                Some(true) => {}
            }
            let cached = match &info.source {
                Source::Binary(data) => Ok(CachedBytes::new(Arc::clone(data))),
                Source::File(path) => self
                    .files
                    .entry(path.clone())
                    .or_insert_with(|| read_file(path))
                    .clone(),
                Source::SharedFile(path, data) => self
                    .files
                    .entry(path.clone())
                    .or_insert_with(|| {
                        // Of a mapped file, whose bytes would follow the file.
                        Ok(CachedBytes::new(Arc::new((**data).as_ref().to_vec())))
                    })
                    .clone(),
            };
            match cached {
                Ok(CachedBytes { bytes, digest, len }) => {
                    if has_color_glyphs((*bytes).as_ref(), info.index) {
                        self.faces.push(LoadedColorFace {
                            info: info.clone(),
                            bytes,
                            digest,
                            len,
                            rank,
                        });
                    }
                }
                Err(reason) => self.note_unreadable(info, reason),
            }
        }
    }

    fn note_unreadable(&mut self, info: &FaceInfo, reason: String) {
        self.unreadable.push(UnreadableFace {
            family: family_name(info).to_owned(),
            index: info.index,
            reason,
        });
    }

    /// Puts the preferred face first.
    pub(super) fn sort(&mut self) {
        self.faces.sort_by(compare_faces);
        self.unreadable
            .sort_by(|a, b| (&a.family, a.index, &a.reason).cmp(&(&b.family, b.index, &b.reason)));
    }

    /// Digest of the faces in their order, and of what could not be read.
    pub(super) fn fingerprint(&self, load_error: Option<&str>) -> String {
        let mut hasher = Sha256::new();
        let text = |hasher: &mut Sha256, text: &str| {
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        };
        hasher.update(b"emoji_fonts:v2\0");
        hasher.update((self.faces.len() as u64).to_le_bytes());
        for face in &self.faces {
            hasher.update(b"face\0");
            text(&mut hasher, family_name(&face.info));
            hasher.update(face.info.index.to_le_bytes());
            hasher.update(face.info.weight.0.to_le_bytes());
            hasher.update((face.len as u64).to_le_bytes());
            hasher.update(face.digest);
        }
        hasher.update((self.unreadable.len() as u64).to_le_bytes());
        for face in &self.unreadable {
            hasher.update(b"unreadable\0");
            text(&mut hasher, &face.family);
            hasher.update(face.index.to_le_bytes());
            text(&mut hasher, &face.reason);
        }
        if let Some(error) = load_error {
            hasher.update(b"load_error\0");
            text(&mut hasher, error);
        }
        hex::encode(hasher.finalize())
    }
}

fn read_file(path: &Path) -> Result<CachedBytes, String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    Ok(CachedBytes::new(Arc::new(bytes)))
}

fn unreadable_reason(info: &FaceInfo) -> String {
    match &info.source {
        Source::File(path) => match std::fs::File::open(path) {
            Ok(_) => match std::fs::metadata(path) {
                Ok(meta) if meta.is_dir() => "face source is a directory".to_owned(),
                Ok(_) => "face data could not be read".to_owned(),
                Err(err) => err.to_string(),
            },
            Err(err) => err.to_string(),
        },
        _ => "face data could not be read".to_owned(),
    }
}

fn has_family(face: &FaceInfo, wanted: &str) -> bool {
    let mut families = face.families.iter();
    families.any(|(family, _)| family.eq_ignore_ascii_case(wanted))
}

fn matches_source(face: &FaceInfo, source: &EmojiSource) -> bool {
    match source {
        EmojiSource::Auto | EmojiSource::FontFile(_) => true,
        EmojiSource::Apple => has_family(face, FIGMA_EMOJI_FAMILY),
        EmojiSource::Noto => has_family(face, NOTO_EMOJI_FAMILY),
    }
}

fn compare_faces(a: &LoadedColorFace, b: &LoadedColorFace) -> Ordering {
    let preferred = |face: &LoadedColorFace| {
        PREFERRED_FAMILIES
            .iter()
            .position(|name| has_family(&face.info, name))
            .unwrap_or(PREFERRED_FAMILIES.len())
    };
    preferred(a)
        .cmp(&preferred(b))
        .then_with(|| a.rank.cmp(&b.rank))
        .then_with(|| family_name(&a.info).cmp(family_name(&b.info)))
        .then_with(|| a.info.index.cmp(&b.info.index))
}
