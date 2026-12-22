#![forbid(unsafe_code)]

use std::{
    fs::{self, File},
    io::Read,
    mem::size_of,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use akort_design::engine::{
    DesignEngine, DesignEngineConfig, RenderRequest, compute_invalidation_closure,
};
use akort_design::error::DesignError;
use akort_design::fixtures::KIWI_SCHEMA_BIN;
use akort_design::fs::{JailedFs, WorkspaceFs as _};
use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, NodeKind, NodeRecord, Paint, PaintKind,
    ParseMode, PreservedFigData, SharedPreservedFigData, SharedStyle, SharedStyleKind, TextStyle,
    WireGuid,
};
use akort_design::kiwi::{
    FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue as K, WireMessageSplicer,
    compile_fig_with_budget, decode_binary_schema, encode_fig_container, encode_message,
    import_fig_with_budget, try_default_fig_schema,
};
use akort_design::lang::parse_source;
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::split_io::compute_legacy_baseline_digests;
use tempfile::TempDir;

#[cfg(unix)]
const AKORT_BIN: &str = env!("CARGO_BIN_EXE_akort-design");

fn wf(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("mkdir");
    }
    fs::write(full, bytes).expect("write");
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

fn build_multi_geom_fig(
    fill_entries: &[(&str, Vec<u8>)],
    stroke_entries: &[(&str, Vec<u8>)],
    weight: f32,
) -> Vec<u8> {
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
    for (pk, gk, (r, gr, bl), entries) in [
        ("fillPaints", "fillGeometry", (0.9, 0.1, 0.1), fill_entries),
        (
            "strokePaints",
            "strokeGeometry",
            (0.1, 0.3, 0.9),
            stroke_entries,
        ),
    ] {
        if !entries.is_empty() {
            vf.push((pk, K::Array(vec![pt(r, gr, bl)])));
            let mut ge = Vec::with_capacity(entries.len());
            for (rule, blob) in entries {
                let idx = blobs.len() as u32;
                blobs.push(kv([("bytes", K::Bytes(blob.clone()))]));
                ge.push(kv([("windingRule", en(rule)), ("commandsBlob", u(idx))]));
            }
            vf.push((gk, K::Array(ge)));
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
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("fig")
}

fn px(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

#[cfg(unix)]
fn run_prog(
    prog: &Path,
    args: &[&str],
    timeout: Duration,
) -> (ExitStatus, String, String, Duration) {
    let io = TempDir::new().expect("io");
    let (op, ep) = (io.path().join("o"), io.path().join("e"));
    let (sf, ef) = (File::create(&op).expect("o"), File::create(&ep).expect("e"));
    let mut cmd = Command::new(prog);
    cmd.args(args).stdin(Stdio::null()).stdout(sf).stderr(ef);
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

#[cfg(unix)]
fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[cfg(unix)]
struct PidCleanup(std::path::PathBuf);

#[cfg(unix)]
impl Drop for PidCleanup {
    fn drop(&mut self) {
        if let Ok(s) = fs::read_to_string(&self.0)
            && let Ok(pid) = s.trim().parse::<u32>()
        {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[cfg(unix)]
#[test]
fn f223_detached_descendant_holding_pipes_returns_at_deadline() {
    use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
    let (ws, aux) = (TempDir::new().expect("ws"), TempDir::new().expect("aux"));
    let (wp, ap) = (ws.path(), aux.path());
    let mut png = Vec::new();
    let raw: Vec<u8> = [0x25, 0x63, 0xeb, 0xff].repeat(256);
    PngEncoder::new(&mut png)
        .write_image(&raw, 16, 16, ExtendedColorType::Rgba8)
        .expect("png");
    let bar = blob_cmds(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (2, 10.0, 10.0)]);
    wf(
        wp,
        "s.fig",
        &build_multi_geom_fig(&[("NONZERO", bar)], &[], 1.0),
    );
    wf(wp, "g.png", &png);
    wf(
        wp,
        "p.toml",
        b"[[targets]]\nname = \"s\"\nsource = \"s.fig\"\nnode_id = \"1:2\"\ntarget_png = \"g.png\"\n",
    );
    let ws_s = wp.to_str().expect("ws");
    let run_p = |bin: &Path, t: &str| {
        let bs = bin.to_str().expect("bin");
        let a = [
            "--root",
            ws_s,
            "parity",
            "p.toml",
            "--engine",
            "openpencil",
            "--openpencil-bin",
            bs,
            "--timeout-secs",
            t,
        ];
        run_prog(Path::new(AKORT_BIN), &a, Duration::from_secs(45))
    };

    let (pid_file, started1, script1) = (
        ap.join("detached.pid"),
        ap.join("started1"),
        ap.join("detached.sh"),
    );
    let _cleanup = PidCleanup(pid_file.clone());
    let body1 = format!(
        "#!/bin/sh\n: > '{}'\nsetsid sh -c 'echo $$ > \"{}\"; exec sleep 60' &\nsleep 0.05\nexit 0\n",
        started1.display(),
        pid_file.display()
    );
    write_exec(&script1, &body1);
    let (st1, out1, err1, el1) = run_p(&script1, "1");
    let after1 = fs::metadata(&started1)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .unwrap_or(el1);
    assert!(!st1.success(), "detached pipe holder must time out");
    assert!(
        after1 < Duration::from_secs(10) && el1 < Duration::from_secs(45),
        "must return promptly at deadline (not wait 60s), after_start={after1:?} total={el1:?}"
    );
    assert!(
        err1.contains("timed out") || out1.contains("timed out"),
        "expected timeout message, out={out1} err={err1}"
    );
    let dpid = fs::read_to_string(&pid_file)
        .expect("pid")
        .trim()
        .to_owned();
    assert!(
        Command::new("kill")
            .args(["-0", &dpid])
            .stderr(Stdio::null())
            .status()
            .expect("kill -0")
            .success(),
        "detached pipe holder should still be alive when timeout fired"
    );

    let (started2, script2) = (ap.join("started2"), ap.join("hang.sh"));
    write_exec(
        &script2,
        &format!("#!/bin/sh\n: > '{}'\nexec sleep 60\n", started2.display()),
    );
    let (st2, out2, err2, el2) = run_p(&script2, "1");
    let after2 = fs::metadata(&started2)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .unwrap_or(el2);
    assert!(!st2.success(), "hanging child must time out");
    assert!(
        after2 < Duration::from_secs(10) && el2 < Duration::from_secs(45),
        "after_start={after2:?} total={el2:?}"
    );
    assert!(
        err2.contains("timed out") || out2.contains("timed out"),
        "expected timeout message, out={out2} err={err2}"
    );
}

#[cfg(unix)]
#[test]
fn f224_fd_pinned_engine_survives_rename_and_rejects_non_dir() {
    use akort_design::engine::TxManager;
    use rustix::fs::{Mode, OFlags};
    let (ws, ext) = (TempDir::new().expect("ws"), TempDir::new().expect("ext"));
    let (wp, ep) = (ws.path(), ext.path());
    let sub = wp.join("sub");
    fs::create_dir_all(&sub).expect("mkdir sub");

    let dir_fd = rustix::fs::open(
        &sub,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("open sub");
    let eng = DesignEngine::from_verified_root_fd(
        sub.display().to_string(),
        dir_fd,
        DesignEngineConfig::default(),
    )
    .expect("from_verified_root_fd");

    let moved = wp.join("sub_moved");
    fs::rename(&sub, &moved).expect("rename sub");
    std::os::unix::fs::symlink(ep, &sub).expect("symlink decoy");

    eng.fs()
        .write_atomic("pinned.txt", b"safe-inode")
        .expect("write through pinned fd");
    assert_eq!(
        fs::read(moved.join("pinned.txt")).expect("read moved"),
        b"safe-inode"
    );
    assert!(!ep.join("pinned.txt").exists(), "escaped to symlink target");

    // F234: exercise transactional commit via TxManager after rename+symlink swap.
    let tx_plan = akort_design::ir::EditPlan {
        description: "pinned fd tx".to_owned(),
        writes: vec![akort_design::ir::PlannedFileWrite {
            rel_path: "tx_pinned.akdesign".to_owned(),
            contents: b"artboard \"T\" id=\"t\" w=10 h=10\n".to_vec(),
            precondition: akort_design::ir::FilePrecondition::Absent,
            stream_source: None,
        }],
        deletes: Vec::new(),
    };
    eng.tx()
        .commit_edit_plan(&tx_plan)
        .expect("tx commit via pinned fd");
    assert_eq!(
        fs::read(moved.join("tx_pinned.akdesign")).expect("read tx moved"),
        b"artboard \"T\" id=\"t\" w=10 h=10\n"
    );
    assert!(
        !ep.join("tx_pinned.akdesign").exists() && !ep.join(".akort").exists(),
        "transactional commit escaped to symlink target"
    );

    let reg = wp.join("regular.txt");
    fs::write(&reg, b"not a dir").expect("write reg");
    let reg_fd =
        rustix::fs::open(&reg, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).expect("open reg");
    assert!(JailedFs::from_root_fd("reg".into(), reg_fd.try_clone().unwrap()).is_err());
    assert!(TxManager::from_root_fd(reg_fd.try_clone().unwrap()).is_err());
    assert!(
        DesignEngine::from_verified_root_fd("reg".into(), reg_fd, DesignEngineConfig::default())
            .is_err()
    );

    let bar = blob_cmds(&[(1, 0.0, 0.0), (2, 10.0, 0.0), (2, 10.0, 10.0)]);
    wf(
        wp,
        "in.fig",
        &build_multi_geom_fig(&[("NONZERO", bar)], &[], 1.0),
    );
    let ws_s = wp.to_str().expect("ws");
    let (st, _, err, _) = run_prog(
        Path::new(AKORT_BIN),
        &[
            "--root",
            ws_s,
            "import",
            "in.fig",
            "--split",
            "-o",
            "clean_sub/out",
        ],
        Duration::from_secs(45),
    );
    assert!(st.success(), "cli import into clean subdir failed: {err}");
    assert!(wp.join("clean_sub").is_dir());
}

fn build_shared_blob_geom_fig(count: usize, blob_idx: u32, shared_blob: &[u8]) -> Vec<u8> {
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
    let blobs = vec![kv([("bytes", K::Bytes(shared_blob.to_vec()))])];
    let mut vf = nc(1, 2, "VECTOR", "Vec");
    vf.extend([
        ("parentIndex", pi(1, 1)),
        ("size", kv([("x", f(120.0)), ("y", f(100.0))])),
        ("strokeWeight", f(2.0)),
    ]);
    for (pk, gk, (r, gr, bl), flip) in [
        ("fillPaints", "fillGeometry", (0.9, 0.1, 0.1), false),
        ("strokePaints", "strokeGeometry", (0.1, 0.3, 0.9), true),
    ] {
        vf.push((pk, K::Array(vec![pt(r, gr, bl)])));
        let ge: Vec<K> = (0..count)
            .map(|i| {
                let rule = if (i % 2 == 0) ^ flip {
                    "ODD"
                } else {
                    "NONZERO"
                };
                kv([("windingRule", en(rule)), ("commandsBlob", u(blob_idx))])
            })
            .collect();
        vf.push((gk, K::Array(ge)));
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
    encode_fig_container(
        FigContainerKind::Design,
        FIG_KIWI_DEFAULT_VERSION,
        KIWI_SCHEMA_BIN,
        &data,
    )
    .expect("fig")
}

#[test]
fn f225_geometry_projection_backing_capacity_budget_and_retention() {
    // One shared ~1.8 KiB blob decoding to ~1.8 KiB path text across 512 fills + 512 strokes
    // (~1.9 MiB of decoded path/rule backing) with zero preservation delta vs blob_idx=1.
    let mut pts = vec![(1_u8, 0.0_f32, 0.0_f32)];
    for k in 1..=200 {
        pts.push((2, k as f32, (k % 3) as f32));
    }
    let shared = blob_cmds(&pts);
    let live_fig = build_shared_blob_geom_fig(512, 0, &shared);
    let unmapped_fig = build_shared_blob_geom_fig(512, 1, &shared);

    let unmapped_budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let (unmapped_doc, unmapped_assets) =
        import_fig_with_budget(&unmapped_fig, &unmapped_budget).expect("unmapped");
    drop(unmapped_assets);
    let unmapped_vd = vec_node(&unmapped_doc)
        .vector
        .as_ref()
        .expect("unmapped_vd");
    assert_eq!(unmapped_vd.fill_geometry_blobs.len(), 512);
    assert_eq!(unmapped_vd.stroke_geometry_blobs.len(), 512);
    assert!(unmapped_vd.path_commands.is_empty());
    assert!(unmapped_vd.baked_stroke_paths.is_empty());
    let unmapped_retained = unmapped_budget.current_bytes();
    let unmapped_peak = unmapped_budget.peak_bytes();
    drop(unmapped_doc);
    assert_eq!(unmapped_budget.current_bytes(), 0);

    let roomy = RequestMemoryBudget::new(32 * 1024 * 1024);
    let (doc, assets) = import_fig_with_budget(&live_fig, &roomy).expect("roomy");
    drop(assets);
    let vd = vec_node(&doc).vector.as_ref().expect("vd");
    assert_eq!(vd.fill_geometry_blobs.len(), 512);
    assert_eq!(vd.stroke_geometry_blobs.len(), 512);
    assert_eq!(vd.path_commands.len(), 512);
    assert_eq!(vd.baked_stroke_paths.len(), 512);
    assert_eq!(vd.path_winding_rules.len(), 512);
    assert_eq!(vd.baked_stroke_windings.len(), 512);

    let decoded_backing = (vd.path_commands.capacity()
        + vd.baked_stroke_paths.capacity()
        + vd.path_winding_rules.capacity()
        + vd.baked_stroke_windings.capacity())
        * size_of::<String>()
        + vd.path_commands
            .iter()
            .chain(&vd.baked_stroke_paths)
            .chain(&vd.path_winding_rules)
            .chain(&vd.baked_stroke_windings)
            .map(String::capacity)
            .sum::<usize>();
    let live_peak = roomy.peak_bytes();
    let delta_retained = roomy.current_bytes().saturating_sub(unmapped_retained);
    assert!(
        delta_retained >= decoded_backing,
        "isolated geometry retention delta {delta_retained} < decoded backing {decoded_backing}"
    );
    assert!(
        live_peak > unmapped_peak,
        "live peak {live_peak} must exceed unmapped peak {unmapped_peak}"
    );
    drop(doc);
    assert_eq!(roomy.current_bytes(), 0);

    // F233: cross-budget absorb must panic even outside debug builds.
    let b1 = RequestMemoryBudget::new(4096);
    let b2 = RequestMemoryBudget::new(4096);
    let cross_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut r1 = b1.try_reserve(16).expect("r1");
        let r2 = b2.try_reserve(16).expect("r2");
        r1.absorb(r2);
    }));
    assert!(cross_panic.is_err(), "cross-budget absorb must panic");
    assert_eq!((b1.current_bytes(), b2.current_bytes()), (0, 0));

    // Unmapped import succeeds inside proj_cap while live_fig exceeds it specifically
    // during geometry projection (after schema, Kiwi decode, and preservation all fit).
    let proj_cap = unmapped_peak + (live_peak - unmapped_peak) / 2;
    let check_unmapped = RequestMemoryBudget::new(proj_cap);
    assert!(import_fig_with_budget(&unmapped_fig, &check_unmapped).is_ok());
    assert_eq!(check_unmapped.current_bytes(), 0);

    let tight = RequestMemoryBudget::new(proj_cap);
    let err = import_fig_with_budget(&live_fig, &tight).unwrap_err();
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "unexpected err: {err:?}"
    );
    assert_eq!(tight.current_bytes(), 0);
}

#[test]
fn f228_centerline_export_includes_arrow_cap_geometry() {
    let make_src = |cap: &str| {
        format!(
            "artboard \"B\" id=\"b\" w=120 h=100 fill=#ffffff clip=true {{\n  vector \"V\" id=\"v\" x=0 y=0 w=120 h=100 stroke-path=\"M 20 50 L 100 50\" {{\n    stroke #1a4de5 weight=6 cap={cap} align=center\n  }}\n}}\n"
        )
    };
    let mem = RequestMemoryBudget::default();
    let compile_and_reimport = |cap: &str| {
        let doc = parse_source(&make_src(cap), Some("a.akdesign"), ParseMode::Strict)
            .expect("parse")
            .document;
        let fig = compile_fig_with_budget(&doc, &AssetStore::new(), None, &mem).expect("compile");
        let (reimp, _) = import_fig_with_budget(&fig, &mem).expect("reimp");
        (fig, reimp)
    };

    let (_, none_doc) = compile_and_reimport("none");
    let none_len = vec_node(&none_doc)
        .vector
        .as_ref()
        .unwrap()
        .baked_stroke_paths[0]
        .len();

    for cap in ["line-arrow", "triangle-arrow"] {
        let (fig, doc) = compile_and_reimport(cap);
        let baked = &vec_node(&doc).vector.as_ref().unwrap().baked_stroke_paths;
        assert_eq!(baked.len(), 1, "{cap} baked count");
        assert!(
            baked[0].len() > none_len,
            "{cap} must include arrowhead geometry ({} <= {none_len})",
            baked[0].len()
        );
        let ws = TempDir::new().expect("ws");
        wf(ws.path(), "arr.fig", &fig);
        let eng = DesignEngine::new(ws.path()).expect("eng");
        eng.import("arr.fig", "arr").expect("import");
        let board_id = doc
            .nodes
            .values()
            .find(|n| n.name == "B")
            .expect("B")
            .id
            .clone();
        let out = eng
            .render(
                "arr.akdesign",
                Some(board_id.as_str()),
                &RenderRequest::default(),
            )
            .expect("render");
        let im = &out.output.image;
        let mut arrow_blue_pixels = 0_usize;
        for y in 40..46 {
            for x in 82..98 {
                let c = px(&im.pixels, im.width, x, y);
                if c[2] > 180 && c[0] < 80 {
                    arrow_blue_pixels += 1;
                }
            }
        }
        assert!(
            arrow_blue_pixels > 0,
            "{cap}: expected arrowhead pixels above shaft"
        );
    }

    let doc = parse_source(
        &make_src("line-arrow"),
        Some("a.akdesign"),
        ParseMode::Strict,
    )
    .expect("parse")
    .document;
    let tiny = RequestMemoryBudget::new(64);
    assert!(compile_fig_with_budget(&doc, &AssetStore::new(), None, &tiny).is_err());
    assert_eq!(tiny.current_bytes(), 0);
}

#[test]
fn f229_legacy_lossless_stroke_path_preserved_no_double_stroke() {
    let pts = [
        (1, 58.0, 10.0),
        (2, 62.0, 10.0),
        (2, 62.0, 90.0),
        (2, 58.0, 90.0),
    ];
    let baked_fig = build_multi_geom_fig(&[], &[("NONZERO", blob_cmds(&pts))], 16.0);
    let mem = RequestMemoryBudget::default();
    let (mut doc, assets) = import_fig_with_budget(&baked_fig, &mem).expect("import");
    let vn_id = vec_node(&doc).id.clone();
    let vn = doc.nodes.get_mut(&vn_id).expect("vn");
    vn.name = "VecEdited".to_owned();
    let vd = vn.vector.as_mut().expect("vd");
    let original_outline = vd.baked_stroke_paths.clone();
    assert_eq!(original_outline.len(), 1);
    vd.stroke_path_commands = original_outline.clone();
    vd.baked_stroke_paths.clear();
    vd.baked_stroke_windings.clear();
    vd.stroke_geometry_blobs.clear();

    // F229: direct Rust rasterization of the legacy lossless doc must also not double-stroke.
    let direct_ws = TempDir::new().expect("direct_ws");
    let direct_eng = DesignEngine::new(direct_ws.path()).expect("direct_eng");
    let direct_resolved = direct_eng
        .resolve_linked_view(&doc, None, None)
        .expect("resolve legacy");
    let direct = akort_design::raster::Rasterizer::new_with_cosmic_shaper(
        &doc,
        &direct_resolved,
        &akort_design::assets::WorkspaceAssetStore::new(),
        direct_eng.shaper(),
        direct_eng.icons(),
    )
    .render_node(&vn_id, &akort_design::raster::RasterOptions::default())
    .expect("direct legacy render");
    let dim = &direct.image;
    let (ddx, ddy) = ((dim.width - 120) / 2, (dim.height - 100) / 2);
    let dp = |x, y| px(&dim.pixels, dim.width, x + ddx, y + ddy);
    let dc = dp(60, 50);
    assert!(dc[2] > 200 && dc[0] < 60 && dc[3] > 200, "direct={dc:?}");
    assert_eq!(
        (dp(53, 50)[3], dp(67, 50)[3]),
        (0, 0),
        "direct rasterizer double-stroked legacy stroke-path"
    );

    let compiled = compile_fig_with_budget(&doc, &assets, None, &mem).expect("compile");
    let (reimp, _) = import_fig_with_budget(&compiled, &mem).expect("reimp");
    let reimp_vd = vec_node(&reimp).vector.as_ref().expect("reimp vd");
    assert_eq!(reimp_vd.baked_stroke_paths, original_outline);

    let ws = TempDir::new().expect("ws");
    wf(ws.path(), "out.fig", &compiled);
    let eng = DesignEngine::new(ws.path()).expect("eng");
    eng.import("out.fig", "out").expect("import");
    let r = eng
        .render(
            "out.akdesign",
            Some(vec_node(&reimp).id.as_str()),
            &RenderRequest::default(),
        )
        .expect("render");
    let im = &r.output.image;
    let (dx, dy) = ((im.width - 120) / 2, (im.height - 100) / 2);
    let p = |x, y| px(&im.pixels, im.width, x + dx, y + dy);
    let c = p(60, 50);
    assert!(c[2] > 200 && c[0] < 60 && c[3] > 200, "center={c:?}");
    assert_eq!(
        (p(53, 50)[3], p(67, 50)[3]),
        (0, 0),
        "legacy stroke-path was double-stroked"
    );
}

#[test]
fn f230_raw_style_paint_decoder_multi_text_styles() {
    let src = "artboard \"A\" id=\"a\" w=100 h=40 fill=#ffffff {\n  text \"Hi\" id=\"a.t\" font=\"Inter\" size=16 color=#4080c0\n}\n";
    let mut doc = parse_source(src, Some("d.akdesign"), ParseMode::LosslessImport)
        .unwrap()
        .document;
    let c1 = ColorRgba::new(0.25, 0.5, 0.75, 1.0);
    let c2 = ColorRgba::new(0.75, 0.25, 0.5, 1.0);
    for (name, color) in [("S1", c1), ("S2", c2)] {
        doc.styles.insert(
            name.into(),
            SharedStyle {
                name: name.into(),
                kind: SharedStyleKind::Text,
                text_style: Some(TextStyle {
                    color: Some(color),
                    ..TextStyle::default()
                }),
                ..SharedStyle::default()
            },
        );
    }
    let mut expected_doc = doc.clone();
    for (name, color, tok) in [
        ("S1", c1, "Brand:Core/Primary"),
        ("S2", c2, "Fallback:Col/Secondary"),
    ] {
        expected_doc.styles.get_mut(name).unwrap().paints = vec![Paint {
            visible: true,
            opacity: 0.6,
            blend_mode: BlendMode::Multiply,
            kind: PaintKind::Solid {
                color,
                token_ref: Some(tok.into()),
            },
        }];
    }
    let pre = compute_legacy_baseline_digests(&expected_doc);

    let col_guid = WireGuid::new(2, 1);
    let (vg1, vg2) = (WireGuid::new(2, 10), WireGuid::new(2, 11));
    let (sg1, sg2) = (WireGuid::new(1, 80), WireGuid::new(1, 81));
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let mut splicer = WireMessageSplicer::new(&budget).expect("splicer");
    let guid_kv = |g: WireGuid| {
        kv([
            ("sessionID", K::Uint(g.session_id)),
            ("localID", K::Uint(g.local_id)),
        ])
    };
    // F238: S1 resolves colon-bearing collection via wire_store; S2 via resource_guids fallback.
    splicer
        .push_node_change_strict(
            schema,
            &kv([
                ("guid", guid_kv(col_guid)),
                ("phase", K::enum_named("CREATED")),
                ("type", K::enum_named("VARIABLE_SET")),
                ("name", K::String("Brand:Core".into())),
            ]),
        )
        .expect("push col nc");
    splicer
        .push_node_change_strict(
            schema,
            &kv([
                ("guid", guid_kv(vg1)),
                ("phase", K::enum_named("CREATED")),
                ("type", K::enum_named("VARIABLE")),
                ("name", K::String("Primary".into())),
                ("variableSetID", kv([("guid", guid_kv(col_guid))])),
            ]),
        )
        .expect("push var nc");
    for (sg, vg, c) in [(sg1, vg1, c1), (sg2, vg2, c2)] {
        let color_var = kv([
            ("value", kv([("alias", kv([("guid", guid_kv(vg))]))])),
            ("dataType", K::enum_named("ALIAS")),
            ("resolvedDataType", K::enum_named("COLOR")),
        ]);
        let paint = kv([
            ("type", K::enum_named("SOLID")),
            ("visible", K::Bool(true)),
            ("opacity", K::Float(0.6)),
            ("blendMode", K::enum_named("MULTIPLY")),
            (
                "color",
                kv([
                    ("r", K::Float(c.r)),
                    ("g", K::Float(c.g)),
                    ("b", K::Float(c.b)),
                    ("a", K::Float(c.a)),
                ]),
            ),
            ("colorVar", color_var),
        ]);
        splicer
            .push_node_change_strict(
                schema,
                &kv([
                    ("guid", guid_kv(sg)),
                    ("phase", K::enum_named("CREATED")),
                    ("type", K::enum_named("TEXT")),
                    ("styleType", K::enum_named("TEXT")),
                    ("fillPaints", K::Array(vec![paint])),
                ]),
            )
            .expect("push style nc");
    }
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
    p.resource_guids
        .insert("collection:Fallback:Col".into(), WireGuid::new(2, 2));
    p.resource_guids
        .insert("variable:Fallback:Col:Secondary".into(), vg2);
    p.resource_guids.insert("style:S1".into(), sg1);
    p.resource_guids.insert("style:S2".into(), sg2);
    doc.preserved = Some(SharedPreservedFigData::new(p));
    let recon = compute_legacy_baseline_digests(&doc);
    assert_eq!(recon.styles["S1"], pre.styles["S1"]);
    assert_eq!(recon.styles["S2"], pre.styles["S2"]);
    let rep = compute_invalidation_closure(&doc, None, None);
    assert!(
        rep.invalidated_styles.is_empty() && rep.is_clean_roundtrip,
        "{rep:?}"
    );
}
