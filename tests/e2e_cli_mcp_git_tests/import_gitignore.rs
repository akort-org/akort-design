use std::fs;
use std::os::unix::fs::symlink;

use akort_design::engine::DesignEngine;
use tempfile::TempDir;

use crate::{run_akort_ok, write_file};

const SOURCE: &str = r##"design "D" version=1 {
  artboard "Screen" id="screen" w=200 h=100 fill=#ffffff {}
}
"##;

fn root_with_fig() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "seed.akdesign", SOURCE.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let artifact = engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile");
    fs::copy(dir.path().join(artifact.path), dir.path().join("in.fig")).expect("copy fig");
    dir
}

#[test]
fn split_import_puts_the_gitignore_in_the_folder_of_the_project() {
    let dir = root_with_fig();
    let external = TempDir::new().expect("external dir");
    let root = dir.path().to_str().expect("UTF-8 root");
    let outside = external.path().to_str().expect("UTF-8 external");
    for out in ["design/app", outside] {
        run_akort_ok(&["--root", root, "import", "in.fig", "--split", "-o", out]);
        let project = dir.path().join(out);
        assert!(project.join("akdesign.toml").is_file());
        let ignored = fs::read(project.join(".gitignore")).expect("read .gitignore");
        assert_eq!(ignored, b".akort/\n");
    }
    assert!(!dir.path().join(".gitignore").exists());
    assert!(!dir.path().join("design/.gitignore").exists());
}

#[test]
fn single_file_import_into_a_folder_writes_no_gitignore() {
    let dir = root_with_fig();
    let root = dir.path().to_str().expect("UTF-8 root");
    let out = "one/home.akdesign";
    run_akort_ok(&["--root", root, "import", "in.fig", "-o", out]);
    assert!(dir.path().join(out).is_file());
    assert!(!dir.path().join("one/.gitignore").exists());
    assert!(!dir.path().join(".gitignore").exists());
}

#[test]
fn split_import_reports_a_gitignore_that_it_cannot_update() {
    let dir = root_with_fig();
    let root = dir.path().to_str().expect("UTF-8 root");
    fs::create_dir(dir.path().join("app")).expect("create app");
    symlink("../in.fig", dir.path().join("app/.gitignore")).expect("symlink");
    let out = run_akort_ok(&["--root", root, "import", "in.fig", "--split", "-o", "app"]);
    assert!(
        out.stderr.contains("ProjectGitignoreNotUpdated"),
        "{}",
        out.stderr
    );
    assert!(dir.path().join("app/akdesign.toml").is_file());
}
