#![forbid(unsafe_code)]

mod oracle_c_neg;
mod oracles_ab;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::decode_png_to_rgba;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const MANIFEST_REL: &str = "tests/fixtures/oracle_manifest.toml";
const MAX_PIPE_BYTES: u64 = 4 * 1024 * 1024;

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
pub(crate) struct ManifestTarget {
    pub(crate) name: String,
    pub(crate) suite: String,
    provenance: String,
    blocking: bool,
    pub(crate) file: String,
    pub(crate) node_id: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    sha256: String,
    input_file: Option<String>,
    pub(crate) input_node_id: Option<String>,
    pub(crate) mode_collection: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) override_target: Option<String>,
    pub(crate) override_fill: Option<String>,
    pub(crate) override_text: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Layout {
    Single,
    Split,
}

impl Layout {
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Split => "split",
        }
    }
}

pub(crate) struct CompiledSuite {
    pub(crate) work_dir: PathBuf,
    pub(crate) entry: String,
    pub(crate) fig: PathBuf,
    pub(crate) sha256: String,
}

pub(crate) struct CmdOutput {
    status: ExitStatus,
    pub(crate) stdout: String,
    stderr: String,
}

#[derive(Clone, Copy)]
pub(crate) struct PassBudget {
    label: &'static str,
    deadline: Instant,
    total: Duration,
}

impl PassBudget {
    pub(crate) fn start(label: &'static str, total: Duration) -> Self {
        assert!(!total.is_zero(), "zero budget `{label}`");
        Self {
            label,
            deadline: Instant::now() + total,
            total,
        }
    }

    pub(crate) fn check(&self, stage: &str) -> Duration {
        let now = Instant::now();
        let s = self.total.as_secs();
        assert!(now < self.deadline, "`{}` > {s}s at `{stage}`", self.label);
        self.deadline.saturating_duration_since(now)
    }

    pub(crate) fn sub(&self, slice: Duration) -> Self {
        Self {
            label: self.label,
            deadline: (Instant::now() + slice).min(self.deadline),
            total: slice,
        }
    }
}

pub(crate) struct OracleEnv {
    pub(crate) repo_root: PathBuf,
    font_dir: PathBuf,
    op_bin: PathBuf,
    manifest: OracleManifest,
    pub(crate) suites: Vec<(String, PathBuf)>,
    pub(crate) targets: Vec<ManifestTarget>,
}

impl OracleEnv {
    pub(crate) fn pass_budget(&self) -> Duration {
        self.stage_budget(self.targets.len())
    }

    pub(crate) fn stage_budget(&self, n: usize) -> Duration {
        let m = &self.manifest;
        Duration::from_secs(m.timeout_base_secs + m.timeout_per_target_secs * (n.max(1) as u64))
    }

    pub(crate) fn target_slice(&self) -> Duration {
        Duration::from_secs(self.manifest.timeout_per_target_secs.max(1))
    }

    pub(crate) fn build_slice(&self) -> Duration {
        let m = &self.manifest;
        Duration::from_secs(m.timeout_base_secs + m.timeout_per_target_secs)
    }

    pub(crate) fn op_render(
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
        b.check(&format!("after render {lbl}"));
        png
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn pstr(p: &Path) -> String {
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

pub(crate) fn run_akort(args: &[&str], cap: Duration, b: &PassBudget, lbl: &str) -> CmdOutput {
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

pub(crate) fn load_env() -> OracleEnv {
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

pub(crate) fn build_ws(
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

pub(crate) fn import_and_build(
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
