#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use akort_design::assets::{
    WorkspaceAssetStore, decode_png_rgba_budgeted_precharged, read_and_decode_png_budgeted,
};
use akort_design::engine::*;
use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::*;
use akort_design::kiwi::import_fig;
use akort_design::lang::AkDesignParser;
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::linker::*;
use akort_design::lint::{LintConfig, detect_overlaps_scoped};
use akort_design::mcp::design_error_to_mcp_code;
use akort_design::raster::{RasterOptions, RasterOutput, Rasterizer};
use akort_design::traits::DesignService;
use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tempfile::TempDir;

fn wf(r: &Path, rel: &str, b: &[u8]) {
    let p = r.join(rel);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(p, b).unwrap();
}

fn png_rgba(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4] + Copy) -> Vec<u8> {
    let raw: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| f(x, y)))
        .collect();
    let mut out = Vec::new();
    let enc = PngEncoder::new(&mut out);
    enc.write_image(&raw, w, h, ExtendedColorType::Rgba8)
        .unwrap();
    out
}

fn assert_peak<T: std::fmt::Debug>(res: Result<T, DesignError>) {
    assert!(matches!(
        res.unwrap_err(),
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
}

fn assert_val<T: std::fmt::Debug>(res: Result<T, DesignError>) {
    assert!(matches!(res.unwrap_err(), DesignError::Validation(_)));
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    img.pixels[i..i + 4].try_into().unwrap()
}

fn reimport(e: &DesignEngine, r: &Path, ent: &str, ov: Option<&ThemeOverlay>) -> AkDesignDocument {
    let art = e.compile_to_fig(ent, ov, None).unwrap();
    import_fig(&std::fs::read(r.join(&art.path)).unwrap())
        .unwrap()
        .0
}

fn load_doc(fs: &JailedFs, ent: &str) -> AkDesignDocument {
    let p = AkDesignParser::new();
    let g = load_project_graph_with_budget(fs, &p, ent, ParseMode::LosslessImport, None).unwrap();
    link_project(g).unwrap().document
}

fn render_img(e: &DesignEngine, f: &str, id: &str) -> RgbaImage {
    e.render(f, Some(id), &RenderRequest::default())
        .unwrap()
        .output
        .image
}

fn render_budgeted(
    doc: &AkDesignDocument,
    res: &ResolvedView,
    a: &WorkspaceAssetStore,
    e: &DesignEngine,
    id: &NodeId,
    b: &RequestMemoryBudget,
) -> DesignResult<RasterOutput> {
    let rz = Rasterizer::new_with_cosmic_shaper(doc, res, a, e.shaper(), e.icons());
    let ro = RasterOptions {
        budget: b.clone(),
        ..Default::default()
    };
    rz.render_node(id, &ro)
}

fn find_ak(r: &Path, s: &str) -> PathBuf {
    let mut st = vec![r.to_path_buf()];
    while let Some(dir) = st.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() && p.file_name().is_some_and(|n| n != ".akort") {
                st.push(p);
            } else if p.extension().is_some_and(|x| x == "akdesign")
                && std::fs::read_to_string(&p).unwrap().contains(s)
            {
                return p;
            }
        }
    }
    panic!("missing .akdesign with `{s}`");
}

#[test]
fn f151_unified_png_budget_and_full_stream_validation() {
    let d = TempDir::new().unwrap();
    let good = png_rgba(8, 8, |x, y| [(x * 17) as u8, (y * 23) as u8, 90, 255]);
    let trunc = good[..good.len() - 12].to_vec();
    let mut trail = good.clone();
    trail.extend_from_slice(b"junk");
    for (n, b) in [("g.png", &good), ("t.png", &trunc), ("x.png", &trail)] {
        wf(d.path(), n, b);
    }
    wf(d.path(), "s.bin", &vec![0x5a; 1234]);
    let fs = JailedFs::new(d.path()).unwrap();
    let lim = DesignLimits::default();
    let ok = RequestMemoryBudget::new(4 << 20);
    for (bad, rel) in [(&trunc, "t.png"), (&trail, "x.png")] {
        assert_val(decode_png_rgba_budgeted(bad, &lim, &ok));
        assert_val(read_and_decode_png_budgeted(&fs, rel, &lim, &ok));
    }
    let s = fs.read_bytes("s.bin", 4096).unwrap();
    assert_eq!((s.len(), s.capacity()), (1234, 1234));
    let tight = RequestMemoryBudget::new(64);
    assert_peak(decode_png_rgba_budgeted(&good, &lim, &tight));
    assert_peak(read_and_decode_png_budgeted(&fs, "g.png", &lim, &tight));
}

#[test]
fn f152_authored_aliases_preserved_and_pinned_mode_renders() {
    let d = TempDir::new().unwrap();
    let src = "design \"A\" version=1 {\
      tokens \"palette\" modes=[light, dark] default=light { color surface = #ffffff dark=#112233 color accent = #ff0000 dark=#00ff00 }\
      tokens \"semantic\" modes=[default] default=default { color bg = alias(\"palette\", \"surface\") }\
      page \"M\" id=\"m\" {\
        frame \"L\" id=\"box.l\" x=0 y=0 w=32 h=32 fill=$semantic.bg {}\
        frame \"D\" id=\"box.d\" x=40 y=0 w=32 h=32 fill=$semantic.bg { mode palette = dark }\
      } }";
    wf(d.path(), "app.akdesign", src.as_bytes());
    let eng = DesignEngine::new(d.path()).unwrap();
    let want = VariableValue::Alias {
        collection: "palette".into(),
        name: "surface".into(),
    };
    let mut ov = ThemeOverlay::default();
    let blue = VariableValue::Color(ColorRgba::from_hex("#0000ff").unwrap());
    ov.token_overrides.insert("palette.accent".into(), blue);
    for o in [None, Some(&ov)] {
        let doc = reimport(&eng, d.path(), "app.akdesign", o);
        let var = &doc.collections["semantic"].variables["bg"];
        assert_eq!(var.values_by_mode.values().next(), Some(&want));
    }
    let l = render_img(&eng, "app.akdesign", "box.l");
    let dk = render_img(&eng, "app.akdesign", "box.d");
    assert_eq!(px(&l, 16, 16), [0xff, 0xff, 0xff, 0xff]);
    assert_eq!(px(&dk, 16, 16), [0x11, 0x22, 0x33, 0xff]);
}

#[test]
fn f158_preserved_data_shared_and_budgeted() {
    let d = TempDir::new().unwrap();
    let src = br##"design "P" version=1 { page "P" id="p" { frame "F" id="f" w=40 h=40 fill=#ffffff {} } }"##;
    wf(d.path(), "a.akdesign", src);
    let mut pres = PreservedFigData::default();
    pres.preserved_videos
        .insert("v1".into(), "A".repeat(512 << 10));
    let sc = serde_json::to_vec(&pres).unwrap();
    let sc_len = sc.len();
    wf(d.path(), &single_file_sidecar_path("a.akdesign"), &sc);
    let fs = JailedFs::new(d.path()).unwrap();
    let p = AkDesignParser::new();
    let b = RequestMemoryBudget::new(8 << 20);
    let m = ParseMode::LosslessImport;
    let g = load_project_graph_with_budget(&fs, &p, "a.akdesign", m, Some(&b)).unwrap();
    let gp = g.preservation.clone().unwrap();
    let linked = link_project(g).unwrap();
    let lp = linked.document.preserved.clone().unwrap();
    let cloned = linked.document.clone();
    assert!(SharedPreservedFigData::ptr_eq(&gp, &lp));
    assert!(SharedPreservedFigData::ptr_eq(
        &lp,
        cloned.preserved.as_ref().unwrap()
    ));
    assert!(b.current_bytes() >= sc_len);
    drop((gp, lp, linked, cloned));
    assert_eq!(b.current_bytes(), 0);
    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_peak_request_bytes = sc_len / 2;
    let tight = DesignEngine::with_config(d.path(), cfg).unwrap();
    assert_peak(tight.compile_to_fig("a.akdesign", None, None));
}

#[test]
fn f147_unsupported_filesystem_atomics_error_code() {
    let err = DesignError::UnsupportedFilesystemAtomics("renameat2".into());
    let code = ErrorCode::UnsupportedFilesystemAtomics;
    assert_eq!(err.code(), code);
    let js = serde_json::to_value(code).unwrap();
    assert_eq!(js, json!("UNSUPPORTED_FILESYSTEM_ATOMICS"));
    assert_eq!(design_error_to_mcp_code(&err), code);
}

#[test]
fn f153_diff_scopes_semantic_report_by_node_id() {
    let d = TempDir::new().unwrap();
    let mk = |wa: u32, wb: u32| {
        format!(
            "design \"D\" version=1 {{ page \"M\" id=\"m\" {{\
             frame \"A\" id=\"box.a\" x=0 y=0 w={wa} h=40 fill=#111111 {{}}\
             frame \"B\" id=\"box.b\" x=0 y=60 w={wb} h=40 fill=#222222 {{}} }} }}"
        )
    };
    wf(d.path(), "b.akdesign", mk(100, 100).as_bytes());
    wf(d.path(), "h.akdesign", mk(160, 240).as_bytes());
    let eng = DesignEngine::new(d.path()).unwrap();
    let opts = DiffOptions::default();
    let nf = eng.diff("b.akdesign", "h.akdesign", Some("nope"), false, opts);
    assert!(matches!(nf, Err(DesignError::NotFound(_))));
    let diff = eng
        .diff("b.akdesign", "h.akdesign", Some("box.a"), false, opts)
        .unwrap();
    assert!(diff.visual.is_none() && !diff.semantic.changes.is_empty());
    let only_a = |id: &str| id.contains("box.a") && !id.contains("box.b");
    assert!(diff.semantic.changes.iter().all(|c| only_a(&c.node_id)));
    let p = VerifyDesignParams::DiffDesign {
        base: "b.akdesign".to_owned(),
        node_id: Some("box.a".to_owned()),
        visual: false,
        threshold: None,
        ignore_aa: true,
    };
    let mcp = DesignService::verify_design(&eng, "h.akdesign", &p).unwrap();
    match mcp.structured_content() {
        McpStructuredContent::VerifyDiffDesign(sc) => {
            assert!(!sc.semantic.changes.is_empty());
            assert!(sc.semantic.changes.iter().all(|c| only_a(&c.node_id)));
        }
        other => panic!("expected VerifyDiffDesign structured content, got {other:?}"),
    }
}

#[test]
fn f155_with_read_lock_drops_optimistic_result_before_retry() {
    let d = TempDir::new().unwrap();
    let tx = TxManager::new(d.path()).unwrap();
    let b = RequestMemoryBudget::new(6000);
    let calls = Cell::new(0usize);
    const N: usize = 4096;
    let res = tx
        .with_read_lock(|| {
            let n = calls.get() + 1;
            calls.set(n);
            if n == 1 {
                let g = b.try_reserve(N)?;
                // Creating the lock file during optimistic read triggers the shared-lock retry.
                wf(d.path(), LOCK_FILE_REL, b"");
                Ok(g)
            } else {
                assert_eq!(b.current_bytes(), 0);
                b.try_reserve(N)
            }
        })
        .unwrap();
    assert_eq!((calls.get(), b.current_bytes()), (2, N));
    drop(res);
    assert_eq!(b.current_bytes(), 0);
}

#[test]
fn f156_conflict_archive_long_250_byte_filename_reversible() {
    let d = TempDir::new().unwrap();
    let long = format!("{}.akdesign", "x".repeat(241));
    assert_eq!(long.len(), 250);
    let (pre, e1) = (b"pre-long-content", b"concurrent-external-e1");
    wf(d.path(), &long, pre);
    let fs = JailedFs::new(d.path()).unwrap();
    let tx = TxManager::new(d.path()).unwrap();
    let precondition = FilePrecondition::from_digest(&fs.stat_digest(&long).unwrap());
    let w = PlannedFileWrite {
        rel_path: long.clone(),
        contents: b"post".to_vec(),
        precondition,
        stream_source: None,
    };
    let plan = EditPlan {
        description: "long".into(),
        writes: vec![w],
        deletes: Vec::new(),
    };
    let root = d.path().to_path_buf();
    let mut hooks = CommitHooks::fail_once(CommitFailpoint::AfterPublishExchange(0));
    hooks.before_publish_op = Some(Arc::new(move |i, rel| {
        if i == 0 {
            std::fs::write(root.join(rel), e1).unwrap();
        }
    }));
    let err = tx.commit_edit_plan_with_hooks(&plan, &hooks).unwrap_err();
    assert!(matches!(err, DesignError::Internal(_)));
    let rec = tx.recover_transactions().unwrap();
    assert_eq!(rec.rolled_back_active.len(), 1);
    assert_eq!(rec.conflicts_archived.len(), 1);
    let tx_id = &rec.rolled_back_active[0];
    let cdir = d.path().join(CONFLICTS_DIR).join(tx_id);
    let mut mf = None;
    for ent in std::fs::read_dir(&cdir).unwrap() {
        let name = ent.unwrap().file_name().into_string().unwrap();
        assert!(name.len() <= 255);
        if name.starts_with("manifest-") && name.ends_with(".json") {
            mf = Some(cdir.join(name));
        }
    }
    let m: Value = serde_json::from_slice(&std::fs::read(mf.unwrap()).unwrap()).unwrap();
    let arch = &rec.conflicts_archived[0];
    assert_eq!(m["original_rel_path"], json!(long));
    assert_eq!(m["archived_rel_path"], json!(arch));
    assert_eq!(m["sha256"], json!(sha256_hex(e1)));
    assert_eq!(std::fs::read(d.path().join(arch)).unwrap(), e1);
    assert_eq!(std::fs::read(d.path().join(&long)).unwrap(), pre);
}

#[test]
fn f159_overlaps_scoped_before_budget_and_truncated_not_passed() {
    let d = TempDir::new().unwrap();
    let noisy: String = (0..35)
        .map(|i| format!("rect \"N{i}\" id=\"n.r{i}\" x=0 y=0 w=20 h=20 fill=#ff0000\n"))
        .collect();
    let s = format!(
        "design \"O\" version=1 {{ page \"M\" id=\"m\" {{ \
         frame \"N\" id=\"n\" x=0 y=0 w=99 h=99 {{ {noisy} }} \
         frame \"S\" id=\"s\" x=120 y=0 w=99 h=99 {{ \
           rect \"S1\" id=\"s.1\" x=0 y=0 w=20 h=20 fill=#00ff00 \
           rect \"S2\" id=\"s.2\" x=0 y=0 w=20 h=20 fill=#0000ff }} \
         frame \"C\" id=\"c\" x=240 y=0 w=99 h=99 {{ \
           rect \"C1\" id=\"c.1\" x=0 y=0 w=20 h=20 fill=#00ff00 \
           rect \"C2\" id=\"c.2\" x=40 y=0 w=20 h=20 fill=#0000ff }} }} }}"
    );
    wf(d.path(), "o.akdesign", s.as_bytes());
    let doc = load_doc(&JailedFs::new(d.path()).unwrap(), "o.akdesign");
    let eng = DesignEngine::new(d.path()).unwrap();
    let res = eng.resolve_linked_view(&doc, None, None).unwrap();
    let cfg = LintConfig {
        max_overlap_reports: 1,
        ..Default::default()
    };
    let sk = BTreeSet::from(["s".into(), "s.1".into(), "s.2".into()]);
    let sc = detect_overlaps_scoped(&doc, &res, &cfg, Some(&sk));
    assert_eq!((sc.reports.len(), sc.truncated), (1, false));
    assert!(sc.reports[0].a.as_str().contains("s."));
    let ck = BTreeSet::from(["c".into(), "c.1".into(), "c.2".into()]);
    let cl = detect_overlaps_scoped(&doc, &res, &cfg, Some(&ck));
    assert!(cl.reports.is_empty() && !cl.truncated);
    let full = DesignService::verify_design(
        &eng,
        "o.akdesign",
        &VerifyDesignParams::Overlaps {
            node_id: None,
            size: None,
            all_viewports: false,
            max_matrix: None,
        },
    )
    .unwrap();
    match full.structured_content() {
        McpStructuredContent::VerifyOverlaps(fv) => {
            assert!(fv.truncated && !fv.passed);
        }
        other => panic!("expected VerifyOverlaps structured content, got {other:?}"),
    }
    let p = VerifyDesignParams::Overlaps {
        node_id: Some("c".to_owned()),
        size: None,
        all_viewports: false,
        max_matrix: None,
    };
    let mc = DesignService::verify_design(&eng, "o.akdesign", &p).unwrap();
    match mc.structured_content() {
        McpStructuredContent::VerifyOverlaps(mv) => {
            assert!(!mv.truncated && mv.passed);
        }
        other => panic!("expected VerifyOverlaps structured content, got {other:?}"),
    }
}

#[test]
fn f160_mcp_screenshot_cold_vs_warm_cache_contract() {
    let d = TempDir::new().unwrap();
    let src = br##"design "C" version=1 { page "P" id="p" { frame "C" id="c" w=40 h=40 fill=#336699 {} } }"##;
    wf(d.path(), "c.akdesign", src);
    let eng = DesignEngine::new(d.path()).unwrap();
    let shot = || {
        let r = DesignService::get_screenshot(
            &eng,
            "c.akdesign",
            None,
            None,
            None,
            None,
            None,
            BlurLook::DEFAULT,
        );
        match r.unwrap().structured_content() {
            McpStructuredContent::Screenshot(content) => content.clone(),
            other => panic!("expected Screenshot structured content, got {other:?}"),
        }
    };
    let cs = shot();
    assert!(cs.compiled_fig_path.is_none() && !d.path().join(DESIGN_CACHE_DIR).exists());
    assert!(cs.compiled_fig_in_memory && !cs.cache_hit);
    let art = eng.compile_to_fig("c.akdesign", None, None).unwrap();
    assert!(art.path.starts_with(DESIGN_CACHE_DIR));
    let ws = shot();
    let wp = ws.compiled_fig_path.as_deref().unwrap();
    assert!(wp.starts_with(DESIGN_CACHE_DIR));
    assert!(!ws.compiled_fig_in_memory && ws.cache_hit);
}

#[test]
fn f148_emitted_geometry_and_theme_override_single_and_split() {
    let bd = TempDir::new().unwrap();
    let src = "design \"R\" version=1 {\
      tokens \"brand\" modes=[default] default=default { color primary = #224466 }\
      page \"M\" id=\"page.m\" {\
        frame \"EditCard\" id=\"c.e\" x=10 y=20 w=200 h=80 fill=$brand.primary { text \"Before\" id=\"l.e\" x=8 y=8 w=100 h=20 color=#ffffff }\
        frame \"KeepCard\" id=\"c.k\" x=300 y=40 w=150 h=60 fill=#8899aa { text \"Untouched\" id=\"l.k\" x=8 y=8 w=100 h=20 color=#000000 }\
      } }";
    wf(bd.path(), "b.akdesign", src.as_bytes());
    let b_eng = DesignEngine::new(bd.path()).unwrap();
    let b_art = b_eng.compile_to_fig("b.akdesign", None, None).unwrap();
    let base_fig = std::fs::read(bd.path().join(&b_art.path)).unwrap();
    let ov_c = ColorRgba::from_hex("#ee3311").unwrap();
    let mut ov = ThemeOverlay::default();
    let ov_v = VariableValue::Color(ov_c);
    ov.token_overrides.insert("brand.primary".into(), ov_v);
    let geom = |n: &NodeRecord| (n.transform.m02, n.transform.m12, n.width, n.height);
    let has_t = |doc: &AkDesignDocument, s: &str| {
        doc.nodes
            .values()
            .any(|n| n.text.as_ref().is_some_and(|t| t.content == s))
    };
    for split in [false, true] {
        let d = TempDir::new().unwrap();
        wf(d.path(), "base.fig", &base_fig);
        let eng = DesignEngine::new(d.path()).unwrap();
        let ent = if split {
            eng.split_import("base.fig").unwrap();
            "akdesign.toml"
        } else {
            eng.import("base.fig", "app").unwrap();
            "app.akdesign"
        };
        let ep = find_ak(d.path(), "Before");
        let s = std::fs::read_to_string(&ep).unwrap();
        let u = s.replacen("x=10 y=20 w=200 h=80", "x=55 y=65 w=260 h=120", 1);
        let u = u.replacen("Before", "After", 1);
        assert_ne!(s, u);
        std::fs::write(&ep, u).unwrap();
        let rd = reimport(&eng, d.path(), ent, None);
        let ec = rd.nodes.values().find(|n| n.name == "EditCard").unwrap();
        let kc = rd.nodes.values().find(|n| n.name == "KeepCard").unwrap();
        assert_eq!(geom(ec), (55., 65., 260., 120.));
        assert_eq!(geom(kc), (300., 40., 150., 60.));
        assert!(has_t(&rd, "After") && has_t(&rd, "Untouched"));
        let od = reimport(&eng, d.path(), ent, Some(&ov));
        let oc = od.nodes.values().find(|n| n.name == "EditCard").unwrap();
        let near = |c: ColorRgba| {
            let d = (c.r - ov_c.r).abs().max((c.g - ov_c.g).abs());
            d.max((c.b - ov_c.b).abs()) < 0.01
        };
        let has_ov = |p: &Paint| matches!(p.kind, PaintKind::Solid { color, .. } if near(color));
        assert!(oc.fills.iter().any(has_ov));
    }
}

#[test]
fn f149_isolated_asset_retention_sensitivity() {
    let d = TempDir::new().unwrap();
    let asset = png_rgba(128, 128, |x, y| {
        let v = x.wrapping_mul(37).wrapping_add(y.wrapping_mul(91)) ^ (x * y);
        [v as u8, (v >> 3) as u8, (v >> 7) as u8, 255]
    });
    assert!(asset.len() >= 32 << 10);
    let h = sha256_hex(&asset);
    wf(d.path(), &format!("assets/{h}.png"), &asset);
    let src = format!(
        "design \"A\" version=1 {{ page \"P\" id=\"p\" {{\
         frame \"H\" id=\"hero\" x=0 y=0 w=512 h=512 fill=#223344 {{\
         frame \"I\" id=\"hi\" x=0 y=0 w=32 h=32 {{ fill image \"{h}\" }} }} }} }}"
    );
    wf(d.path(), "photo.akdesign", src.as_bytes());
    let fs = JailedFs::new(d.path()).unwrap();
    let doc = load_doc(&fs, "photo.akdesign");
    let eng = DesignEngine::new(d.path()).unwrap();
    let res = eng.resolve_linked_view(&doc, None, None).unwrap();
    let lim = DesignLimits::default();
    let hid = NodeId::new("hero");
    let pb = RequestMemoryBudget::new(16 << 20);
    let pa = WorkspaceAssetStore::load_referenced_from_fs(&fs, &doc, &lim, &pb).unwrap();
    let a_bytes = pb.current_bytes();
    let out = render_budgeted(&doc, &res, &pa, &eng, &hid, &pb).unwrap();
    let s_bytes = out.image.budget_guard.reserved_bytes();
    let pg_bytes = out.budget_guard.reserved_bytes();
    let (png, pg) = (out.png_bytes, out.budget_guard);
    drop((out.image, pa));
    assert_eq!(pb.current_bytes(), pg_bytes);
    assert!(pb.current_bytes() > 0);
    let r_peak = pb.peak_bytes();
    drop((pg, pb));
    let dp = RequestMemoryBudget::new(16 << 20);
    let _enc = dp.try_reserve(pg_bytes).unwrap();
    let _dec = decode_png_rgba_budgeted_precharged(&png, &lim, true, &dp).unwrap();
    let d_peak = dp.peak_bytes();
    let tight = d_peak.max(r_peak) + 4096;
    assert!(d_peak + s_bytes > tight && d_peak + a_bytes > tight);
    let run = |keep_s: bool, keep_a: bool| -> Result<(), DesignError> {
        let b = RequestMemoryBudget::new(tight);
        let a = WorkspaceAssetStore::load_referenced_from_fs(&fs, &doc, &lim, &b)?;
        let out = render_budgeted(&doc, &res, &a, &eng, &hid, &b)?;
        let (_ks, _ka) = (keep_s.then_some(out.image), keep_a.then_some(a));
        decode_png_rgba_budgeted_precharged(&out.png_bytes, &lim, true, &b).map(|_| ())
    };
    assert_peak(run(true, false));
    assert_peak(run(false, true));
    run(false, false).unwrap();
}
