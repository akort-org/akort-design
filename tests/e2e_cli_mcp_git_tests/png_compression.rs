//! `--png-compression` changes the size of the files and nothing else.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::{run_akort, run_akort_ok, write_file};

const MINIMAL: &[u8] = include_bytes!("../fixtures/minimal.akdesign");

fn project() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "minimal.akdesign", MINIMAL);
    let file = dir.path().join("minimal.akdesign");
    let file = file.to_str().unwrap().to_owned();
    (dir, file)
}

/// Bytes of the file, and its size and pixels.
fn picture(path: &Path) -> (usize, ([u32; 2], Vec<u8>)) {
    let bytes = fs::read(path).unwrap();
    let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
    let size = [image.width(), image.height()];
    (bytes.len(), (size, image.into_raw()))
}

fn assert_only_smaller(fast: &Path, compact: &Path) {
    let ((fast, pixels), (compact, same)) = (picture(fast), picture(compact));
    assert!(pixels == same, "the pixels differ");
    assert!(compact < fast, "compact {compact}, fast {fast}");
}

#[test]
fn both_png_compressions_keep_the_pixels_and_compact_files_are_smaller() {
    let (dir, file) = project();
    let render = |name: &str, flags: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let args = [
            "render",
            &file,
            "--backend",
            "cpu",
            "-o",
            out.to_str().unwrap(),
        ];
        let run = run_akort_ok(&[&args[..], flags].concat());
        assert!(!run.stderr.contains("PngCompressionFallback"));
        out
    };
    let default = render("default.png", &[]);
    let fast = render("fast.png", &["--png-compression", "fast"]);
    let compact = render("compact.png", &["--png-compression", "compact"]);
    assert_eq!(fs::read(default).unwrap(), fs::read(&fast).unwrap());
    assert_only_smaller(&fast, &compact);
}

#[test]
fn inspect_at_takes_the_png_compression_too() {
    let (dir, file) = project();
    let inspect = |mode: &str| {
        let out = dir.path().join(mode);
        run_akort_ok(&[
            "inspect-at",
            &file,
            "--x",
            "40",
            "--y",
            "40",
            "--pad",
            "200",
            "--backend",
            "cpu",
            "--png-compression",
            mode,
            "-o",
            out.to_str().unwrap(),
        ]);
        out.join("context.png")
    };
    assert_only_smaller(&inspect("fast"), &inspect("compact"));
}

#[test]
fn a_wrong_png_compression_is_an_error() {
    let (_dir, file) = project();
    for (flags, message) in [
        (
            &["--png-compression", "tiny"][..],
            "expected `fast` or `compact`",
        ),
        (
            &["--png-compression", "compact", "-f", "svg"],
            "not supported for SVG",
        ),
    ] {
        let run = run_akort(&[&["render", &file][..], flags].concat());
        assert!(!run.status.success());
        assert!(
            run.stderr.contains(message) || run.stdout.contains(message),
            "{}",
            run.stderr
        );
    }
}
