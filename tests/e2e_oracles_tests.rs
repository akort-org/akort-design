#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::ir::{
    BlendMode, ColorRgba, InstanceOverride, ModuleKind, NodeId, NodeKind, OverrideValue, Paint,
    PaintKind, ParityTarget, ParseMode, RgbaImage,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::{compare_png_bytes_with_budget, decode_png_to_rgba};
use akort_design::traits::DesignFormatter as _;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const MANIFEST_REL: &str = "tests/fixtures/oracle_manifest.toml";
const MAX_PIPE_BYTES: u64 = 4 * 1024 * 1024;
const ORACLE_C_MAX_DIFF_PCT: f64 = 2.0;
const ORACLE_C_MIN_SSIM: f64 = 0.96;
const ORACLE_C_COLOR_THRESHOLD: f32 = 0.1;

#[derive(Deserialize)]
struct OracleManifest {
    schema_version: u32,
    openpencil_version: String,
    font_policy: String,
    font_dirs: Vec<String>,
    timeout_base_secs: u64,
    timeout_per_target_secs: u64,
    suites: BTreeMap<String, SuiteEntry>,
    targets: Vec<ManifestTarget>,
}

#[derive(Deserialize)]
struct SuiteEntry {
    provenance: String,
    blocking: bool,
    file: String,
    sha256: String,
}

#[derive(Clone, Deserialize)]
struct ManifestTarget {
    name: String,
    suite: String,
    provenance: String,
    blocking: bool,
    file: String,
    node_id: String,
    width: u32,
    height: u32,
    sha256: String,
    input_file: Option<String>,
    input_node_id: Option<String>,
    mode_collection: Option<String>,
    mode: Option<String>,
    override_target: Option<String>,
    override_fill: Option<String>,
    override_text: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layout {
    Single,
    Split,
}

impl Layout {
    fn tag(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Split => "split",
        }
    }
}

struct CompiledSuite {
    work_dir: PathBuf,
    entry: String,
    fig: PathBuf,
    sha256: String,
}

struct CmdOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Clone, Copy)]
struct PassBudget {
    label: &'static str,
    deadline: Instant,
    total: Duration,
}

impl PassBudget {
    fn start(label: &'static str, total: Duration) -> Self {
        assert!(!total.is_zero(), "zero budget `{label}`");
        Self {
            label,
            deadline: Instant::now() + total,
            total,
        }
    }

    fn check(&self, stage: &str) -> Duration {
        let now = Instant::now();
        let s = self.total.as_secs();
        assert!(now < self.deadline, "`{}` > {s}s at `{stage}`", self.label);
        self.deadline.saturating_duration_since(now)
    }
}

struct OracleEnv {
    repo_root: PathBuf,
    font_dir: PathBuf,
    op_bin: PathBuf,
    manifest: OracleManifest,
    suites: Vec<(String, PathBuf)>,
    targets: Vec<ManifestTarget>,
}

impl OracleEnv {
    fn pass_budget(&self) -> Duration {
        self.stage_budget(self.targets.len())
    }

    fn stage_budget(&self, n: usize) -> Duration {
        let m = &self.manifest;
        Duration::from_secs(m.timeout_base_secs + m.timeout_per_target_secs * (n.max(1) as u64))
    }

    fn target_slice(&self) -> Duration {
        Duration::from_secs(self.manifest.timeout_per_target_secs.max(1))
    }

    fn build_slice(&self) -> Duration {
        let m = &self.manifest;
        Duration::from_secs(m.timeout_base_secs + m.timeout_per_target_secs)
    }

    fn op_render(
        &self,
        fig: &Path,
        node: &str,
        dims: (u32, u32),
        out: &Path,
        b: &PassBudget,
        lbl: &str,
    ) -> Vec<u8> {
        if let Some(p) = out.parent() {
            fs::create_dir_all(p).expect("mkdir png");
        }
        let (fs_p, os_p) = (pstr(fig), pstr(out));
        let args = [
            "export",
            &fs_p,
            "--node",
            node,
            "-f",
            "png",
            "-o",
            &os_p,
            "--font-policy",
            "strict",
        ];
        let env = Some(("OPENPENCIL_FONT_DIRS", self.font_dir.as_path()));
        let max = self.target_slice().min(b.check(lbl));
        let res = run_cmd(&self.op_bin, &args, env, max, lbl);
        assert!(
            res.status.success(),
            "openpencil `{lbl}` ({}): {}",
            res.status,
            res.stderr
        );
        let err = res.stderr.to_ascii_lowercase();
        let bad = err.contains("font-policy")
            || err.contains("font policy")
            || err.contains("missing font");
        assert!(!bad, "font-policy error on `{lbl}`: {}", res.stderr);
        let png = fs::read(out).unwrap_or_else(|e| panic!("missing PNG `{lbl}`: {e}"));
        assert!(!png.is_empty(), "empty PNG `{lbl}`");
        let img = decode_png_to_rgba(&png, &RequestMemoryBudget::default()).expect("decode PNG");
        assert_eq!((img.width, img.height), dims, "PNG dims mismatch `{lbl}`");
        png
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn pstr(p: &Path) -> String {
    p.to_string_lossy().into_owned()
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
    max: Duration,
    lbl: &str,
) -> CmdOutput {
    let io_dir = TempDir::new().expect("io tempdir");
    let (out_p, err_p) = (io_dir.path().join("stdout"), io_dir.path().join("stderr"));
    let out_f = File::create(&out_p).expect("create stdout");
    let err_f = File::create(&err_p).expect("create stderr");
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_f))
        .stderr(Stdio::from(err_f));
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn `{lbl}`: {e}"));
    let deadline = Instant::now() + max;
    let mut poll_ms = 5_u64;
    let status = loop {
        match child
            .try_wait()
            .unwrap_or_else(|e| panic!("try_wait `{lbl}`: {e}"))
        {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "`{lbl}` timed out ({:.1}s)\nstdout:{}\nstderr:{}",
                    max.as_secs_f64(),
                    read_bounded(&out_p),
                    read_bounded(&err_p)
                );
            }
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(poll_ms).min(rem));
                poll_ms = (poll_ms * 2).min(50);
            }
        }
    };
    CmdOutput {
        status,
        stdout: read_bounded(&out_p),
        stderr: read_bounded(&err_p),
    }
}

fn run_akort(args: &[&str], cap: Duration, b: &PassBudget, lbl: &str) -> CmdOutput {
    let out = run_cmd(Path::new(AKORT_BIN), args, None, cap.min(b.check(lbl)), lbl);
    assert!(
        out.status.success(),
        "akort `{lbl}` ({}): {}",
        out.status,
        out.stderr
    );
    out
}

fn resolve_openpencil_bin(expected_ver: &str) -> PathBuf {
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
        .expect("pinned openpencil binary not found");
    let v = run_cmd(
        &bin,
        &["--version"],
        None,
        Duration::from_secs(15),
        "op --version",
    );
    assert!(v.status.success(), "openpencil --version: {}", v.stderr);
    assert_eq!(v.stdout.trim(), expected_ver, "openpencil version mismatch");
    bin
}

fn load_env() -> OracleEnv {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let raw = fs::read_to_string(root.join(MANIFEST_REL)).expect("read manifest");
    assert!(!raw.trim().is_empty(), "empty oracle_manifest.toml");
    let m: OracleManifest = toml::from_str(&raw).expect("parse oracle_manifest.toml");

    assert_eq!(m.schema_version, 1, "bad schema_version");
    assert_eq!(
        m.font_policy, "strict",
        "manifest must enforce strict font_policy"
    );
    assert!(
        !m.openpencil_version.trim().is_empty(),
        "empty openpencil_version"
    );
    assert!(
        m.font_dirs.iter().any(|d| d == "assets/fonts"),
        "missing assets/fonts"
    );
    assert!(
        m.timeout_base_secs > 0 && m.timeout_per_target_secs > 0,
        "bad timeouts"
    );

    let font_dir = root.join("assets").join("fonts");
    let has_ttf = fs::read_dir(&font_dir)
        .expect("read assets/fonts")
        .filter_map(Result::ok)
        .any(|e| e.path().extension().is_some_and(|x| x == "ttf"));
    assert!(has_ttf, "assets/fonts has no .ttf fonts");

    for req in ["kitchen_sink", "mode_override_ref"] {
        assert!(
            m.suites.get(req).is_some_and(|s| s.blocking),
            "missing `{req}`"
        );
    }
    assert!(!m.targets.is_empty(), "empty target list");

    let mut suites = Vec::new();
    for (name, s) in &m.suites {
        if !s.blocking {
            let ok = name == "akort_suite" && s.provenance == "absent_unverified";
            assert!(ok, "disallowed non-blocking `{name}` ({})", s.provenance);
            continue;
        }
        assert!(!s.provenance.trim().is_empty() && s.provenance != "absent_unverified");
        assert!(s.sha256.len() == 64 && s.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        let fig = root.join(&s.file);
        let bytes = fs::read(&fig).unwrap_or_else(|e| panic!("missing `{}`: {e}", s.file));
        assert!(!bytes.is_empty(), "empty fixture `{}`", s.file);
        assert_eq!(sha256_hex(&bytes), s.sha256, "sha256 mismatch `{name}`");
        suites.push((name.clone(), fig));
    }
    assert!(!suites.is_empty(), "0 blocking suites");

    let mut seen = BTreeSet::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut targets = Vec::new();
    for t in &m.targets {
        let key = format!("{}/{}", t.suite, t.name);
        assert!(seen.insert(key.clone()), "duplicate `{key}`");
        let s = m
            .suites
            .get(&t.suite)
            .unwrap_or_else(|| panic!("unknown `{key}`"));
        assert!(t.blocking && s.blocking, "skipped target `{key}`");
        assert_eq!(
            (&t.file, &t.sha256, &t.provenance),
            (&s.file, &s.sha256, &s.provenance)
        );
        assert!(
            !t.node_id.trim().is_empty() && t.width > 0 && t.height > 0,
            "bad `{key}`"
        );
        if t.suite == "mode_override_ref" {
            assert_eq!(t.input_file.as_deref(), Some(s.file.as_str()));
            let in_id = t.input_node_id.as_deref().expect("input_node_id");
            assert!(
                !in_id.trim().is_empty() && in_id != t.node_id,
                "bad input_node_id"
            );
        }
        *counts.entry(t.suite.clone()).or_default() += 1;
        targets.push(t.clone());
    }
    assert!(!targets.is_empty(), "0 runnable targets");
    for (name, _) in &suites {
        assert!(
            counts.get(name).copied().unwrap_or(0) > 0,
            "0 targets in `{name}`"
        );
    }

    let op_bin = resolve_openpencil_bin(&m.openpencil_version);
    OracleEnv {
        repo_root: root,
        font_dir,
        op_bin,
        manifest: m,
        suites,
        targets,
    }
}

fn changed_rgba(a: &RgbaImage, b: &RgbaImage) -> u64 {
    assert_eq!(
        (a.width, a.height),
        (b.width, b.height),
        "RGBA dims mismatch"
    );
    a.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0.iter())
        .filter(|(x, y)| x != y)
        .count() as u64
}

fn assert_zero_rgba(actual: &[u8], expected: &[u8], lbl: &str) {
    let mem = RequestMemoryBudget::default();
    let a = decode_png_to_rgba(actual, &mem).expect("decode actual");
    let b = decode_png_to_rgba(expected, &mem).expect("decode expected");
    let diff = changed_rgba(&a, &b);
    assert_eq!(diff, 0, "Oracle A `{lbl}`: {diff} changed RGBA pixels");
    assert_eq!(a.pixels, b.pixels, "Oracle A `{lbl}`: exact RGBA mismatch");
}

fn build_ws(
    dir: &Path,
    entry: &str,
    out_fig: &Path,
    extra: &[&str],
    cap: Duration,
    b: &PassBudget,
    lbl: &str,
) -> String {
    if let Some(p) = out_fig.parent() {
        fs::create_dir_all(p).expect("mkdir fig");
    }
    let (rs, os) = (pstr(dir), pstr(out_fig));
    let mut args = vec!["--root", &rs, "build", entry, "-o", &os];
    args.extend_from_slice(extra);
    run_akort(&args, cap, b, lbl);
    let bytes = fs::read(out_fig).unwrap_or_else(|e| panic!("missing `{lbl}` .fig: {e}"));
    assert!(!bytes.is_empty(), "empty .fig `{lbl}`");
    sha256_hex(&bytes)
}

fn import_and_build(
    layout: Layout,
    fig: &Path,
    suite: &str,
    dir: &Path,
    out: &Path,
    cap: Duration,
    b: &PassBudget,
) -> CompiledSuite {
    fs::create_dir_all(dir).expect("mkdir ws");
    let fp = pstr(fig);
    let entry = match layout {
        Layout::Single => {
            let e = format!("{suite}.akdesign");
            let os = pstr(&dir.join(&e));
            run_akort(
                &["import", &fp, "-o", &os],
                cap,
                b,
                &format!("import single {suite}"),
            );
            e
        }
        Layout::Split => {
            let ds = pstr(dir);
            run_akort(
                &["import", "--split", &fp, "-o", &ds],
                cap,
                b,
                &format!("import split {suite}"),
            );
            "akdesign.toml".to_owned()
        }
    };
    let sha256 = build_ws(
        dir,
        &entry,
        out,
        &[],
        cap,
        b,
        &format!("build {} {suite}", layout.tag()),
    );
    CompiledSuite {
        work_dir: dir.to_path_buf(),
        entry,
        fig: out.to_path_buf(),
        sha256,
    }
}

fn copy_ws(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir copy");
    for e in fs::read_dir(src).expect("readdir") {
        let e = e.expect("entry");
        if e.file_name() == ".akort" {
            continue;
        }
        let (from, to) = (e.path(), dst.join(e.file_name()));
        if from.is_dir() {
            copy_ws(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy file");
        }
    }
}

fn collect_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(cur).expect("readdir") {
            let p = e.expect("entry").path();
            let rel = p
                .strip_prefix(base)
                .expect("strip")
                .to_string_lossy()
                .replace('\\', "/");
            if rel == ".akort" || rel.starts_with(".akort/") {
                continue;
            }
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(rel, fs::read(&p).expect("read file"));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

fn kind_for(rel: &str, layout: Layout) -> ModuleKind {
    if layout == Layout::Single {
        ModuleKind::SingleFile
    } else if rel.starts_with("screens/") {
        ModuleKind::Screen
    } else if rel.starts_with("components/") {
        ModuleKind::Component
    } else if rel.starts_with("tokens/") {
        ModuleKind::Token
    } else {
        ModuleKind::Page
    }
}

fn apply_override_edit(dir: &Path, layout: Layout, in_id: &str, tgt: &str, fill: &str, text: &str) {
    let mut mods = BTreeMap::new();
    for (rel, bytes) in collect_tree(dir) {
        if !rel.ends_with(".akdesign") {
            continue;
        }
        let src = std::str::from_utf8(&bytes).expect("utf8");
        let mut p = parse_source(src, Some(&rel), ParseMode::LosslessImport).expect("parse");
        p.kind = kind_for(&rel, layout);
        mods.insert(rel, p);
    }
    let (t_rel, iid, comp_raw) = mods
        .iter()
        .find_map(|(rel, m)| {
            let p = m.document.nodes.get(&NodeId::new(in_id))?;
            let id = p.children.iter().find(|c| {
                m.document
                    .nodes
                    .get(*c)
                    .is_some_and(|n| n.kind == NodeKind::Instance && n.name == tgt)
            })?;
            Some((
                rel.clone(),
                id.clone(),
                m.document.nodes.get(id)?.component_id.clone()?,
            ))
        })
        .unwrap_or_else(|| panic!("instance `{tgt}` under `{in_id}` not found"));

    let comp_id = comp_raw
        .as_str()
        .rsplit_once('.')
        .map_or(comp_raw.as_str(), |(_, id)| id);
    let txt_id = mods
        .values()
        .find_map(|m| {
            let c = m.document.nodes.get(&NodeId::new(comp_id))?;
            c.children.iter().find(|id| {
                m.document
                    .nodes
                    .get(*id)
                    .is_some_and(|n| n.kind == NodeKind::Text)
            })
        })
        .cloned()
        .unwrap_or_else(|| panic!("text child of `{comp_id}` not found"));

    let color = ColorRgba::from_hex(fill).expect("hex color");
    let m = mods.get_mut(&t_rel).expect("target module");
    let inst = m.document.nodes.get_mut(&iid).expect("instance");
    inst.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    }];
    inst.instance_overrides
        .retain(|ov| ov.target_path != txt_id.as_str());
    inst.instance_overrides.push(InstanceOverride {
        target_path: txt_id.as_str().to_owned(),
        value: OverrideValue::Text(text.to_owned()),
    });
    let out = AkDesignFormatter::new().format_module(m).expect("format");
    fs::write(dir.join(&t_rel), out).expect("write");
}

fn mutate_one_px(dir: &Path, entry: &str, root_id: &str) {
    let path = dir.join(entry);
    let src = fs::read_to_string(&path).expect("read");
    let mut m = parse_source(&src, Some(entry), ParseMode::LosslessImport).expect("parse");
    m.kind = ModuleKind::SingleFile;
    let mut stack = vec![NodeId::new(root_id)];
    let mut hit = None;
    while let Some(id) = stack.pop() {
        let Some(n) = m.document.nodes.get(&id) else {
            continue;
        };
        if n.kind == NodeKind::Rectangle && !n.fills.is_empty() && id.as_str() != root_id {
            hit = Some(id);
            break;
        }
        stack.extend(n.children.iter().rev().cloned());
    }
    let id = hit.unwrap_or_else(|| panic!("no painted rect under `{root_id}`"));
    m.document.nodes.get_mut(&id).expect("node").transform.m02 += 1.0;
    let out = AkDesignFormatter::new().format_module(&m).expect("format");
    fs::write(&path, out).expect("write");
}

#[test]
fn oracle_a_skia_exact_zero_rgba_single_split_overrides_and_mutation() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");

    let ref_b = PassBudget::start("oracle-a-ref", env.pass_budget());
    let mut refs = BTreeMap::new();
    for (i, t) in env.targets.iter().enumerate() {
        let fig = env.repo_root.join(&t.file);
        let out = tmp.path().join(format!("ref_{i}_{}.png", t.name));
        let lbl = format!("ref {}/{}", t.suite, t.name);
        let png = env.op_render(&fig, &t.node_id, (t.width, t.height), &out, &ref_b, &lbl);
        refs.insert((t.suite.clone(), t.name.clone()), png);
    }

    let mut compiled = BTreeMap::new();
    for (layout, plbl) in [
        (Layout::Single, "oracle-a-single"),
        (Layout::Split, "oracle-a-split"),
    ] {
        let b = PassBudget::start(plbl, env.pass_budget());
        for (suite, fig) in &env.suites {
            let dir = tmp.path().join(format!("{}_{suite}", layout.tag()));
            let out = tmp.path().join(format!("{}_{suite}.fig", layout.tag()));
            compiled.insert(
                (layout, suite.clone()),
                import_and_build(layout, fig, suite, &dir, &out, env.build_slice(), &b),
            );
        }
        for (i, t) in env.targets.iter().enumerate() {
            let cs = &compiled[&(layout, t.suite.clone())];
            let out = tmp
                .path()
                .join(format!("{}_{i}_{}.png", layout.tag(), t.name));
            let lbl = format!("{} {}/{}", layout.tag(), t.suite, t.name);
            let got = env.op_render(&cs.fig, &t.node_id, (t.width, t.height), &out, &b, &lbl);
            assert_zero_rgba(&got, &refs[&(t.suite.clone(), t.name.clone())], &lbl);
            b.check(&format!("after compare {lbl}"));
        }
    }

    let mor: Vec<&ManifestTarget> = env
        .targets
        .iter()
        .filter(|t| t.suite == "mode_override_ref")
        .collect();
    assert!(!mor.is_empty(), "mode_override_ref has 0 targets");
    let app_b = PassBudget::start("oracle-a-applied", env.stage_budget(mor.len() * 2));
    for layout in [Layout::Single, Layout::Split] {
        let base = &compiled[&(layout, "mode_override_ref".to_owned())];
        for t in &mor {
            let in_id = t.input_node_id.as_deref().expect("input_node_id");
            assert_ne!(in_id, t.node_id);
            let out_fig = tmp
                .path()
                .join(format!("app_{}_{}.fig", layout.tag(), t.name));
            let out_png = tmp
                .path()
                .join(format!("app_{}_{}.png", layout.tag(), t.name));
            if let (Some(col), Some(mode)) = (t.mode_collection.as_deref(), t.mode.as_deref()) {
                let m_arg = format!("{col}={mode}");
                let lbl = format!("mode {} {} ({m_arg})", layout.tag(), t.name);
                build_ws(
                    &base.work_dir,
                    &base.entry,
                    &out_fig,
                    &["--mode", &m_arg],
                    env.build_slice(),
                    &app_b,
                    &lbl,
                );
            } else if let (Some(ot), Some(of), Some(ox)) = (
                t.override_target.as_deref(),
                t.override_fill.as_deref(),
                t.override_text.as_deref(),
            ) {
                let edit = tmp.path().join(format!("ov_{}_{}", layout.tag(), t.name));
                copy_ws(&base.work_dir, &edit);
                apply_override_edit(&edit, layout, in_id, ot, of, ox);
                let lbl = format!("override {} {}", layout.tag(), t.name);
                build_ws(
                    &edit,
                    &base.entry,
                    &out_fig,
                    &[],
                    env.build_slice(),
                    &app_b,
                    &lbl,
                );
            } else {
                panic!(
                    "mode_override_ref `{}` missing mode/override fields",
                    t.name
                );
            }
            let lbl = format!(
                "applied {} {} ({in_id} vs {})",
                layout.tag(),
                t.name,
                t.node_id
            );
            let got = env.op_render(&out_fig, in_id, (t.width, t.height), &out_png, &app_b, &lbl);
            assert_zero_rgba(&got, &refs[&(t.suite.clone(), t.name.clone())], &lbl);
            app_b.check(&format!("after compare {lbl}"));
        }
    }

    let mut_b = PassBudget::start("oracle-a-mutation", env.stage_budget(1));
    let ks = env
        .targets
        .iter()
        .find(|t| t.suite == "kitchen_sink")
        .expect("ks target");
    let base_ks = &compiled[&(Layout::Single, "kitchen_sink".to_owned())];
    let mut_dir = tmp.path().join("mut_single_ks");
    copy_ws(&base_ks.work_dir, &mut_dir);
    mutate_one_px(&mut_dir, &base_ks.entry, &ks.node_id);
    let mut_fig = tmp.path().join("mut_ks.fig");
    build_ws(
        &mut_dir,
        &base_ks.entry,
        &mut_fig,
        &[],
        env.build_slice(),
        &mut_b,
        "build 1px mutation",
    );
    let out_p = tmp.path().join("mut_ks.png");
    let mut_png = env.op_render(
        &mut_fig,
        &ks.node_id,
        (ks.width, ks.height),
        &out_p,
        &mut_b,
        "mut",
    );
    let mem = RequestMemoryBudget::default();
    let a = decode_png_to_rgba(&mut_png, &mem).expect("decode mut");
    let b =
        decode_png_to_rgba(&refs[&(ks.suite.clone(), ks.name.clone())], &mem).expect("decode ref");
    assert!(
        changed_rgba(&a, &b) > 0,
        "1-px mutation must yield changed_pixels > 0"
    );
}

#[test]
fn oracle_b_second_roundtrip_sha256_and_canonical_tree_determinism() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");
    let p = tmp.path();
    let run_pair = |layout: Layout, orig: &Path, suite: &str, pfx: &str, b: &PassBudget| {
        let first = import_and_build(
            layout,
            orig,
            suite,
            &p.join(format!("{pfx}1_{suite}")),
            &p.join(format!("{pfx}1_{suite}.fig")),
            env.build_slice(),
            b,
        );
        let second = import_and_build(
            layout,
            &first.fig,
            suite,
            &p.join(format!("{pfx}2_{suite}")),
            &p.join(format!("{pfx}2_{suite}.fig")),
            env.build_slice(),
            b,
        );
        (first, second)
    };

    let b_single = PassBudget::start("oracle-b-single", env.pass_budget());
    for (suite, orig) in &env.suites {
        let (s1, s2) = run_pair(Layout::Single, orig, suite, "s", &b_single);
        let src = format!("{suite}.akdesign");
        let env_f = format!("{suite}.akdesign.fig-envelope.json");
        let (t1, t2) = (collect_tree(&s1.work_dir), collect_tree(&s2.work_dir));
        assert!(
            t1.get(&src).is_some_and(|b| !b.is_empty()),
            "missing `{src}`"
        );
        assert!(
            t1.get(&env_f).is_some_and(|b| !b.is_empty()),
            "missing `{env_f}`"
        );
        assert_eq!(t1.get(&src), t2.get(&src), "single source drift `{suite}`");
        assert_eq!(
            t1.get(&env_f),
            t2.get(&env_f),
            "single envelope drift `{suite}`"
        );
        assert_eq!(t1, t2, "single tree drift `{suite}`");
        assert_eq!(s1.sha256, s2.sha256, "single .fig SHA-256 drift `{suite}`");
        b_single.check(&format!("after compare single {suite}"));
    }

    let b_split = PassBudget::start("oracle-b-split", env.pass_budget());
    for (suite, orig) in &env.suites {
        let (d1, d2) = run_pair(Layout::Split, orig, suite, "d", &b_split);
        let (dt1, dt2) = (collect_tree(&d1.work_dir), collect_tree(&d2.work_dir));
        assert!(
            dt1.get("akdesign.toml").is_some_and(|b| !b.is_empty()),
            "missing akdesign.toml"
        );
        assert!(
            dt1.get("preservation/fig-envelope.json")
                .is_some_and(|b| !b.is_empty())
        );
        assert!(
            dt1.keys().any(|k| k.starts_with("screens/")),
            "missing screens/*"
        );
        assert_eq!(
            dt1.keys().collect::<Vec<_>>(),
            dt2.keys().collect::<Vec<_>>(),
            "split paths drift"
        );
        assert_eq!(dt1, dt2, "split file bytes drift `{suite}`");
        assert_eq!(d1.sha256, d2.sha256, "split .fig SHA-256 drift `{suite}`");
        b_split.check(&format!("after compare split {suite}"));
    }
}

#[test]
fn oracle_c_pure_rust_raster_vs_openpencil_skia_parity() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");
    let mut worst_diff: (f64, String) = (-1.0, String::new());
    let mut lowest_ssim: (f64, String) = (2.0, String::new());

    for (layout, plbl) in [
        (Layout::Single, "oracle-c-single"),
        (Layout::Split, "oracle-c-split"),
    ] {
        let b = PassBudget::start(plbl, env.pass_budget());
        let mut suites = BTreeMap::new();
        for (suite, orig) in &env.suites {
            let dir = tmp.path().join(format!("{}_{suite}", layout.tag()));
            let out = tmp.path().join(format!("{}_{suite}.fig", layout.tag()));
            suites.insert(
                suite.clone(),
                import_and_build(layout, orig, suite, &dir, &out, env.build_slice(), &b),
            );
        }
        for (i, t) in env.targets.iter().enumerate() {
            let cs = &suites[&t.suite];
            let target_b = PassBudget {
                label: plbl,
                deadline: (Instant::now() + env.target_slice()).min(b.deadline),
                total: env.target_slice(),
            };
            let rust_p = tmp
                .path()
                .join(format!("rust_{}_{i}_{}.png", layout.tag(), t.name));
            let (rs, rp) = (pstr(&cs.work_dir), pstr(&rust_p));
            let args = [
                "--root", &rs, "--json", "render", &cs.entry, "--node", &t.node_id, "-f", "png",
                "-o", &rp,
            ];
            let out = run_akort(
                &args,
                env.target_slice(),
                &target_b,
                &format!("rust {} {}/{}", layout.tag(), t.suite, t.name),
            );
            let meta: Value = serde_json::from_str(&out.stdout).expect("render JSON");
            assert_eq!(
                meta.get("compiled_fig_sha256").and_then(Value::as_str),
                Some(cs.sha256.as_str())
            );
            let rust_png = fs::read(&rust_p).expect("read rust PNG");
            assert!(!rust_png.is_empty(), "empty rust PNG");

            let skia_p = tmp
                .path()
                .join(format!("skia_{}_{i}_{}.png", layout.tag(), t.name));
            let lbl = format!("skia {} {}/{}", layout.tag(), t.suite, t.name);
            let skia_png = env.op_render(
                &cs.fig,
                &t.node_id,
                (t.width, t.height),
                &skia_p,
                &target_b,
                &lbl,
            );

            let pt = ParityTarget {
                name: format!("{}__{}__{}", layout.tag(), t.suite, t.name),
                source: t.file.clone(),
                node_id: Some(t.node_id.clone()),
                max_diff_pct: ORACLE_C_MAX_DIFF_PCT,
                color_threshold: ORACLE_C_COLOR_THRESHOLD,
                min_ssim: ORACLE_C_MIN_SSIM,
                ignore_aa: true,
                ..ParityTarget::default()
            };
            let mem = RequestMemoryBudget::default();
            let rep = compare_png_bytes_with_budget(&rust_png, &skia_png, &pt, false, &mem)
                .unwrap_or_else(|e| panic!("Oracle C compare `{}`: {e}", pt.name));
            let d = rep.diff.as_ref().expect("PixelDiffReport");
            assert_eq!(
                (d.width, d.height),
                (t.width, t.height),
                "Oracle C dims `{}`",
                pt.name
            );
            if d.diff_pct > worst_diff.0 {
                worst_diff = (d.diff_pct, pt.name.clone());
            }
            if d.ssim < lowest_ssim.0 {
                lowest_ssim = (d.ssim, pt.name.clone());
            }
            eprintln!(
                "ORACLE_C {}: diff_pct={:.4}% ssim={:.4}",
                pt.name, d.diff_pct, d.ssim
            );
            assert!(
                d.diff_pct <= ORACLE_C_MAX_DIFF_PCT && d.ssim >= ORACLE_C_MIN_SSIM && rep.passed,
                "Oracle C `{}`: diff={:.4}% ssim={:.4} diag={:?}",
                pt.name,
                d.diff_pct,
                d.ssim,
                rep.diagnostics
            );
            target_b.check(&format!("after compare {}", pt.name));
        }
    }
    eprintln!(
        "ORACLE_C_SUMMARY worst_diff_pct={:.4}% ({}) lowest_ssim={:.4} ({})",
        worst_diff.0, worst_diff.1, lowest_ssim.0, lowest_ssim.1
    );
}
