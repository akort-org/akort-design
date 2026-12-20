#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::engine::{DesignEngine, compute_invalidation_closure};
use akort_design::error::DesignError;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::fs::WorkspaceFs;
use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, FontSpec, LayoutBox, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, ParseMode, PreservedFigData,
    ResolvedView, ShapedText, SharedPreservedFigData, SharedStyle, SharedStyleKind, Stroke,
    StrokeAlign, TextAlign, TextAutoResize, TextData, TextStyle, Transform2D, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue, ViewportSpec,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue, compile_fig_with_budget,
    decode_binary_schema, encode_fig_container, encode_message, import_fig_with_budget,
};
use akort_design::lang::parse_source;
use akort_design::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use akort_design::linker::sha256_hex;
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::split_io::compute_legacy_baseline_digests;
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use akort_design::traits::{AssetLookup, TextShaper as _};
use image::ImageEncoder as _;
use serde_json::Value;
use tempfile::TempDir;

const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const CMD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUT_BYTES: u64 = 1024 * 1024;

struct CmdOut {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

fn read_cap(path: &Path) -> String {
    let Ok(f) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = f.take(MAX_OUT_BYTES).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn run_cmd(mut cmd: Command, timeout: Duration, label: &str) -> CmdOut {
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

fn run_akort(args: &[&str], timeout: Duration) -> CmdOut {
    let mut cmd = Command::new(AKORT_BIN);
    cmd.args(args);
    run_cmd(cmd, timeout, &format!("akort-design {}", args.join(" ")))
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("create_dir_all");
    }
    fs::write(full, bytes).expect("write");
}

fn snapshot_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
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

fn compile_minimal_fig(src: &str) -> Vec<u8> {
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

type VecSeg = (u32, (f32, f32), u32, (f32, f32));

fn encode_vector_network(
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

fn solid_paint(color: ColorRgba, token_ref: Option<&str>) -> Paint {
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
fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn build_vector_fig(blob: Vec<u8>, w: f32, h: f32) -> Vec<u8> {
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

#[test]
fn f179_split_import_with_root_and_out_preserves_root() {
    let root_dir = TempDir::new().expect("root tempdir");
    let dest_dir = TempDir::new().expect("dest tempdir");
    let fig_dir = TempDir::new().expect("fig tempdir");

    write_file(root_dir.path(), "akdesign.toml", b"name = \"Keep Root\"\n");
    write_file(
        root_dir.path(),
        "screens/existing.akdesign",
        b"artboard \"Existing\" id=\"existing\" w=120 h=80 fill=#111827 {}\n",
    );
    let fig_bytes =
        compile_minimal_fig("artboard \"Imported\" id=\"imported\" w=240 h=160 fill=#2563eb {}\n");
    let fig_path = fig_dir.path().join("in.fig");
    fs::write(&fig_path, fig_bytes).expect("write fig");

    let before = snapshot_files(root_dir.path());
    let (fp, rp, dp) = (
        fig_path.to_str().expect("fig"),
        root_dir.path().to_str().expect("root"),
        dest_dir.path().to_str().expect("dest"),
    );
    let out = run_akort(
        &["import", fp, "--split", "--root", rp, "-o", dp],
        CMD_TIMEOUT,
    );
    assert!(out.status.success(), "import failed: {}", out.stderr);
    assert!(dest_dir.path().join("akdesign.toml").is_file());
    assert_eq!(snapshot_files(root_dir.path()), before);
}

#[test]
fn f180_f194_vector_network_budget_mixed_winding_and_open_strokes() {
    // (a) Repeating cubic loops expand far past the 256 KiB request budget.
    let big_verts = [(10.5, 20.5), (60.25, 20.5), (60.25, 70.75), (10.5, 70.75)];
    let big_segs = [
        (0, (5.25, 3.75), 1, (-4.5, 2.25)),
        (1, (2.5, 6.25), 2, (-1.75, -3.5)),
        (2, (-5.25, 3.25), 3, (4.5, -2.5)),
        (3, (-2.25, -4.5), 0, (1.5, 5.25)),
    ];
    let big_loop: Vec<u32> = (0..100_u32).map(|i| i % 4).collect();
    let big_regions: Vec<(u32, Vec<Vec<u32>>)> =
        (0..200).map(|i| (i % 2, vec![big_loop.clone()])).collect();
    let big_fig = build_vector_fig(
        encode_vector_network(&big_verts, &big_segs, &big_regions),
        100.0,
        100.0,
    );
    let tight = RequestMemoryBudget::new(256 * 1024);
    let err = import_fig_with_budget(&big_fig, &tight).expect_err("must hit memory budget");
    assert!(
        matches!(err, DesignError::LimitExceeded { .. }),
        "got {err:?}"
    );
    assert_eq!(tight.current_bytes(), 0);

    // (b) Mixed ODD + NONZERO closed regions alongside an unreferenced open stroke segment.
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
    let regions = [(0, vec![vec![0, 1, 2]]), (1, vec![vec![3, 4, 5]])];
    let fig = build_vector_fig(encode_vector_network(&verts, &segs, &regions), 100.0, 100.0);
    let (doc, _) = import_fig_with_budget(&fig, &RequestMemoryBudget::default()).expect("import");
    let vec_node = doc
        .nodes
        .values()
        .find(|n| n.kind == NodeKind::Vector)
        .expect("vector node");
    let vd = vec_node.vector.as_ref().expect("vector data");
    assert_eq!(vd.path_commands.len(), 2);
    assert_eq!(
        vd.path_winding_rules,
        vec!["ODD".to_owned(), "NONZERO".to_owned()]
    );
    let stroke_joined = vd.stroke_path_commands.join(" ");
    assert!(!vd.stroke_path_commands.is_empty());
    assert!(
        stroke_joined.contains("10")
            && stroke_joined.contains("90")
            && stroke_joined.contains("80"),
        "missing open stroke coords in {stroke_joined:?}"
    );
}

#[cfg(unix)]
#[test]
fn f181_f199_openpencil_inherited_fd_and_timeout_overflow() {
    let ws = TempDir::new().expect("ws");
    let stub_dir = TempDir::new().expect("stub");
    write_file(
        ws.path(),
        "screens/s.akdesign",
        b"artboard \"S\" id=\"s\" w=16 h=16 fill=#2563eb {}\n",
    );
    write_file(ws.path(), "golden/s.png", b"\x89PNG\r\n\x1a\n");
    write_file(
        ws.path(),
        "parity.toml",
        b"[[targets]]\nname = \"s\"\nsource = \"screens/s.akdesign\"\nnode_id = \"s\"\ntarget_png = \"golden/s.png\"\n",
    );

    let stub_fd = stub_dir.path().join("stub-fd.sh");
    write_exec(&stub_fd, "#!/bin/sh\n(sleep 4) &\nexit 1\n");
    let (ws_s, fd_s) = (
        ws.path().to_str().expect("ws"),
        stub_fd.to_str().expect("stub"),
    );
    let run_parity = |bin: &str, t: &str, cap: Duration| {
        let args = [
            "parity",
            "parity.toml",
            "--engine",
            "openpencil",
            "--openpencil-bin",
            bin,
            "--root",
            ws_s,
            "--timeout-secs",
            t,
        ];
        run_akort(&args, cap)
    };
    let out = run_parity(fd_s, "1", Duration::from_secs(6));
    assert!(!out.status.success());
    assert!(
        out.elapsed < Duration::from_millis(2500),
        "waited on inherited-fd helper: {:?}",
        out.elapsed
    );

    let sentinel = stub_dir.path().join("ran.sentinel");
    let stub_mark = stub_dir.path().join("stub-mark.sh");
    write_exec(
        &stub_mark,
        &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", sentinel.display()),
    );
    let mark_s = stub_mark.to_str().expect("mark");
    for bad in ["18446744073709551615", "0"] {
        let r = run_parity(mark_s, bad, CMD_TIMEOUT);
        assert_eq!(r.status.code(), Some(2), "timeout={bad}: {}", r.stderr);
        assert!(!sentinel.exists(), "stub must not spawn for timeout={bad}");
    }
}

#[test]
fn f182_constrained_stretching_text_updates_geometry_on_size() {
    let dir = TempDir::new().expect("tempdir");
    write_file(
        dir.path(),
        "seed.akdesign",
        b"artboard \"Resize\" id=\"resize\" w=400 h=200 fill=#ffffff {\n  text \"One Two Three Four Five Six Seven Eight Nine Ten\" id=\"resize.body\" x=20 y=20 w=360 h=120 constraints-h=stretch font=\"Inter\" size=16 color=#111827\n}\n",
    );
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let seed_art = engine
        .compile_to_fig("seed.akdesign", None, None)
        .expect("compile seed");
    let seed_bytes = engine
        .fs()
        .read_bytes(&seed_art.path, MAX_FIG_INPUT_BYTES)
        .expect("read seed");
    write_file(dir.path(), "seed.fig", &seed_bytes);
    engine.import("seed.fig", "imported").expect("import seed");
    let sidecar_bytes =
        fs::read(dir.path().join("imported.akdesign.fig-envelope.json")).expect("read sidecar");
    let sidecar: PreservedFigData = serde_json::from_slice(&sidecar_bytes).expect("parse sidecar");
    assert!(!sidecar.derived_text.is_empty() && !sidecar.saved_geometry.is_empty());
    let compile_import = |vp: Option<&ViewportSpec>| {
        let art = engine
            .compile_to_fig("imported.akdesign", None, vp)
            .expect("compile");
        let bytes = engine
            .fs()
            .read_bytes(&art.path, MAX_FIG_INPUT_BYTES)
            .expect("read");
        import_fig_with_budget(&bytes, &RequestMemoryBudget::default())
            .expect("import")
            .0
    };
    let wide_vp = ViewportSpec {
        name: None,
        width: 900,
        height: 400,
        scale: 1.0,
    };
    let (base_doc, wide_doc) = (compile_import(None), compile_import(Some(&wide_vp)));
    fn find_text(d: &AkDesignDocument) -> &NodeRecord {
        d.nodes
            .values()
            .find(|n| n.kind == NodeKind::Text)
            .expect("text node")
    }
    let (bt, wt) = (find_text(&base_doc), find_text(&wide_doc));
    assert!(
        (wt.width - 860.0).abs() < 1.0 && wt.width > bt.width + 400.0,
        "expected stretched width ~860, got base={} wide={}",
        bt.width,
        wt.width
    );
    let (bp, wp) = (
        base_doc.preserved.as_ref().expect("base preserved"),
        wide_doc.preserved.as_ref().expect("wide preserved"),
    );
    let bd = bp.derived_text.get(&bt.wire_guid.expect("base guid"));
    let wd = wp.derived_text.get(&wt.wire_guid.expect("wide guid"));
    assert!(bd.is_some() && wd.is_some() && bd != wd);
}

#[cfg(unix)]
#[test]
fn f183_f198_vcs_merge_and_import_budget_and_fifo_rejection() {
    let dir = TempDir::new().expect("tempdir");
    let fifo = dir.path().join("input.fifo");
    let mk = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(mk.success());
    let fs_p = fifo.to_str().expect("fifo");
    let out_p = dir.path().join("out.akdesign");
    let out_s = out_p.to_str().expect("out");
    for args in [
        vec!["vcs", "textconv", fs_p],
        vec!["vcs", "merge", fs_p, fs_p, fs_p],
        vec!["import", fs_p, "-o", out_s],
    ] {
        let r = run_akort(&args, Duration::from_secs(5));
        assert!(!r.status.success(), "{args:?} must reject FIFO");
        assert!(
            r.elapsed < Duration::from_secs(3),
            "{args:?} stalled: {:?}",
            r.elapsed
        );
    }

    let big = dir.path().join("sparse.fig");
    let f = File::create(&big).expect("create sparse");
    f.set_len((MAX_FIG_INPUT_BYTES + 4096) as u64)
        .expect("set_len");
    drop(f);
    let bs = big.to_str().expect("big");
    for args in [
        vec!["vcs", "textconv", bs],
        vec!["vcs", "merge", bs, bs, bs, "--path", "design.fig"],
        vec!["import", bs, "-o", out_s],
    ] {
        let r = run_akort(&args, Duration::from_secs(5));
        assert_eq!(r.status.code(), Some(5), "{args:?}: {}", r.stderr);
    }
}

#[test]
fn f184_dashed_stroke_charges_budget_instead_of_solid_fallback() {
    let make_doc = |dash_pattern: Vec<f32>| {
        let mut doc = AkDesignDocument::default();
        let pid = NodeId::new("p1");
        let rid = NodeId::new("r1");
        doc.pages.push(PageMeta {
            id: pid,
            name: "Page".to_owned(),
            root_children: vec![rid.clone()],
            ..Default::default()
        });
        doc.nodes.insert(
            rid.clone(),
            NodeRecord {
                id: rid,
                kind: NodeKind::Rectangle,
                name: "Dashed".to_owned(),
                width: 400.0,
                height: 400.0,
                strokes: vec![Stroke {
                    paint: solid_paint(ColorRgba::new(1.0, 0.0, 0.0, 1.0), None),
                    weight: 2.0,
                    align: StrokeAlign::Center,
                    dash_pattern,
                    ..Stroke::default()
                }],
                ..NodeRecord::default()
            },
        );
        let mut resolved = ResolvedView::default();
        resolved.layout.insert(
            OccurrenceId::new("r1"),
            LayoutBox {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 400.0,
                render_x: 0.0,
                render_y: 0.0,
                render_width: 400.0,
                render_height: 400.0,
            },
        );
        resolved
            .world_transforms
            .insert(OccurrenceId::new("r1"), Transform2D::identity());
        (doc, resolved)
    };
    struct EmptyAssets;
    impl AssetLookup for EmptyAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }
    let (assets, cosmic, icons) = (
        EmptyAssets,
        CosmicTextShaper::new(),
        LucideIconResolver::new(),
    );
    let limit = 2 * 1024 * 1024;
    let render = |dash: Vec<f32>| {
        let (doc, res) = make_doc(dash);
        let opts = RasterOptions {
            budget: RequestMemoryBudget::new(limit),
            ..RasterOptions::default()
        };
        Rasterizer::new_with_cosmic_shaper(&doc, &res, &assets, &cosmic, &icons)
            .render_node(&NodeId::new("r1"), &opts)
    };
    render(Vec::new()).expect("solid stroke fits budget");
    let dash_err = render(vec![0.1, 0.1]).expect_err("dense dashed stroke must charge budget");
    assert!(
        matches!(dash_err, DesignError::LimitExceeded { .. }),
        "got {dash_err:?}"
    );
}

#[cfg(unix)]
#[test]
fn f186_f193_atomic_write_refuses_symlink_and_openpencil_staged_sha() {
    use std::os::unix::fs::symlink;

    let ws = TempDir::new().expect("ws");
    let aux = TempDir::new().expect("aux");
    write_file(
        ws.path(),
        "screens/a.akdesign",
        b"artboard \"A\" id=\"a\" w=16 h=16 fill=#2563eb {}\n",
    );
    let sentinel = aux.path().join("sentinel.fig");
    fs::write(&sentinel, b"KEEP_ME").expect("sentinel");
    let link = aux.path().join("out.fig");
    symlink(&sentinel, &link).expect("symlink");
    let (ws_s, link_s) = (
        ws.path().to_str().expect("ws"),
        link.to_str().expect("link"),
    );
    let bad_build = run_akort(
        &["build", "screens/a.akdesign", "--root", ws_s, "-o", link_s],
        CMD_TIMEOUT,
    );
    assert!(!bad_build.status.success());
    assert_eq!(fs::read(&sentinel).expect("read sentinel"), b"KEEP_ME");

    let ref_png = {
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .write_image(
                &[0x25, 0x63, 0xeb, 0xff].repeat(16 * 16),
                16,
                16,
                image::ExtendedColorType::Rgba8,
            )
            .expect("png");
        buf
    };
    write_file(ws.path(), "golden/a.png", &ref_png);
    write_file(
        ws.path(),
        "parity.toml",
        b"[[targets]]\nname = \"a\"\nsource = \"screens/a.akdesign\"\nnode_id = \"a\"\ntarget_png = \"golden/a.png\"\n",
    );
    let recorded_path = aux.path().join("recorded.path");
    let recorded_fig = aux.path().join("recorded.fig");
    let match_png = aux.path().join("match.png");
    fs::write(&match_png, &ref_png).expect("match png");
    let stub = aux.path().join("op-stub.sh");
    write_exec(
        &stub,
        &format!(
            "#!/bin/sh\nset -eu\nfig=\"$2\"\nout=\"\"\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-o\" ]; then out=\"$a\"; fi\n  prev=\"$a\"\ndone\nprintf '%s' \"$fig\" > '{}'\ncp \"$fig\" '{}'\ncp '{}' \"$out\"\n",
            recorded_path.display(),
            recorded_fig.display(),
            match_png.display()
        ),
    );
    let stub_s = stub.to_str().expect("stub");
    let out = run_akort(
        &[
            "parity",
            "parity.toml",
            "--engine",
            "openpencil",
            "--openpencil-bin",
            stub_s,
            "--root",
            ws_s,
            "--json",
        ],
        CMD_TIMEOUT,
    );
    assert!(out.status.success(), "parity failed: {}", out.stderr);
    let report: Value = serde_json::from_str(&out.stdout).expect("json");
    let received = fs::read_to_string(&recorded_path).expect("recorded path");
    let ws_canon = fs::canonicalize(ws.path()).unwrap_or_else(|_| ws.path().to_path_buf());
    assert!(
        !Path::new(&received).starts_with(&ws_canon),
        "expected staged temp fig, got {received}"
    );
    let got_sha = sha256_hex(&fs::read(&recorded_fig).expect("recorded fig"));
    assert_eq!(
        report["results"][0]["report"]["compiled_fig_sha256"].as_str(),
        Some(got_sha.as_str())
    );
}

#[test]
fn f189_opsz_narrow_justified_and_rtl_text() {
    let shaper = CosmicTextShaper::new();
    let mk = |content: &str, align: TextAlign| TextData {
        content: content.to_owned(),
        align,
        auto_resize: TextAutoResize::Height,
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 32.0,
            ..TextStyle::default()
        },
        ..TextData::default()
    };
    let collect_lines = |shaped: &ShapedText, max_x: f32, tag: &str| {
        let mut lines: BTreeMap<i32, Vec<(f32, f32)>> = BTreeMap::new();
        for g in shaped.runs.iter().flat_map(|r| &r.glyphs) {
            assert!(g.x.is_finite() && g.x_advance.is_finite());
            assert!(g.x >= -0.5 && g.x + g.x_advance <= max_x, "{tag}: {g:?}");
            lines
                .entry(g.y.round() as i32)
                .or_default()
                .push((g.x, g.x + g.x_advance));
        }
        lines
    };
    let narrow = shaper
        .shape_text(
            &mk("Typography shaping across narrow columns", TextAlign::Left),
            Some(80.0),
            None,
        )
        .expect("narrow");
    assert!(narrow.metrics.line_count >= 2);
    let _ = collect_lines(&narrow, 81.5, "narrow overflow");

    let just = shaper
        .shape_text(
            &mk(
                "Justified wrapping line test with multiple words here",
                TextAlign::Justified,
            ),
            Some(160.0),
            None,
        )
        .expect("justified");
    assert!(just.metrics.line_count >= 2);
    let just_lines = collect_lines(&just, 161.5, "justified overflow");
    let first_line = just_lines.values().next().expect("first justified line");
    let first_span = first_line
        .iter()
        .map(|&(_, r)| r)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        first_span > 100.0,
        "justified first line too narrow: {first_span}"
    );

    let rtl = shaper
        .shape_text(
            &mk("مرحبا بالعالم الطويل", TextAlign::Right),
            Some(200.0),
            None,
        )
        .expect("rtl");
    let rtl_lines = collect_lines(&rtl, 201.5, "rtl bounds");
    assert!(!rtl_lines.is_empty());
    for line in rtl_lines.values() {
        let non_dec = line.windows(2).all(|w| w[0].0 <= w[1].0 + 0.01);
        let non_inc = line.windows(2).all(|w| w[0].0 + 0.01 >= w[1].0);
        assert!(
            non_dec || non_inc,
            "RTL glyph x positions not monotonic: {line:?}"
        );
        let mut spans = line.clone();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        for w in spans.windows(2) {
            assert!(w[0].1 <= w[1].0 + 0.5, "overlapping RTL glyphs: {w:?}");
        }
    }
}

#[test]
fn f190_legacy_sidecar_baseline_digests_no_spurious_invalidation() {
    let mut doc = AkDesignDocument::default();
    let mut vars = BTreeMap::new();
    vars.insert(
        "bg".to_owned(),
        VariableDef {
            name: "bg".to_owned(),
            var_type: VariableType::Color,
            values_by_mode: BTreeMap::from([(
                "dark".to_owned(),
                VariableValue::Color(ColorRgba::new(0.1, 0.1, 0.2, 1.0)),
            )]),
            description: None,
        },
    );
    doc.collections.insert(
        "Theme".to_owned(),
        VariableCollection {
            name: "Theme".to_owned(),
            default_mode: "dark".to_owned(),
            modes: vec![VariableMode {
                id: "dark".to_owned(),
                name: "dark".to_owned(),
            }],
            variables: vars,
        },
    );
    doc.styles.insert(
        "Heading".to_owned(),
        SharedStyle {
            name: "Heading".to_owned(),
            kind: SharedStyleKind::Text,
            paints: vec![solid_paint(
                ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                Some("$Theme.bg"),
            )],
            text_style: Some(TextStyle::default()),
            effects: Vec::new(),
        },
    );
    let (n1, n2) = (NodeId::new("n1"), NodeId::new("n2"));
    doc.nodes.insert(
        n1.clone(),
        NodeRecord {
            id: n1,
            width: 100.0,
            fills: vec![solid_paint(
                ColorRgba::new(0.1, 0.1, 0.2, 1.0),
                Some("$Theme.bg"),
            )],
            ..NodeRecord::default()
        },
    );
    doc.nodes.insert(
        n2.clone(),
        NodeRecord {
            id: n2.clone(),
            width: 50.0,
            ..NodeRecord::default()
        },
    );
    let legacy = compute_legacy_baseline_digests(&doc);
    let preserved = PreservedFigData {
        baseline_node_digests: legacy.nodes,
        baseline_collection_digests: legacy.collections,
        baseline_variable_digests: legacy.variables,
        baseline_style_digests: legacy.styles,
        ..PreservedFigData::default()
    };
    doc.preserved = Some(SharedPreservedFigData::new(preserved));

    let clean = compute_invalidation_closure(&doc, None, None);
    assert!(clean.invalidated_nodes.is_empty(), "{clean:?}");
    assert!(clean.invalidated_styles.is_empty(), "{clean:?}");

    doc.nodes.get_mut(&n2).expect("n2").width = 75.0;
    let dirty = compute_invalidation_closure(&doc, None, None);
    assert_eq!(dirty.invalidated_nodes, BTreeSet::from([n2]));
}

#[test]
fn f191_f195_matrix_unique_filenames_flag_compat_and_non_utf8_json() {
    let ws = TempDir::new().expect("ws");
    let out_dir = TempDir::new().expect("out");
    write_file(
        ws.path(),
        "akdesign.toml",
        b"name = \"Matrix\"\n\n[viewports.a]\nname = \"a/b\"\nwidth = 800\nheight = 600\n\n[viewports.b]\nname = \"a-b\"\nwidth = 800\nheight = 600\n",
    );
    write_file(
        ws.path(),
        "screens/home.akdesign",
        b"artboard \"Home\" id=\"home\" w=800 h=600 fill=#111827 {}\n",
    );
    let (rs, os, home) = (
        ws.path().to_str().expect("ws"),
        out_dir.path().to_str().expect("out"),
        "screens/home.akdesign",
    );
    let build = run_akort(
        &[
            "build",
            "akdesign.toml",
            "--root",
            rs,
            "--all-viewports",
            "-o",
            os,
        ],
        CMD_TIMEOUT,
    );
    assert!(
        build.status.success(),
        "matrix build failed: {}",
        build.stderr
    );
    let figs: BTreeSet<_> = fs::read_dir(out_dir.path())
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().ends_with(".fig"))
        .collect();
    assert_eq!(figs.len(), 2, "expected 2 unique .fig files, got {figs:?}");

    let bad_combos: [&[&str]; 5] = [
        &["tokens", home, "--root", rs, "--matrix"],
        &["tokens", home, "--root", rs, "--viewport", "800x600"],
        &["diff", home, home, "--root", rs, "--all-modes"],
        &["watch", home, "--root", rs, "--matrix"],
        &["lint", home, "--root", rs, "--fix", "--matrix"],
    ];
    for args in bad_combos {
        let r = run_akort(args, CMD_TIMEOUT);
        assert_eq!(r.status.code(), Some(2), "{args:?}: {}", r.stderr);
    }

    let bad = run_akort(&["--json", "--bogus-flag"], CMD_TIMEOUT);
    assert_eq!(bad.status.code(), Some(2));
    let bad_json: Value = serde_json::from_str(&bad.stderr).expect("json error on stderr");
    assert!(bad_json["error"]["code"].is_string());

    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;
        let mut cmd = Command::new(AKORT_BIN);
        cmd.arg("--json").arg(OsString::from_vec(vec![0xff, 0xfe]));
        let r = run_cmd(cmd, CMD_TIMEOUT, "non-utf8 json");
        assert_eq!(r.status.code(), Some(2));
        let j: Value = serde_json::from_str(&r.stderr).expect("json error for non-utf8");
        assert!(j["error"]["code"].is_string());
    }
}

#[test]
fn f192_install_git_drivers_in_linked_worktree() {
    let base = TempDir::new().expect("repo");
    let wt = TempDir::new().expect("worktree");
    let run_git = |cwd: &Path, args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.current_dir(cwd)
            .args(["-c", "commit.gpgsign=false"])
            .args(args);
        let out = run_cmd(cmd, CMD_TIMEOUT, &format!("git {}", args.join(" ")));
        assert!(out.status.success(), "git {args:?}: {}", out.stderr);
        out
    };
    run_git(base.path(), &["init", "-b", "main"]);
    run_git(base.path(), &["config", "user.name", "Test"]);
    run_git(base.path(), &["config", "user.email", "t@example.com"]);
    write_file(base.path(), "README.md", b"init\n");
    run_git(base.path(), &["add", "README.md"]);
    run_git(base.path(), &["commit", "-m", "init"]);
    let wt_path = wt.path().join("linked");
    let wts = wt_path.to_str().expect("wt");
    run_git(base.path(), &["worktree", "add", wts, "-b", "wt-branch"]);

    let inst = run_akort(
        &[
            "vcs",
            "install-git-drivers",
            "--root",
            wts,
            "--bin",
            AKORT_BIN,
        ],
        CMD_TIMEOUT,
    );
    assert!(inst.status.success(), "install failed: {}", inst.stderr);
    let merge_drv = run_git(&wt_path, &["config", "--get", "merge.akort-design.driver"]).stdout;
    let textconv = run_git(&wt_path, &["config", "--get", "diff.akort-design.textconv"]).stdout;
    assert!(
        merge_drv.contains(AKORT_BIN) && merge_drv.contains("vcs merge"),
        "{merge_drv}"
    );
    assert!(
        textconv.contains(AKORT_BIN) && textconv.contains("vcs textconv"),
        "{textconv}"
    );
}
