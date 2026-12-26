use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use akort_design::error::ErrorCode;
use akort_design::ir::{AkDesignDocument, NodeId, ParityTarget, ResolvedView, RgbaImage};
use akort_design::layout::TaffyLayoutEngine;
use akort_design::layout::taffy_adapter::compute_world_transforms_with_limits;
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::parity::decode_png_to_rgba;
use akort_design::scene::{expand_scene_with_limits, validate_tree_with_limits};
use akort_design::text_icons::CosmicTextShaper;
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
pub(crate) const ORACLE_C_MAX_DIFF: f64 = 2.0;
pub(crate) const ORACLE_C_MIN_SSIM: f64 = 0.96;
const ORACLE_C_THRESHOLD: f32 = 0.1;
/// Memory-regression ceiling for Sunrise, kept far below `MAX_PEAK_REQUEST_BYTES` on purpose.
pub(crate) const SUNRISE_PEAK_CEILING_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn sunrise_budget() -> RequestMemoryBudget {
    RequestMemoryBudget::new(SUNRISE_PEAK_CEILING_BYTES)
}

pub(crate) type PinnedTarget = (&'static str, &'static str, (u32, u32));

pub(crate) const PINNED: &[PinnedTarget] = &[
    ("cover", "31:28", (1600, 960)),
    ("foundations", "31:66", (1194, 1499)),
    ("notes", "31:2", (1368, 484)),
];

pub(crate) struct CmdOut {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) stdout_len: u64,
    pub(crate) stdout_sha256: String,
}

#[derive(Deserialize)]
pub(crate) struct RenderMeta {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) compiled_fig_sha256: String,
    #[serde(default)]
    pub(crate) cache_hit: bool,
    #[serde(default)]
    pub(crate) direct: bool,
}

#[derive(Deserialize)]
pub(crate) struct CliErrDetail {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
}

#[derive(Deserialize)]
pub(crate) struct CliErrOut {
    pub(crate) error: CliErrDetail,
}

pub(crate) struct SunriseTools {
    op_bin: PathBuf,
    font_dir: PathBuf,
}

impl SunriseTools {
    pub(crate) fn resolve() -> Self {
        Self {
            op_bin: resolve_openpencil_bin(OP_VER),
            font_dir: resolve_font_dir(),
        }
    }

    pub(crate) fn op_render(
        &self,
        fig: &Path,
        target: PinnedTarget,
        out: &Path,
        lbl: &str,
    ) -> Vec<u8> {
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

/// The outside file of every test here, all of which are ignored unless they are asked for.
pub(crate) fn sunrise_fig() -> PathBuf {
    let path = PathBuf::from(SUNRISE_FIG);
    assert!(path.is_file(), "`{SUNRISE_FIG}` is missing");
    path
}

/// The exports of Figma, also from outside.
pub(crate) fn figma_goldens_dir() -> PathBuf {
    let raw = std::env::var("AKORT_FIGMA_GOLDENS_DIR").unwrap_or_default();
    let dir = PathBuf::from(raw.trim());
    assert!(
        dir.is_dir(),
        "AKORT_FIGMA_GOLDENS_DIR `{}` is not a directory",
        dir.display()
    );
    dir
}

pub(crate) fn pstr(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

pub(crate) fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read `{}`: {e}", path.display()));
    assert!(!bytes.is_empty(), "empty `{}`", path.display());
    hex::encode(Sha256::digest(&bytes))
}

fn read_stdout_and_hash(path: &Path) -> (String, u64, String) {
    let mut f =
        File::open(path).unwrap_or_else(|e| panic!("open stdout `{}`: {e}", path.display()));
    let (mut hasher, mut preview, mut total) = (Sha256::new(), Vec::new(), 0_u64);
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).expect("read stdout");
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        let rem = (MAX_PIPE_BYTES as usize).saturating_sub(preview.len());
        if rem > 0 {
            preview.extend_from_slice(&buf[..n.min(rem)]);
        }
    }
    (
        String::from_utf8_lossy(&preview).into_owned(),
        total,
        hex::encode(hasher.finalize()),
    )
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
    let (stdout, stdout_len, stdout_sha256) = read_stdout_and_hash(&out_p);
    CmdOut {
        status,
        stdout,
        stderr: read_bounded(&err_p),
        stdout_len,
        stdout_sha256,
    }
}

pub(crate) fn run_akort_raw(args: &[&str], lbl: &str) -> CmdOut {
    run_cmd(Path::new(AKORT_BIN), args, None, CMD_TIMEOUT, lbl)
}

pub(crate) fn run_akort_ok(args: &[&str], lbl: &str) -> CmdOut {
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

pub(crate) fn orig_refs(
    tools: &SunriseTools,
    orig: &Path,
) -> &'static BTreeMap<&'static str, Vec<u8>> {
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

pub(crate) fn changed_rgba_pngs(actual: &[u8], expected: &[u8], lbl: &str) -> u64 {
    let mem = sunrise_budget();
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

pub(crate) fn assert_zero_rgba(actual: &[u8], expected: &[u8], lbl: &str) {
    let diff = changed_rgba_pngs(actual, expected, lbl);
    eprintln!("SUNRISE_ORACLE_A {lbl}: changed_px={diff}");
    assert_eq!(diff, 0, "Oracle A `{lbl}`: {diff} changed px");
}

pub(crate) fn assert_oracle_a_all(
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

pub(crate) fn single_rt(src: &Path, ws: &Path, out: &Path, tag: &str) -> String {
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

pub(crate) fn resolve_doc_pages(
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
        stored_geometry: BTreeSet::new(),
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

pub(crate) fn run_akort_render(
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

pub(crate) fn parity_target(name: String, source: String, node_id: &str) -> ParityTarget {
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

pub(crate) fn read_valid_png(path: &Path, dims: (u32, u32), lbl: &str) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read PNG `{lbl}`: {e}"));
    assert!(!bytes.is_empty(), "empty PNG `{lbl}`");
    let img = decode_png_to_rgba(&bytes, &sunrise_budget()).expect("decode PNG");
    assert_eq!((img.width, img.height), dims, "dims `{lbl}`");
    bytes
}

pub(crate) fn count_fig_files(root: &Path) -> usize {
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
