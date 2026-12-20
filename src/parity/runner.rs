use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::io::Cursor;
use std::str::FromStr;

use image::{
    ColorType, DynamicImage, ImageDecoder as _, ImageError, ImageFormat, ImageReader, Limits,
};
use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    DiffOptions, ParityManifest, ParityReport, ParityTarget, PixelDiffReport, RgbaImage,
    normalize_f64,
};
use crate::limits::{
    ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MAX_IMAGE_ENCODED_BYTES,
    RequestMemoryBudget, ReservationHandle, estimate_image_decode_scratch_bytes,
};
use crate::parity::manifest::{
    LoadedParityManifest, SSIM_CHECK_DISABLED, load_parity_manifest, validate_parity_manifest,
    validate_parity_target,
};
use crate::traits::RenderAndCompare;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_MIN_IHDR_LEN: usize = 24;
const PNG_IHDR_CHUNK_LEN: u32 = 13;
const DIFF_PCT_TOLERANCE: f64 = 1e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ParityEngine {
    #[default]
    Rust,
    OpenPencil,
}

impl fmt::Display for ParityEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rust => f.write_str("rust"),
            Self::OpenPencil => f.write_str("openpencil"),
        }
    }
}

impl FromStr for ParityEngine {
    type Err = DesignError;

    fn from_str(s: &str) -> DesignResult<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rust" | "pure-rust" => Ok(Self::Rust),
            "openpencil" | "open-pencil" => Ok(Self::OpenPencil),
            other => Err(DesignError::InvalidParams(format!(
                "invalid parity engine `{other}`: expected `rust` or `openpencil`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPencilConfig {
    pub bin: Option<String>,
    pub font_dir: Option<String>,
    pub font_policy: String,
    pub timeout_secs: u64,
}

impl Default for OpenPencilConfig {
    fn default() -> Self {
        Self {
            bin: None,
            font_dir: None,
            font_policy: "strict".to_owned(),
            timeout_secs: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ParityRunOptions {
    pub engine: ParityEngine,
    pub openpencil: Option<OpenPencilConfig>,
    #[serde(default)]
    pub target_filter: Vec<String>,
    #[serde(default)]
    pub max_diff_pct_override: Option<f64>,
    #[serde(default)]
    pub color_threshold_override: Option<f32>,
    #[serde(default)]
    pub min_ssim_override: Option<f64>,
    #[serde(default)]
    pub ignore_aa_override: Option<bool>,
    #[serde(default)]
    pub scale_override: Option<f32>,
    #[serde(default)]
    pub fail_fast: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParityTargetResult {
    pub target_name: String,
    pub source: String,
    pub passed: bool,
    pub max_diff_pct: f64,
    pub color_threshold: f32,
    pub min_ssim: f64,
    pub ignore_aa: bool,
    pub scale: f32,
    pub report: ParityReport,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParitySuiteReport {
    pub engine: ParityEngine,
    pub manifest_path: Option<String>,
    pub total_targets: usize,
    pub passed_count: usize,
    pub failed_count: usize,
    pub passed: bool,
    pub results: Vec<ParityTargetResult>,
}

impl ParitySuiteReport {
    pub fn ensure_passed(&self) -> DesignResult<()> {
        if self.total_targets == 0 {
            return Err(DesignError::Validation(
                "parity suite executed zero targets".to_owned(),
            ));
        }
        if !self.passed || self.failed_count > 0 {
            let failed_names: Vec<&str> = self
                .results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| r.target_name.as_str())
                .collect();
            return Err(DesignError::Validation(format!(
                "parity suite failed ({}/{} failed: {})",
                self.failed_count,
                self.total_targets,
                failed_names.join(", ")
            )));
        }
        Ok(())
    }

    pub fn exit_code(&self) -> i32 {
        if self.passed { 0 } else { 1 }
    }

    pub fn to_json(&self) -> DesignResult<String> {
        serde_json::to_string(self).map_err(|err| {
            DesignError::Internal(format!("failed to serialize parity report: {err}"))
        })
    }

    pub fn to_json_pretty(&self) -> DesignResult<String> {
        serde_json::to_string_pretty(self).map_err(|err| {
            DesignError::Internal(format!("failed to serialize parity report: {err}"))
        })
    }

    pub fn format_table(&self) -> String {
        let headers = [
            "TARGET", "SIZE", "DIFF %", "MAX %", "SSIM", "MIN SSIM", "STATUS", "DETAILS",
        ];
        let mut widths = headers.map(str::len);
        let mut rows = Vec::with_capacity(self.results.len());

        for result in &self.results {
            let (size, diff_pct, ssim) = match &result.report.diff {
                Some(diff) => (
                    format!("{}x{}", diff.width, diff.height),
                    format!("{:.3}%", diff.diff_pct),
                    format!("{:.4}", diff.ssim),
                ),
                None => ("-".to_owned(), "-".to_owned(), "-".to_owned()),
            };
            let max_pct = format!("{:.3}%", result.max_diff_pct);
            let min_ssim = if result.min_ssim <= SSIM_CHECK_DISABLED {
                "off".to_owned()
            } else {
                format!("{:.4}", result.min_ssim)
            };
            let status = if result.passed { "PASS" } else { "FAIL" }.to_owned();
            let details = if result.failure_reasons.is_empty() {
                "-".to_owned()
            } else {
                result.failure_reasons.join("; ")
            };
            let row = [
                result.target_name.clone(),
                size,
                diff_pct,
                max_pct,
                ssim,
                min_ssim,
                status,
                details,
            ];
            for (width, cell) in widths.iter_mut().zip(&row) {
                *width = (*width).max(cell.len());
            }
            rows.push(row);
        }

        let mut out = String::new();
        let format_row = |buf: &mut String, cols: &[&str; 8]| {
            for (idx, (col, width)) in cols.iter().zip(widths.iter()).enumerate() {
                if idx > 0 {
                    buf.push_str(" | ");
                }
                let _ = write!(buf, "{col:<width$}");
            }
            buf.push('\n');
        };

        format_row(&mut out, &headers);
        for (idx, width) in widths.iter().enumerate() {
            if idx > 0 {
                out.push_str("-+-");
            }
            for _ in 0..*width {
                out.push('-');
            }
        }
        out.push('\n');

        for row in &rows {
            let refs = [
                row[0].as_str(),
                row[1].as_str(),
                row[2].as_str(),
                row[3].as_str(),
                row[4].as_str(),
                row[5].as_str(),
                row[6].as_str(),
                row[7].as_str(),
            ];
            format_row(&mut out, &refs);
        }

        let overall = if self.passed { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "Summary: engine={} passed={}/{} failed={} status={overall}",
            self.engine, self.passed_count, self.total_targets, self.failed_count
        );
        out
    }
}

pub struct ParityRunner<'a> {
    fs: &'a dyn WorkspaceFs,
    rust_renderer: &'a dyn RenderAndCompare,
    openpencil_renderer: Option<&'a dyn RenderAndCompare>,
}

impl<'a> ParityRunner<'a> {
    pub fn new(fs: &'a dyn WorkspaceFs, renderer: &'a dyn RenderAndCompare) -> Self {
        Self {
            fs,
            rust_renderer: renderer,
            openpencil_renderer: None,
        }
    }

    pub fn with_openpencil_renderer(mut self, renderer: &'a dyn RenderAndCompare) -> Self {
        self.openpencil_renderer = Some(renderer);
        self
    }

    pub fn load_manifest(&self, manifest_path: Option<&str>) -> DesignResult<LoadedParityManifest> {
        load_parity_manifest(self.fs, manifest_path)
    }

    pub fn run_manifest(
        &self,
        manifest: &ParityManifest,
        manifest_path: Option<&str>,
        opts: &ParityRunOptions,
    ) -> DesignResult<ParitySuiteReport> {
        validate_parity_manifest(manifest)?;
        validate_run_options(opts)?;
        let renderer = match opts.engine {
            ParityEngine::Rust => self.rust_renderer,
            ParityEngine::OpenPencil => self.openpencil_renderer.ok_or_else(|| {
                DesignError::UnsupportedFeature(
                    "ParityEngine::OpenPencil requested but no OpenPencil renderer is configured"
                        .to_owned(),
                )
            })?,
        };
        let selected = select_targets(manifest, &opts.target_filter)?;

        let mut results = Vec::with_capacity(selected.len());
        let mut passed_count = 0usize;
        let mut failed_count = 0usize;

        for target in selected {
            let mut effective = target.clone();
            apply_overrides(&mut effective, opts);
            effective.normalize();
            validate_parity_target(&effective)?;

            if !self.fs.exists(&effective.source)? {
                return Err(DesignError::NotFound(format!(
                    "target `{}`: source file `{}` not found",
                    effective.name, effective.source
                )));
            }
            if let Some(theme) = effective.theme.as_deref()
                && !self.fs.exists(theme)?
            {
                return Err(DesignError::NotFound(format!(
                    "target `{}`: theme file `{theme}` not found",
                    effective.name
                )));
            }

            let expected_dims = if let Some(png_path) = effective.target_png.as_deref() {
                let png_bytes = self.fs.read_bytes(png_path, MAX_IMAGE_ENCODED_BYTES)?;
                if png_bytes.is_empty() {
                    return Err(DesignError::Validation(format!(
                        "target `{}`: target PNG `{png_path}` is empty (0 bytes)",
                        effective.name
                    )));
                }
                let budget = RequestMemoryBudget::default();
                let decoded = decode_png_to_rgba(&png_bytes, &budget)?;
                let dims = (decoded.width, decoded.height);
                drop(decoded);
                Some(dims)
            } else {
                None
            };

            let mut report = renderer.render_and_compare(&effective)?;
            if report.target_name.is_empty() {
                report.target_name = effective.name.clone();
            } else if report.target_name != effective.name {
                return Err(DesignError::Internal(format!(
                    "renderer returned report for `{}` when executing target `{}`",
                    report.target_name, effective.name
                )));
            }

            let (diff_pct, ssim, diff_dims) = {
                let diff = report.diff.as_mut().ok_or_else(|| {
                    DesignError::Render(format!(
                        "target `{}`: renderer returned no pixel diff report",
                        effective.name
                    ))
                })?;
                diff.normalize();
                let exact_diff_pct = validate_diff_report(diff, &effective.name, true)?;
                (exact_diff_pct, diff.ssim, (diff.width, diff.height))
            };

            if let Some((pw, ph)) = expected_dims
                && diff_dims != (pw, ph)
            {
                return Err(DesignError::Validation(format!(
                    "target `{}`: rendered dimensions {}x{} do not match target PNG {}x{}",
                    effective.name, diff_dims.0, diff_dims.1, pw, ph
                )));
            }

            let mut failure_reasons = collect_threshold_failures(diff_pct, ssim, &effective);
            if !report.passed && failure_reasons.is_empty() {
                failure_reasons.push("renderer reported failure".to_owned());
            }
            let passed = report.passed && failure_reasons.is_empty();
            report.passed = passed;

            if passed {
                passed_count += 1;
            } else {
                failed_count += 1;
            }

            results.push(ParityTargetResult {
                target_name: effective.name,
                source: effective.source,
                passed,
                max_diff_pct: effective.max_diff_pct,
                color_threshold: effective.color_threshold,
                min_ssim: effective.min_ssim,
                ignore_aa: effective.ignore_aa,
                scale: effective.scale,
                report,
                failure_reasons,
            });

            if !passed && opts.fail_fast {
                break;
            }
        }

        let total_targets = results.len();
        let passed = total_targets > 0 && failed_count == 0;
        Ok(ParitySuiteReport {
            engine: opts.engine,
            manifest_path: manifest_path.map(str::to_owned),
            total_targets,
            passed_count,
            failed_count,
            passed,
            results,
        })
    }

    pub fn run_from_path(
        &self,
        manifest_path: Option<&str>,
        opts: &ParityRunOptions,
    ) -> DesignResult<ParitySuiteReport> {
        let loaded = self.load_manifest(manifest_path)?;
        self.run_manifest(&loaded.manifest, Some(&loaded.path), opts)
    }
}

pub fn run_parity(
    fs: &dyn WorkspaceFs,
    renderer: &dyn RenderAndCompare,
    manifest: &ParityManifest,
    opts: &ParityRunOptions,
) -> DesignResult<ParitySuiteReport> {
    ParityRunner::new(fs, renderer).run_manifest(manifest, None, opts)
}

pub fn run_parity_from_path(
    fs: &dyn WorkspaceFs,
    renderer: &dyn RenderAndCompare,
    manifest_path: Option<&str>,
    opts: &ParityRunOptions,
) -> DesignResult<ParitySuiteReport> {
    ParityRunner::new(fs, renderer).run_from_path(manifest_path, opts)
}

pub fn parse_png_dimensions(png_bytes: &[u8]) -> DesignResult<(u32, u32)> {
    if png_bytes.is_empty() {
        return Err(DesignError::Validation("PNG data is empty".to_owned()));
    }
    if png_bytes.len() < PNG_MIN_IHDR_LEN {
        return Err(DesignError::Validation(format!(
            "PNG data too short ({} bytes < {PNG_MIN_IHDR_LEN})",
            png_bytes.len()
        )));
    }
    if &png_bytes[..8] != PNG_SIGNATURE {
        return Err(DesignError::Validation("invalid PNG signature".to_owned()));
    }
    let ihdr_len = u32::from_be_bytes([png_bytes[8], png_bytes[9], png_bytes[10], png_bytes[11]]);
    if ihdr_len != PNG_IHDR_CHUNK_LEN {
        return Err(DesignError::Validation(format!(
            "invalid PNG IHDR length {ihdr_len} (expected {PNG_IHDR_CHUNK_LEN})"
        )));
    }
    if &png_bytes[12..16] != b"IHDR" {
        return Err(DesignError::Validation(
            "invalid PNG: first chunk is not IHDR".to_owned(),
        ));
    }
    let width = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let height = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    if width == 0 || height == 0 {
        return Err(DesignError::Validation(format!(
            "invalid PNG dimensions {width}x{height}: must be non-zero"
        )));
    }
    if width > MAX_IMAGE_EDGE || height > MAX_IMAGE_EDGE {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE",
            actual: u64::from(width.max(height)),
            max: u64::from(MAX_IMAGE_EDGE),
        });
    }
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|p| p.checked_mul(4));
    if decoded_bytes.is_none_or(|b| b > MAX_IMAGE_DECODED_BYTES as u64) {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            actual: decoded_bytes.unwrap_or(u64::MAX),
            max: MAX_IMAGE_DECODED_BYTES as u64,
        });
    }
    Ok((width, height))
}

pub fn validate_png_stream(png_bytes: &[u8]) -> DesignResult<(u32, u32)> {
    let dims = parse_png_dimensions(png_bytes)?;
    let mut offset = PNG_SIGNATURE.len();
    let mut chunk_idx = 0usize;
    let mut saw_idat = false;

    while offset < png_bytes.len() {
        let len_end = offset
            .checked_add(4)
            .ok_or_else(|| DesignError::Validation("PNG chunk offset overflow".to_owned()))?;
        let data_offset = offset
            .checked_add(8)
            .ok_or_else(|| DesignError::Validation("PNG chunk offset overflow".to_owned()))?;
        if data_offset > png_bytes.len() {
            return Err(DesignError::Validation(format!(
                "truncated PNG chunk header at offset {offset}"
            )));
        }
        let chunk_len = u32::from_be_bytes([
            png_bytes[offset],
            png_bytes[offset + 1],
            png_bytes[offset + 2],
            png_bytes[offset + 3],
        ]);
        let chunk_len_usize = usize::try_from(chunk_len)
            .map_err(|_| DesignError::Validation("PNG chunk length overflows usize".to_owned()))?;
        let crc_offset = data_offset
            .checked_add(chunk_len_usize)
            .ok_or_else(|| DesignError::Validation("PNG chunk length overflow".to_owned()))?;
        let next_offset = crc_offset
            .checked_add(4)
            .ok_or_else(|| DesignError::Validation("PNG chunk CRC offset overflow".to_owned()))?;
        if next_offset > png_bytes.len() {
            return Err(DesignError::Validation(format!(
                "truncated PNG chunk at offset {offset}: expected end {next_offset}, len {}",
                png_bytes.len()
            )));
        }

        let chunk_type = &png_bytes[len_end..data_offset];
        let stored_crc = u32::from_be_bytes([
            png_bytes[crc_offset],
            png_bytes[crc_offset + 1],
            png_bytes[crc_offset + 2],
            png_bytes[crc_offset + 3],
        ]);
        let computed_crc = crc32fast::hash(&png_bytes[len_end..crc_offset]);
        if computed_crc != stored_crc {
            return Err(DesignError::Validation(format!(
                "PNG CRC mismatch at offset {offset}: computed {computed_crc:#010x} != stored {stored_crc:#010x}"
            )));
        }

        if chunk_idx == 0 && chunk_type != b"IHDR" {
            return Err(DesignError::Validation(
                "invalid PNG: first chunk is not IHDR".to_owned(),
            ));
        }
        if chunk_idx > 0 && chunk_type == b"IHDR" {
            return Err(DesignError::Validation(
                "invalid PNG: duplicate IHDR chunk".to_owned(),
            ));
        }
        if chunk_type == b"IDAT" {
            saw_idat = true;
        }
        if chunk_type == b"IEND" {
            if chunk_len != 0 {
                return Err(DesignError::Validation(format!(
                    "invalid PNG: IEND chunk must be empty (got {chunk_len} bytes)"
                )));
            }
            if next_offset != png_bytes.len() {
                return Err(DesignError::Validation(format!(
                    "invalid PNG: trailing data after IEND ({} extra bytes)",
                    png_bytes.len() - next_offset
                )));
            }
            if !saw_idat {
                return Err(DesignError::Validation(
                    "invalid PNG: missing IDAT chunk".to_owned(),
                ));
            }
            return Ok(dims);
        }

        offset = next_offset;
        chunk_idx += 1;
    }

    Err(DesignError::Validation(
        "invalid PNG: missing IEND chunk".to_owned(),
    ))
}

fn build_image_limits(max_alloc: usize) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(u64::try_from(max_alloc).unwrap_or(u64::MAX));
    limits
}

fn map_image_err(err: ImageError, budget: &RequestMemoryBudget) -> DesignError {
    match err {
        ImageError::Limits(_) => DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        },
        other => DesignError::Validation(format!("PNG decode failed: {other}")),
    }
}

fn enforce_encoded_png_limit(png_bytes: &[u8]) -> DesignResult<()> {
    if png_bytes.len() > MAX_IMAGE_ENCODED_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual: png_bytes.len() as u64,
            max: MAX_IMAGE_ENCODED_BYTES as u64,
        });
    }
    Ok(())
}

fn decode_png_to_rgba_precharged(
    png_bytes: &[u8],
    encoded_precharged: bool,
    budget: &RequestMemoryBudget,
) -> DesignResult<RgbaImage> {
    enforce_encoded_png_limit(png_bytes)?;
    let (width, height) = validate_png_stream(png_bytes)?;
    let _encoded_res = if encoded_precharged {
        None
    } else {
        Some(budget.try_reserve(png_bytes.len())?)
    };

    let decoded_bytes =
        usize::try_from(u64::from(width) * u64::from(height) * 4).map_err(|_| {
            DesignError::LimitExceeded {
                limit: "MAX_IMAGE_DECODED_BYTES",
                actual: u64::MAX,
                max: MAX_IMAGE_DECODED_BYTES as u64,
            }
        })?;
    let scratch_bytes =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, width, height, png_bytes.len())
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    let mut res = budget.try_reserve(scratch_bytes)?;

    let mut reader = ImageReader::with_format(Cursor::new(png_bytes), ImageFormat::Png);
    reader.limits(build_image_limits(scratch_bytes));
    let decoder = reader
        .into_decoder()
        .map_err(|err| map_image_err(err, budget))?;
    let (dw, dh) = decoder.dimensions();
    if (dw, dh) != (width, height) {
        return Err(DesignError::Validation(format!(
            "PNG decoder dimensions {dw}x{dh} do not match IHDR {width}x{height}"
        )));
    }
    let native_bytes = usize::try_from(decoder.total_bytes()).unwrap_or(usize::MAX);
    if native_bytes > MAX_IMAGE_DECODED_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            actual: native_bytes as u64,
            max: MAX_IMAGE_DECODED_BYTES as u64,
        });
    }
    let conversion_extra = if decoder.color_type() == ColorType::Rgba8 {
        0
    } else {
        decoded_bytes
    };
    let live_peak = scratch_bytes
        .checked_add(native_bytes)
        .and_then(|v| v.checked_add(conversion_extra))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    res.resize(live_peak)?;

    let decoded = DynamicImage::from_decoder(decoder).map_err(|err| map_image_err(err, budget))?;
    if (decoded.width(), decoded.height()) != (width, height) {
        return Err(DesignError::Validation(format!(
            "decoded PNG dimensions {}x{} do not match IHDR {width}x{height}",
            decoded.width(),
            decoded.height()
        )));
    }
    let pixels = decoded.into_rgba8().into_raw();
    if pixels.len() != decoded_bytes {
        return Err(DesignError::Validation(format!(
            "decoded RGBA buffer length {} != expected {decoded_bytes}",
            pixels.len()
        )));
    }
    res.resize(decoded_bytes)?;
    Ok(RgbaImage {
        width,
        height,
        pixels,
        budget_guard: ReservationHandle::from_reservation(res),
    })
}

pub fn decode_png_to_rgba(
    png_bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<RgbaImage> {
    decode_png_to_rgba_precharged(png_bytes, false, budget)
}

fn reserve_encoded_pair(
    rendered_png: &[u8],
    target_png: &[u8],
    budget: &RequestMemoryBudget,
) -> DesignResult<crate::limits::MemoryReservation> {
    enforce_encoded_png_limit(rendered_png)?;
    enforce_encoded_png_limit(target_png)?;
    let encoded_total =
        rendered_png
            .len()
            .checked_add(target_png.len())
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
    budget.try_reserve(encoded_total)
}

fn finalize_png_comparison(
    mut diff: PixelDiffReport,
    expected_dims: (u32, u32),
    target: &ParityTarget,
) -> DesignResult<ParityReport> {
    diff.normalize();
    let exact_diff_pct = validate_diff_report(&mut diff, &target.name, false)?;
    if (diff.width, diff.height) != expected_dims {
        return Err(DesignError::Render(format!(
            "target `{}`: comparator returned dimensions {}x{} for {}x{} inputs",
            target.name, diff.width, diff.height, expected_dims.0, expected_dims.1
        )));
    }

    let diagnostics = collect_threshold_failures(exact_diff_pct, diff.ssim, target);
    let passed = diagnostics.is_empty();
    Ok(ParityReport {
        target_name: target.name.clone(),
        passed,
        diff: Some(diff),
        compiled_fig_path: None,
        compiled_fig_sha256: None,
        diagnostics,
    })
}

pub fn compare_png_bytes_with_budget(
    rendered_png: &[u8],
    target_png: &[u8],
    target: &ParityTarget,
    include_diff_image: bool,
    budget: &RequestMemoryBudget,
) -> DesignResult<ParityReport> {
    validate_parity_target(target)?;
    let _encoded_res = reserve_encoded_pair(rendered_png, target_png, budget)?;
    let rendered = decode_png_to_rgba_precharged(rendered_png, true, budget)?;
    let expected = decode_png_to_rgba_precharged(target_png, true, budget)?;
    if rendered.width != expected.width || rendered.height != expected.height {
        return Err(DesignError::InvalidParams(format!(
            "target `{}`: image dimensions mismatch: {}x{} vs {}x{}",
            target.name, rendered.width, rendered.height, expected.width, expected.height
        )));
    }

    let expected_dims = (rendered.width, rendered.height);
    let (diff, _bounds) = crate::raster::diff_rgba_with_bounds_precharged(
        &rendered,
        &expected,
        true,
        true,
        DiffOptions {
            threshold: target.color_threshold,
            ignore_aa: target.ignore_aa,
            include_diff_image,
        },
        budget,
    )?;
    drop(rendered);
    drop(expected);
    finalize_png_comparison(diff, expected_dims, target)
}

pub fn compare_png_bytes(
    rendered_png: &[u8],
    target_png: &[u8],
    target: &ParityTarget,
    include_diff_image: bool,
) -> DesignResult<ParityReport> {
    let budget = RequestMemoryBudget::default();
    compare_png_bytes_with_budget(
        rendered_png,
        target_png,
        target,
        include_diff_image,
        &budget,
    )
}

fn validate_trimmed_non_empty(value: &str, label: &str) -> DesignResult<()> {
    if value.is_empty() || value != value.trim() || value.contains('\0') {
        return Err(DesignError::InvalidParams(format!(
            "invalid {label} `{value}`: must be non-empty, trimmed, and free of NUL bytes"
        )));
    }
    Ok(())
}

fn validate_run_options(opts: &ParityRunOptions) -> DesignResult<()> {
    if opts.engine == ParityEngine::Rust && opts.openpencil.is_some() {
        return Err(DesignError::InvalidParams(
            "openpencil config cannot be supplied when engine is `rust`".to_owned(),
        ));
    }
    if let Some(cfg) = &opts.openpencil {
        if cfg.timeout_secs == 0 {
            return Err(DesignError::InvalidParams(
                "openpencil timeout_secs must be > 0".to_owned(),
            ));
        }
        if !matches!(cfg.font_policy.as_str(), "strict" | "warn" | "allow") {
            return Err(DesignError::InvalidParams(format!(
                "invalid openpencil font_policy `{}`: expected `strict`, `warn`, or `allow`",
                cfg.font_policy
            )));
        }
        if let Some(bin) = cfg.bin.as_deref() {
            validate_trimmed_non_empty(bin, "openpencil.bin")?;
        }
        if let Some(font_dir) = cfg.font_dir.as_deref() {
            validate_trimmed_non_empty(font_dir, "openpencil.font_dir")?;
        }
    }
    if let Some(scale) = opts.scale_override
        && (!scale.is_finite() || scale <= 0.0)
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid scale_override {scale}: expected finite value > 0.0"
        )));
    }
    if let Some(max_diff_pct) = opts.max_diff_pct_override
        && (!max_diff_pct.is_finite() || !(0.0..=100.0).contains(&max_diff_pct))
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid max_diff_pct_override {max_diff_pct}: expected finite value in 0.0..=100.0"
        )));
    }
    if let Some(color_threshold) = opts.color_threshold_override
        && (!color_threshold.is_finite() || !(0.0..=1.0).contains(&color_threshold))
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid color_threshold_override {color_threshold}: expected finite value in 0.0..=1.0"
        )));
    }
    if let Some(min_ssim) = opts.min_ssim_override
        && (!min_ssim.is_finite() || !(0.0..=1.0).contains(&min_ssim))
    {
        return Err(DesignError::InvalidParams(format!(
            "invalid min_ssim_override {min_ssim}: expected finite value in 0.0..=1.0"
        )));
    }
    for name in &opts.target_filter {
        validate_trimmed_non_empty(name, "target_filter entry")?;
    }
    Ok(())
}

fn select_targets<'a>(
    manifest: &'a ParityManifest,
    filter: &[String],
) -> DesignResult<Vec<&'a ParityTarget>> {
    if filter.is_empty() {
        return Ok(manifest.targets.iter().collect());
    }
    let available: BTreeSet<&str> = manifest.targets.iter().map(|t| t.name.as_str()).collect();
    let mut requested = BTreeSet::new();
    let mut missing = Vec::new();
    for name in filter {
        if !available.contains(name.as_str()) {
            missing.push(name.as_str());
        } else {
            requested.insert(name.as_str());
        }
    }
    if !missing.is_empty() {
        return Err(DesignError::NotFound(format!(
            "requested parity target(s) not found: {}",
            missing.join(", ")
        )));
    }
    let selected: Vec<&ParityTarget> = manifest
        .targets
        .iter()
        .filter(|t| requested.contains(t.name.as_str()))
        .collect();
    if selected.is_empty() {
        return Err(DesignError::NotFound(
            "no parity targets matched target_filter".to_owned(),
        ));
    }
    Ok(selected)
}

fn apply_overrides(target: &mut ParityTarget, opts: &ParityRunOptions) {
    if let Some(scale) = opts.scale_override {
        target.scale = scale;
        if let Some(vp) = &mut target.viewport {
            vp.scale = scale;
        }
    }
    if let Some(max_diff_pct) = opts.max_diff_pct_override {
        target.max_diff_pct = max_diff_pct;
    }
    if let Some(color_threshold) = opts.color_threshold_override {
        target.color_threshold = color_threshold;
    }
    if let Some(min_ssim) = opts.min_ssim_override {
        target.min_ssim = min_ssim;
    }
    if let Some(ignore_aa) = opts.ignore_aa_override {
        target.ignore_aa = ignore_aa;
    }
}

fn validate_diff_report(
    diff: &mut PixelDiffReport,
    target_name: &str,
    decode_diff_png: bool,
) -> DesignResult<f64> {
    if diff.width == 0 || diff.height == 0 || diff.total_pixels == 0 {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: invalid pixel diff dimensions {}x{} (total_pixels={})",
            diff.width, diff.height, diff.total_pixels
        )));
    }
    let expected_pixels = u64::from(diff.width) * u64::from(diff.height);
    if diff.total_pixels != expected_pixels {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: diff total_pixels {} != {}x{} ({expected_pixels})",
            diff.total_pixels, diff.width, diff.height
        )));
    }
    if diff.changed_pixels > diff.total_pixels {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: diff changed_pixels {} > total_pixels {}",
            diff.changed_pixels, diff.total_pixels
        )));
    }
    if !diff.diff_pct.is_finite() || !(0.0..=100.0).contains(&diff.diff_pct) {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: diff_pct {} must be finite and within 0.0..=100.0",
            diff.diff_pct
        )));
    }
    if !diff.ssim.is_finite() || !(-1.0..=1.0).contains(&diff.ssim) {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: ssim {} must be finite and within -1.0..=1.0",
            diff.ssim
        )));
    }
    let exact_diff_pct = (diff.changed_pixels as f64 / diff.total_pixels as f64) * 100.0;
    if (diff.diff_pct - exact_diff_pct).abs() > DIFF_PCT_TOLERANCE {
        return Err(DesignError::Render(format!(
            "target `{target_name}`: diff_pct {} does not match changed_pixels/total_pixels ({exact_diff_pct})",
            diff.diff_pct
        )));
    }
    if let Some(diff_png) = diff.diff_png.as_deref() {
        let (png_w, png_h) = if decode_diff_png {
            let diff_budget = RequestMemoryBudget::default();
            let decoded = decode_png_to_rgba(diff_png, &diff_budget).map_err(|err| {
                DesignError::Render(format!("target `{target_name}`: invalid diff_png: {err}"))
            })?;
            let dims = (decoded.width, decoded.height);
            drop(decoded);
            dims
        } else {
            validate_png_stream(diff_png).map_err(|err| {
                DesignError::Render(format!("target `{target_name}`: invalid diff_png: {err}"))
            })?
        };
        if (png_w, png_h) != (diff.width, diff.height) {
            return Err(DesignError::Render(format!(
                "target `{target_name}`: diff_png dimensions {png_w}x{png_h} do not match diff report {}x{}",
                diff.width, diff.height
            )));
        }
    }
    diff.diff_pct = normalize_f64(exact_diff_pct);
    Ok(exact_diff_pct)
}

fn collect_threshold_failures(diff_pct: f64, ssim: f64, target: &ParityTarget) -> Vec<String> {
    let mut reasons = Vec::new();
    if diff_pct > target.max_diff_pct {
        reasons.push(format!(
            "diff_pct {diff_pct:.3}% exceeded max {:.3}%",
            target.max_diff_pct
        ));
    }
    if target.min_ssim > SSIM_CHECK_DISABLED && ssim < target.min_ssim {
        reasons.push(format!("ssim {ssim:.4} below min {:.4}", target.min_ssim));
    }
    reasons
}
