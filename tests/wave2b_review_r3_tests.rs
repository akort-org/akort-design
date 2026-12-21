#![forbid(unsafe_code)]

use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use akort_design::assets::WorkspaceAssetStore;
use akort_design::engine::{DesignEngine, RenderRequest, compute_invalidation_closure};
use akort_design::error::DesignError;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::fs::WorkspaceFs as _;
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, NodeId, NodeKind, NodeRecord, Paint, PaintKind,
    ParseMode, PreservedFigData, SharedPreservedFigData, SharedStyle, SharedStyleKind, TextStyle,
    WireGuid,
};
use akort_design::kiwi::convert::decode_commands_blob_with_budget;
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue as K, WireMessageSplicer,
    decode_binary_schema, encode_fig_container, encode_message, import_fig_with_budget,
    try_default_fig_schema,
};
use akort_design::lang::parse_source;
use akort_design::limits::{DesignLimits, MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use akort_design::parity::decode_png_to_rgba;
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::split_io::compute_legacy_baseline_digests;
use tempfile::TempDir;

#[cfg(unix)]
const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");
const CMD_TIMEOUT: Duration = Duration::from_secs(20);

fn run_prog(
    prog: &Path,
    args: &[&str],
    env: Option<(&str, &Path)>,
    timeout: Duration,
) -> (ExitStatus, String, String, Duration) {
    let io = TempDir::new().expect("io");
    let (op, ep) = (io.path().join("o"), io.path().join("e"));
    let mut cmd = Command::new(prog);
    let (sf, ef) = (File::create(&op).expect("o"), File::create(&ep).expect("e"));
    cmd.args(args).stdin(Stdio::null()).stdout(sf).stderr(ef);
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    let t0 = Instant::now();
    let mut ch = cmd.spawn().expect("spawn");
    let dl = t0 + timeout;
    let mut ms = 5_u64;
    let st = loop {
        match ch.try_wait().expect("try_wait") {
            Some(s) => break s,
            None if Instant::now() >= dl => {
                let _ = ch.kill();
                let _ = ch.wait();
                panic!("cmd timed out after {:.1}s", timeout.as_secs_f64());
            }
            None => {
                let rem = dl.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(ms).min(rem));
                ms = (ms * 2).min(50);
            }
        }
    };
    let cap = |p: &Path| {
        let mut b = Vec::new();
        if let Ok(f) = File::open(p) {
            let _ = f.take(1024 * 1024).read_to_end(&mut b);
        }
        String::from_utf8_lossy(&b).into_owned()
    };
    (st, cap(&op), cap(&ep), t0.elapsed())
}

fn wf(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("mkdir");
    }
    fs::write(full, bytes).expect("write");
}

#[cfg(unix)]
fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[cfg(unix)]
fn assert_pid_dead(pid_path: &Path, label: &str) {
    let pid = fs::read_to_string(pid_path).expect("pid").trim().to_owned();
    let dl = Instant::now() + Duration::from_secs(2);
    loop {
        let st = Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status();
        if !st.expect("kill").success() {
            return;
        }
        if Instant::now() >= dl {
            let _ = Command::new("kill").args(["-9", &pid]).status();
            panic!("{label}: helper pid {pid} survived");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn assert_limit_err(st: ExitStatus, out: &str, err: &str) {
    let hit =
        st.code() == Some(5) || err.contains("LIMIT_EXCEEDED") || out.contains("LIMIT_EXCEEDED");
    assert!(!st.success() && hit, "st={st} out={out} err={err}");
}

fn resolve_openpencil_bin() -> PathBuf {
    let mut c: Vec<PathBuf> = ["AKORT_OPENPENCIL_BIN", "OPENPENCIL_BIN"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .map(|v| PathBuf::from(v.trim()))
        .collect();
    c.push(PathBuf::from("/home/umceko/.local/bin/openpencil"));
    if let Ok(p) = std::env::var("PATH") {
        c.extend(std::env::split_paths(&p).map(|d| d.join("openpencil")));
    }
    c.into_iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file()))
        .expect("openpencil bin")
}

fn blob_cmds(pts: &[(u8, f32, f32)]) -> Vec<u8> {
    let mut b = Vec::with_capacity(pts.len() * 9 + 1);
    for &(op, x, y) in pts {
        b.push(op);
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    b.push(0);
    b
}

fn kv(e: impl IntoIterator<Item = (&'static str, K)>) -> K {
    K::Object(e.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn vec_node(doc: &AkDesignDocument) -> &NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.kind == NodeKind::Vector)
        .expect("vec")
}

fn build_geom_fig(fill: Option<Vec<u8>>, stroke: Option<Vec<u8>>, weight: f32) -> Vec<u8> {
    let schema = decode_binary_schema(KIWI_SCHEMA_BIN).expect("schema");
    let (u, f, en) = (K::Uint, K::Float, K::enum_named);
    let st = |x: &str| K::String(x.into());
    let g = |a, b| kv([("sessionID", u(a)), ("localID", u(b))]);
    let pi = |a, b| kv([("guid", g(a, b)), ("position", st("!"))]);
    let pt = |r, gr, b| {
        let c = kv([("r", f(r)), ("g", f(gr)), ("b", f(b)), ("a", f(1.0))]);
        kv([("type", en("SOLID")), ("color", c), ("opacity", f(1.0))])
    };
    let nc = |a, b, ty, nm| {
        vec![
            ("guid", g(a, b)),
            ("phase", en("CREATED")),
            ("type", en(ty)),
            ("name", st(nm)),
        ]
    };
    let mut blobs = Vec::new();
    let mut vf = nc(1, 2, "VECTOR", "Vec");
    vf.extend([
        ("parentIndex", pi(1, 1)),
        ("size", kv([("x", f(120.0)), ("y", f(100.0))])),
        ("strokeWeight", f(weight)),
    ]);
    for (pk, gk, (r, gr, bl), blob) in [
        ("fillPaints", "fillGeometry", (0.9, 0.1, 0.1), fill),
        ("strokePaints", "strokeGeometry", (0.1, 0.3, 0.9), stroke),
    ] {
        if let Some(b) = blob {
            let idx = blobs.len() as u32;
            blobs.push(kv([("bytes", K::Bytes(b))]));
            vf.push((pk, K::Array(vec![pt(r, gr, bl)])));
            let ge = kv([("windingRule", en("NONZERO")), ("commandsBlob", u(idx))]);
            vf.push((gk, K::Array(vec![ge])));
        }
    }
    let mut page = nc(1, 1, "CANVAS", "Page");
    page.push(("parentIndex", pi(0, 0)));
    let ncs = K::Array(vec![kv(nc(0, 0, "DOCUMENT", "Doc")), kv(page), kv(vf)]);
    let msg = kv([
        ("type", en("NODE_CHANGES")),
        ("sessionID", u(0)),
        ("ackID", u(0)),
        ("nodeChanges", ncs),
        ("blobs", K::Array(blobs)),
    ]);
    let data = encode_message(&schema, "Message", &msg).expect("encode");
    let kind = FigContainerKind::Design;
    encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &data).expect("fig")
}

fn px(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

#[test]
fn f215_f218_baked_stroke_outline_and_open_centerline_parity() {
    let pts = [
        (1, 58.0, 10.0),
        (2, 62.0, 10.0),
        (2, 62.0, 90.0),
        (2, 58.0, 90.0),
    ];
    let baked_fig = build_geom_fig(None, Some(blob_cmds(&pts)), 16.0);
    let mem = RequestMemoryBudget::default();
    let (doc, _) = import_fig_with_budget(&baked_fig, &mem).expect("import baked");
    let vn = vec_node(&doc);
    let vd = vn.vector.as_ref().expect("vd");
    assert_eq!(vd.baked_stroke_paths.len(), 1);
    assert!(vd.stroke_path_commands.is_empty());

    let ws = TempDir::new().expect("ws");
    let wp = ws.path();
    wf(wp, "baked.fig", &baked_fig);
    let eng = DesignEngine::new(wp).expect("eng");
    eng.import("baked.fig", "baked").expect("import");
    let req = RenderRequest::default();
    let r0 = eng
        .render("baked.akdesign", Some(vn.id.as_str()), &req)
        .expect("render");
    let im0 = &r0.output.image;
    let (dx, dy) = ((im0.width - 120) / 2, (im0.height - 100) / 2);
    let p0 = |x, y| px(&im0.pixels, im0.width, x + dx, y + dy);
    let c = p0(60, 50);
    assert!(c[2] > 200 && c[0] < 60 && c[3] > 200, "{c:?}");
    assert_eq!((p0(53, 50)[3], p0(67, 50)[3]), (0, 0), "double-stroked");

    let mixed = concat!(
        "artboard \"Board\" id=\"board\" w=120 h=100 fill=#ffffff clip=true {\n",
        "  vector \"Vec\" id=\"vec\" x=0 y=0 w=120 h=100 ",
        "paths=[\"M 0 0 L 40 0 L 20 30 Z\", \"M 50 0 L 90 0 L 70 30 Z\"] ",
        "path-windings=[\"ODD\", \"NONZERO\"] stroke-path=\"M 10 80 L 110 80\" ",
        "fill=#e51a1a stroke=#1a4de5 stroke-weight=6 stroke-align=center\n}\n"
    );
    wf(wp, "mixed.akdesign", mixed.as_bytes());
    let mixed_doc = parse_source(mixed, Some("mixed.akdesign"), ParseMode::Strict)
        .expect("parse mixed")
        .document;
    let mixed_vd = vec_node(&mixed_doc).vector.as_ref().expect("mixed vd");
    assert!(mixed_vd.baked_stroke_paths.is_empty());
    assert!(!mixed_vd.stroke_path_commands.is_empty());
    let mixed_resolved = eng
        .resolve_linked_view(&mixed_doc, None, None)
        .expect("resolve mixed");
    let rust = Rasterizer::new_with_cosmic_shaper(
        &mixed_doc,
        &mixed_resolved,
        &WorkspaceAssetStore::new(),
        eng.shaper(),
        eng.icons(),
    )
    .render_node(&NodeId::from("board"), &RasterOptions::default())
    .expect("rust direct unbaked render");
    let art = eng
        .compile_to_fig("mixed.akdesign", None, None)
        .expect("compile");
    let fb = eng
        .fs()
        .read_bytes(&art.path, MAX_FIG_INPUT_BYTES)
        .expect("read");
    let (reimp, _) = import_fig_with_budget(&fb, &mem).expect("reimport");
    let bn = reimp
        .nodes
        .values()
        .find(|n| n.name == "Board")
        .expect("Board");
    let guid = bn.wire_guid.expect("guid").to_string();

    let (op_png, fig_abs) = (wp.join("op.png"), wp.join(&art.path));
    let (fs_s, ps_s) = (fig_abs.to_str().unwrap(), op_png.to_str().unwrap());
    let fdir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let mut args = vec!["export", fs_s, "--node", &guid, "-f", "png"];
    args.extend(["-o", ps_s, "--font-policy", "strict"]);
    let env = Some(("OPENPENCIL_FONT_DIRS", fdir.as_path()));
    let (st, _, err, _) = run_prog(&resolve_openpencil_bin(), &args, env, CMD_TIMEOUT);
    assert!(st.success(), "op stderr: {err}");
    let op_img = decode_png_to_rgba(&fs::read(&op_png).expect("png"), &mem).expect("decode");

    for (tag, im) in [("rust", &rust.image), ("openpencil", &op_img)] {
        assert_eq!((im.width, im.height), (120, 100), "{tag} dims");
        let p = |x, y| px(&im.pixels, im.width, x, y);
        let (on, up, dn) = (p(60, 80), p(60, 68), p(60, 92));
        assert!(on[2] > 190 && on[0] < 60 && on[3] == 255, "{tag} on={on:?}");
        assert!(up[0] > 240 && up[1] > 240 && up[2] > 240, "{tag} up={up:?}");
        assert!(dn[0] > 240 && dn[1] > 240 && dn[2] > 240, "{tag} dn={dn:?}");
    }
}

fn is_peak_err(e: &DesignError) -> bool {
    matches!(
        e,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    )
}

#[test]
fn f216_commands_blob_fill_and_stroke_budget_and_retention() {
    let make_big = |y: f32| {
        let mut pts = vec![(1, 0.0, y)];
        pts.extend((1..=4000).map(|i| (2, i as f32 * 0.25, y + (i % 7) as f32)));
        blob_cmds(&pts)
    };
    let (fb, sb) = (make_big(10.0), make_big(50.0));

    let td = RequestMemoryBudget::new(4096);
    let mut dr = td.try_reserve(0).expect("zero");
    let derr = decode_commands_blob_with_budget(&fb, &td, &mut dr).unwrap_err();
    assert!(is_peak_err(&derr) && dr.bytes() == 0);
    drop(dr);
    assert_eq!(td.current_bytes(), 0);

    let fig = build_geom_fig(Some(fb), Some(sb), 2.0);
    let roomy = RequestMemoryBudget::new(16 * 1024 * 1024);
    let (doc, assets) = import_fig_with_budget(&fig, &roomy).expect("roomy");
    drop(assets);
    let vd = vec_node(&doc).vector.as_ref().expect("vd");
    let it = vd.path_commands.iter().chain(&vd.baked_stroke_paths);
    let n: usize = it.map(String::len).sum();
    assert!(n > 64 * 1024 && roomy.current_bytes() >= n);
    drop(doc);
    assert_eq!(roomy.current_bytes(), 0);

    let tight = RequestMemoryBudget::new(n / 2);
    assert!(is_peak_err(
        &import_fig_with_budget(&fig, &tight).unwrap_err()
    ));
    assert_eq!(tight.current_bytes(), 0);
}

#[cfg(unix)]
#[test]
fn f217_openpencil_pgroup_killed_after_leader_exit_and_write_time_log_cap() {
    use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
    let (ws, aux) = (TempDir::new().expect("ws"), TempDir::new().expect("aux"));
    let (wp, ap) = (ws.path(), aux.path());
    let mut png = Vec::new();
    let raw: Vec<u8> = [0x25, 0x63, 0xeb, 0xff].repeat(256);
    let enc = PngEncoder::new(&mut png);
    enc.write_image(&raw, 16, 16, ExtendedColorType::Rgba8)
        .expect("png");
    let src = b"artboard \"S\" id=\"s\" w=16 h=16 fill=#2563eb {}\n";
    let toml = b"[[targets]]\nname = \"s\"\nsource = \"s.akdesign\"\nnode_id = \"s\"\ntarget_png = \"g.png\"\n";
    wf(wp, "s.akdesign", src);
    wf(wp, "g.png", &png);
    wf(wp, "p.toml", toml);
    let ws_s = wp.to_str().expect("ws");
    let run_p = |bin: &Path, t: &str, max: u64| {
        let bs = bin.to_str().expect("bin");
        let mut a = vec!["--root", ws_s, "parity", "p.toml", "--engine", "openpencil"];
        a.extend(["--openpencil-bin", bs, "--timeout-secs", t]);
        run_prog(Path::new(AKORT_BIN), &a, None, Duration::from_secs(max))
    };

    let (p1, s1, gp) = (ap.join("h1.pid"), ap.join("leader.sh"), wp.join("g.png"));
    let body1 = format!(
        "#!/bin/sh\nout=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = '-o' ]; then out=\"$2\"; shift 2; else shift; fi\ndone\ncp '{}' \"$out\"\nsh -c 'while :; do echo noise; sleep 0.05; done' &\necho $! > '{}'\nexit 0\n",
        gp.display(),
        p1.display()
    );
    write_exec(&s1, &body1);
    let (st1, _, err1, el1) = run_p(&s1, "5", 10);
    assert!(
        st1.success() && el1 < Duration::from_secs(4),
        "{st1} {el1:?} {err1}"
    );
    assert_pid_dead(&p1, "leader helper");

    let (p2, s2) = (ap.join("h2.pid"), ap.join("noisy.sh"));
    let body2 = format!(
        "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nhead -c 716800 /dev/zero | tr '\\0' 'X'\nwait\n",
        p2.display()
    );
    write_exec(&s2, &body2);
    let (st2, out2, err2, el2) = run_p(&s2, "10", 8);
    assert!(el2 < Duration::from_secs(5), "el={el2:?}");
    assert_limit_err(st2, &out2, &err2);
    assert_pid_dead(&p2, "noisy helper");
}

#[cfg(unix)]
#[test]
fn f219_f221_jailed_nested_subdir_symlink_rejection_and_fig_cap_preflight() {
    let (ws, out_d) = (TempDir::new().expect("ws"), TempDir::new().expect("out"));
    let (wp, op) = (ws.path(), out_d.path());
    let bar = blob_cmds(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (2, 10.0, 10.0)]);
    wf(wp, "in.fig", &build_geom_fig(Some(bar), None, 1.0));
    std::os::unix::fs::symlink(op, wp.join("link")).expect("symlink");
    let ws_s = wp.to_str().expect("ws");
    let imp = |f, o| {
        let a = ["--root", ws_s, "import", f, "--split", "-o", o];
        run_prog(Path::new(AKORT_BIN), &a, None, CMD_TIMEOUT)
    };

    let (st1, _, _, _) = imp("in.fig", "link/nested");
    assert!(!st1.success() && !op.join("nested").exists());

    let huge = File::create(wp.join("huge.fig")).expect("huge");
    huge.set_len(MAX_FIG_INPUT_BYTES as u64 + 4096)
        .expect("len");
    drop(huge);
    let (st2, out2, err2, _) = imp("huge.fig", "nested/out");
    assert!(!wp.join("nested").exists());
    assert_limit_err(st2, &out2, &err2);
}

#[test]
fn f222_legacy_text_style_digest_reconstructs_raw_fill_paints() {
    let src = "artboard \"A\" id=\"a\" w=100 h=40 fill=#ffffff {\n  text \"Hi\" id=\"a.t\" font=\"Inter\" size=16 color=#4080c0\n}\n";
    let mut doc = parse_source(src, Some("d.akdesign"), ParseMode::LosslessImport)
        .unwrap()
        .document;
    let c1 = ColorRgba::new(0.25, 0.5, 0.75, 1.0);
    let c2 = ColorRgba::new(0.875, 0.125, 0.25, 1.0);
    let solid = |color, opacity, blend_mode, visible| Paint {
        visible,
        opacity,
        blend_mode,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    };
    let hero = SharedStyle {
        name: "Hero".into(),
        kind: SharedStyleKind::Text,
        text_style: Some(TextStyle {
            color: Some(c1),
            ..TextStyle::default()
        }),
        ..SharedStyle::default()
    };
    doc.styles.insert("Hero".into(), hero);
    let digest_with = |paints| {
        let mut d = doc.clone();
        d.styles.get_mut("Hero").unwrap().paints = paints;
        compute_legacy_baseline_digests(&d)
    };
    let p2 = vec![
        solid(c1, 0.5, BlendMode::Multiply, true),
        solid(c2, 0.75, BlendMode::Normal, false),
    ];
    let pre = digest_with(p2);
    let single = digest_with(vec![solid(c1, 1.0, BlendMode::Normal, true)]);
    assert_ne!(pre.styles["Hero"], single.styles["Hero"]);

    let sg = WireGuid::new(1, 77);
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let mut splicer = WireMessageSplicer::new(&budget).expect("splicer");
    let raw_paint = |vis, op, bm, c: ColorRgba| {
        kv([
            ("type", K::enum_named("SOLID")),
            ("visible", K::Bool(vis)),
            ("opacity", K::Float(op)),
            ("blendMode", K::enum_named(bm)),
            (
                "color",
                kv([
                    ("r", K::Float(c.r)),
                    ("g", K::Float(c.g)),
                    ("b", K::Float(c.b)),
                    ("a", K::Float(c.a)),
                ]),
            ),
        ])
    };
    let style_nc = kv([
        (
            "guid",
            kv([
                ("sessionID", K::Uint(sg.session_id)),
                ("localID", K::Uint(sg.local_id)),
            ]),
        ),
        ("phase", K::enum_named("CREATED")),
        ("type", K::enum_named("TEXT")),
        ("styleType", K::enum_named("TEXT")),
        (
            "fillPaints",
            K::Array(vec![
                raw_paint(true, 0.5, "MULTIPLY", c1),
                raw_paint(false, 0.75, "NORMAL", c2),
            ]),
        ),
    ]);
    splicer
        .push_node_change_strict(schema, &style_nc)
        .expect("push style nc");
    let (wire_store, _res) = splicer
        .finish_compact_store(schema, &limits)
        .expect("wire store");
    let mut p = PreservedFigData {
        wire_store,
        baseline_node_digests: pre.nodes,
        baseline_collection_digests: pre.collections,
        baseline_variable_digests: pre.variables,
        baseline_style_digests: pre.styles.clone(),
        ..PreservedFigData::default()
    };
    p.resource_guids.insert("style:Hero".into(), sg);
    doc.preserved = Some(SharedPreservedFigData::new(p));
    let recon = compute_legacy_baseline_digests(&doc);
    assert_eq!(recon.styles["Hero"], pre.styles["Hero"]);
    assert_ne!(recon.styles["Hero"], single.styles["Hero"]);
    let rep = compute_invalidation_closure(&doc, None, None);
    assert!(
        rep.invalidated_styles.is_empty() && rep.is_clean_roundtrip,
        "{rep:?}"
    );
}
