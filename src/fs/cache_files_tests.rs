use std::fs::File;
use std::time::{Duration, SystemTime};

use crate::error::DesignError;
use crate::fs::{JailedFs, WorkspaceFs as _};
use crate::limits::DesignLimits;

#[test]
fn cache_files_lists_regular_files_past_project_file_cap_and_skips_dirs_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let dl = dir.path().join(".akort/design-cache/dl");
    std::fs::create_dir_all(dl.join("nested")).unwrap();
    for idx in 0..12 {
        let p = dl.join(format!("entry_{idx:02}.akdl"));
        std::fs::write(&p, vec![b'x'; idx + 1]).unwrap();
        let file = File::options().write(true).open(&p).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + idx as u64))
            .unwrap();
    }
    std::os::unix::fs::symlink(dl.join("entry_00.akdl"), dl.join("link.akdl")).unwrap();

    // Limit max_project_files below 12 to prove cache_files is not capped by list_dir limits.
    let limits = DesignLimits {
        max_project_files: 4,
        ..DesignLimits::default()
    };
    let jail = JailedFs::new_with_limits(dir.path(), limits).unwrap();
    let files = jail.cache_files(".akort/design-cache/dl").unwrap();
    assert_eq!(files.len(), 12);
    assert_eq!(files[0].0, ".akort/design-cache/dl/entry_00.akdl");
    assert_eq!(files[0].1, 1);
    assert_eq!(files[0].2, 1_000_i128 * 1_000_000_000);
    assert_eq!(files[11].0, ".akort/design-cache/dl/entry_11.akdl");
    assert_eq!(files[11].1, 12);
    assert_eq!(files[11].2, 1_011_i128 * 1_000_000_000);
}

#[test]
fn cache_files_errors_when_missing_or_not_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".akort/design-cache")).unwrap();
    std::fs::write(dir.path().join(".akort/design-cache/dl"), b"not a dir").unwrap();
    let jail = JailedFs::new(dir.path()).unwrap();

    assert!(matches!(
        jail.cache_files(".akort/design-cache/missing"),
        Err(DesignError::NotFound(_))
    ));
    assert!(matches!(
        jail.cache_files(".akort/design-cache/dl"),
        Err(DesignError::PathOutsideRoot { .. })
    ));
}

#[test]
fn remove_cache_file_is_confined_to_design_cache_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let dl = dir.path().join(".akort/design-cache/dl");
    std::fs::create_dir_all(dl.join("subdir")).unwrap();
    std::fs::write(dir.path().join("outside.txt"), b"keep").unwrap();
    std::fs::write(dir.path().join(".akort/design.lock"), b"lock").unwrap();
    std::fs::write(dl.join("a.akdl"), b"hello").unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside.txt"), dl.join("sym.akdl")).unwrap();

    let jail = JailedFs::new(dir.path()).unwrap();

    for forbidden in [
        "outside.txt",
        ".akort/design.lock",
        ".akort/design-cache",
        ".akort/design-cache/dl/subdir",
        ".akort/design-cache/dl/sym.akdl",
        "../outside.txt",
    ] {
        let err = jail.remove_cache_file(forbidden).unwrap_err();
        assert!(
            matches!(err, DesignError::PathOutsideRoot { .. }),
            "expected PathOutsideRoot for `{forbidden}`, got {err:?}"
        );
    }

    assert!(
        jail.remove_cache_file(".akort/design-cache/dl/a.akdl")
            .unwrap()
    );
    assert!(
        !jail
            .remove_cache_file(".akort/design-cache/dl/a.akdl")
            .unwrap()
    );
    assert!(
        !jail
            .remove_cache_file(".akort/design-cache/no-such-dir/a.akdl")
            .unwrap()
    );
    assert!(jail.exists("outside.txt").unwrap());
    assert!(jail.exists(".akort/design.lock").unwrap());
}
