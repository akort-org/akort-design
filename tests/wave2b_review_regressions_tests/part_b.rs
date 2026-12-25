use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use akort_design::engine::compute_invalidation_closure;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, FontSpec, NodeId, NodeRecord, PreservedFigData, ShapedText,
    SharedPreservedFigData, SharedStyle, SharedStyleKind, TextAlign, TextAutoResize, TextData,
    TextStyle, VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
};
#[cfg(unix)]
use akort_design::linker::sha256_hex;
use akort_design::split_io::compute_legacy_baseline_digests;
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::TextShaper as _;
#[cfg(unix)]
use image::ImageEncoder as _;
use serde_json::Value;
use tempfile::TempDir;

#[cfg(unix)]
use crate::write_exec;
use crate::{AKORT_BIN, CMD_TIMEOUT, run_akort, run_cmd, solid_paint, write_file};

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
            semantic: None,
            usage: None,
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
            documentation: None,
            guides: Vec::new(),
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
