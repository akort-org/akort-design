use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use akort_design::engine::{DesignDiffResult, DesignEngine};
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    BlendMode, ColorRgba, DiffOptions, NodeKind, RgbaImage, Transform2D, gpu_fallback_diag,
};
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, PaintCmd, PathData, PathFillRule, PathVerb, Placement,
    ResolvedPaint,
};
use akort_design::raster::exact::curve::MAX_COORDINATE_TEXELS;
use akort_design::raster::gpu::flatten::{FrameFlattenTracker, flatten_path};
use akort_design::raster::{RenderBackend, RequestMemoryBudget, ResolvedRenderBackend};
use tempfile::TempDir;

use crate::{ALIGNED, Scene, assert_parity, filled, pixel_at, render_list, require_gpu_or_skip};

/// 37 pixels are 148 bytes, which readback must pad to 256 and strip again.
const SIZE: [u32; 2] = [37, 21];
const PREFLIGHT_LIMIT: Duration = Duration::from_secs(5);
const COMMAND_LIMIT: Duration = Duration::from_secs(45);

fn unit([r, g, b, a]: [u8; 4]) -> [f32; 4] {
    [r, g, b, a].map(|byte| f32::from(byte) / 255.0)
}

fn assert_pixel(image: &RgbaImage, [x, y]: [u32; 2], want: [u8; 4]) {
    let got = pixel_at(image, x, y);
    let close = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3);
    assert!(close, "({x},{y}) is {got:?}, expected {want:?}");
}

#[test]
fn unaligned_rows_are_read_back_without_shear() {
    if !require_gpu_or_skip("unaligned_rows_are_read_back_without_shear") {
        return;
    }
    const LEFT: [u8; 4] = [200, 30, 60, 255];
    const MIDDLE: [u8; 4] = [20, 160, 90, 255];
    const BOTTOM: [u8; 4] = [240, 200, 10, 255];
    let [width, height] = SIZE;
    let (last_x, last_y) = (width - 1, height - 1);
    // Neighbouring rows differ by far more than the tolerance.
    let row_color = |y: u32| {
        let ramp = (y * 12) as u8;
        [ramp, 255 - ramp, (y % 2 * 128) as u8, 255]
    };

    let rect = |id: &str, xywh, color| filled(id, NodeKind::Rectangle, xywh, unit(color));
    let mut nodes = vec![
        rect("left", [0.0, 0.0, 12.0, 20.0], LEFT),
        rect("middle", [12.0, 0.0, 24.0, 20.0], MIDDLE),
        rect("bottom", [0.0, 20.0, 36.0, 1.0], BOTTOM),
    ];
    for y in 0..height {
        let xywh = [last_x as f32, y as f32, 1.0, 1.0];
        nodes.push(rect(&format!("edge-{y}"), xywh, row_color(y)));
    }
    let scene = Scene::board(width as f32, height as f32, nodes);

    let (gpu, _) = assert_parity("unaligned-readback", &scene, ALIGNED);
    let image = &gpu.image;
    assert_eq!([image.width, image.height], SIZE);
    assert_eq!(image.pixels.len(), 37 * 21 * 4);
    for y in 0..height {
        assert_pixel(image, [last_x, y], row_color(y));
    }
    for y in [0, 1, 7, 13, last_y - 1] {
        assert_pixel(image, [0, y], LEFT);
        assert_pixel(image, [11, y], LEFT);
        assert_pixel(image, [12, y], MIDDLE);
        assert_pixel(image, [last_x - 1, y], MIDDLE);
    }
    for x in [0, 18, last_x - 1] {
        assert_pixel(image, [x, last_y], BOTTOM);
    }
}

/// Finite, but far outside of any canvas.
fn pathological_cubic() -> PathData {
    let points = vec![[0.0, 0.0], [1e30, -1e30], [-1e30, 1e30], [1.0, 1.0]];
    PathData {
        verbs: vec![PathVerb::MoveTo, PathVerb::CubicTo, PathVerb::Close],
        bounds: PathData::compute_bounds(&points),
        points,
        placement: Placement::Grid,
    }
}

fn whole_canvas_rect() -> PathData {
    let [w, h] = SIZE.map(|side| side as f32);
    let points = vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
    PathData {
        verbs: vec![
            PathVerb::MoveTo,
            PathVerb::LineTo,
            PathVerb::LineTo,
            PathVerb::LineTo,
            PathVerb::Close,
        ],
        bounds: PathData::compute_bounds(&points),
        points,
        placement: Placement::Grid,
    }
}

fn fill_list(path: PathData, color: [u8; 4]) -> DisplayList {
    let [w, h] = SIZE.map(|side| side as f32);
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0, 0.0, w, h], None, budget).unwrap();
    let path = builder.push_path(path).unwrap();
    let [r, g, b, a] = unit(color);
    builder
        .push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [w, h],
            paint: ResolvedPaint::Solid(ColorRgba::new(r, g, b, a)),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
    builder.finish()
}

/// Fails instead of hanging the suite when `work` takes longer than [`PREFLIGHT_LIMIT`].
fn within_preflight_limit<T: Send + 'static>(
    what: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || sender.send(work()));
    let result = receiver
        .recv_timeout(PREFLIGHT_LIMIT)
        .unwrap_or_else(|error| panic!("{what}: no result in {PREFLIGHT_LIMIT:?}: {error}"));
    assert!(matches!(worker.join(), Ok(Ok(()))), "{what}: worker failed");
    result
}

fn assert_coordinate_limit<T: std::fmt::Debug>(result: DesignResult<T>) {
    match result {
        Err(DesignError::LimitExceeded { limit, actual, max }) => {
            assert_eq!(limit, "MAX_CURVE_COORDINATE_TEXELS");
            assert_eq!(max, u64::from(MAX_COORDINATE_TEXELS.unsigned_abs()));
            assert!(actual > max, "{actual} <= {max}");
        }
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
}

#[test]
fn a_pathological_cubic_is_rejected_before_its_rows_are_counted() {
    let budget = RequestMemoryBudget::default();
    let charged = budget.clone();
    let (result, vertices) = within_preflight_limit("flatten_path", move || {
        let mut frame = FrameFlattenTracker::default();
        let flat = flatten_path(
            &pathological_cubic(),
            PathFillRule::NonZero,
            &Transform2D::identity().into(),
            SIZE,
            &charged,
            &mut frame,
        );
        (flat.map(|flat| flat.fan_triangles()), frame.vertices())
    });
    assert_coordinate_limit(result);
    assert_eq!(vertices, 0, "a rejected path must not charge the frame");
    assert_eq!(budget.current_bytes(), 0);
    let peak = budget.peak_bytes();
    assert!(
        peak < 4096,
        "{peak} bytes were reserved for a rejected path"
    );
}

#[test]
fn a_pathological_cubic_leaves_the_gpu_runtime_usable() {
    const COLOR: [u8; 4] = [30, 120, 210, 255];
    if !require_gpu_or_skip("a_pathological_cubic_leaves_the_gpu_runtime_usable") {
        return;
    }
    let normal = fill_list(whole_canvas_rect(), COLOR);
    // Creates the runtime, so that the timed render below does not pay for the pipelines.
    let (before, _) = render_list(&normal, SIZE, 1.0).unwrap();

    let rejected = within_preflight_limit("render_list", || {
        render_list(&fill_list(pathological_cubic(), COLOR), SIZE, 1.0)
    });
    assert_coordinate_limit(rejected);

    let (after, diagnostics) = render_list(&normal, SIZE, 1.0).unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(after.pixels, before.pixels);
    for at in [[0, 0], [36, 0], [18, 10], [36, 20]] {
        assert_pixel(&after, at, COLOR);
    }
}

const LEFT_FILE: &str = "left.akdesign";
const RIGHT_FILE: &str = "right.akdesign";
const CHANGED_RECT_PIXELS: u64 = 20 * 10;

fn design_source(rect_color: &str) -> String {
    format!(
        "design \"Diff\" version=1 {{\n  artboard \"Board\" id=\"board\" w=64 h=48 fill=#ffffff {{\n    rect \"Box\" id=\"box\" x=8 y=6 w=20 h=10 fill={rect_color}\n  }}\n}}\n"
    )
}

fn diff_workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, color) in [(LEFT_FILE, "#3b82f6"), (RIGHT_FILE, "#ef4444")] {
        std::fs::write(dir.path().join(name), design_source(color)).expect("write design");
    }
    dir
}

fn visual_diff(root: &Path, right: &str, backend: RenderBackend) -> DesignDiffResult {
    // The antialiasing heuristic could drop the corners of the rect.
    let opts = DiffOptions {
        ignore_aa: false,
        ..DiffOptions::default()
    };
    DesignEngine::new(root)
        .expect("engine")
        .diff_with_backend(LEFT_FILE, right, None, true, opts, backend)
        .unwrap_or_else(|error| panic!("{backend} diff failed: {error}"))
}

fn changed_pixels(diff: &DesignDiffResult) -> u64 {
    let report = diff.visual.as_ref().expect("visual report");
    assert_eq!((report.width, report.height), (64, 48));
    report.changed_pixels
}

fn has_diff_diag(diff: &DesignDiffResult, code: &str) -> bool {
    diff.diagnostics.iter().any(|d| d.code == code)
}

/// Diffs both files and one file with itself, and returns the backend that rendered both sides.
fn assert_unmixed_diff(backend: RenderBackend) -> ResolvedRenderBackend {
    let dir = diff_workspace();
    let fallback = gpu_fallback_diag("").code;
    let mut used = Vec::new();
    for (right, expected) in [(RIGHT_FILE, CHANGED_RECT_PIXELS), (LEFT_FILE, 0)] {
        let diff = visual_diff(dir.path(), right, backend);
        let left_backend = diff.backend_used.expect("left backend");
        assert_eq!(Some(left_backend), diff.backend_used_right, "mixed diff");
        assert_eq!(changed_pixels(&diff), expected, "{backend}: {right}");
        let fell_back =
            backend == RenderBackend::Auto && left_backend == ResolvedRenderBackend::Cpu;
        assert_eq!(
            has_diff_diag(&diff, &fallback),
            fell_back,
            "{backend}: {:?}",
            diff.diagnostics
        );
        if left_backend == ResolvedRenderBackend::Gpu {
            assert!(!has_diff_diag(&diff, "GpuSupersampleFallback"));
        }
        used.push(left_backend);
    }
    assert_eq!(used[0], used[1], "{backend} changed its backend");
    used[0]
}

#[test]
fn a_cpu_visual_diff_counts_exactly_the_changed_rect() {
    let used = assert_unmixed_diff(RenderBackend::Cpu);
    assert_eq!(used, ResolvedRenderBackend::Cpu);
}

/// Matches the CPU count, because every backend must report exactly the changed rect.
#[test]
fn a_gpu_visual_diff_counts_the_same_pixels_as_the_cpu() {
    if !require_gpu_or_skip("a_gpu_visual_diff_counts_the_same_pixels_as_the_cpu") {
        return;
    }
    let used = assert_unmixed_diff(RenderBackend::Gpu);
    assert_eq!(used, ResolvedRenderBackend::Gpu);
}

#[test]
fn an_auto_visual_diff_never_mixes_backends() {
    let used = assert_unmixed_diff(RenderBackend::Auto);
    if require_gpu_or_skip("an_auto_visual_diff_never_mixes_backends (GPU expectation)") {
        assert_eq!(used, ResolvedRenderBackend::Gpu);
    } else if used == ResolvedRenderBackend::Gpu {
        // Without a hardware GPU, only a software adapter can have rendered this.
        let dir = diff_workspace();
        let diff = visual_diff(dir.path(), RIGHT_FILE, RenderBackend::Auto);
        assert!(has_diff_diag(&diff, "GpuSoftwareAdapter"), "{diff:?}");
    }
}

struct CommandOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn drain(mut reader: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read child output");
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Runs the CLI inside `workspace` and kills it after [`COMMAND_LIMIT`].
fn run_cli(workspace: &Path, args: &[&str]) -> CommandOutput {
    let mut child = Command::new(env!("CARGO_BIN_EXE_akort-design"))
        .args(args)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn akort-design");
    let stdout = drain(child.stdout.take().expect("stdout"));
    let stderr = drain(child.stderr.take().expect("stderr"));
    let deadline = Instant::now() + COMMAND_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for child") {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().expect("kill child");
            child.wait().expect("reap child");
            panic!("{args:?} timed out after {COMMAND_LIMIT:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    CommandOutput {
        code: status.code(),
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
    }
}

/// Expects a usage error about `--backend` itself, not about an unknown flag or a missing file.
fn assert_backend_rejected(workspace: &Path, args: &[&str], reason: &str) {
    let CommandOutput {
        code,
        stdout,
        stderr,
    } = run_cli(workspace, args);
    assert_eq!(code, Some(2), "{args:?}: stdout={stdout} stderr={stderr}");
    assert!(
        stderr.contains("--backend") && stderr.contains(reason),
        "{args:?}: {stderr}"
    );
    assert!(!stderr.contains("unknown flag"), "{args:?}: {stderr}");
    assert!(stdout.is_empty(), "{args:?} still wrote output: {stdout}");
}

#[test]
fn svg_render_rejects_a_backend() {
    let dir = diff_workspace();
    let plain = ["render", LEFT_FILE, "--format", "svg"];
    let accepted = run_cli(dir.path(), &plain);
    assert_eq!(accepted.code, Some(0), "{}", accepted.stderr);
    assert!(accepted.stdout.contains("<svg"), "{}", accepted.stdout);

    let args = [&plain[..], &["--backend", "gpu"]].concat();
    assert_backend_rejected(dir.path(), &args, "SVG");
}

#[test]
fn a_semantic_diff_rejects_a_backend() {
    let dir = diff_workspace();
    let args = ["diff", LEFT_FILE, RIGHT_FILE, "--backend", "gpu"];
    assert_backend_rejected(dir.path(), &args, "--visual");
}

#[test]
fn openpencil_parity_rejects_a_backend() {
    let dir = diff_workspace();
    image::RgbaImage::from_pixel(64, 48, image::Rgba([255; 4]))
        .save(dir.path().join("target.png"))
        .expect("write target");
    let manifest = format!(
        "[[targets]]\nname = \"board\"\nsource = \"{LEFT_FILE}\"\nnode_id = \"board\"\ntarget_png = \"target.png\"\n"
    );
    std::fs::write(dir.path().join("parity.toml"), manifest).expect("write manifest");
    let args = [
        "parity",
        "parity.toml",
        "--engine",
        "openpencil",
        "--backend",
        "gpu",
    ];
    assert_backend_rejected(dir.path(), &args, "openpencil");
}
