//! Several writers of one key, and inputs that only another process can change.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Barrier;
use std::thread;

use akort_design::engine::{ListCacheStatus, RenderRequest};
use tempfile::TempDir;

use crate::common::{DL_DIR, engine, entries, picture_difference, write_file};
use crate::designs::{FEATURES, emoji_fig, features_workspace};

const CHILD_ROOT: &str = "LIST_CACHE_CHILD_ROOT";
const CHILD_FILE: &str = "LIST_CACHE_CHILD_FILE";
const CHILD_NODE: &str = "LIST_CACHE_CHILD_NODE";
const CHILD_TEST: &str = "concurrency::child_render";

/// Renders once for a parent test; does nothing when no parent asked.
#[test]
fn child_render() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let file = std::env::var(CHILD_FILE).expect("file");
    let node = std::env::var(CHILD_NODE).expect("node");
    let res = engine(Path::new(&root))
        .render(
            &file,
            Some(node.as_str()).filter(|n| !n.is_empty()),
            &RenderRequest::default(),
        )
        .expect("child render");
    let codes: Vec<String> = res
        .output
        .diagnostics
        .iter()
        .filter(|d| d.code.starts_with("DisplayListCache"))
        .map(|d| d.message.clone())
        .collect();
    println!(
        "\nCHILD {:?} {} {:?}",
        res.list_cache, res.output.png_sha256, codes
    );
}

struct ChildRun {
    status: String,
    sha: String,
    line: String,
}

fn spawn(exe: &Path, root: &Path, file: &str, node: &str, env: &[(&str, &str)]) -> Child {
    let mut cmd = Command::new(exe);
    cmd.args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ROOT, root)
        .env(CHILD_FILE, file)
        .env(CHILD_NODE, node)
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn().expect("spawn child")
}

fn finish(child: Child) -> ChildRun {
    let out = child.wait_with_output().expect("child output");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout
        .lines()
        .find(|l| l.starts_with("CHILD "))
        .unwrap_or_else(|| {
            panic!(
                "no child line: {stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
        .to_owned();
    let mut words = line.split(' ').skip(1);
    ChildRun {
        status: words.next().expect("status").to_owned(),
        sha: words.next().expect("sha").to_owned(),
        line: line.clone(),
    }
}

fn this_exe() -> PathBuf {
    std::env::current_exe().expect("current exe")
}

fn child(root: &Path, env: &[(&str, &str)]) -> ChildRun {
    finish(spawn(&this_exe(), root, FEATURES, "text", env))
}

fn assert_no_temp_files(root: &Path) {
    let left: Vec<_> = fs::read_dir(root.join(DL_DIR))
        .expect("cache dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".akdl"))
        .collect();
    assert!(left.is_empty(), "left in the cache folder: {left:?}");
}

#[test]
fn eight_threads_on_one_key_agree() {
    let (dir, _) = features_workspace();
    engine(dir.path())
        .compile_to_fig(FEATURES, None, None)
        .expect("compile");
    for round in 0..3 {
        crate::common::clear_entries(dir.path());
        let barrier = Barrier::new(8);
        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let engine = engine(dir.path());
                        barrier.wait();
                        engine
                            .render(FEATURES, Some("fx"), &RenderRequest::default())
                            .expect("render")
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("join"))
                .collect()
        });
        for res in &results {
            assert_eq!(picture_difference(&results[0], res), Vec::<&str>::new());
            assert!(
                matches!(
                    res.list_cache,
                    ListCacheStatus::Stored | ListCacheStatus::Hit
                ),
                "round {round}: {:?} {:?}",
                res.list_cache,
                res.output.diagnostics
            );
        }
        assert_eq!(entries(dir.path()).len(), 1);
        assert_no_temp_files(dir.path());
        let after = engine(dir.path())
            .render(FEATURES, Some("fx"), &RenderRequest::default())
            .expect("render");
        assert_eq!(after.list_cache, ListCacheStatus::Hit);
    }
}

#[test]
fn two_processes_on_one_key_agree() {
    let (dir, _) = features_workspace();
    engine(dir.path())
        .compile_to_fig(FEATURES, None, None)
        .expect("compile");
    let exe = this_exe();
    let a = spawn(&exe, dir.path(), FEATURES, "text", &[]);
    let b = spawn(&exe, dir.path(), FEATURES, "text", &[]);
    let (a, b) = (finish(a), finish(b));
    assert_eq!(a.sha, b.sha);
    for run in [&a, &b] {
        assert!(
            run.status == "Stored" || run.status == "Hit",
            "{}",
            run.line
        );
    }
    assert_eq!(entries(dir.path()).len(), 1);
    assert_no_temp_files(dir.path());
    let third = child(dir.path(), &[]);
    assert_eq!((third.status.as_str(), &third.sha), ("Hit", &a.sha));
}

#[test]
fn another_program_misses_and_a_replay_variable_hits() {
    let (dir, _) = features_workspace();
    engine(dir.path())
        .compile_to_fig(FEATURES, None, None)
        .expect("compile");
    let first = child(dir.path(), &[]);
    assert_eq!(first.status, "Stored", "{}", first.line);
    let replay = child(dir.path(), &[("AKORT_TEST_GPU_SLICE_BYTES", "4096")]);
    assert_eq!(replay.status, "Hit", "{}", replay.line);

    let bin = TempDir::new().expect("tempdir");
    let copy = bin.path().join("another-program");
    fs::copy(this_exe(), &copy).expect("copy test binary");
    let other = finish(spawn(&copy, dir.path(), FEATURES, "text", &[]));
    assert_eq!(other.status, "Stored", "{}", other.line);
}

#[test]
fn other_font_directories_miss() {
    let (dir, _) = features_workspace();
    engine(dir.path())
        .compile_to_fig(FEATURES, None, None)
        .expect("compile");
    let first = child(dir.path(), &[]);
    assert_eq!(first.status, "Stored", "{}", first.line);
    let fonts = TempDir::new().expect("tempdir");
    // A copy of a built-in face is ignored, so this needs a font of the system.
    let source = Path::new("/usr/share/fonts/noto/NotoZnamennyMusicalNotation-Regular.ttf");
    if !source.is_file() {
        eprintln!("SKIP font directories: no {}", source.display());
        return;
    }
    fs::copy(source, fonts.path().join("Another.ttf")).expect("copy font");
    let path = fonts.path().to_str().expect("utf-8 path");
    let other = child(dir.path(), &[("OPENPENCIL_FONT_DIRS", path)]);
    assert_ne!(other.status, "Hit", "{}", other.line);
}

#[cfg(target_os = "linux")]
#[test]
fn other_installed_emoji_fonts_miss() {
    let dir = TempDir::new().expect("tempdir");
    write_file(dir.path(), "emoji.fig", &emoji_fig());
    let installed = Path::new("/usr/share/fonts/noto/NotoColorEmoji.ttf");
    if !installed.is_file() {
        eprintln!("SKIP emoji fonts: no {}", installed.display());
        return;
    }
    let run = |env: &[(&str, &str)]| finish(spawn(&this_exe(), dir.path(), "emoji.fig", "", env));
    let first = run(&[]);
    assert_eq!(first.status, "Stored", "{}", first.line);
    let again = run(&[]);
    assert_eq!(again.status, "Hit", "{}", again.line);
    // One more installed colour face: a user font below XDG_DATA_HOME.
    let data = TempDir::new().expect("tempdir");
    fs::create_dir(data.path().join("fonts")).expect("fonts dir");
    fs::copy(installed, data.path().join("fonts/Extra.ttf")).expect("copy emoji font");
    let other = run(&[("XDG_DATA_HOME", data.path().to_str().expect("utf-8 path"))]);
    eprintln!("EMOJI first: {} | another face: {}", first.line, other.line);
    assert_eq!(other.status, "Rebuilt", "{}", other.line);
}
