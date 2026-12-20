#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::fs::WorkspaceFs as _;
use akort_design::ir::NodeKind;
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue, decode_binary_schema,
    encode_fig_container, encode_message, import_fig_with_budget,
};
use akort_design::limits::RequestMemoryBudget;
use akort_design::raster::paint::dash_and_stroke_budgeted;
use tempfile::TempDir;
use tiny_skia::{PathBuilder, Stroke as SkiaStroke, StrokeDash};

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const CMD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUT_BYTES: u64 = 1024 * 1024;

struct CmdOut {
    status: ExitStatus,
    stderr: String,
}

fn read_cap(path: &Path) -> String {
    let mut buf = Vec::new();
    if let Ok(f) = File::open(path) {
        let _ = f.take(MAX_OUT_BYTES).read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn run_cmd(mut cmd: Command, timeout: Duration, label: &str) -> CmdOut {
    let io = TempDir::new().expect("io");
    let (out_p, err_p) = (io.path().join("out"), io.path().join("err"));
    let (s_out, s_err) = (
        File::create(&out_p).expect("out"),
        File::create(&err_p).expect("err"),
    );
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(s_out))
        .stderr(Stdio::from(s_err));
    let deadline = Instant::now() + timeout;
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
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
                std::thread::sleep(
                    Duration::from_millis(poll_ms)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
                poll_ms = (poll_ms * 2).min(50);
            }
        }
    };
    CmdOut {
        status,
        stderr: read_cap(&err_p),
    }
}

fn run_akort(args: &[&str], timeout: Duration) -> CmdOut {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    run_cmd(cmd, timeout, &format!("akort-design {}", args.join(" ")))
}

fn wf(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("mkdir");
    }
    fs::write(full, bytes).expect("write");
}

type VecSeg = (u32, (f32, f32), u32, (f32, f32));

fn encode_vector_network(
    verts: &[(f32, f32)],
    segs: &[VecSeg],
    regions: &[(u32, Vec<Vec<u32>>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    for n in [verts.len(), segs.len(), regions.len()] {
        out.extend_from_slice(&(n as u32).to_le_bytes());
    }
    for &(x, y) in verts {
        for v in [0.0_f32.to_bits(), x.to_bits(), y.to_bits()] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    for &(s, ts, e, te) in segs {
        for v in [
            0_u32,
            s,
            ts.0.to_bits(),
            ts.1.to_bits(),
            e,
            te.0.to_bits(),
            te.1.to_bits(),
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (wr, loops) in regions {
        out.extend_from_slice(&wr.to_le_bytes());
        out.extend_from_slice(&(loops.len() as u32).to_le_bytes());
        for lp in loops {
            out.extend_from_slice(&(lp.len() as u32).to_le_bytes());
            for si in lp {
                out.extend_from_slice(&si.to_le_bytes());
            }
        }
    }
    out
}

fn build_mixed_vector_fig(with_paints: bool) -> Vec<u8> {
    let verts = [
        (0.0, 0.0),
        (40.0, 0.0),
        (20.0, 30.0),
        (50.0, 0.0),
        (90.0, 0.0),
        (70.0, 30.0),
        (10.0, 80.0),
        (90.0, 80.0),
    ];
    let segs = [
        (0, (0.0, 0.0), 1, (0.0, 0.0)),
        (1, (0.0, 0.0), 2, (0.0, 0.0)),
        (2, (0.0, 0.0), 0, (0.0, 0.0)),
        (3, (0.0, 0.0), 4, (0.0, 0.0)),
        (4, (0.0, 0.0), 5, (0.0, 0.0)),
        (5, (0.0, 0.0), 3, (0.0, 0.0)),
        (6, (0.0, 0.0), 7, (0.0, 0.0)),
    ];
    let blob = encode_vector_network(
        &verts,
        &segs,
        &[(0, vec![vec![0, 1, 2]]), (1, vec![vec![3, 4, 5]])],
    );
    let schema = decode_binary_schema(KIWI_SCHEMA_BIN).expect("schema");
    let obj = |e: Vec<(&str, KiwiValue)>| {
        KiwiValue::Object(e.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    };
    let guid = |s, l| {
        obj(vec![
            ("sessionID", KiwiValue::Uint(s)),
            ("localID", KiwiValue::Uint(l)),
        ])
    };
    let pidx = |s, l| {
        obj(vec![
            ("guid", guid(s, l)),
            ("position", KiwiValue::String("!".to_owned())),
        ])
    };
    let xy = |x, y| obj(vec![("x", KiwiValue::Float(x)), ("y", KiwiValue::Float(y))]);
    let paint = |r, g, b| {
        obj(vec![
            ("type", KiwiValue::enum_named("SOLID")),
            (
                "color",
                obj(vec![
                    ("r", KiwiValue::Float(r)),
                    ("g", KiwiValue::Float(g)),
                    ("b", KiwiValue::Float(b)),
                    ("a", KiwiValue::Float(1.0)),
                ]),
            ),
            ("opacity", KiwiValue::Float(1.0)),
            ("visible", KiwiValue::Bool(true)),
        ])
    };
    let mut vec_fields = vec![
        ("guid", guid(1, 2)),
        ("phase", KiwiValue::enum_named("CREATED")),
        ("type", KiwiValue::enum_named("VECTOR")),
        ("name", KiwiValue::String("Vec".to_owned())),
        ("parentIndex", pidx(1, 1)),
        ("size", xy(100.0, 100.0)),
        (
            "vectorData",
            obj(vec![
                ("vectorNetworkBlob", KiwiValue::Uint(0)),
                ("normalizedSize", xy(100.0, 100.0)),
            ]),
        ),
    ];
    if with_paints {
        vec_fields.push(("fillPaints", KiwiValue::Array(vec![paint(0.9, 0.1, 0.1)])));
        vec_fields.push(("strokePaints", KiwiValue::Array(vec![paint(0.1, 0.3, 0.9)])));
        vec_fields.push(("strokeWeight", KiwiValue::Float(4.0)));
    }
    let msg = obj(vec![
        ("type", KiwiValue::enum_named("NODE_CHANGES")),
        ("sessionID", KiwiValue::Uint(0)),
        ("ackID", KiwiValue::Uint(0)),
        (
            "nodeChanges",
            KiwiValue::Array(vec![
                obj(vec![
                    ("guid", guid(0, 0)),
                    ("phase", KiwiValue::enum_named("CREATED")),
                    ("type", KiwiValue::enum_named("DOCUMENT")),
                    ("name", KiwiValue::String("Doc".to_owned())),
                ]),
                obj(vec![
                    ("guid", guid(1, 1)),
                    ("phase", KiwiValue::enum_named("CREATED")),
                    ("type", KiwiValue::enum_named("CANVAS")),
                    ("name", KiwiValue::String("Page".to_owned())),
                    ("parentIndex", pidx(0, 0)),
                ]),
                obj(vec_fields),
            ]),
        ),
        (
            "blobs",
            KiwiValue::Array(vec![obj(vec![("bytes", KiwiValue::Bytes(blob))])]),
        ),
    ]);
    let data = encode_message(&schema, "Message", &msg).expect("encode");
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("container")
}

fn find_akdesign_with(dir: &Path, needle: &str) -> (PathBuf, String) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "akdesign") {
                let text = fs::read_to_string(&p).expect("read");
                if text.contains(needle) {
                    return (p, text);
                }
            }
        }
    }
    panic!("no .akdesign containing `{needle}` in {}", dir.display());
}

#[test]
fn f200_f214_import_vector_network_retains_budget_until_drop() {
    let fig = build_mixed_vector_fig(false);
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let (doc, assets) = import_fig_with_budget(&fig, &budget).expect("import");
    assert!(budget.current_bytes() > 0);
    drop(assets);
    assert!(
        budget.current_bytes() > 0,
        "doc.preserved must retain budget reservation"
    );
    drop(doc);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn f202_dash_and_stroke_budgeted_retains_stroked_path_reservation() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(100.0, 0.0);
    pb.line_to(100.0, 40.0);
    let path = pb.finish().expect("path");
    let cases: [(&[f32], Option<StrokeDash>); 2] = [
        (&[4.0, 2.0], StrokeDash::new(vec![4.0, 2.0], 0.0)),
        (&[], None),
    ];
    for (pat, dash) in cases {
        let budget = RequestMemoryBudget::new(1024 * 1024);
        let mut stroke = SkiaStroke {
            width: 2.0,
            dash,
            ..SkiaStroke::default()
        };
        let (stroked, res) = dash_and_stroke_budgeted(&path, pat, &mut stroke, 1.0, &budget)
            .expect("ok")
            .expect("some");
        assert!(
            stroked.segments().next().is_some()
                && res.bytes() > 0
                && budget.current_bytes() >= res.bytes()
        );
        drop(res);
        assert_eq!(budget.current_bytes(), 0);
    }
}

#[test]
fn f204_mixed_winding_and_open_strokes_roundtrip_single_and_split() {
    let fig = build_mixed_vector_fig(true);
    for split in [false, true] {
        let dir = TempDir::new().expect("dir");
        wf(dir.path(), "in.fig", &fig);
        let eng = DesignEngine::new(dir.path()).expect("eng");
        if split {
            eng.split_import("in.fig").expect("split_import");
        } else {
            eng.import("in.fig", "out").expect("import");
        }
        let (ak_path, ak_src) = find_akdesign_with(dir.path(), "path-windings=");
        assert!(
            ak_src.contains("stroke-path=") || ak_src.contains("stroke-paths="),
            "{ak_src}"
        );
        let entry = ak_path
            .strip_prefix(dir.path())
            .expect("rel")
            .to_string_lossy()
            .replace('\\', "/");
        let art = eng.compile_to_fig(&entry, None, None).expect("compile");
        let bytes = eng
            .fs()
            .read_bytes(&art.path, akort_design::limits::MAX_FIG_INPUT_BYTES)
            .expect("read fig");
        let (doc, _) =
            import_fig_with_budget(&bytes, &RequestMemoryBudget::default()).expect("reimport");
        let vn = doc
            .nodes
            .values()
            .find(|n| n.kind == NodeKind::Vector)
            .expect("vector");
        let vd = vn.vector.as_ref().expect("vector data");
        assert_eq!(
            vd.path_winding_rules,
            vec!["ODD".to_owned(), "NONZERO".to_owned()]
        );
        let sj = vd.stroke_path_commands.join(" ");
        assert!(
            !vd.stroke_path_commands.is_empty()
                && sj.contains("10")
                && sj.contains("90")
                && sj.contains("80"),
            "{sj}"
        );
        let rendered = eng
            .render(&entry, Some(vn.id.as_str()), &RenderRequest::default())
            .expect("render");
        assert!(
            rendered
                .output
                .image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 0)
        );
    }
}

#[test]
fn f205_f213_import_root_containment_and_nested_out() {
    let (cwd_dir, parent_dir) = (
        TempDir::new().expect("cwd"),
        TempDir::new().expect("parent"),
    );
    let root_dir = parent_dir.path().join("root");
    fs::create_dir(&root_dir).expect("mkdir root");
    wf(cwd_dir.path(), "in.fig", &build_mixed_vector_fig(false));
    let rs = root_dir.to_str().expect("root");
    let mut esc_in = Command::new(AKORT_BIN);
    esc_in
        .current_dir(cwd_dir.path())
        .args(["--root", rs, "import", "in.fig"]);
    assert!(!run_cmd(esc_in, CMD_TIMEOUT, "f205").status.success());
    assert!(fs::read_dir(&root_dir).expect("rd").next().is_none());

    wf(&root_dir, "in.fig", &build_mixed_vector_fig(false));
    let ok = run_akort(
        &[
            "--root",
            rs,
            "import",
            "in.fig",
            "-o",
            "nested/sub/out.akdesign",
        ],
        CMD_TIMEOUT,
    );
    assert!(ok.status.success(), "nested out failed: {}", ok.stderr);
    assert!(root_dir.join("nested/sub/out.akdesign").is_file());
    assert!(
        root_dir
            .join("nested/sub/out.akdesign.fig-envelope.json")
            .is_file()
    );
    let esc_out = run_akort(
        &["--root", rs, "import", "in.fig", "-o", "../escape.akdesign"],
        CMD_TIMEOUT,
    );
    assert!(!esc_out.status.success());
    assert!(!parent_dir.path().join("escape.akdesign").exists());
}
