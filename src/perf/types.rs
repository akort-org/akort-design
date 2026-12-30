//! Public report, stage, op, counter, cache, and trace event types for the in-engine profiler.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Coarse grouping of pipeline stages for waterfall and summary views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageCategory {
    Ingest,
    Layout,
    Cache,
    Gpu,
    Cpu,
    Output,
}

impl StageCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Layout => "layout",
            Self::Cache => "cache",
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
            Self::Output => "output",
        }
    }
}

impl fmt::Display for StageCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Pipeline stages instrumented by the in-engine profiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    FileRead,
    FigZipOpen,
    KiwiDecode,
    AkdParse,
    LinkGraph,
    FontDbInit,
    TaffyLayout,
    TextShape,
    GlyphOutline,
    CacheKeyHash,
    CacheDlRead,
    FigEncode,
    DisplayListRecord,
    CacheDlWrite,
    ImageDecode,
    GpuInitWait,
    GpuAdapterInit,
    GpuDeviceInit,
    GpuPipelineCompile,
    GpuUpload,
    GpuEncode,
    GpuSubmitWait,
    GpuReadback,
    CpuReplay,
    PngEncode,
    SvgEmit,
    FileWrite,
}

impl Stage {
    pub const COUNT: usize = 27;

    pub const ALL: [Self; Self::COUNT] = [
        Self::FileRead,
        Self::FigZipOpen,
        Self::KiwiDecode,
        Self::AkdParse,
        Self::LinkGraph,
        Self::FontDbInit,
        Self::TaffyLayout,
        Self::TextShape,
        Self::GlyphOutline,
        Self::CacheKeyHash,
        Self::CacheDlRead,
        Self::FigEncode,
        Self::DisplayListRecord,
        Self::CacheDlWrite,
        Self::ImageDecode,
        Self::GpuInitWait,
        Self::GpuAdapterInit,
        Self::GpuDeviceInit,
        Self::GpuPipelineCompile,
        Self::GpuUpload,
        Self::GpuEncode,
        Self::GpuSubmitWait,
        Self::GpuReadback,
        Self::CpuReplay,
        Self::PngEncode,
        Self::SvgEmit,
        Self::FileWrite,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FileRead => "file_read",
            Self::FigZipOpen => "fig_zip_open",
            Self::KiwiDecode => "kiwi_decode",
            Self::AkdParse => "akd_parse",
            Self::LinkGraph => "link_graph",
            Self::FontDbInit => "font_db_init",
            Self::TaffyLayout => "taffy_layout",
            Self::TextShape => "text_shape",
            Self::GlyphOutline => "glyph_outline",
            Self::CacheKeyHash => "cache_key_hash",
            Self::CacheDlRead => "cache_dl_read",
            Self::FigEncode => "fig_encode",
            Self::DisplayListRecord => "display_list_record",
            Self::CacheDlWrite => "cache_dl_write",
            Self::ImageDecode => "image_decode",
            Self::GpuInitWait => "gpu_init_wait",
            Self::GpuAdapterInit => "gpu_adapter_init",
            Self::GpuDeviceInit => "gpu_device_init",
            Self::GpuPipelineCompile => "gpu_pipeline_compile",
            Self::GpuUpload => "gpu_upload",
            Self::GpuEncode => "gpu_encode",
            Self::GpuSubmitWait => "gpu_submit_wait",
            Self::GpuReadback => "gpu_readback",
            Self::CpuReplay => "cpu_replay",
            Self::PngEncode => "png_encode",
            Self::SvgEmit => "svg_emit",
            Self::FileWrite => "file_write",
        }
    }

    pub const fn category(self) -> StageCategory {
        match self {
            Self::FileRead
            | Self::FigZipOpen
            | Self::KiwiDecode
            | Self::AkdParse
            | Self::LinkGraph
            | Self::ImageDecode => StageCategory::Ingest,
            Self::FontDbInit | Self::TaffyLayout | Self::TextShape | Self::GlyphOutline => {
                StageCategory::Layout
            }
            Self::CacheKeyHash | Self::CacheDlRead | Self::FigEncode | Self::CacheDlWrite => {
                StageCategory::Cache
            }
            Self::GpuInitWait
            | Self::GpuAdapterInit
            | Self::GpuDeviceInit
            | Self::GpuPipelineCompile
            | Self::GpuUpload
            | Self::GpuEncode
            | Self::GpuSubmitWait
            | Self::GpuReadback => StageCategory::Gpu,
            Self::DisplayListRecord | Self::CpuReplay => StageCategory::Cpu,
            Self::PngEncode | Self::SvgEmit | Self::FileWrite => StageCategory::Output,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Raster paint operations timed independently of pipeline stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaintOp {
    Fill,
    Stroke,
    Blur,
    BackdropBlur,
    Glass,
    Noise,
    Shadow,
    Mask,
    Image,
}

impl PaintOp {
    pub const COUNT: usize = 9;

    pub const ALL: [Self; Self::COUNT] = [
        Self::Fill,
        Self::Stroke,
        Self::Blur,
        Self::BackdropBlur,
        Self::Glass,
        Self::Noise,
        Self::Shadow,
        Self::Mask,
        Self::Image,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Stroke => "stroke",
            Self::Blur => "blur",
            Self::BackdropBlur => "backdrop_blur",
            Self::Glass => "glass",
            Self::Noise => "noise",
            Self::Shadow => "shadow",
            Self::Mask => "mask",
            Self::Image => "image",
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for PaintOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Numeric counters recorded during a profiling session (`Peak*` take the max, others add).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Counter {
    DisplayListCommands,
    TexturesUploaded,
    TextureUploadBytes,
    BufferUploadBytes,
    PipelinesCompiled,
    GpuSubmissions,
    PeakSurfaces,
    PeakVramBytes,
    PeakRequestBytes,
}

impl Counter {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisplayListCommands => "display_list_commands",
            Self::TexturesUploaded => "textures_uploaded",
            Self::TextureUploadBytes => "texture_upload_bytes",
            Self::BufferUploadBytes => "buffer_upload_bytes",
            Self::PipelinesCompiled => "pipelines_compiled",
            Self::GpuSubmissions => "gpu_submissions",
            Self::PeakSurfaces => "peak_surfaces",
            Self::PeakVramBytes => "peak_vram_bytes",
            Self::PeakRequestBytes => "peak_request_bytes",
        }
    }
}

impl fmt::Display for Counter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Display-list cache outcome observed for a profiled render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheOutcome {
    Hit,
    Miss,
    Bypass,
    Mixed,
}

impl CacheOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
            Self::Bypass => "bypass",
            Self::Mixed => "mixed",
        }
    }
}

impl fmt::Display for CacheOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Aggregated counters collected over a profiling session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCounters {
    pub display_list_commands: u64,
    pub textures_uploaded: u64,
    pub texture_upload_bytes: u64,
    pub buffer_upload_bytes: u64,
    pub pipelines_compiled: u64,
    pub gpu_submissions: u64,
    pub peak_surfaces: u64,
    pub peak_vram_bytes: u64,
    pub peak_request_bytes: u64,
    #[serde(default)]
    pub cache_hits: u64,
    #[serde(default)]
    pub cache_misses: u64,
    #[serde(default)]
    pub cache_bypasses: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl ProfileCounters {
    pub(crate) fn record(&mut self, counter: Counter, value: u64) {
        match counter {
            Counter::DisplayListCommands => {
                self.display_list_commands = self.display_list_commands.saturating_add(value);
            }
            Counter::TexturesUploaded => {
                self.textures_uploaded = self.textures_uploaded.saturating_add(value);
            }
            Counter::TextureUploadBytes => {
                self.texture_upload_bytes = self.texture_upload_bytes.saturating_add(value);
            }
            Counter::BufferUploadBytes => {
                self.buffer_upload_bytes = self.buffer_upload_bytes.saturating_add(value);
            }
            Counter::PipelinesCompiled => {
                self.pipelines_compiled = self.pipelines_compiled.saturating_add(value);
            }
            Counter::GpuSubmissions => {
                self.gpu_submissions = self.gpu_submissions.saturating_add(value);
            }
            Counter::PeakSurfaces => self.peak_surfaces = self.peak_surfaces.max(value),
            Counter::PeakVramBytes => self.peak_vram_bytes = self.peak_vram_bytes.max(value),
            Counter::PeakRequestBytes => {
                self.peak_request_bytes = self.peak_request_bytes.max(value);
            }
        }
    }
}

/// Aggregated timing statistics for one pipeline stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageStat {
    pub stage: Stage,
    pub category: StageCategory,
    pub count: u64,
    pub start_ms: f64,
    pub total_ms: f64,
    pub self_ms: f64,
}

/// Aggregated timing statistics for one paint operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpStat {
    pub op: PaintOp,
    pub count: u64,
    pub total_ms: f64,
    pub self_ms: f64,
}

/// One GPU timestamped pass measured by hardware queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuPass {
    pub label: String,
    /// Since the session started: the frame's CPU start plus the GPU offset within the frame.
    pub start_us: f64,
    pub duration_us: f64,
}

/// Diagnostic note describing unmeasured or capped profiling data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileNote {
    pub code: String,
    pub message: String,
}

/// Kind of trace event recorded for Chrome trace export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileEventKind {
    Stage(Stage),
    Op(PaintOp),
}

/// One timestamped span or op event retained for trace rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileEvent {
    pub kind: ProfileEventKind,
    pub tid: u32,
    pub start_us: f64,
    pub duration_us: f64,
}

/// Metadata for a thread that contributed to a profiling session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadInfo {
    pub tid: u32,
    pub name: String,
}

/// Complete profiling report produced when a [`super::ProfileSession`] finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileReport {
    pub label: String,
    pub wall_ms: f64,
    #[serde(default)]
    pub unattributed_ms: f64,
    pub stages: Vec<StageStat>,
    pub ops: Vec<OpStat>,
    pub gpu_passes: Vec<GpuPass>,
    pub counters: ProfileCounters,
    pub cache: Option<CacheOutcome>,
    pub notes: Vec<ProfileNote>,
    #[serde(skip)]
    pub events: Vec<ProfileEvent>,
    #[serde(skip)]
    pub threads: Vec<ThreadInfo>,
}
