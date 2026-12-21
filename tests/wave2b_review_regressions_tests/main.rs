#![forbid(unsafe_code)]

mod part_a;
mod part_b;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::ir::{AssetStore, BlendMode, ColorRgba, Paint, PaintKind, ParseMode};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue, compile_fig_with_budget,
    decode_binary_schema, encode_fig_container, encode_message,
};
use akort_design::lang::parse_source;
use akort_design::limits::RequestMemoryBudget;
use tempfile::TempDir;

pub(crate) const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
pub(crate) const CMD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUT_BYTES: u64 = 1024 * 1024;

pub(crate) struct CmdOut {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) elapsed: Duration,
}

fn read_cap(path: &Path) -> String {
    let Ok(f) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = f.take(MAX_OUT_BYTES).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

pub(crate) fn run_cmd(mut cmd: Command, timeout: Duration, label: &str) -> CmdOut {
    let io_dir = TempDir::new().expect("io tempdir");
    let (out_p, err_p) = (io_dir.path().join("out"), io_dir.path().join("err"));
    let out_f = File::create(&out_p).expect("create out");
    let err_f = File::create(&err_p).expect("create err");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(out_f))
        .stderr(Stdio::from(err_f));
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let deadline = started + timeout;
    let mut poll_ms = 5_u64;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{label} timed out after {:.1}s", timeout.as_secs_f64());
            }
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(poll_ms).min(rem));
                poll_ms = (poll_ms * 2).min(50);
            }
        }
    };
    CmdOut {
        status,
        stdout: read_cap(&out_p),
        stderr: read_cap(&err_p),
        elapsed: started.elapsed(),
    }
}

pub(crate) fn run_akort(args: &[&str], timeout: Duration) -> CmdOut {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    run_cmd(cmd, timeout, &format!("akort-design {}", args.join(" ")))
}

pub(crate) fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("create_dir_all");
    }
    fs::write(full, bytes).expect("write");
}

pub(crate) fn snapshot_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .expect("strip")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).expect("read"));
            }
        }
    }
    out
}

pub(crate) fn compile_minimal_fig(src: &str) -> Vec<u8> {
    let doc = parse_source(src, Some("design.akdesign"), ParseMode::LosslessImport)
        .expect("parse")
        .document;
    compile_fig_with_budget(
        &doc,
        &AssetStore::new(),
        None,
        &RequestMemoryBudget::default(),
    )
    .expect("compile fig")
}

pub(crate) type VecSeg = (u32, (f32, f32), u32, (f32, f32));

pub(crate) fn encode_vector_network(
    verts: &[(f32, f32)],
    segs: &[VecSeg],
    regions: &[(u32, Vec<Vec<u32>>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(verts.len() as u32).to_le_bytes());
    out.extend_from_slice(&(segs.len() as u32).to_le_bytes());
    out.extend_from_slice(&(regions.len() as u32).to_le_bytes());
    for &(x, y) in verts {
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
    }
    for &(s, ts, e, te) in segs {
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
        out.extend_from_slice(&ts.0.to_le_bytes());
        out.extend_from_slice(&ts.1.to_le_bytes());
        out.extend_from_slice(&e.to_le_bytes());
        out.extend_from_slice(&te.0.to_le_bytes());
        out.extend_from_slice(&te.1.to_le_bytes());
    }
    for (wr, loops) in regions {
        out.extend_from_slice(&wr.to_le_bytes());
        out.extend_from_slice(&(loops.len() as u32).to_le_bytes());
        for lp in loops {
            out.extend_from_slice(&(lp.len() as u32).to_le_bytes());
            for sidx in lp {
                out.extend_from_slice(&sidx.to_le_bytes());
            }
        }
    }
    out
}

pub(crate) fn solid_paint(color: ColorRgba, token_ref: Option<&str>) -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: token_ref.map(str::to_owned),
        },
    }
}

#[cfg(unix)]
pub(crate) fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

pub(crate) fn build_vector_fig(blob: Vec<u8>, w: f32, h: f32) -> Vec<u8> {
    let schema = decode_binary_schema(KIWI_SCHEMA_BIN).expect("schema");
    let obj = |entries: Vec<(&str, KiwiValue)>| {
        KiwiValue::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    };
    let guid = |s, l| {
        obj(vec![
            ("sessionID", KiwiValue::Uint(s)),
            ("localID", KiwiValue::Uint(l)),
        ])
    };
    let p_idx = |s, l| {
        obj(vec![
            ("guid", guid(s, l)),
            ("position", KiwiValue::String("!".to_owned())),
        ])
    };
    let xy = |x, y| obj(vec![("x", KiwiValue::Float(x)), ("y", KiwiValue::Float(y))]);
    let node = |g: (u32, u32), ty: &str, name: &str, extra: Vec<(&str, KiwiValue)>| {
        let mut fields = vec![
            ("guid", guid(g.0, g.1)),
            ("phase", KiwiValue::enum_named("CREATED")),
            ("type", KiwiValue::enum_named(ty)),
            ("name", KiwiValue::String(name.to_owned())),
        ];
        fields.extend(extra);
        obj(fields)
    };
    let doc_nc = node((0, 0), "DOCUMENT", "Document", vec![]);
    let page_nc = node(
        (1, 1),
        "CANVAS",
        "Page 1",
        vec![("parentIndex", p_idx(0, 0))],
    );
    let vec_nc = node(
        (1, 2),
        "VECTOR",
        "Vec",
        vec![
            ("parentIndex", p_idx(1, 1)),
            ("size", xy(w, h)),
            (
                "vectorData",
                obj(vec![
                    ("vectorNetworkBlob", KiwiValue::Uint(0)),
                    ("normalizedSize", xy(w, h)),
                ]),
            ),
        ],
    );
    let msg = obj(vec![
        ("type", KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID", KiwiValue::Uint(0)),
        ("ackID", KiwiValue::Uint(0)),
        (
            "nodeChanges",
            KiwiValue::Array(vec![doc_nc, page_nc, vec_nc]),
        ),
        (
            "blobs",
            KiwiValue::Array(vec![obj(vec![("bytes", KiwiValue::Bytes(blob))])]),
        ),
    ]);
    let data = encode_message(&schema, "Message", &msg).expect("encode message");
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("encode container")
}
