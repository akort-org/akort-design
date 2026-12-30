//! The binary writes the same PNG bytes for `angle=` and `transform=`, on every render route.

use std::fs;

use akort_design::raster::gpu::device::GpuContext;
use tempfile::TempDir;

use crate::run_akort_ok;
use crate::skip::without_gpu;

#[test]
fn render_writes_the_same_png_for_angle_and_transform() {
    let dir = TempDir::new().expect("tempdir");
    let paint = |turn: &str| {
        format!(
            "design \"A\" version=1 {{\n  artboard \"root\" id=\"root\" w=96 h=32 {{\n    rect \"r\" id=\"r\" w=96 h=32 {{\n      fill linear(#000000 0, #ffffff 1) {turn}\n      stroke linear(#ff0000 0, #0000ff 1) {turn} weight=4 align=inside\n    }}\n  }}\n}}\n"
        )
    };
    let turns = ["angle=180deg", "transform=[0, 1, 0, -1, 0, 1]"];
    let files = turns.map(|turn| {
        // A directory each, so that neither is served from the other's cache.
        let own = dir.path().join(&turn[..5]);
        fs::create_dir(&own).expect("mkdir");
        let path = own.join("a.akd");
        fs::write(&path, paint(turn)).expect("write");
        path.to_str().expect("utf-8").to_owned()
    });
    let has_gpu = GpuContext::new_headless_blocking().is_ok_and(|ctx| !ctx.is_software_adapter());
    if !has_gpu {
        without_gpu(
            "render_writes_the_same_png_for_angle_and_transform",
            "no GPU",
        );
    }
    let backends: &[&str] = if has_gpu { &["cpu", "gpu"] } else { &["cpu"] };
    for &backend in backends {
        // The default render twice, so that the second one is served from the caches.
        for route in [&[][..], &[], &["--direct"]] {
            let [angle, matrix] = files.each_ref().map(|file| {
                let out = format!("{file}.png");
                let mut args = vec!["render", file, "--backend", backend, "-o", &out];
                args.extend_from_slice(route);
                let shot = run_akort_ok(&args);
                assert!(!shot.stderr.contains("Fallback"), "{}", shot.stderr);
                fs::read(out).expect("png")
            });
            assert_eq!(angle, matrix, "{backend} {route:?}");
        }
    }
}
