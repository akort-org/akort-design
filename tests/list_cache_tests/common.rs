//! Workspaces, requests and the three-run comparison shared by the cache tests.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use akort_design::engine::{
    DesignEngine, DesignEngineConfig, ListCacheMode, ListCacheStatus, RenderRequest, RenderResult,
};
use akort_design::ir::CapabilityDiagnostic;
use akort_design::linker::sha256_hex;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

pub const DL_DIR: &str = ".akort/design-cache/dl";

pub fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(full, bytes).expect("write file");
}

pub fn picture(w: u32, h: u32, seed: u32, format: ImageFormat) -> Vec<u8> {
    let img = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([
            ((x * 7 + y * 3 + seed * 41) % 255) as u8,
            ((x * 5 + y * 11 + seed * 89) % 255) as u8,
            ((x * 13 + y * 2 + seed * 17) % 255) as u8,
            255,
        ])
    });
    let mut out = Cursor::new(Vec::new());
    let img = DynamicImage::ImageRgba8(img);
    let img = match format {
        ImageFormat::Jpeg => DynamicImage::ImageRgb8(img.to_rgb8()),
        _ => img,
    };
    img.write_to(&mut out, format).expect("encode image");
    out.into_inner()
}

/// Writes `assets/<sha>.<ext>` and returns the hash.
pub fn add_asset(root: &Path, bytes: &[u8], ext: &str) -> String {
    let hash = sha256_hex(bytes);
    write_file(root, &format!("assets/{hash}.{ext}"), bytes);
    hash
}

pub fn off(req: &RenderRequest) -> RenderRequest {
    RenderRequest {
        list_cache: ListCacheMode::Off,
        ..req.clone()
    }
}

pub fn engine(root: &Path) -> DesignEngine {
    DesignEngine::new(root).expect("engine")
}

pub fn entries(root: &Path) -> Vec<PathBuf> {
    let Ok(dir) = fs::read_dir(root.join(DL_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = dir
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "akdl"))
        .collect();
    out.sort();
    out
}

pub fn clear_entries(root: &Path) {
    for path in entries(root) {
        fs::remove_file(path).expect("remove entry");
    }
}

pub fn without_cache_diags(diags: &[CapabilityDiagnostic]) -> Vec<CapabilityDiagnostic> {
    diags
        .iter()
        .filter(|d| {
            !d.code.starts_with("DisplayListCache") && d.code != "CompiledFigCacheUnavailable"
        })
        .cloned()
        .collect()
}

pub fn cache_diag_codes(res: &RenderResult) -> Vec<String> {
    res.output
        .diagnostics
        .iter()
        .filter(|d| d.code.starts_with("DisplayListCache"))
        .map(|d| d.code.clone())
        .collect()
}

pub fn picture_difference(a: &RenderResult, b: &RenderResult) -> Vec<&'static str> {
    let (x, y) = (&a.output, &b.output);
    let mut out = Vec::new();
    if (x.image.width, x.image.height) != (y.image.width, y.image.height) {
        out.push("size");
    }
    if x.image.pixels != y.image.pixels {
        out.push("pixels");
    }
    if x.png_bytes != y.png_bytes {
        out.push("png bytes");
    }
    if x.png_sha256 != y.png_sha256 {
        out.push("png sha256");
    }
    if x.scale_applied.to_bits() != y.scale_applied.to_bits() {
        out.push("scale");
    }
    if x.backend_used != y.backend_used {
        out.push("backend");
    }
    out
}

fn full_difference(a: &RenderResult, b: &RenderResult) -> Vec<String> {
    let mut out: Vec<String> = picture_difference(a, b)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if a.output.diagnostics != b.output.diagnostics {
        out.push(format!(
            "diagnostics {:?} != {:?}",
            brief(&a.output.diagnostics),
            brief(&b.output.diagnostics)
        ));
    }
    if a.artifact != b.artifact {
        out.push(format!("artifact {:?} != {:?}", a.artifact, b.artifact));
    }
    out
}

pub fn brief(diags: &[CapabilityDiagnostic]) -> Vec<String> {
    let mut out: Vec<String> = diags
        .iter()
        .take(6)
        .map(|d| {
            format!(
                "{}:{}",
                d.code,
                d.message.chars().take(160).collect::<String>()
            )
        })
        .collect();
    if diags.len() > 6 {
        out.push(format!("... {} in all", diags.len()));
    }
    out
}

/// Cases of one test; every failure is kept so that one run reports them all.
#[derive(Default)]
pub struct Tally {
    pub config: DesignEngineConfig,
    cases: usize,
    stored: usize,
    hits: usize,
    failures: Vec<String>,
}

impl Tally {
    /// Off, first store and a hit from a new engine; returns the uncached result.
    pub fn case(
        &mut self,
        label: &str,
        root: &Path,
        file: &str,
        target: Option<&str>,
        req: &RenderRequest,
    ) -> Option<RenderResult> {
        self.cases += 1;
        clear_entries(root);
        let open = || DesignEngine::with_config(root, self.config.clone()).expect("engine");
        let first = open();
        if (file.ends_with(".akdesign") || file == "akdesign.toml")
            && let Err(err) =
                first.compile_to_fig(file, req.overlay.as_ref(), req.viewport.as_ref())
        {
            self.failures
                .push(format!("{label}: compile failed: {err}"));
            return None;
        }
        let run = |e: &DesignEngine, r: &RenderRequest| {
            e.render(file, target, r)
                .map_err(|err| format!("{label}: render failed: {err}"))
        };
        let results = run(&first, &off(req)).and_then(|a| {
            let b = run(&first, req)?;
            let c = run(&open(), req)?;
            Ok((a, b, c))
        });
        let (uncached, stored, hit) = match results {
            Ok(all) => all,
            Err(err) => {
                self.failures.push(err);
                return None;
            }
        };
        if uncached.list_cache != ListCacheStatus::Off {
            self.failures
                .push(format!("{label}: Off run says {:?}", uncached.list_cache));
        }
        if stored.list_cache == ListCacheStatus::Stored {
            self.stored += 1;
        } else {
            self.failures.push(format!(
                "{label}: first run is {:?}, not Stored: {:?}",
                stored.list_cache,
                brief(&stored.output.diagnostics)
            ));
        }
        if hit.list_cache == ListCacheStatus::Hit {
            self.hits += 1;
        } else {
            self.failures.push(format!(
                "{label}: second run is {:?}, not Hit: {:?}",
                hit.list_cache,
                brief(&hit.output.diagnostics)
            ));
        }
        for (name, other) in [("stored", &stored), ("hit", &hit)] {
            let diff = full_difference(&uncached, other);
            if !diff.is_empty() {
                self.failures
                    .push(format!("{label}: off vs {name}: {}", diff.join(", ")));
            }
        }
        Some(uncached)
    }

    pub fn fail(&mut self, message: String) {
        self.failures.push(message);
    }

    pub fn finish(self, label: &str) {
        eprintln!(
            "EQUALITY {label}: cases={} stored={} hits={}",
            self.cases, self.stored, self.hits
        );
        assert!(
            self.failures.is_empty(),
            "{label}: {} cases, {} failures:\n{}",
            self.cases,
            self.failures.len(),
            self.failures.join("\n")
        );
    }
}
