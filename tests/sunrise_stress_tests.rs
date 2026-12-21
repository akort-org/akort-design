#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use akort_design::assets::WorkspaceAssetStore;
use akort_design::error::ErrorCode;
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, LimitsProfile, ModuleKind, NodeId, NodeKind,
    OccurrenceId, Paint, PaintKind, ParityTarget, ParseMode, ProjectManifest, ResolvedView,
    RgbaImage,
};
use akort_design::kiwi::{compile_fig_with_budget_and_limits, import_fig_with_budget_and_limits};
use akort_design::lang::{AkDesignFormatter, parse_source_with_limits};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::layout::taffy_adapter::compute_world_transforms_with_limits;
use akort_design::limits::{DesignLimits, MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget};
use akort_design::parity::{compare_png_bytes_with_budget, decode_png_to_rgba};
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::scene::{expand_scene_with_limits, validate_tree_with_limits};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use akort_design::traits::DesignFormatter as _;
use akort_design::variables::resolve_view_bindings;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const SUNRISE_FIG: &str = "/tmp/sunrise-stress/orig.fig";
const OP_VER: &str = "0.18.0";
const MAX_PIPE_BYTES: u64 = 8 * 1024 * 1024;
const CMD_TIMEOUT: Duration = Duration::from_secs(120);
const OP_TIMEOUT: Duration = Duration::from_secs(60);
const ORACLE_C_MAX_DIFF: f64 = 2.0;
const ORACLE_C_MIN_SSIM: f64 = 0.96;
const ORACLE_C_THRESHOLD: f32 = 0.1;
const NOTES_GEOM_MAX_ERR_PX: f32 = 0.01;
const FIGMA_GOLDEN_MAX_DIFF: f64 = 2.0;
const FIGMA_GOLDEN_MIN_SSIM: f64 = 0.96;

type PinnedTarget = (&'static str, &'static str, (u32, u32));
type FigmaGolden = (&'static str, &'static str, &'static str, (u32, u32));

const PINNED: &[PinnedTarget] = &[
    ("cover", "31:28", (1600, 960)),
    ("foundations", "31:66", (1194, 1499)),
    ("notes", "31:2", (1368, 484)),
];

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

struct CmdOut {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Deserialize)]
struct RenderMeta {
    width: u32,
    height: u32,
    compiled_fig_sha256: String,
    #[serde(default)]
    cache_hit: bool,
    #[serde(default)]
    direct: bool,
}

#[derive(Deserialize)]
struct CliErrDetail {
    code: ErrorCode,
    message: String,
}

#[derive(Deserialize)]
struct CliErrOut {
    error: CliErrDetail,
}

struct SunriseTools {
    op_bin: PathBuf,
    font_dir: PathBuf,
}

impl SunriseTools {
    fn resolve() -> Self {
        Self {
            op_bin: resolve_openpencil_bin(OP_VER),
            font_dir: resolve_font_dir(),
        }
    }

    fn op_render(&self, fig: &Path, target: PinnedTarget, out: &Path, lbl: &str) -> Vec<u8> {
        let (_, nid, dims) = target;
        if let Some(p) = out.parent() {
            fs::create_dir_all(p).expect("mkdir png");
        }
        let (fs_p, os_p) = (pstr(fig), pstr(out));
        let args = [
            "export",
            &fs_p,
            "--node",
            nid,
            "-f",
            "png",
            "-o",
            &os_p,
            "--font-policy",
            "strict",
        ];
        let env = Some(("OPENPENCIL_FONT_DIRS", self.font_dir.as_path()));
        let res = run_cmd(&self.op_bin, &args, env, OP_TIMEOUT, lbl);
        assert!(res.status.success(), "op `{lbl}`: {}", res.stderr);
        let low = res.stderr.to_ascii_lowercase();
        let bad = low.contains("font-policy")
            || low.contains("font policy")
            || low.contains("missing font");
        assert!(!bad, "font-policy `{lbl}`: {}", res.stderr);
        read_valid_png(out, dims, lbl)
    }
}

fn require_sunrise_fig() -> Option<PathBuf> {
    let path = PathBuf::from(SUNRISE_FIG);
    if path.is_file() {
        return Some(path);
    }
    if std::env::var("AKORT_REQUIRE_SUNRISE").as_deref() == Ok("1") {
        panic!("AKORT_REQUIRE_SUNRISE=1 set but `{SUNRISE_FIG}` is missing");
    }
    eprintln!("skipping sunrise stress test: `{SUNRISE_FIG}` absent");
    None
}

fn pstr(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read `{}`: {e}", path.display()));
    assert!(!bytes.is_empty(), "empty `{}`", path.display());
    hex::encode(Sha256::digest(&bytes))
}

fn read_bounded(path: &Path) -> String {
    let Ok(f) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = f.take(MAX_PIPE_BYTES).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn run_cmd(
    prog: &Path,
    args: &[&str],
    env: Option<(&str, &Path)>,
    timeout: Duration,
    lbl: &str,
) -> CmdOut {
    let io = TempDir::new().expect("io tempdir");
    let (out_p, err_p) = (io.path().join("stdout"), io.path().join("stderr"));
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(File::create(&out_p).expect("stdout")))
        .stderr(Stdio::from(File::create(&err_p).expect("stderr")));
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn `{lbl}`: {e}"));
    let deadline = Instant::now() + timeout;
    let mut poll = 5_u64;
    let status = loop {
        match child
            .try_wait()
            .unwrap_or_else(|e| panic!("wait `{lbl}`: {e}"))
        {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "`{lbl}` timeout ({}s)\nout:{}\nerr:{}",
                    timeout.as_secs(),
                    read_bounded(&out_p),
                    read_bounded(&err_p)
                );
            }
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(poll).min(rem));
                poll = (poll * 2).min(50);
            }
        }
    };
    CmdOut {
        status,
        stdout: read_bounded(&out_p),
        stderr: read_bounded(&err_p),
    }
}

fn run_akort_raw(args: &[&str], lbl: &str) -> CmdOut {
    run_cmd(Path::new(AKORT_BIN), args, None, CMD_TIMEOUT, lbl)
}

fn run_akort_ok(args: &[&str], lbl: &str) -> CmdOut {
    let out = run_akort_raw(args, lbl);
    assert!(out.status.success(), "akort `{lbl}`: {}", out.stderr);
    out
}

fn resolve_font_dir() -> PathBuf {
    let env_dir = std::env::var("OPENPENCIL_FONT_DIRS")
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_dir());
    let dir =
        env_dir.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/fonts"));
    let has_ttf = fs::read_dir(&dir)
        .expect("read font dir")
        .filter_map(Result::ok)
        .any(|e| e.path().extension().is_some_and(|x| x == "ttf"));
    assert!(has_ttf, "no .ttf fonts in `{}`", dir.display());
    dir
}

fn resolve_openpencil_bin(expected: &str) -> PathBuf {
    let mut cands = Vec::new();
    for k in ["AKORT_OPENPENCIL_BIN", "OPENPENCIL_BIN"] {
        if let Ok(v) = std::env::var(k)
            && !v.trim().is_empty()
        {
            cands.push(PathBuf::from(v.trim()));
        }
    }
    cands.push(PathBuf::from("/home/umceko/.local/bin/openpencil"));
    if let Ok(p) = std::env::var("PATH") {
        cands.extend(std::env::split_paths(&p).map(|d| d.join("openpencil")));
    }
    let bin = cands
        .into_iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file()))
        .expect("openpencil binary not found");
    let ver = run_cmd(
        &bin,
        &["--version"],
        None,
        Duration::from_secs(15),
        "op --version",
    );
    assert!(ver.status.success(), "op --version: {}", ver.stderr);
    assert_eq!(ver.stdout.trim(), expected, "openpencil version mismatch");
    bin
}

fn orig_refs(tools: &SunriseTools, orig: &Path) -> &'static BTreeMap<&'static str, Vec<u8>> {
    static REFS: OnceLock<BTreeMap<&'static str, Vec<u8>>> = OnceLock::new();
    REFS.get_or_init(|| {
        let tmp = TempDir::new().expect("ref tempdir");
        PINNED
            .iter()
            .map(|&t| {
                let out = tmp.path().join(format!("orig_{}.png", t.0));
                (
                    t.1,
                    tools.op_render(orig, t, &out, &format!("orig {}", t.0)),
                )
            })
            .collect()
    })
}

fn changed_rgba_pngs(actual: &[u8], expected: &[u8], lbl: &str) -> u64 {
    let mem = RequestMemoryBudget::default();
    let a: RgbaImage = decode_png_to_rgba(actual, &mem).expect("decode actual");
    let b: RgbaImage = decode_png_to_rgba(expected, &mem).expect("decode expected");
    assert_eq!((a.width, a.height), (b.width, b.height), "dims `{lbl}`");
    a.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0.iter())
        .filter(|(x, y)| x != y)
        .count() as u64
}

fn assert_zero_rgba(actual: &[u8], expected: &[u8], lbl: &str) {
    let diff = changed_rgba_pngs(actual, expected, lbl);
    eprintln!("SUNRISE_ORACLE_A {lbl}: changed_px={diff}");
    assert_eq!(diff, 0, "Oracle A `{lbl}`: {diff} changed px");
}

fn assert_oracle_a_all(
    tools: &SunriseTools,
    fig: &Path,
    refs: &BTreeMap<&'static str, Vec<u8>>,
    dir: &Path,
    tag: &str,
) {
    for &t in PINNED {
        let out = dir.join(format!("{tag}_{}.png", t.0));
        let lbl = format!("{tag} {} ({})", t.0, t.1);
        let got = tools.op_render(fig, t, &out, &lbl);
        assert_zero_rgba(&got, &refs[t.1], &lbl);
    }
}

fn single_rt(src: &Path, ws: &Path, out: &Path, tag: &str) -> String {
    let ak = ws.join("sunrise.akdesign");
    let (ss, aks, wss, os) = (pstr(src), pstr(&ak), pstr(ws), pstr(out));
    run_akort_ok(
        &["import", &ss, "--large-file", "-o", &aks],
        &format!("import {tag}"),
    );
    let args = [
        "--root",
        &wss,
        "--large-file",
        "build",
        "sunrise.akdesign",
        "-o",
        &os,
    ];
    run_akort_ok(&args, &format!("build {tag}"));
    sha256_file(out)
}

fn resolve_doc_pages(
    doc: &AkDesignDocument,
    page_ids: &[NodeId],
    shaper: &CosmicTextShaper,
    limits: &DesignLimits,
) -> ResolvedView {
    validate_tree_with_limits(doc, limits).expect("validate_tree");
    let mut instances = BTreeMap::new();
    for pid in page_ids {
        instances.extend(expand_scene_with_limits(doc, pid, limits).expect("expand_scene"));
    }
    let (tokens, bindings) = resolve_view_bindings(doc, &instances, None).expect("bindings");
    let mut resolved = ResolvedView {
        active_modes: tokens.active_modes.clone(),
        viewport: None,
        tokens,
        bindings,
        instances,
        layout: BTreeMap::new(),
        world_transforms: BTreeMap::new(),
        diagnostics: Vec::new(),
    };
    let engine = TaffyLayoutEngine;
    for pid in page_ids {
        let lay = engine
            .compute_layout_with_limits(doc, pid, &resolved, shaper, limits)
            .expect("compute_layout");
        let tf = compute_world_transforms_with_limits(doc, pid, &resolved, &lay, limits)
            .expect("compute_world_transforms");
        resolved.layout.extend(lay);
        resolved.world_transforms.extend(tf);
    }
    resolved.normalize();
    resolved
}

fn run_akort_render(
    root: Option<&str>,
    file: &str,
    node: &str,
    fmt_out: (&str, &str),
    extra: &[&str],
    lbl: &str,
) -> CmdOut {
    let mut args = Vec::with_capacity(14);
    if let Some(r) = root {
        args.extend(["--root", r]);
    }
    args.push("--large-file");
    if extra.contains(&"--json") {
        args.push("--json");
    }
    args.extend(["render", file]);
    for &flag in extra {
        if flag != "--json" {
            args.push(flag);
        }
    }
    args.extend(["--node", node, "-f", fmt_out.0, "-o", fmt_out.1]);
    run_akort_ok(&args, lbl)
}

fn parity_target(name: String, source: String, node_id: &str) -> ParityTarget {
    ParityTarget {
        name,
        source,
        node_id: Some(node_id.to_owned()),
        max_diff_pct: ORACLE_C_MAX_DIFF,
        color_threshold: ORACLE_C_THRESHOLD,
        min_ssim: ORACLE_C_MIN_SSIM,
        ignore_aa: true,
        ..ParityTarget::default()
    }
}

fn read_valid_png(path: &Path, dims: (u32, u32), lbl: &str) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read PNG `{lbl}`: {e}"));
    assert!(!bytes.is_empty(), "empty PNG `{lbl}`");
    let img = decode_png_to_rgba(&bytes, &RequestMemoryBudget::default()).expect("decode PNG");
    assert_eq!((img.width, img.height), dims, "dims `{lbl}`");
    bytes
}

fn count_fig_files(root: &Path) -> usize {
    if !root.exists() {
        return 0;
    }
    let (mut stack, mut count) = (vec![root.to_path_buf()], 0_usize);
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "fig") {
                count += 1;
            }
        }
    }
    count
}

fn assert_notes_figma_ground_truth(orig: &Path, edited_rust_notes: &[u8], out_dir: &Path) {
    // OpenPencil 0.18.0 reads nc.strokesIncludedInLayout instead of nc.bordersTakeSpace (@open-pencil/fig/dist/node-change2.js:4533) and skips derived_text with online Geist, so verify Notes (31:2) against Figma saved_geometry, derived_text, and Akort self-RT.
    let fig_bytes = fs::read(orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();
    let mem = RequestMemoryBudget::default();
    let (doc, _assets) =
        import_fig_with_budget_and_limits(&fig_bytes, &mem, &limits).expect("import orig.fig");
    let pres = doc.preserved.as_deref().expect("preserved");
    let notes_pid = doc
        .pages
        .iter()
        .find(|p| p.root_children.iter().any(|c| c.as_str() == "31:2"))
        .expect("Notes page")
        .id
        .clone();
    let shaper = CosmicTextShaper::new();
    let resolved = resolve_doc_pages(&doc, &[notes_pid], &shaper, &limits);

    let occ_by_src: BTreeMap<&str, &OccurrenceId> = resolved
        .instances
        .iter()
        .filter_map(|(occ, inst)| {
            let s = inst.source_node_id.as_str();
            s.strip_prefix("31:")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| (2..=27).contains(&n))
                .then_some((s, occ))
        })
        .collect();

    let check_saved = |id: &str| -> (f32, f32) {
        let occ = *occ_by_src
            .get(id)
            .unwrap_or_else(|| panic!("no occ `{id}`"));
        let inst = &resolved.instances[occ];
        let parent = inst.parent.as_ref().expect("Notes parent occ");
        let (bx, pbx) = (&resolved.layout[occ], &resolved.layout[parent]);
        let node = &doc.nodes[&inst.source_node_id];
        let guid = node
            .wire_guid
            .or_else(|| pres.source_to_wire.get(&node.id).copied())
            .unwrap_or_else(|| panic!("no WireGuid `{id}`"));
        let sg = pres
            .saved_geometry
            .get(&guid)
            .unwrap_or_else(|| panic!("no saved_geometry `{id}`"));
        let (lx, ly) = (bx.x - pbx.x, bx.y - pbx.y);
        let errs = [
            (lx - sg.transform.m02).abs(),
            (ly - sg.transform.m12).abs(),
            (bx.width - sg.size_x).abs(),
            (bx.height - sg.size_y).abs(),
        ];
        assert!(
            errs.into_iter().all(|e| e <= NOTES_GEOM_MAX_ERR_PX),
            "Notes `{id}` geom err > {NOTES_GEOM_MAX_ERR_PX}px: got=({lx:.3},{ly:.3},{:.3}x{:.3}) saved=({:.3},{:.3},{:.3}x{:.3})",
            bx.width,
            bx.height,
            sg.transform.m02,
            sg.transform.m12,
            sg.size_x,
            sg.size_y
        );
        (lx, ly)
    };

    for card_id in ["31:3", "31:11", "31:19"] {
        let _ = check_saved(card_id);
    }
    let (mut text_count, mut saw_31_4) = (0_usize, false);
    for n in 4..=27 {
        let id = format!("31:{n}");
        let Some(node) = doc.nodes.get(&NodeId::new(id.as_str())) else {
            continue;
        };
        if node.kind != NodeKind::Text {
            continue;
        }
        text_count += 1;
        let (lx, ly) = check_saved(&id);
        if id == "31:4" {
            saw_31_4 = true;
            assert!(
                (lx - 25.0).abs() <= NOTES_GEOM_MAX_ERR_PX
                    && (ly - 25.0).abs() <= NOTES_GEOM_MAX_ERR_PX,
                "Notes `31:4` expected (25, 25) from bordersTakeSpace, got ({lx:.3}, {ly:.3})"
            );
        }
        let guid = node
            .wire_guid
            .or_else(|| pres.source_to_wire.get(&node.id).copied())
            .unwrap_or_else(|| panic!("no WireGuid `{id}`"));
        let dt = pres
            .derived_text
            .get(&guid)
            .unwrap_or_else(|| panic!("no derived_text `{id}`"));
        assert!(!dt.glyphs.is_empty(), "empty derived_text glyphs `{id}`");
        assert!(
            dt.glyphs.iter().all(|g| pres.has_blob(g.commands_blob)),
            "missing glyph blob `{id}`"
        );
    }
    assert!(
        text_count > 0 && saw_31_4,
        "Notes text check incomplete: count={text_count} saw_31_4={saw_31_4}"
    );
    eprintln!(
        "SUNRISE_NOTES_GROUND_TRUTH cards=3 texts={text_count} max_err_px<={NOTES_GEOM_MAX_ERR_PX}"
    );

    let orig_notes_p = out_dir.join("orig_rust_notes.png");
    let (os, onp) = (pstr(orig), pstr(&orig_notes_p));
    run_akort_render(None, &os, "31:2", ("png", &onp), &[], "orig notes");
    let orig_notes = read_valid_png(&orig_notes_p, (1368, 484), "orig.fig notes");
    assert_zero_rgba(edited_rust_notes, &orig_notes, "notes akort self-rt");
}

#[test]
fn sunrise_default_64mib_budget_import_and_compile() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let bytes = fs::read(&orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();

    let ib = RequestMemoryBudget::default();
    assert_eq!(ib.limit_bytes(), MAX_PEAK_REQUEST_BYTES);
    let (doc, assets) = import_fig_with_budget_and_limits(&bytes, &ib, &limits).expect("import");
    assert!(ib.peak_bytes() > 0 && ib.peak_bytes() <= MAX_PEAK_REQUEST_BYTES);
    assert!(doc.nodes.len() > 5_000, "nodes={}", doc.nodes.len());

    let pres = doc.preserved.as_deref().expect("preserved");
    let slices: usize = pres.wire_store.node_slices.values().map(Vec::len).sum();
    assert_eq!(slices, 7_724, "wire node slices");
    assert!((7_700..=7_724).contains(&pres.wire_node_count()));
    assert_eq!(pres.blob_count(), 1_904, "wire blobs");
    assert_eq!(pres.wire_store.data_sha256.len(), 64);
    assert!(
        pres.wire_store
            .data_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    );

    let cb = RequestMemoryBudget::default();
    assert_eq!(cb.limit_bytes(), MAX_PEAK_REQUEST_BYTES);
    let fig =
        compile_fig_with_budget_and_limits(&doc, &assets, None, &cb, &limits).expect("compile");
    assert!(!fig.is_empty());
    assert!(cb.peak_bytes() > 0 && cb.peak_bytes() <= MAX_PEAK_REQUEST_BYTES);
    assert_eq!(cb.current_bytes(), 0, "compile leaked live bytes");
    eprintln!(
        "SUNRISE_MEM import_peak={} ({:.2} MiB) compile_peak={} ({:.2} MiB) limit={} nodes={} slices={} blobs={}",
        ib.peak_bytes(),
        ib.peak_bytes() as f64 / (1024.0 * 1024.0),
        cb.peak_bytes(),
        cb.peak_bytes() as f64 / (1024.0 * 1024.0),
        MAX_PEAK_REQUEST_BYTES,
        doc.nodes.len(),
        slices,
        pres.blob_count()
    );

    // Drop doc and assets first because they hold import reservations.
    drop((doc, assets));
    assert_eq!(ib.current_bytes(), 0, "import leaked live bytes");
}

#[test]
fn sunrise_single_file_roundtrip_oracle_a_and_oracle_b() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let tools = SunriseTools::resolve();
    let refs = orig_refs(&tools, &orig);
    let tmp = TempDir::new().expect("tempdir");

    let rt1 = tmp.path().join("rt1.fig");
    let sha1 = single_rt(&orig, &tmp.path().join("s1"), &rt1, "rt1");
    assert_oracle_a_all(&tools, &rt1, refs, tmp.path(), "single_rt1");

    let rt2 = tmp.path().join("rt2.fig");
    let sha2 = single_rt(&rt1, &tmp.path().join("s2"), &rt2, "rt2");
    eprintln!("SUNRISE_ORACLE_B rt1_sha256={sha1} rt2_sha256={sha2}");
    assert_eq!(sha1, sha2, "Oracle B: 2nd RT SHA-256 drifted");
}

#[test]
fn sunrise_split_project_auto_limits_roundtrip_oracle_a() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let tools = SunriseTools::resolve();
    let refs = orig_refs(&tools, &orig);
    let tmp = TempDir::new().expect("tempdir");
    let split = tmp.path().join("split-proj");
    let out = tmp.path().join("split-rt.fig");
    let (os, ss, fs_out) = (pstr(&orig), pstr(&split), pstr(&out));

    run_akort_ok(
        &["import", &os, "--large-file", "--split", "-o", &ss],
        "import split",
    );

    let raw = fs::read_to_string(split.join("akdesign.toml")).expect("read akdesign.toml");
    assert!(raw.contains("[limits]") && raw.contains("profile = \"large_file\""));
    let man: ProjectManifest = toml::from_str(&raw).expect("parse akdesign.toml");
    assert_eq!(
        man.limits.as_ref().and_then(|l| l.profile),
        Some(LimitsProfile::LargeFile)
    );

    // Build without --large-file to prove auto-emitted [limits] applies flag-free.
    run_akort_ok(
        &["--root", &ss, "build", "akdesign.toml", "-o", &fs_out],
        "build split",
    );
    assert_oracle_a_all(&tools, &out, refs, tmp.path(), "split_rt");
}

#[test]
fn sunrise_cover_edit_selective_invalidation_and_oracle_c() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let tools = SunriseTools::resolve();
    let refs = orig_refs(&tools, &orig);
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("edit-ws");
    let ak = ws.join("sunrise.akdesign");
    let edited = tmp.path().join("edited.fig");
    let (os, aks, wss, eds) = (pstr(&orig), pstr(&ak), pstr(&ws), pstr(&edited));

    run_akort_ok(&["import", &os, "--large-file", "-o", &aks], "import edit");

    let src = fs::read_to_string(&ak).expect("read sunrise.akdesign");
    let mut m = parse_source_with_limits(
        &src,
        Some("sunrise.akdesign"),
        ParseMode::LosslessImport,
        &DesignLimits::large_file(),
    )
    .expect("parse sunrise");
    m.kind = ModuleKind::SingleFile;
    let cover = m
        .document
        .nodes
        .get_mut(&NodeId::new("31:28"))
        .expect("Cover 31:28");
    // Unbind fills/0/color so the explicit solid fill is not overridden by the color token.
    cover.variable_bindings.fields.remove("fills/0/color");
    cover.style_refs.remove("fill");
    cover.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::from_hex("#263b59").expect("hex"),
            token_ref: None,
        },
    }];
    let out_src = AkDesignFormatter::new()
        .format_module(&m)
        .expect("format edited");
    fs::write(&ak, out_src).expect("write edited");

    let b_args = [
        "--root",
        &wss,
        "--large-file",
        "build",
        "sunrise.akdesign",
        "-o",
        &eds,
    ];
    run_akort_ok(&b_args, "build edited");
    let edited_sha = sha256_file(&edited);

    for &t in PINNED {
        let skia_p = tmp.path().join(format!("edited_skia_{}.png", t.0));
        let lbl = format!("edited {} ({})", t.0, t.1);
        let skia_png = tools.op_render(&edited, t, &skia_p, &lbl);

        if t.1 == "31:28" {
            let changed = changed_rgba_pngs(&skia_png, &refs[t.1], &lbl);
            eprintln!("SUNRISE_EDIT {lbl}: changed_px={changed}");
            assert!(changed > 0, "Cover edit unchanged");
        } else {
            assert_zero_rgba(&skia_png, &refs[t.1], &lbl);
        }

        let rust_p = tmp.path().join(format!("edited_rust_{}.png", t.0));
        let rp = pstr(&rust_p);
        let lbl_r = format!("render {}", t.0);
        let out = run_akort_render(
            Some(&wss),
            "sunrise.akdesign",
            t.1,
            ("png", &rp),
            &["--json"],
            &lbl_r,
        );
        let meta: RenderMeta = serde_json::from_str(&out.stdout).expect("render JSON");
        assert_eq!(meta.compiled_fig_sha256, edited_sha);
        assert_eq!((meta.width, meta.height), t.2);

        let rust_png = fs::read(&rust_p).expect("read rust PNG");
        if t.1 == "31:2" {
            assert_notes_figma_ground_truth(&orig, &rust_png, tmp.path());
            continue;
        }
        let pt = parity_target(
            format!("sunrise_edited_{}", t.0),
            "sunrise.akdesign".to_owned(),
            t.1,
        );
        let mem = RequestMemoryBudget::default();
        let rep = compare_png_bytes_with_budget(&rust_png, &skia_png, &pt, false, &mem)
            .unwrap_or_else(|e| panic!("Oracle C `{}`: {e}", pt.name));
        let d = rep.diff.as_ref().expect("PixelDiffReport");
        assert_eq!((d.width, d.height), t.2, "Oracle C dims `{}`", pt.name);
        eprintln!(
            "SUNRISE_ORACLE_C {}: diff={:.4}% ssim={:.4}",
            pt.name, d.diff_pct, d.ssim
        );
        assert!(
            d.diff_pct <= ORACLE_C_MAX_DIFF && d.ssim >= ORACLE_C_MIN_SSIM && rep.passed,
            "Oracle C `{}`: diff={:.4}% ssim={:.4} diag={:?}",
            pt.name,
            d.diff_pct,
            d.ssim,
            rep.diagnostics
        );
    }
}

#[test]
fn sunrise_vcs_textconv_and_default_limit_rejection() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let tmp = TempDir::new().expect("tempdir");
    let os = pstr(&orig);

    let tc1 = run_akort_ok(&["--large-file", "vcs", "textconv", &os], "textconv #1");
    let tc2 = run_akort_ok(&["--large-file", "vcs", "textconv", &os], "textconv #2");
    assert!(!tc1.stdout.trim().is_empty(), "empty textconv");
    assert!(tc1.stdout.starts_with("design ") && tc1.stdout.contains("Cover"));
    assert_eq!(tc1.stdout, tc2.stdout, "non-deterministic textconv");

    let fail_ak = tmp.path().join("fail.akdesign");
    let fail_s = pstr(&fail_ak);
    let fail = run_akort_raw(
        &["--json", "import", &os, "-o", &fail_s],
        "import default limits",
    );
    assert!(!fail.status.success(), "default limits must reject Sunrise");
    assert_eq!(
        fail.status.code(),
        Some(5),
        "expected exit 5: {}",
        fail.stderr
    );
    let err: CliErrOut = serde_json::from_str(&fail.stderr).expect("parse error JSON");
    assert_eq!(err.error.code, ErrorCode::LimitExceeded);
    assert!(
        err.error.message.contains("MAX_NODES") || err.error.message.contains("MAX_ARTBOARDS"),
        "unexpected message: {}",
        err.error.message
    );
    assert!(!fail_ak.exists(), "rejected import wrote output file");
}

#[test]
fn sunrise_direct_fig_and_akdesign_cli_render() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let tmp = TempDir::new().expect("direct render tempdir");
    let os = pstr(&orig);
    let (fig_png, fig_svg, mat_dir) = (
        tmp.path().join("orig_foundations.png"),
        tmp.path().join("orig_foundations.svg"),
        tmp.path().join("matrix_out"),
    );
    let (fp_s, fs_s, md_s) = (pstr(&fig_png), pstr(&fig_svg), pstr(&mat_dir));

    let fig_out = run_akort_render(None, &os, "31:66", ("png", &fp_s), &["--json"], "fig png");
    let fig_meta: RenderMeta = serde_json::from_str(&fig_out.stdout).expect("fig render JSON");
    assert_eq!((fig_meta.width, fig_meta.height), (1194, 1499));
    assert!(fig_meta.direct, "orig.fig render must set direct=true");
    let _ = read_valid_png(&fig_png, (1194, 1499), "orig.fig foundations");

    run_akort_render(None, &os, "31:66", ("svg", &fs_s), &[], "fig svg");
    let svg = fs::read_to_string(&fig_svg).expect("read fig SVG");
    assert!(svg.contains("<svg") && svg.contains("</svg>"), "bad SVG");

    let rejected = run_akort_raw(
        &[
            "--large-file",
            "render",
            &os,
            "--node",
            "31:66",
            "--all-modes",
            "-o",
            &md_s,
        ],
        "reject matrix on orig.fig",
    );
    assert!(!rejected.status.success(), "--all-modes on .fig must fail");

    let ws = tmp.path().join("direct-ws");
    let (ak, akd_png) = (
        ws.join("sunrise.akdesign"),
        tmp.path().join("akd_direct.png"),
    );
    let (wss, aks, ap_s) = (pstr(&ws), pstr(&ak), pstr(&akd_png));
    run_akort_ok(&["import", &os, "--large-file", "-o", &aks], "import ws");

    let akd_out = run_akort_render(
        Some(&wss),
        "sunrise.akdesign",
        "31:66",
        ("png", &ap_s),
        &["--json", "--direct"],
        "akd direct",
    );
    let akd_meta: RenderMeta = serde_json::from_str(&akd_out.stdout).expect("akd direct JSON");
    assert_eq!((akd_meta.width, akd_meta.height), (1194, 1499));
    assert!(akd_meta.direct && akd_meta.compiled_fig_sha256.is_empty() && !akd_meta.cache_hit);
    let _ = read_valid_png(&akd_png, (1194, 1499), "akdesign --direct");

    let cache_dir = ws.join(".akort").join("design-cache");
    assert_eq!(
        count_fig_files(&cache_dir),
        0,
        "design-cache must stay empty"
    );
}

#[test]
fn sunrise_official_figma_1x_goldens_parity() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let raw_dir = std::env::var("AKORT_FIGMA_GOLDENS_DIR").unwrap_or_default();
    if raw_dir.trim().is_empty() {
        eprintln!("skipping official Figma 1x goldens test: AKORT_FIGMA_GOLDENS_DIR unset/empty");
        return;
    }
    struct LoadedGolden<'a> {
        name: &'a str,
        node_id: &'a str,
        dims: (u32, u32),
        png: Vec<u8>,
    }
    let goldens_dir = PathBuf::from(raw_dir.trim());
    let expected_goldens: Vec<LoadedGolden<'_>> = FIGMA_1X_GOLDENS
        .iter()
        .map(|&(name, node_id, rel, dims)| {
            let p = goldens_dir.join(rel);
            assert!(
                p.is_file(),
                "missing official Figma golden `{name}` at `{}`",
                p.display()
            );
            let png = fs::read(&p).unwrap_or_else(|e| panic!("read `{}`: {e}", p.display()));
            assert!(!png.is_empty(), "empty official golden `{}`", p.display());
            LoadedGolden {
                name,
                node_id,
                dims,
                png,
            }
        })
        .collect();

    let fig_bytes = fs::read(&orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();
    let import_mem = RequestMemoryBudget::default();
    let (doc, assets) =
        import_fig_with_budget_and_limits(&fig_bytes, &import_mem, &limits).expect("import");
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let page_ids: Vec<NodeId> = doc.pages.iter().map(|p| p.id.clone()).collect();
    let resolved = resolve_doc_pages(&doc, &page_ids, &shaper, &limits);
    let asset_store = WorkspaceAssetStore::from_asset_store(assets);
    let rasterizer =
        Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &asset_store, &shaper, &icons)
            .with_limits(limits);

    let mut failures = Vec::new();
    for g in &expected_goldens {
        let (name, node_id, dims, expected_png) = (g.name, g.node_id, g.dims, &g.png);
        let out = rasterizer
            .render_node(&NodeId::new(node_id), &RasterOptions::default())
            .unwrap_or_else(|e| panic!("render `{name}` ({node_id}): {e}"));
        assert_eq!((out.image.width, out.image.height), dims, "dims `{name}`");
        let pt = parity_target(
            format!("figma_1x_{node_id}"),
            "orig.fig".to_owned(),
            node_id,
        );
        let rep = compare_png_bytes_with_budget(
            &out.png_bytes,
            expected_png,
            &pt,
            false,
            &RequestMemoryBudget::default(),
        )
        .unwrap_or_else(|e| panic!("compare `{name}` ({node_id}): {e}"));
        let d = rep.diff.as_ref().expect("PixelDiffReport");
        assert_eq!((d.width, d.height), dims, "golden dims `{name}`");
        eprintln!(
            "FIGMA_GOLDEN {name} ({node_id}): diff={:.4}% ssim={:.4}",
            d.diff_pct, d.ssim
        );
        if !(d.diff_pct <= FIGMA_GOLDEN_MAX_DIFF && d.ssim >= FIGMA_GOLDEN_MIN_SSIM && rep.passed) {
            failures.push(format!(
                "{name} ({node_id}): diff={:.4}% ssim={:.4} passed={} diag={:?}",
                d.diff_pct, d.ssim, rep.passed, rep.diagnostics
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "official Figma 1x goldens failed ({}/{}):\n{}",
        failures.len(),
        expected_goldens.len(),
        failures.join("\n")
    );
}
