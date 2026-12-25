use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use akort_design::assets::WorkspaceAssetStore;
use akort_design::engine::compute_invalidation_closure;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, BlurLook, NodeId, PreparedRenderData, RenderBackend, ResolvedRenderBackend,
    ResolvedView,
};
use akort_design::kiwi::import_fig_with_budget_and_limits;
use akort_design::limits::DesignLimits;
use akort_design::parity::{compare_png_bytes_with_budget, decode_png_to_rgba};
use akort_design::raster::display_list::DisplayList;
use akort_design::raster::{
    RasterOptions, RasterOutput, Rasterizer, encode_rgba_png_deterministic_budgeted,
};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

use crate::goldens::FIGMA_GOLDEN_TOTAL_PIXELS;
use crate::harness::{
    SUNRISE_PEAK_CEILING_BYTES, changed_rgba_pngs, parity_target, require_sunrise_fig,
    resolve_doc_pages, sunrise_budget, sunrise_required,
};

const EXPECTED_GOLDENS: usize = 9;
const EXPECTED_SCREENS: usize = 36;
/// Total over all goldens for GPU replay, execution and readback.
const MAX_TOTAL_GPU_MS: f64 = 500.0;
const TIMING_RUNS: usize = 3;
const FOUNDATIONS_NODE: &str = "31:66";
const SCREENS_PAGE: &str = "3:4";
const SOFTWARE_ADAPTER: &str = "GpuSoftwareAdapter";
const SUPERSAMPLE_FALLBACK: &str = "GpuSupersampleFallback";

/// Same table as `goldens.rs`; change both together.
type FigmaGolden = (&'static str, &'static str, &'static str, (u32, u32));

const D1280: (u32, u32) = (1280, 800);

const FIGMA_1X_GOLDENS: &[FigmaGolden] = &[
    ("Foundations", "31:66", "Foundations_1x.png", (1194, 1499)),
    (
        "Collection page",
        "22:3716",
        "1x/Collection page.png",
        D1280,
    ),
    (
        "Settings · Appearance",
        "27:5351",
        "1x/Settings · Appearance.png",
        D1280,
    ),
    (
        "Settings · Storage",
        "27:5596",
        "1x/Settings · Storage.png",
        D1280,
    ),
    ("Profile · Logs", "20:1210", "1x/Profile · Logs.png", D1280),
    ("Profile · Mods", "17:46", "1x/Profile · Mods.png", D1280),
    (
        "Discover · Mods",
        "21:1704",
        "1x/Discover · Mods.png",
        D1280,
    ),
    (
        "Server · Overview",
        "25:4330",
        "1x/Server · Overview.png",
        D1280,
    ),
    ("Skins", "27:4701", "1x/Skins.png", D1280),
];

/// Keeps the two suites from timing each other's work.
static GPU_SUITE: Mutex<()> = Mutex::new(());

fn lock_suite() -> MutexGuard<'static, ()> {
    GPU_SUITE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn strict() -> bool {
    sunrise_required() || std::env::var("AKORT_REQUIRE_GPU").as_deref() == Ok("1")
}

/// Panics in strict mode; otherwise the caller must return after this notice.
fn skip_or_panic(test: &str, reason: &str) {
    assert!(
        !strict(),
        "{test}: {reason}, but AKORT_REQUIRE_SUNRISE=1 or AKORT_REQUIRE_GPU=1 forbids skipping"
    );
    eprintln!("SKIP {test}: {reason}");
}

fn sunrise_fig(test: &str) -> Option<PathBuf> {
    let fig = require_sunrise_fig();
    if fig.is_none() {
        skip_or_panic(test, "Sunrise orig.fig is missing");
    }
    fig
}

fn goldens_dir(test: &str) -> Option<PathBuf> {
    let raw = std::env::var("AKORT_FIGMA_GOLDENS_DIR").unwrap_or_default();
    if raw.trim().is_empty() {
        skip_or_panic(test, "AKORT_FIGMA_GOLDENS_DIR is unset or empty");
        return None;
    }
    let dir = PathBuf::from(raw.trim());
    assert!(
        dir.is_dir(),
        "AKORT_FIGMA_GOLDENS_DIR `{}` is not a directory",
        dir.display()
    );
    Some(dir)
}

struct Scene {
    doc: AkDesignDocument,
    resolved: ResolvedView,
    assets: WorkspaceAssetStore,
    shaper: CosmicTextShaper,
    icons: LucideIconResolver,
    limits: DesignLimits,
    prepared: PreparedRenderData,
}

impl Scene {
    fn load(fig: &Path) -> Self {
        let bytes = fs::read(fig).expect("read orig.fig");
        let limits = DesignLimits::large_file();
        let (doc, assets) = import_fig_with_budget_and_limits(&bytes, &sunrise_budget(), &limits)
            .expect("import orig.fig");
        let shaper = CosmicTextShaper::new();
        let page_ids: Vec<NodeId> = doc.pages.iter().map(|p| p.id.clone()).collect();
        let resolved = resolve_doc_pages(&doc, &page_ids, &shaper, &limits);
        // Without it every render hashes the whole document again to find the same nodes.
        let prepared = PreparedRenderData {
            invalidated_nodes: compute_invalidation_closure(&doc, None, None).invalidated_nodes,
            ..PreparedRenderData::default()
        };
        Self {
            doc,
            resolved,
            assets: WorkspaceAssetStore::from_asset_store(assets),
            shaper,
            icons: LucideIconResolver::new(),
            limits,
            prepared,
        }
    }

    fn rasterizer(&self) -> Rasterizer<'_> {
        Rasterizer::new_with_cosmic_shaper(
            &self.doc,
            &self.resolved,
            &self.assets,
            &self.shaper,
            &self.icons,
        )
        .with_limits(self.limits)
        .with_prepared(&self.prepared)
    }
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let result = run();
    (result, start.elapsed().as_secs_f64() * 1000.0)
}

/// The last result and the milliseconds of the fastest run, which other load disturbed least.
fn fastest<T>(mut run: impl FnMut() -> T) -> (T, f64) {
    let (mut result, mut best_ms) = timed(&mut run);
    for _ in 1..TIMING_RUNS {
        let (next, ms) = timed(&mut run);
        (result, best_ms) = (next, best_ms.min(ms));
    }
    (result, best_ms)
}

struct Timed {
    output: RasterOutput,
    /// Whole `render_node` call: recording, rasterization and PNG encoding.
    wall_ms: f64,
    peak_bytes: usize,
}

/// Stages of one render that both backends share, each timed on its own.
struct Shared {
    list: DisplayList,
    record_ms: f64,
    png_ms: f64,
}

impl Timed {
    fn dims(&self) -> (u32, u32) {
        (self.output.image.width, self.output.image.height)
    }

    fn peak_mib(&self) -> f64 {
        self.peak_bytes as f64 / (1024.0 * 1024.0)
    }

    fn diag_messages(&self, code: &str) -> Vec<&str> {
        self.output
            .diagnostics
            .iter()
            .filter(|d| d.code == code)
            .map(|d| d.message.as_str())
            .collect()
    }

    /// Lists what stops this from being a hardware GPU render within the host budget.
    fn gpu_violations(&self) -> Vec<String> {
        let mut found = Vec::new();
        if self.output.backend_used != ResolvedRenderBackend::Gpu {
            found.push(format!("backend_used={}", self.output.backend_used));
        }
        let software = self.diag_messages(SOFTWARE_ADAPTER);
        if !software.is_empty() {
            found.push(format!("{SOFTWARE_ADAPTER}: {software:?}"));
        }
        if self.peak_bytes == 0 || self.peak_bytes > SUNRISE_PEAK_CEILING_BYTES {
            found.push(format!(
                "host peak {} bytes outside 1..={SUNRISE_PEAK_CEILING_BYTES}",
                self.peak_bytes
            ));
        }
        found
    }
}

fn render(
    rasterizer: &Rasterizer<'_>,
    node: &NodeId,
    backend: RenderBackend,
) -> DesignResult<Timed> {
    let budget = sunrise_budget();
    assert_eq!(budget.limit_bytes(), SUNRISE_PEAK_CEILING_BYTES);
    let opts = RasterOptions {
        backend,
        budget: budget.clone(),
        ..RasterOptions::default()
    };
    let (output, wall_ms) = timed(|| rasterizer.render_node(node, &opts));
    Ok(Timed {
        output: output?,
        wall_ms,
        peak_bytes: budget.peak_bytes(),
    })
}

/// Repeats the recording and the PNG encoding that `render_node` does around the rasterization.
fn time_shared_stages(rasterizer: &Rasterizer<'_>, node: &NodeId, output: &RasterOutput) -> Shared {
    let opts = RasterOptions {
        budget: sunrise_budget(),
        ..RasterOptions::default()
    };
    let (recorded, record_ms) = fastest(|| rasterizer.record_node(node, &opts));
    let (list, _) = recorded.unwrap_or_else(|e| panic!("record `{}`: {e}", node.as_str()));
    let budget = sunrise_budget();
    let (encoded, png_ms) =
        fastest(|| encode_rgba_png_deterministic_budgeted(&output.image, &budget));
    let (png, _res) = encoded.expect("encode the rendered image");
    assert!(png == output.png_bytes, "PNG encoding is deterministic");
    Shared {
        list,
        record_ms,
        png_ms,
    }
}

/// Replay, execution and readback alone, with the same pixels as `render_node`.
#[cfg(feature = "gpu")]
fn time_gpu(scene: &Scene, list: &DisplayList, output: &RasterOutput) -> f64 {
    use akort_design::ir::{FigmaRounding, Transform2D};
    use akort_design::raster::gpu::render_display_list_blocking;
    use akort_design::raster::gpu::replay::GpuReplayTarget;

    let [crop_x, crop_y, ..] = list.crop_bounds;
    let target = GpuReplayTarget {
        viewport_ts: Transform2D {
            m02: -crop_x,
            m12: -crop_y,
            ..Transform2D::identity()
        },
        eff_scale: 1.0,
        target_size: [output.image.width, output.image.height],
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let (replayed, gpu_ms) = fastest(|| {
        let (budget, mut found) = (sunrise_budget(), Vec::new());
        render_display_list_blocking(list, target, &scene.assets, &budget, &mut found)
    });
    let (pixels, _res) = replayed.expect("replay the recorded list");
    assert!(pixels == output.image.pixels, "the replay differs");
    gpu_ms
}

#[cfg(not(feature = "gpu"))]
fn time_gpu(_: &Scene, _: &DisplayList, _: &RasterOutput) -> f64 {
    unreachable!("`hardware_gpu_ready` rejects builds without the `gpu` feature")
}

/// Also builds the cached device and pipelines, so that per-screen times exclude that setup.
fn hardware_gpu_ready(test: &str, rasterizer: &Rasterizer<'_>) -> bool {
    let probe = match render(
        rasterizer,
        &NodeId::new(FOUNDATIONS_NODE),
        RenderBackend::Gpu,
    ) {
        Ok(probe) => probe,
        Err(DesignError::UnsupportedFeature(reason)) => {
            skip_or_panic(test, &format!("no usable GPU backend ({reason})"));
            return false;
        }
        Err(e) => panic!("{test}: GPU probe render failed: {e}"),
    };
    if let Some(message) = probe.diag_messages(SOFTWARE_ADAPTER).first() {
        skip_or_panic(test, &format!("no hardware GPU ({message})"));
        return false;
    }
    eprintln!("GPU_WARMUP {test}: gpu_wall_ms={:.2}", probe.wall_ms);
    true
}

#[derive(Default)]
struct PixelStats {
    changed_px: u64,
    raw_diff_px: u64,
    total_pixels: u64,
    max_channel_delta: u8,
}

impl PixelStats {
    /// `changed_px` uses the same metric as the CPU goldens; `raw_diff_px` counts any RGBA inequality.
    fn measure(node_id: &str, actual: &RasterOutput, expected_png: &[u8]) -> Self {
        let target = parity_target(format!("gpu_{node_id}"), "orig.fig".to_owned(), node_id);
        let report = compare_png_bytes_with_budget(
            &actual.png_bytes,
            expected_png,
            &target,
            false,
            &sunrise_budget(),
        )
        .unwrap_or_else(|e| panic!("compare `{node_id}`: {e}"));
        let diff = report.diff.expect("PixelDiffReport");
        let expected = decode_png_to_rgba(expected_png, &sunrise_budget())
            .unwrap_or_else(|e| panic!("decode expected `{node_id}`: {e}"));
        let deltas = actual.image.pixels.iter().zip(&expected.pixels);
        Self {
            changed_px: diff.changed_pixels,
            raw_diff_px: changed_rgba_pngs(&actual.png_bytes, expected_png, node_id),
            total_pixels: diff.total_pixels,
            max_channel_delta: deltas.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0),
        }
    }

    fn add(&mut self, other: &Self) {
        self.changed_px += other.changed_px;
        self.raw_diff_px += other.raw_diff_px;
        self.total_pixels += other.total_pixels;
        self.max_channel_delta = self.max_channel_delta.max(other.max_channel_delta);
    }

    fn summary(&self) -> String {
        format!(
            "changed_px={}/{} raw_diff_px={}/{} max_channel_delta={}",
            self.changed_px,
            self.total_pixels,
            self.raw_diff_px,
            self.total_pixels,
            self.max_channel_delta
        )
    }
}

fn assert_no_failures(test: &str, failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{test}: {} failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn sunrise_gpu_official_figma_1x_goldens_parity() {
    const TEST: &str = "sunrise_gpu_official_figma_1x_goldens_parity";
    let _suite = lock_suite();
    let Some(fig) = sunrise_fig(TEST) else {
        return;
    };
    let Some(dir) = goldens_dir(TEST) else {
        return;
    };
    let scene = Scene::load(&fig);
    let rasterizer = scene.rasterizer();
    if !hardware_gpu_ready(TEST, &rasterizer) {
        return;
    }

    let (mut goldens_checked, mut total, mut failures) =
        (0_usize, PixelStats::default(), Vec::new());
    let (mut gpu_ms, mut record_ms, mut png_ms) = (0.0_f64, 0.0_f64, 0.0_f64);
    let (mut wall_ms, mut peak_mib) = (0.0_f64, 0.0_f64);
    for &(name, node_id, file, dims) in FIGMA_1X_GOLDENS {
        let path = dir.join(file);
        let expected_png = fs::read(&path)
            .unwrap_or_else(|e| panic!("read golden `{name}` at `{}`: {e}", path.display()));
        let node = NodeId::new(node_id);
        let gpu = render(&rasterizer, &node, RenderBackend::Gpu)
            .unwrap_or_else(|e| panic!("GPU render `{name}` ({node_id}): {e}"));
        assert_eq!(gpu.dims(), dims, "GPU dims `{name}` ({node_id})");
        let shared = time_shared_stages(&rasterizer, &node, &gpu.output);
        let replay_ms = time_gpu(&scene, &shared.list, &gpu.output);

        let mut violations = gpu.gpu_violations();
        let fallbacks = gpu.diag_messages(SUPERSAMPLE_FALLBACK);
        if !fallbacks.is_empty() {
            violations.push(format!("{SUPERSAMPLE_FALLBACK}: {fallbacks:?}"));
        }
        let stats = PixelStats::measure(node_id, &gpu.output, &expected_png);
        eprintln!(
            "GPU_GOLDEN {name} ({node_id}): {} gpu_ms={replay_ms:.2} record_ms={:.2} png_ms={:.2} wall_ms={:.2} host_peak_mib={:.2}",
            stats.summary(),
            shared.record_ms,
            shared.png_ms,
            gpu.wall_ms,
            gpu.peak_mib()
        );
        failures.extend(
            violations
                .iter()
                .map(|v| format!("{name} ({node_id}): {v}")),
        );
        total.add(&stats);
        gpu_ms += replay_ms;
        record_ms += shared.record_ms;
        png_ms += shared.png_ms;
        wall_ms += gpu.wall_ms;
        peak_mib = peak_mib.max(gpu.peak_mib());
        goldens_checked += 1;
    }
    eprintln!(
        "GPU_GOLDEN_TOTAL goldens_checked={goldens_checked} {} gpu_ms={gpu_ms:.2} record_ms={record_ms:.2} png_ms={png_ms:.2} wall_ms={wall_ms:.2} max_host_peak_mib={peak_mib:.2}",
        total.summary()
    );
    assert_eq!(goldens_checked, EXPECTED_GOLDENS, "goldens checked");
    if total.changed_px != 0 {
        failures.push(format!(
            "total changed_px={}/{} is not 0",
            total.changed_px, total.total_pixels
        ));
    }
    if total.total_pixels != FIGMA_GOLDEN_TOTAL_PIXELS {
        failures.push(format!(
            "total_pixels={} is not {FIGMA_GOLDEN_TOTAL_PIXELS}",
            total.total_pixels
        ));
    }
    if gpu_ms >= MAX_TOTAL_GPU_MS {
        failures.push(format!(
            "total gpu_ms={gpu_ms:.2} is not below {MAX_TOTAL_GPU_MS}"
        ));
    }
    assert_no_failures(TEST, &failures);
}

/// Foundations plus every artboard on the Screens page, a superset of the official goldens.
fn sweep_screens(doc: &AkDesignDocument) -> Vec<NodeId> {
    let page = doc
        .pages
        .iter()
        .find(|p| p.id.as_str() == SCREENS_PAGE)
        .unwrap_or_else(|| panic!("no Screens page `{SCREENS_PAGE}`"));
    std::iter::once(NodeId::new(FOUNDATIONS_NODE))
        .chain(page.root_children.iter().cloned())
        .collect()
}

#[test]
fn sunrise_gpu_vs_cpu_36_screens_sweep() {
    const TEST: &str = "sunrise_gpu_vs_cpu_36_screens_sweep";
    let _suite = lock_suite();
    let Some(fig) = sunrise_fig(TEST) else {
        return;
    };
    let scene = Scene::load(&fig);
    let rasterizer = scene.rasterizer();
    if !hardware_gpu_ready(TEST, &rasterizer) {
        return;
    }

    let (mut screens_checked, mut total, mut failures) =
        (0_usize, PixelStats::default(), Vec::new());
    let (mut gpu_ms, mut shared_ms, mut fallback_screens) = (0.0_f64, 0.0_f64, 0_usize);
    let (mut gpu_wall_ms, mut cpu_wall_ms) = (0.0_f64, 0.0_f64);
    for node_id in sweep_screens(&scene.doc) {
        let name = scene.doc.nodes[&node_id].name.as_str();
        let label = format!("{name} ({})", node_id.as_str());
        let gpu = render(&rasterizer, &node_id, RenderBackend::Gpu)
            .unwrap_or_else(|e| panic!("GPU render `{label}`: {e}"));
        let (cpu, cpu_wall) = fastest(|| render(&rasterizer, &node_id, RenderBackend::Cpu));
        let cpu = cpu.unwrap_or_else(|e| panic!("CPU render `{label}`: {e}"));
        assert_eq!(cpu.output.backend_used, ResolvedRenderBackend::Cpu);
        assert_eq!(gpu.dims(), cpu.dims(), "GPU vs CPU dims `{label}`");

        let fallbacks = gpu.diag_messages(SUPERSAMPLE_FALLBACK);
        let stats = PixelStats::measure(node_id.as_str(), &gpu.output, &cpu.output.png_bytes);
        let shared = time_shared_stages(&rasterizer, &node_id, &gpu.output);
        let replay_ms = time_gpu(&scene, &shared.list, &gpu.output);
        eprintln!(
            "GPU_VS_CPU {label}: {} gpu_ms={replay_ms:.2} record_ms={:.2} png_ms={:.2} gpu_wall_ms={:.2} cpu_wall_ms={:.2} gpu_host_peak_mib={:.2} supersample_fallbacks={fallbacks:?}",
            stats.summary(),
            shared.record_ms,
            shared.png_ms,
            gpu.wall_ms,
            cpu_wall,
            gpu.peak_mib()
        );
        failures.extend(gpu.gpu_violations().iter().map(|v| format!("{label}: {v}")));
        fallback_screens += usize::from(!fallbacks.is_empty());
        total.add(&stats);
        gpu_ms += replay_ms;
        shared_ms += shared.record_ms + shared.png_ms;
        gpu_wall_ms += gpu.wall_ms;
        cpu_wall_ms += cpu_wall;
        screens_checked += 1;
    }
    // Only the CPU's whole call can be timed, and single screens are too noisy for the difference.
    let cpu_ms = cpu_wall_ms - shared_ms;
    eprintln!(
        "GPU_VS_CPU_TOTAL screens_checked={screens_checked} {} gpu_ms={gpu_ms:.2} cpu_ms={cpu_ms:.2} speedup={:.2}x gpu_wall_ms={gpu_wall_ms:.2} cpu_wall_ms={cpu_wall_ms:.2} supersample_fallback_screens={fallback_screens}",
        total.summary(),
        cpu_ms / gpu_ms
    );
    assert_eq!(screens_checked, EXPECTED_SCREENS, "screens checked");
    assert_no_failures(TEST, &failures);
}
