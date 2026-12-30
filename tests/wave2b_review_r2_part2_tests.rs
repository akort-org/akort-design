#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use akort_design::engine::{
    COMPILER_VERSION, DesignEngine, SCHEMA_VERSION, cache_rel_path, compute_invalidation_closure,
    compute_project_cache_key, lookup_cached_fig,
};
use akort_design::error::DesignError;
use akort_design::fs::JailedFs;
use akort_design::ir::{
    AssetSnapshot, AssetStore, BlendMode, ColorRgba, FontSpec, ImageScaleMode, NodeKind, Paint,
    PaintKind, ParseMode, PreservedFigData, SharedPreservedFigData, SharedStyle, SharedStyleKind,
    TextAlign, TextAutoResize, TextData, TextStyle,
};
use akort_design::kiwi::{compile_fig_with_budget, import_fig_with_budget};
use akort_design::lang::{AkDesignFormatter, AkDesignParser, parse_source};
use akort_design::limits::RequestMemoryBudget;
use akort_design::linker::{
    build_cache_key_for_project, link_project, load_project_graph_with_budget, sha256_hex,
};
use akort_design::split_io::compute_legacy_baseline_digests;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{DesignFormatter as _, TextShaper as _};
use akort_design::vcs::merge_scenes;
use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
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
    let start = Instant::now();
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let deadline = start + timeout;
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
        stdout: read_cap(&out_p),
        stderr: read_cap(&err_p),
        elapsed: start.elapsed(),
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

#[cfg(unix)]
fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn make_noisy_png(seed: u64, side: u32) -> Vec<u8> {
    let mut s = seed;
    let mut raw = vec![0u8; (side * side * 4) as usize];
    for px in raw.as_chunks_mut::<4>().0 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        px.copy_from_slice(&[s as u8, (s >> 8) as u8, (s >> 16) as u8, 255]);
    }
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&raw, side, side, ExtendedColorType::Rgba8)
        .expect("png");
    out
}

fn compile_image_fig(seed: u64, id: &str) -> Vec<u8> {
    let png = make_noisy_png(seed, 256);
    let hash = sha256_hex(&png);
    let src = format!(
        "artboard \"A\" id=\"a\" w=256 h=256 {{\n  rect \"R\" id=\"{id}\" w=256 h=256\n}}\n"
    );
    let mut doc = parse_source(&src, Some("leg.akdesign"), ParseMode::LosslessImport)
        .expect("parse")
        .document;
    let node = doc
        .nodes
        .values_mut()
        .find(|n| n.kind == NodeKind::Rectangle)
        .expect("rect");
    node.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Image {
            asset_hash: hash.clone(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
    }];
    let mut assets = AssetStore::new();
    let snap = AssetSnapshot {
        sha256: hash.clone(),
        ext: "png".to_owned(),
        width: Some(256),
        height: Some(256),
        byte_len: png.len(),
    };
    assets.insert(hash, png, snap);
    compile_fig_with_budget(&doc, &assets, None, &RequestMemoryBudget::default()).expect("compile")
}

#[test]
fn f201_vcs_merge_retains_merged_asset_budget_through_compile() {
    let legs = [
        compile_image_fig(0x1111_2222_3333_4444, "base_r"),
        compile_image_fig(0x5555_6666_7777_8888, "ours_r"),
        compile_image_fig(0x9999_aaaa_bbbb_cccc, "theirs_r"),
    ];
    let run = |cap: usize| {
        let budget = RequestMemoryBudget::new(cap);
        let (b_doc, b_assets) = import_fig_with_budget(&legs[0], &budget).expect("base");
        let (o_doc, o_assets) = import_fig_with_budget(&legs[1], &budget).expect("ours");
        let (t_doc, t_assets) = import_fig_with_budget(&legs[2], &budget).expect("theirs");
        let merged = merge_scenes(&b_doc, &o_doc, &t_doc).expect("merge");
        drop((b_doc, o_doc, t_doc));
        let mut merged_assets = b_assets;
        merged_assets.merge_from(o_assets);
        merged_assets.merge_from(t_assets);
        let live = budget.current_bytes();
        assert!(live > 0, "merged assets must retain budget");
        let peak_before_compile = budget.peak_bytes();
        let compiled = compile_fig_with_budget(&merged.document, &merged_assets, None, &budget);
        (compiled, peak_before_compile, budget, merged, merged_assets)
    };
    let (ok, peak_pre, roomy, m_doc, m_assets) = run(16 * 1024 * 1024);
    assert!(ok.is_ok());
    drop((m_doc, m_assets));
    assert_eq!(roomy.current_bytes(), 0);
    let (err, _, tight, m_doc2, m_assets2) = run(peak_pre);
    assert!(
        matches!(err, Err(DesignError::LimitExceeded { .. })),
        "got {err:?}"
    );
    drop((m_doc2, m_assets2));
    assert_eq!(tight.current_bytes(), 0);
}

#[cfg(unix)]
#[test]
fn f203_openpencil_timeout_kills_process_group_and_caps_logs() {
    let ws = TempDir::new().expect("ws");
    let aux = TempDir::new().expect("aux");
    wf(
        ws.path(),
        "s.akdesign",
        b"artboard \"S\" id=\"s\" w=16 h=16 fill=#2563eb {}\n",
    );
    wf(ws.path(), "g.png", &make_noisy_png(1, 16));
    wf(ws.path(), "p.toml", b"[[targets]]\nname = \"s\"\nsource = \"s.akdesign\"\nnode_id = \"s\"\ntarget_png = \"g.png\"\n");
    let pidfile = aux.path().join("child.pid");
    let sleep_stub = aux.path().join("sleep-pg.sh");
    write_exec(
        &sleep_stub,
        &format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
            pidfile.display()
        ),
    );
    let (ws_s, ss) = (
        ws.path().to_str().expect("ws"),
        sleep_stub.to_str().expect("stub"),
    );
    let r1 = run_akort(
        &[
            "parity",
            "p.toml",
            "--engine",
            "openpencil",
            "--openpencil-bin",
            ss,
            "--root",
            ws_s,
            "--timeout-secs",
            "1",
        ],
        Duration::from_secs(6),
    );
    assert!(!r1.status.success());
    let pid = fs::read_to_string(&pidfile)
        .expect("pidfile")
        .trim()
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(2);
    let alive = loop {
        let chk = Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .expect("kill");
        if !chk.success() {
            break false;
        }
        if Instant::now() >= deadline {
            break true;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if alive {
        let _ = Command::new("kill").args(["-9", &pid]).status();
    }
    assert!(!alive, "grandchild pid {pid} survived timeout");

    let noisy_stub = aux.path().join("noisy.sh");
    write_exec(
        &noisy_stub,
        "#!/bin/sh\nhead -c 2097152 /dev/zero | tr '\\0' 'A'\nsleep 30\n",
    );
    let ns = noisy_stub.to_str().expect("noisy");
    let r2 = run_akort(
        &[
            "parity",
            "p.toml",
            "--engine",
            "openpencil",
            "--openpencil-bin",
            ns,
            "--root",
            ws_s,
            "--timeout-secs",
            "10",
        ],
        Duration::from_secs(8),
    );
    assert!(
        !r2.status.success() && r2.elapsed < Duration::from_secs(5),
        "elapsed={:?}",
        r2.elapsed
    );
    assert!(
        r2.status.code() == Some(5)
            || r2.stderr.contains("LIMIT_EXCEEDED")
            || r2.stdout.contains("LIMIT_EXCEEDED"),
        "out={} err={}",
        r2.stdout,
        r2.stderr
    );
}

#[test]
fn f206_cache_version_r4_skips_r3_artifact() {
    assert!(COMPILER_VERSION.ends_with("-r56"));
    let d = TempDir::new().expect("d");
    wf(
        d.path(),
        "a.akdesign",
        b"artboard \"A\" id=\"a\" w=32 h=32 fill=#123456 {}\n",
    );
    let fs_j = JailedFs::new(d.path()).expect("fs");
    let g = load_project_graph_with_budget(
        &fs_j,
        &AkDesignParser::new(),
        "a.akdesign",
        ParseMode::LosslessImport,
        None,
    )
    .expect("g");
    let linked = link_project(g).expect("link");
    let r4_key = compute_project_cache_key(&linked, None, None, None).expect("r4");
    let r3_ver = concat!("akort-design-", env!("CARGO_PKG_VERSION"), "-r3");
    let r3_key =
        build_cache_key_for_project(&linked, r3_ver, SCHEMA_VERSION, None, None, None).expect("r3");
    assert_ne!(r4_key, r3_key);
    wf(d.path(), &cache_rel_path(&r3_key), b"stale-r3-artifact");
    assert!(lookup_cached_fig(&fs_j, &r4_key).expect("lookup").is_none());
    let eng = DesignEngine::new(d.path()).expect("eng");
    assert!(
        !eng.compile_to_fig("a.akdesign", None, None)
            .expect("compile")
            .cache_hit
    );
}

#[test]
fn f210_narrowing_opsz_fits_without_false_wrap() {
    let shaper = CosmicTextShaper::new();
    let td = TextData {
        content: "MMMM MMMM MMMM".to_owned(),
        align: TextAlign::Left,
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
    let unwrapped = shaper.shape_text(&td, None, None).expect("unwrapped");
    let max_width = unwrapped.metrics.width + 6.0;
    let shaped = shaper
        .shape_text(&td, Some(max_width), None)
        .expect("shaped");
    assert_eq!(
        shaped.metrics.line_count, 1,
        "unwrapped={} max={max_width}",
        unwrapped.metrics.width
    );
}

#[test]
fn f211_legacy_text_style_digest_matches_on_disk_reload() {
    let d = TempDir::new().expect("d");
    wf(
        d.path(),
        "theme.akdesign",
        b"tokens \"Theme\" modes=[dark] {\n  color bg = #112233\n}\n",
    );
    let src = "use \"theme.akdesign\" as Theme\nartboard \"A\" id=\"a\" w=100 h=40 fill=$Theme.bg {\n  text \"Hi\" id=\"a.t\" font=\"Inter\" size=16 color=$Theme.bg\n}\n";
    let mut seed = parse_source(src, Some("design.akdesign"), ParseMode::LosslessImport)
        .expect("parse")
        .document;
    let init_color = ColorRgba::new(
        0x11 as f32 / 255.0,
        0x22 as f32 / 255.0,
        0x33 as f32 / 255.0,
        1.0,
    );
    let ts = TextStyle {
        color: Some(init_color),
        color_token: Some("$Theme.bg".to_owned()),
        ..TextStyle::default()
    };
    seed.styles.insert(
        "Heading".to_owned(),
        SharedStyle {
            name: "Heading".to_owned(),
            kind: SharedStyleKind::Text,
            paints: Vec::new(),
            text_style: Some(ts),
            effects: Vec::new(),
            documentation: None,
            guides: Vec::new(),
        },
    );
    let formatted = format!(
        "use \"theme.akdesign\" as Theme\n{}",
        AkDesignFormatter::new().format(&seed)
    );
    wf(d.path(), "design.akdesign", formatted.as_bytes());
    let fs_j = JailedFs::new(d.path()).expect("fs");
    let load = || {
        link_project(
            load_project_graph_with_budget(
                &fs_j,
                &AkDesignParser::new(),
                "design.akdesign",
                ParseMode::LosslessImport,
                None,
            )
            .expect("g"),
        )
        .expect("link")
    };
    let mut pre_upgrade = load().document;
    let hs = pre_upgrade.styles.get_mut("Heading").expect("Heading");
    assert!(hs.paints.is_empty());
    let (color, token_ref) = hs.text_style.as_ref().map_or((init_color, None), |s| {
        (s.color.unwrap_or(init_color), s.color_token.clone())
    });
    assert_eq!(token_ref.as_deref(), Some("Theme.bg"));
    hs.paints.push(Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid { color, token_ref },
    });
    let legacy = compute_legacy_baseline_digests(&pre_upgrade);
    let preserved = PreservedFigData {
        baseline_node_digests: legacy.nodes,
        baseline_collection_digests: legacy.collections,
        baseline_variable_digests: legacy.variables,
        baseline_style_digests: legacy.styles,
        ..PreservedFigData::default()
    };
    wf(
        d.path(),
        "design.akdesign.fig-envelope.json",
        &serde_json::to_vec_pretty(&preserved).expect("json"),
    );
    let mut reloaded = load().document;
    assert!(reloaded.styles["Heading"].paints.is_empty());
    reloaded.preserved = Some(SharedPreservedFigData::new(preserved));
    let rep = compute_invalidation_closure(&reloaded, None, None);
    assert!(
        rep.invalidated_styles.is_empty() && rep.is_clean_roundtrip,
        "{rep:?}"
    );
}

#[test]
fn f212_diff_rejects_theme_flags_without_visual() {
    let d = TempDir::new().expect("d");
    wf(
        d.path(),
        "a.akdesign",
        b"artboard \"A\" id=\"a\" w=32 h=32 fill=#111111 {}\n",
    );
    wf(
        d.path(),
        "b.akdesign",
        b"artboard \"A\" id=\"a\" w=32 h=32 fill=#222222 {}\n",
    );
    wf(d.path(), "t.json", b"{}");
    let rs = d.path().to_str().expect("root");
    for extra in [
        ["--mode", "Theme:dark"],
        ["--theme", "t.json"],
        ["--set", "bg=#000"],
    ] {
        let r = run_akort(
            &[
                "diff",
                "a.akdesign",
                "b.akdesign",
                "--root",
                rs,
                extra[0],
                extra[1],
            ],
            CMD_TIMEOUT,
        );
        assert_eq!(r.status.code(), Some(2), "{extra:?}: {}", r.stderr);
    }
}
