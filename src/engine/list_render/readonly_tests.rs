//! Unit tests for cache filesystem error classification and read-only wiring.

use std::io::{Error as IoError, ErrorKind};

use crate::engine::cache::DESIGN_CACHE_DIR;
use crate::engine::cache::fig_write::is_cache_fs_error;
use crate::error::DesignError;

#[test]
fn cache_fs_error_matches_only_filesystem_and_cache_path_blocks() {
    for kind in [
        ErrorKind::PermissionDenied,
        ErrorKind::ReadOnlyFilesystem,
        ErrorKind::StorageFull,
        ErrorKind::NotADirectory,
        ErrorKind::IsADirectory,
        ErrorKind::AlreadyExists,
    ] {
        assert!(
            is_cache_fs_error(&DesignError::Io(IoError::new(kind, "fs block"))),
            "{kind:?} must be classified as a cache fs error"
        );
    }

    assert!(is_cache_fs_error(&DesignError::PathOutsideRoot {
        path: format!("{DESIGN_CACHE_DIR}/abc.fig"),
        reason: "non-directory or symlink component in path".to_owned(),
    }));
    assert!(is_cache_fs_error(&DesignError::PathOutsideRoot {
        path: DESIGN_CACHE_DIR.to_owned(),
        reason: "non-directory or symlink component in path".to_owned(),
    }));

    // Design errors, limits, and non-cache paths must never trigger in-memory fallback.
    for non_cache in [
        DesignError::Render("bad render".to_owned()),
        DesignError::Validation("bad node".to_owned()),
        DesignError::Codec("bad fig".to_owned()),
        DesignError::NotFound("missing.akdesign".to_owned()),
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: 2,
            max: 1,
        },
        DesignError::PathOutsideRoot {
            path: "../outside.akdesign".to_owned(),
            reason: "escapes root".to_owned(),
        },
        DesignError::PathOutsideRoot {
            path: ".akort/design-cache-other/file.fig".to_owned(),
            reason: "different prefix".to_owned(),
        },
        DesignError::Io(IoError::new(ErrorKind::InvalidData, "bad utf8")),
    ] {
        assert!(
            !is_cache_fs_error(&non_cache),
            "{non_cache:?} must stay a hard error"
        );
    }
}
