use std::fs;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

use akort_design::engine::DesignEngine;
use akort_design::error::DesignError;
use akort_design::fs::WorkspaceFs;
use akort_design::ir::{
    AkDesignDocument, ColorRgba, LayoutBox, NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta,
    PreservedFigData, ResolvedView, Stroke, StrokeAlign, Transform2D, ViewportSpec,
};
use akort_design::kiwi::import_fig_with_budget;
use akort_design::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};
use akort_design::traits::AssetLookup;
use tempfile::TempDir;

#[cfg(unix)]
use crate::write_exec;
use crate::{
    CMD_TIMEOUT, build_vector_fig, compile_minimal_fig, encode_vector_network, run_akort,
    snapshot_files, solid_paint, write_file,
};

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
        "seed.akd",
        b"artboard \"Resize\" id=\"resize\" w=400 h=200 fill=#ffffff {\n  text \"One Two Three Four Five Six Seven Eight Nine Ten\" id=\"resize.body\" x=20 y=20 w=360 h=120 constraints-h=stretch font=\"Inter\" size=16 color=#111827\n}\n",
    );
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let seed_art = engine
        .compile_to_fig("seed.akd", None, None)
        .expect("compile seed");
    let seed_bytes = engine
        .fs()
        .read_bytes(&seed_art.path, MAX_FIG_INPUT_BYTES)
        .expect("read seed");
    write_file(dir.path(), "seed.fig", &seed_bytes);
    engine.import("seed.fig", "imported").expect("import seed");
    let sidecar_bytes =
        fs::read(dir.path().join("imported.akd.fig-envelope.json")).expect("read sidecar");
    let sidecar: PreservedFigData = serde_json::from_slice(&sidecar_bytes).expect("parse sidecar");
    assert!(!sidecar.derived_text.is_empty() && !sidecar.saved_geometry.is_empty());
    let compile_import = |vp: Option<&ViewportSpec>| {
        let art = engine
            .compile_to_fig("imported.akd", None, vp)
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
            background_token: None,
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
