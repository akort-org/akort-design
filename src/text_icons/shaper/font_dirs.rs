//! The fonts of the directories in `OPENPENCIL_FONT_DIRS`.
//!
//! A family found there takes the place of a built-in family of the same name, which is reported. A copy of a built-in
//! font changes nothing. Whatever cannot be used is reported too, and the rest is used.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cosmic_text::fontdb;
use sha2::{Digest as _, Sha256};

use crate::ir::CapabilityDiagnostic;
use crate::linker::sha256_hex;

pub(super) const FONT_DIRS_VAR: &str = "OPENPENCIL_FONT_DIRS";
const EXTRA_DIRS_LABEL: &str = "font_dirs";
const UNUSABLE: &str = "FontDirUnusable";
const REPLACED: &str = "BuiltInFontReplaced";
/// All fonts of the directories together; they stay in memory.
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DEPTH: usize = 16;

/// What the directories add to the built-in fonts.
#[derive(Default)]
pub(super) struct FontDirs {
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
    pub(super) loaded_bytes: usize,
    /// Changes with every font and message; `None` where the directories change nothing.
    pub(super) fingerprint: Option<String>,
}

impl FontDirs {
    fn report(&mut self, code: &str, message: String) {
        self.diagnostics.push(CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: None,
            message,
        });
    }

    /// Loads the fonts of `dirs`, a list like `PATH`, into `db`, which holds the built-in ones.
    #[cfg(test)]
    pub(super) fn load(dirs: &OsStr, db: &mut fontdb::Database) -> Self {
        Self::load_with_extra(&[], Some(dirs), db)
    }

    /// Loads `extra` directories first, then any `PATH`-like `env_dirs`, into `db`.
    pub(super) fn load_with_extra(
        extra: &[PathBuf],
        env_dirs: Option<&OsStr>,
        db: &mut fontdb::Database,
    ) -> Self {
        let mut entries: Vec<(PathBuf, &'static str)> = extra
            .iter()
            .map(|dir| (dir.clone(), EXTRA_DIRS_LABEL))
            .collect();
        if let Some(dirs) = env_dirs {
            entries.extend(
                std::env::split_paths(dirs)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .map(|dir| (dir, FONT_DIRS_VAR)),
            );
        }
        Self::load_entries(&entries, db)
    }

    fn load_entries(entries: &[(PathBuf, &'static str)], db: &mut fontdb::Database) -> Self {
        let mut out = Self::default();
        if entries.is_empty() {
            return out;
        }
        let built_in: Vec<fontdb::FaceInfo> = db.faces().cloned().collect();
        let mut seen: BTreeSet<[u8; 32]> = BTreeSet::new();
        for face in &built_in {
            let digest: Option<[u8; 32]> =
                db.with_face_data(face.id, |bytes, _| Sha256::digest(bytes).into());
            seen.extend(digest);
        }
        let copies = seen.clone();
        let mut content: Vec<u8> = Vec::new();
        for (dir, source) in entries {
            let mut files = Vec::new();
            out.find_fonts(dir, source, MAX_DEPTH, &mut files);
            files.sort();
            if files.is_empty() && dir.is_dir() {
                out.report(
                    UNUSABLE,
                    format!("{source}: `{}` holds no font", dir.display()),
                );
            }
            for file in files {
                let Some(bytes) = out.read_font(&file, source) else {
                    continue;
                };
                let digest: [u8; 32] = Sha256::digest(&bytes).into();
                if copies.contains(&digest) || !seen.insert(digest) {
                    continue;
                }
                let len = bytes.len();
                let ids = db.load_font_source(fontdb::Source::Binary(Arc::new(bytes)));
                if ids.is_empty() {
                    let file = file.display();
                    out.report(UNUSABLE, format!("{source}: `{file}` is no usable font"));
                    continue;
                }
                content.extend(digest);
                out.loaded_bytes += len;
                for id in ids {
                    out.replace_built_in(db, &built_in, id, &file, source);
                }
            }
        }
        if out.loaded_bytes > 0 || !out.diagnostics.is_empty() {
            for diagnostic in &out.diagnostics {
                content.extend(diagnostic.message.as_bytes());
            }
            out.fingerprint = Some(sha256_hex(&content));
        }
        out
    }

    fn find_fonts(&mut self, dir: &Path, source: &str, depth: usize, files: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir).and_then(Iterator::collect::<Result<Vec<_>, _>>);
        let entries = match entries {
            Ok(entries) => entries,
            Err(err) => {
                let dir = dir.display();
                self.report(UNUSABLE, format!("{source}: `{dir}` cannot be read: {err}"));
                return;
            }
        };
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                if depth == 0 {
                    let dir = path.display();
                    self.report(UNUSABLE, format!("{source}: `{dir}` lies too deep"));
                } else {
                    self.find_fonts(&path, source, depth - 1, files);
                }
            } else if is_font_name(&path) {
                files.push(path);
            }
        }
    }

    fn read_font(&mut self, file: &Path, source: &str) -> Option<Vec<u8>> {
        let shown = file.display();
        let len = std::fs::metadata(file).map_or(0, |meta| meta.len());
        if self.loaded_bytes as u64 + len > MAX_BYTES {
            let limit = MAX_BYTES / (1024 * 1024);
            let message =
                format!("{source}: `{shown}` is left out, the fonts take more than {limit} MiB");
            self.report(UNUSABLE, message);
            return None;
        }
        match std::fs::read(file) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                let message = format!("{source}: `{shown}` cannot be read: {err}");
                self.report(UNUSABLE, message);
                None
            }
        }
    }

    /// Removes the built-in faces whose family the new face `id` of `file` has too.
    fn replace_built_in(
        &mut self,
        db: &mut fontdb::Database,
        built_in: &[fontdb::FaceInfo],
        id: fontdb::ID,
        file: &Path,
        source: &str,
    ) {
        let Some(new) = db.face(id).cloned() else {
            return;
        };
        for old in built_in {
            let shared = new.families.iter().find(|(name, _)| {
                let mut names = old.families.iter();
                names.any(|(old, _)| old.eq_ignore_ascii_case(name))
            });
            let Some((family, _)) = shared.filter(|_| db.face(old.id).is_some()) else {
                continue;
            };
            db.remove_face(old.id);
            let message = format!(
                "the font '{family}' of `{}` ({source}) is used in place of the built-in '{}'",
                file.display(),
                old.post_script_name,
            );
            self.report(REPLACED, message);
        }
    }
}

fn is_font_name(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| {
        ["ttf", "otf", "ttc", "otc"]
            .iter()
            .any(|known| known.eq_ignore_ascii_case(extension))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};

    fn codes(dirs: &FontDirs) -> Vec<&str> {
        dirs.diagnostics.iter().map(|d| d.code.as_str()).collect()
    }

    fn inter_only() -> fontdb::Database {
        let mut db = fontdb::Database::new();
        db.load_font_data(INTER_FONT_TTF.to_vec());
        db
    }

    #[test]
    fn a_copy_of_a_built_in_font_changes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("Copy.ttf"), INTER_FONT_TTF).expect("font");
        let mut db = inter_only();
        let dirs = FontDirs::load(dir.path().as_os_str(), &mut db);
        assert!(dirs.diagnostics.is_empty(), "{:?}", dirs.diagnostics);
        assert_eq!((dirs.fingerprint, db.len()), (None, 1));
    }

    #[test]
    fn a_new_font_is_added_and_the_same_family_takes_over() {
        let dir = tempfile::tempdir().expect("dir");
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).expect("nested");
        std::fs::write(nested.join("Mono.TTF"), JETBRAINS_MONO_FONT_TTF).expect("font");
        // One more byte at the end leaves a usable font that is not the built-in file.
        let other = [INTER_FONT_TTF, &[0]].concat();
        std::fs::write(dir.path().join("Other.ttf"), other).expect("font");
        let mut db = inter_only();
        let old = db.faces().next().expect("face").id;
        let dirs = FontDirs::load(dir.path().as_os_str(), &mut db);
        assert_eq!(codes(&dirs), [REPLACED]);
        assert!(dirs.diagnostics[0].message.contains("Other.ttf"));
        assert!(dirs.fingerprint.is_some());
        assert_eq!((db.len(), db.face(old).is_none()), (2, true));
    }

    #[test]
    fn whatever_cannot_be_used_is_reported() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("broken.otf"), b"no font").expect("file");
        std::fs::write(dir.path().join("LICENSE.txt"), b"text").expect("file");
        let empty = tempfile::tempdir().expect("dir");
        let missing = dir.path().join("missing");
        let list = std::env::join_paths([dir.path(), empty.path(), &missing]).expect("list");
        let mut db = inter_only();
        let dirs = FontDirs::load(&list, &mut db);
        assert_eq!(codes(&dirs), [UNUSABLE; 3], "{:?}", dirs.diagnostics);
        assert!(dirs.fingerprint.is_some());
        assert_eq!(db.len(), 1);
    }

    #[test]
    fn extra_dirs_precede_env_dirs_and_differ_in_fingerprint() {
        let extra = tempfile::tempdir().expect("extra");
        let env = tempfile::tempdir().expect("env");
        let first = [INTER_FONT_TTF, &[1]].concat();
        let second = [INTER_FONT_TTF, &[2]].concat();
        std::fs::write(extra.path().join("First.ttf"), &first).expect("first");
        std::fs::write(env.path().join("Second.ttf"), &second).expect("second");

        let mut db_ab = inter_only();
        let dirs_ab = FontDirs::load_with_extra(
            &[extra.path().to_path_buf()],
            Some(env.path().as_os_str()),
            &mut db_ab,
        );
        assert_eq!(codes(&dirs_ab), [REPLACED]);
        assert!(dirs_ab.diagnostics[0].message.contains("First.ttf"));
        let queried = db_ab
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name("Inter")],
                ..fontdb::Query::default()
            })
            .expect("query Inter");
        let chosen_len = db_ab.with_face_data(queried, |bytes, _| bytes.len());
        assert_eq!(chosen_len, Some(first.len()));

        let mut db_ba = inter_only();
        let dirs_ba = FontDirs::load_with_extra(
            &[env.path().to_path_buf()],
            Some(extra.path().as_os_str()),
            &mut db_ba,
        );
        assert!(dirs_ba.diagnostics[0].message.contains("Second.ttf"));
        assert_ne!(dirs_ab.fingerprint, dirs_ba.fingerprint);
    }
}
