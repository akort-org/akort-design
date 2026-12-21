#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::sync::Mutex;

#[cfg(unix)]
use akort_design::error::{DesignError, DesignResult};
#[cfg(unix)]
use akort_design::ir::{ParityManifest, ParityReport, PixelDiffReport};
use akort_design::ir::{ParityTarget, RgbaImage, ViewportSpec};
use akort_design::limits::ReservationHandle;
use akort_design::raster::encode_rgba_png_deterministic;
#[cfg(unix)]
use akort_design::traits::RenderAndCompare;

pub(crate) fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let pixel_count = (width as usize) * (height as usize);
    let mut pixels = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        pixels.extend_from_slice(&rgba);
    }
    let image = RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::default(),
    };
    encode_rgba_png_deterministic(&image).expect("encode deterministic RGBA PNG")
}

#[cfg(unix)]
pub(crate) fn corrupt_idat_byte(png: &[u8]) -> Vec<u8> {
    let mut corrupted = png.to_vec();
    let mut offset = 8;
    while offset + 8 <= corrupted.len() {
        let len = u32::from_be_bytes([
            corrupted[offset],
            corrupted[offset + 1],
            corrupted[offset + 2],
            corrupted[offset + 3],
        ]) as usize;
        let kind = &corrupted[offset + 4..offset + 8];
        if kind == b"IDAT" && len > 0 {
            corrupted[offset + 8] ^= 0xFF;
            return corrupted;
        }
        offset += 12 + len;
    }
    panic!("PNG test fixture did not contain a non-empty IDAT chunk");
}

#[cfg(unix)]
pub(crate) fn corrupt_idat_with_valid_crc(png: &[u8]) -> Vec<u8> {
    let mut corrupted = png.to_vec();
    let mut offset = 8;
    while offset + 8 <= corrupted.len() {
        let len = u32::from_be_bytes([
            corrupted[offset],
            corrupted[offset + 1],
            corrupted[offset + 2],
            corrupted[offset + 3],
        ]) as usize;
        let kind = &corrupted[offset + 4..offset + 8];
        if kind == b"IDAT" && len > 0 {
            corrupted[offset + 8] ^= 0xFF;
            let crc = crc32fast::hash(&corrupted[offset + 4..offset + 8 + len]);
            corrupted[offset + 8 + len..offset + 12 + len].copy_from_slice(&crc.to_be_bytes());
            return corrupted;
        }
        offset += 12 + len;
    }
    panic!("PNG test fixture did not contain a non-empty IDAT chunk");
}

pub(crate) fn make_target(
    name: &str,
    source: &str,
    target_png: &str,
    w: u32,
    h: u32,
) -> ParityTarget {
    ParityTarget {
        name: name.to_owned(),
        source: source.to_owned(),
        viewport: Some(ViewportSpec {
            name: None,
            width: w,
            height: h,
            scale: 1.0,
        }),
        target_png: Some(target_png.to_owned()),
        ..Default::default()
    }
}

#[cfg(unix)]
pub(crate) fn single_manifest(
    name: &str,
    source: &str,
    target_png: &str,
    w: u32,
    h: u32,
) -> ParityManifest {
    ParityManifest {
        targets: vec![make_target(name, source, target_png, w, h)],
    }
}

#[cfg(unix)]
pub(crate) struct MockRenderer {
    responses: Mutex<BTreeMap<String, DesignResult<ParityReport>>>,
    calls: Mutex<Vec<String>>,
}

#[cfg(unix)]
impl MockRenderer {
    pub(crate) fn new(entries: Vec<(&str, DesignResult<ParityReport>)>) -> Self {
        let mut responses = BTreeMap::new();
        for (name, res) in entries {
            responses.insert(name.to_owned(), res);
        }
        Self {
            responses: Mutex::new(responses),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock calls").clone()
    }
}

#[cfg(unix)]
impl RenderAndCompare for MockRenderer {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        self.calls
            .lock()
            .expect("lock calls")
            .push(target.name.clone());
        let mut map = self.responses.lock().expect("lock responses");
        map.remove(&target.name).unwrap_or_else(|| {
            Err(DesignError::NotFound(format!(
                "no mock response for target `{}`",
                target.name
            )))
        })
    }
}

#[cfg(unix)]
pub(crate) fn mock_diff_report(
    name: &str,
    passed: bool,
    width: u32,
    height: u32,
    changed_pixels: u64,
    ssim: f64,
    diff_png: Option<Vec<u8>>,
) -> ParityReport {
    let total_pixels = u64::from(width) * u64::from(height);
    let diff_pct = if total_pixels == 0 {
        0.0
    } else {
        (changed_pixels as f64 / total_pixels as f64) * 100.0
    };
    ParityReport {
        target_name: name.to_owned(),
        passed,
        diff: Some(PixelDiffReport {
            width,
            height,
            total_pixels,
            changed_pixels,
            diff_pct,
            ssim,
            diff_png,
            budget_guard: ReservationHandle::default(),
        }),
        compiled_fig_path: Some(format!(".akort/cache/{name}.fig")),
        compiled_fig_sha256: Some("a".repeat(64)),
        diagnostics: Vec::new(),
        backend_used: None,
    }
}

#[cfg(unix)]
pub(crate) fn single_diff_mock(
    name: &str,
    passed: bool,
    width: u32,
    height: u32,
    changed_pixels: u64,
    ssim: f64,
    diff_png: Option<Vec<u8>>,
) -> MockRenderer {
    MockRenderer::new(vec![(
        name,
        Ok(mock_diff_report(
            name,
            passed,
            width,
            height,
            changed_pixels,
            ssim,
            diff_png,
        )),
    )])
}

#[cfg(unix)]
pub(crate) fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::process::ExitStatus {
    let mut child = cmd.spawn().expect("spawn command");
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll child status") {
            return status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("command timed out after {timeout:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
