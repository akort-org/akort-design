//! The extensions of design sources: `.akd`, and `.akdesign` as its older alias.
//!
//! Both name the same slot: `home.akd` and `home.akdesign` may not lie in one directory, and neither may their
//! `.fig-envelope.json` files. The manifest is always `akdesign.toml`.

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;

/// The extension of the sources that are written.
pub const SOURCE_EXT: &str = ".akd";
/// The older extension, which is read like [`SOURCE_EXT`].
pub const LEGACY_SOURCE_EXT: &str = ".akdesign";
const ENVELOPE_SUFFIX: &str = ".fig-envelope.json";

/// `path` without its source extension; `None` if it has none of the two.
pub fn strip_source_ext(path: &str) -> Option<&str> {
    path.strip_suffix(SOURCE_EXT)
        .or_else(|| path.strip_suffix(LEGACY_SOURCE_EXT))
}

/// Whether `path` ends in `.akd` or `.akdesign`.
pub fn is_source_path(path: &str) -> bool {
    strip_source_ext(path).is_some()
}

/// The path of the same source, or of the envelope of a source, with the other extension.
pub fn twin_path(path: &str) -> Option<String> {
    let (source, suffix) = match path.strip_suffix(ENVELOPE_SUFFIX) {
        Some(source) => (source, ENVELOPE_SUFFIX),
        None => (path, ""),
    };
    let stem = strip_source_ext(source)?;
    let other = if source.ends_with(LEGACY_SOURCE_EXT) {
        SOURCE_EXT
    } else {
        LEGACY_SOURCE_EXT
    };
    Some(format!("{stem}{other}{suffix}"))
}

pub(crate) fn twin_error(path: &str, twin: &str) -> DesignError {
    DesignError::Validation(format!(
        "`{path}` and `{twin}` name the same source; keep only one of them"
    ))
}

/// Refuses a source whose twin exists as well, and names the twin where only that one exists.
pub(crate) fn ensure_no_twin(fs: &dyn WorkspaceFs, path: &str) -> DesignResult<()> {
    let Some(twin) = twin_path(path) else {
        return Ok(());
    };
    if !fs.exists(&twin)? {
        return Ok(());
    }
    if fs.exists(path)? {
        return Err(twin_error(path, &twin));
    }
    Err(DesignError::NotFound(format!(
        "`{path}` does not exist, but `{twin}` does; use that name"
    )))
}

/// Refuses to write `path` where its twin exists.
pub(crate) fn ensure_free_of_twin(
    path: &str,
    exists: impl FnOnce(&str) -> bool,
) -> DesignResult<()> {
    match twin_path(path) {
        Some(twin) if exists(&twin) => Err(DesignError::Validation(format!(
            "cannot write `{path}`: `{twin}` exists and names the same source; rename or remove it first"
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_extensions_are_sources_and_twins_of_each_other() {
        for (path, stem, twin) in [
            ("pages/home.akd", "pages/home", "pages/home.akdesign"),
            ("pages/home.akdesign", "pages/home", "pages/home.akd"),
        ] {
            assert_eq!(strip_source_ext(path), Some(stem));
            assert_eq!(twin_path(path).as_deref(), Some(twin));
            let envelope = twin_path(&format!("{path}.fig-envelope.json"));
            assert_eq!(envelope, Some(format!("{twin}.fig-envelope.json")));
        }
        for path in [
            "akdesign.toml",
            "home.fig",
            "home.akdx",
            "akd",
            "preservation/fig-envelope.json",
        ] {
            assert!(!is_source_path(path), "{path}");
            assert_eq!(twin_path(path), None, "{path}");
        }
    }
}
