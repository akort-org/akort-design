#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use akort_design::assets::{
    WorkspaceAssetStore, decode_png_rgba_budgeted, png_decoder_limits, read_bytes_budgeted,
};
use akort_design::engine::*;
use akort_design::error::{DesignError as DE, DesignResult};
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::*;
use akort_design::kiwi::{
    KiwiValue, WireMessageSplicer, WireStoreReader, decode_binary_schema, decode_fig_container,
    decode_message, encode_message, import_fig, is_zip_archive, kiwi_to_property, read_zip_archive,
    try_default_fig_schema,
};
use akort_design::lang::AkDesignParser;
use akort_design::limits::{
    DesignLimits, ImageDecodeFormat, RequestMemoryBudget as Rmb,
    estimate_image_decode_scratch_bytes,
};
use akort_design::linker::*;
use akort_design::lint::{LintConfig, detect_overlaps_scoped};
use akort_design::traits::{DesignService as DS, RenderAndCompare as RC};
use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use serde_json::json;
use tempfile::TempDir;

fn wf(r: &Path, rel: &str, b: &[u8]) {
    let p = r.join(rel);
    p.parent().map(std::fs::create_dir_all).transpose().unwrap();
    std::fs::write(p, b).unwrap();
}

fn png_rgba(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4] + Copy) -> Vec<u8> {
    let raw: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| f(x, y)))
        .collect();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&raw, w, h, ExtendedColorType::Rgba8)
        .unwrap();
    out
}

fn assert_peak<T: std::fmt::Debug>(res: Result<T, DE>) {
    let err = res.unwrap_err();
    assert!(matches!(
        err,
        DE::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    img.pixels[i..i + 4].try_into().unwrap()
}

fn load_doc(fs: &JailedFs, ent: &str) -> AkDesignDocument {
    let p = AkDesignParser::new();
    let g = load_project_graph_with_budget(fs, &p, ent, ParseMode::LosslessImport, None).unwrap();
    link_project(g).unwrap().document
}

fn decode_fig_property(b: &[u8]) -> PropertyValue {
    let raw = if is_zip_archive(b) {
        read_zip_archive(b).unwrap().remove("canvas.fig").unwrap()
    } else {
        b.to_vec()
    };
    let c = decode_fig_container(&raw).unwrap();
    let s = decode_binary_schema(&c.schema_raw).unwrap();
    kiwi_to_property(&decode_message(&s, "Message", &c.data_raw).unwrap())
}

fn find_node_change(msg: &PropertyValue, g: WireGuid) -> &PropertyValue {
    msg.get("nodeChanges")
        .and_then(PropertyValue::as_array)
        .unwrap()
        .iter()
        .find(|nc| {
            nc.get("guid")
                .and_then(|gv| gv.get("sessionID"))
                .and_then(PropertyValue::as_u64)
                == Some(u64::from(g.session_id))
                && nc
                    .get("guid")
                    .and_then(|gv| gv.get("localID"))
                    .and_then(PropertyValue::as_u64)
                    == Some(u64::from(g.local_id))
        })
        .unwrap()
}

fn engine_with_peak(root: &Path, peak: usize) -> DesignEngine {
    let mut cfg = DesignEngineConfig::default();
    cfg.limits.max_peak_request_bytes = peak;
    DesignEngine::with_config(root, cfg).unwrap()
}

fn verify(
    eng: &DesignEngine,
    file: &str,
    params: &VerifyDesignParams,
) -> DesignResult<McpToolResult> {
    DS::verify_design(eng, file, params)
}

fn read_f(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

struct LyingDigestFs {
    inner: JailedFs,
    fake_len: u64,
}

impl WorkspaceFs for LyingDigestFs {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }
    fn read_bytes(&self, rel: &str, max: usize) -> DesignResult<Vec<u8>> {
        self.inner.read_bytes(rel, max)
    }
    fn read_bytes_fixed_cap(&self, rel: &str, cap: usize) -> DesignResult<Vec<u8>> {
        self.inner.read_bytes_fixed_cap(rel, cap)
    }
    fn read_to_string(&self, rel: &str, max: usize) -> DesignResult<String> {
        self.inner.read_to_string(rel, max)
    }
    fn exists(&self, rel: &str) -> DesignResult<bool> {
        self.inner.exists(rel)
    }
    fn list_dir(&self, rel: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir(rel)
    }
    fn write_atomic(&self, rel: &str, b: &[u8]) -> DesignResult<()> {
        self.inner.write_atomic(rel, b)
    }
    fn stat_digest(&self, rel: &str) -> DesignResult<FileDigest> {
        let mut d = self.inner.stat_digest(rel)?;
        d.len = self.fake_len;
        Ok(d)
    }
}

#[test]
fn f161_mode_export_preserves_inherited_fallback_and_alias() {
    let d = TempDir::new().unwrap();
    let src = "design \"M\" version=1 {\
      tokens \"palette\" modes=[light, dark] default=light {\
        color surface = #ffffff dark=#112233 \
        color inherited = #228844 \
        color brand_alias = alias(\"palette\", \"surface\") }\
      page \"P\" id=\"p\" {\
        frame \"I\" id=\"box.inh\" x=0 y=0 w=32 h=32 fill=$palette.inherited {}\
        frame \"A\" id=\"box.ali\" x=40 y=0 w=32 h=32 fill=$palette.brand_alias {} } }";
    wf(d.path(), "app.akdesign", src.as_bytes());
    let eng = DesignEngine::new(d.path()).unwrap();
    let mut ov = ThemeOverlay::default();
    ov.active_modes.insert("palette".into(), "dark".into());
    let art = eng.compile_to_fig("app.akdesign", Some(&ov), None).unwrap();
    let doc = import_fig(&read_f(&d.path().join(&art.path))).unwrap().0;
    let pal = &doc.collections["palette"];
    assert_eq!(pal.default_mode, "dark");
    let inh_w = VariableValue::Color(ColorRgba::from_hex("#228844").unwrap());
    let ali_w = VariableValue::Alias {
        collection: "palette".into(),
        name: "surface".into(),
    };
    let vbm = |n: &str| pal.variables[n].values_by_mode.get("dark");
    assert_eq!(
        (vbm("inherited"), vbm("brand_alias")),
        (Some(&inh_w), Some(&ali_w))
    );
    let req = RenderRequest {
        overlay: Some(ov),
        ..Default::default()
    };
    let inh = eng.render("app.akdesign", Some("box.inh"), &req).unwrap();
    let ali = eng.render("app.akdesign", Some("box.ali"), &req).unwrap();
    assert_eq!(px(&inh.output.image, 16, 16), [0x22, 0x88, 0x44, 0xff]);
    assert_eq!(px(&ali.output.image, 16, 16), [0x11, 0x22, 0x33, 0xff]);
}

#[test]
fn f162_sidecar_pre_parse_budget_and_shared_matrix_budget() {
    assert!(estimate_sidecar_json_parse_peak_bytes(b"[0,1,2,3]") >= 640);
    let d = TempDir::new().unwrap();
    let sc_rel = single_file_sidecar_path("a.akdesign");
    wf(d.path(), &sc_rel, &vec![b'!'; 4096]);
    let fs = JailedFs::new(d.path()).unwrap();
    let small = Rmb::new(4096 * 2 - 1);
    assert_peak(load_preservation_sidecar_with_budget(
        &fs,
        &sc_rel,
        Some(&small),
    ));
    let src = "design \"M\" version=1 {\
      tokens \"palette\" modes=[light, dark] default=light { color bg = #ffffff dark=#000000 }\
      page \"P\" id=\"p\" { frame \"F\" id=\"f\" w=40 h=40 fill=$palette.bg {} } }";
    wf(d.path(), "a.akdesign", src.as_bytes());
    let mut pres = PreservedFigData::default();
    pres.preserved_videos
        .insert("v1".into(), "A".repeat(128 << 10));
    let sc = serde_json::to_vec(&pres).unwrap();
    let sc_len = sc.len();
    wf(d.path(), &sc_rel, &sc);
    let opts = MatrixSweepOptions {
        all_modes: true,
        compile_fig: true,
        ..Default::default()
    };
    assert_peak(engine_with_peak(d.path(), sc_len * 2).sweep_matrix("a.akdesign", &opts));
    let ok = engine_with_peak(d.path(), sc_len * 4 + (256 << 10));
    let rep = ok.sweep_matrix("a.akdesign", &opts).unwrap();
    assert!(rep.cells.len() == 2 && rep.cells.iter().all(|c| c.artifact.is_some()));
}

#[test]
fn f163_png_limits_separate_scratch_and_fixed_cap_read() {
    let png = png_rgba(64, 64, |x, y| [(x * 3) as u8, (y * 5) as u8, 120, 255]);
    let native = 64usize * 64 * 4;
    let scratch =
        estimate_image_decode_scratch_bytes(ImageDecodeFormat::Png, 64, 64, png.len()).unwrap();
    let lims = png_decoder_limits(4096, scratch);
    assert_eq!(lims.max_alloc, Some(scratch as u64));
    assert!(lims.max_alloc.unwrap() < (scratch + native) as u64);
    let dl = DesignLimits::default();
    let exact = Rmb::new(png.len() + scratch + native);
    assert!(decode_png_rgba_budgeted(&png, &dl, &exact).is_ok());
    assert_peak(decode_png_rgba_budgeted(
        &png,
        &dl,
        &Rmb::new(scratch + native - 1),
    ));
    let d = TempDir::new().unwrap();
    wf(d.path(), "f.bin", &vec![0xab; 2048]);
    let fs = JailedFs::new(d.path()).unwrap();
    let buf = fs.read_bytes_fixed_cap("f.bin", 2048).unwrap();
    assert_eq!((buf.len(), buf.capacity()), (2048, 2048));
    let e = fs.read_bytes_fixed_cap("f.bin", 1024).unwrap_err();
    assert!(matches!(
        e,
        DE::LimitExceeded {
            limit: "read_bytes_fixed_cap",
            max: 1024,
            ..
        }
    ));
    let lying = LyingDigestFs {
        inner: fs,
        fake_len: 512,
    };
    let e2 = read_bytes_budgeted(&lying, "f.bin", 4096, &Rmb::new(1 << 20)).unwrap_err();
    assert!(matches!(e2, DE::Merge(_)));
}

#[test]
fn f164_scoped_overlap_sweep_no_uncharged_quadratic_out_of_scope_work() {
    let d = TempDir::new().unwrap();
    let noise: String = (0..250)
        .map(|i| format!("rect \"N{i}\" id=\"n.{i}\" x=0 y=0 w=20 h=20 fill=#ff0000\n"))
        .collect();
    let src = format!(
        "design \"Q\" version=1 {{ page \"P\" id=\"p\" {{ frame \"C\" id=\"c\" x=0 y=0 w=400 h=100 {{\
         {noise} rect \"A\" id=\"in.a\" x=200 y=0 w=20 h=20 fill=#00ff00 \
         rect \"B\" id=\"in.b\" x=240 y=0 w=20 h=20 fill=#0000ff \
         rect \"H\" id=\"in.hit\" x=0 y=0 w=20 h=20 fill=#ffff00 }} }} }}"
    );
    wf(d.path(), "q.akdesign", src.as_bytes());
    let doc = load_doc(&JailedFs::new(d.path()).unwrap(), "q.akdesign");
    let res = DesignEngine::new(d.path())
        .unwrap()
        .resolve_linked_view(&doc, None, None)
        .unwrap();
    let cfg = LintConfig {
        max_overlap_checks: 50,
        ..Default::default()
    };
    let sk = BTreeSet::from(["c/in.a".into(), "c/in.b".into()]);
    let sc = detect_overlaps_scoped(&doc, &res, &cfg, Some(&sk));
    assert!((1..=10).contains(&sc.checks_performed) && !sc.truncated && sc.reports.is_empty());
    let hcfg = LintConfig {
        max_overlap_checks: 10,
        ..Default::default()
    };
    let hk = BTreeSet::from(["c/in.hit".into()]);
    let hit = detect_overlaps_scoped(&doc, &res, &hcfg, Some(&hk));
    assert_eq!((hit.checks_performed, hit.truncated), (10, true));
}

#[test]
fn f165_scoped_overlap_uses_canonical_occurrence_ids_only() {
    let d = TempDir::new().unwrap();
    let src = "design \"C\" version=1 {\
      component \"Card\" id=\"card\" w=60 h=40 {\
        rect \"A\" id=\"card.a\" x=0 y=0 w=20 h=20 fill=#ff0000 \
        rect \"B\" id=\"card.b\" x=0 y=0 w=20 h=20 fill=#00ff00 }\
      page \"P\" id=\"p\" {\
        instance \"Card\" id=\"inst_a\" component=\"card\" x=0 y=0 { override \"card.b\" visible=false }\
        instance \"Card\" id=\"inst_b\" component=\"card\" x=100 y=0 } }";
    wf(d.path(), "comp.akdesign", src.as_bytes());
    let eng = DesignEngine::new(d.path()).unwrap();
    let clean = verify(
        &eng,
        "comp.akdesign",
        &VerifyDesignParams::Overlaps {
            node_id: Some("inst_a".to_owned()),
            size: None,
            all_viewports: false,
            max_matrix: None,
        },
    )
    .unwrap();
    match clean.structured_content() {
        McpStructuredContent::VerifyOverlaps(cv) => {
            assert!(cv.overlap_count == 0 && cv.passed);
        }
        other => panic!("expected VerifyOverlaps structured content, got {other:?}"),
    }
    let dirty = verify(
        &eng,
        "comp.akdesign",
        &VerifyDesignParams::Overlaps {
            node_id: Some("inst_b".to_owned()),
            size: None,
            all_viewports: false,
            max_matrix: None,
        },
    )
    .unwrap();
    match dirty.structured_content() {
        McpStructuredContent::VerifyOverlaps(dv) => {
            assert!(dv.overlap_count >= 1 && !dv.passed);
        }
        other => panic!("expected VerifyOverlaps structured content, got {other:?}"),
    }
}

#[test]
fn f167_semantic_diff_rejects_expanded_instance_occurrence() {
    let d = TempDir::new().unwrap();
    let mk = |txt: &str| {
        format!(
            "design \"D\" version=1 {{\
              component \"Card\" id=\"card\" w=120 h=60 {{ text \"Hi\" id=\"card.title\" x=8 y=8 w=100 h=20 color=#000000 }}\
              page \"P\" id=\"p\" {{ instance \"Card\" id=\"inst_a\" component=\"card\" {{ override \"card.title\" text=\"{txt}\" }} }} }}"
        )
    };
    wf(d.path(), "base.akdesign", mk("Old").as_bytes());
    wf(d.path(), "head.akdesign", mk("New").as_bytes());
    let eng = DesignEngine::new(d.path()).unwrap();
    let opts = DiffOptions::default();
    let err = eng
        .diff(
            "base.akdesign",
            "head.akdesign",
            Some("inst_a/card.title"),
            false,
            opts,
        )
        .unwrap_err();
    assert!(matches!(err, DE::UnsupportedFeature(_)));
    let ok = eng
        .diff(
            "base.akdesign",
            "head.akdesign",
            Some("inst_a"),
            false,
            opts,
        )
        .unwrap();
    assert!(!ok.semantic.changes.is_empty());
}

#[test]
fn f168_compiler_version_bump_invalidates_stale_cache_key() {
    assert!(COMPILER_VERSION.ends_with("-r42"));
    let d = TempDir::new().unwrap();
    let src = br##"design "K" version=1 { page "P" id="p" { frame "F" id="f" w=32 h=32 fill=#123456 {} } }"##;
    wf(d.path(), "a.akdesign", src);
    let fs = JailedFs::new(d.path()).unwrap();
    let p = AkDesignParser::new();
    let g = load_project_graph_with_budget(&fs, &p, "a.akdesign", ParseMode::LosslessImport, None)
        .unwrap();
    let linked = link_project(g).unwrap();
    let new_key = compute_project_cache_key(&linked, None, None, None).unwrap();
    let old_ver = concat!("akort-design-", env!("CARGO_PKG_VERSION"));
    let old_key =
        build_cache_key_for_project(&linked, old_ver, SCHEMA_VERSION, None, None, None).unwrap();
    assert_ne!(new_key, old_key);
    wf(d.path(), &cache_rel_path(&old_key), b"stale-pre-r2");
    assert!(lookup_cached_fig(&fs, &new_key).unwrap().is_none());
    let eng = DesignEngine::new(d.path()).unwrap();
    assert!(
        !eng.compile_to_fig("a.akdesign", None, None)
            .unwrap()
            .cache_hit
    );
}

#[test]
fn f169_sidecar_invalidation_updates_dependent_geometry_and_preserves_untouched_derived_text() {
    let bd = TempDir::new().unwrap();
    let src = "design \"S\" version=1 { page \"P\" id=\"p\" {\
      frame \"Row\" id=\"row\" x=0 y=0 w=400 h=60 layout=row gap=10 {\
        rect \"First\" id=\"sib.first\" w=40 h=30 fill=#ff0000 \
        rect \"Dep\" id=\"sib.dep\" w=50 h=30 fill=#00ff00 }\
      frame \"Keep\" id=\"keep.frame\" x=0 y=100 w=200 h=60 {\
        text \"Untouched\" id=\"keep.text\" x=8 y=8 w=100 h=20 color=#000000 } } }";
    wf(bd.path(), "b.akdesign", src.as_bytes());
    let b_art = DesignEngine::new(bd.path())
        .unwrap()
        .compile_to_fig("b.akdesign", None, None)
        .unwrap();
    let base_fig = read_f(&bd.path().join(&b_art.path));
    let d = TempDir::new().unwrap();
    wf(d.path(), "base.fig", &base_fig);
    let eng = DesignEngine::new(d.path()).unwrap();
    eng.import("base.fig", "app").unwrap();
    let imported = load_doc(&JailedFs::new(d.path()).unwrap(), "app.akdesign");
    let keep_nid = imported
        .nodes
        .values()
        .find(|n| n.text.as_ref().is_some_and(|t| t.content == "Untouched"))
        .unwrap()
        .id
        .clone();
    // DerivedTextData is re-emitted via PreservedFigData::derived_text when no wire_store slice shadows it.
    let sc_rel = single_file_sidecar_path("app.akdesign");
    let mut pres: PreservedFigData =
        serde_json::from_slice(&read_f(&d.path().join(&sc_rel))).unwrap();
    let keep_guid = *pres.source_to_wire.get(&keep_nid).unwrap();
    let owned_schema =
        (!pres.schema_blob.is_empty()).then(|| decode_binary_schema(&pres.schema_blob).unwrap());
    let schema = match owned_schema.as_ref() {
        Some(s) => s,
        None => try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
    };
    let sentinel_layout = KiwiValue::Object(BTreeMap::from([
        ("x".to_owned(), KiwiValue::Float(77.5)),
        ("y".to_owned(), KiwiValue::Float(19.25)),
    ]));
    let sentinel_dt = KiwiValue::Object(BTreeMap::from([(
        "layoutSize".to_owned(),
        sentinel_layout.clone(),
    )]));
    let snap = DerivedTextData {
        glyphs: Vec::new(),
        glyph_blobs: Vec::new(),
        raw_kiwi_bytes: encode_message(schema, "DerivedTextData", &sentinel_dt).unwrap(),
        truncation_start_index: None,
        is_blank_layout: false,
        ..DerivedTextData::default()
    };
    if !pres.wire_store.is_empty() {
        let budget = Rmb::default();
        let limits = DesignLimits::default();
        let reader = WireStoreReader::open(schema, &pres.wire_store, &budget, &limits).unwrap();
        let mut splicer = WireMessageSplicer::new(&budget).unwrap();
        for &range in &pres.wire_store.header_field_ranges {
            splicer
                .push_header_field_raw(reader.slice(range).unwrap())
                .unwrap();
        }
        let mut slices: Vec<(u32, WireByteRange)> = pres
            .wire_store
            .node_slices
            .iter()
            .filter(|&(&g, _)| g != keep_guid)
            .flat_map(|(_, list)| list.iter().map(|s| (s.record_order, s.range)))
            .collect();
        slices.sort_unstable_by_key(|(order, _)| *order);
        for (_, range) in slices {
            splicer
                .push_node_change_raw(reader.slice(range).unwrap())
                .unwrap();
        }
        for idx in 0..pres.wire_store.blob_count() {
            let entry = reader
                .blob_entry_bytes(&pres.wire_store, idx as u32)
                .unwrap()
                .unwrap();
            splicer.push_blob_entry_raw(entry).unwrap();
        }
        let (rebuilt_store, _res) = splicer.finish_compact_store(schema, &limits).unwrap();
        pres.wire_store = rebuilt_store;
    }
    pres.derived_text.insert(keep_guid, snap);
    wf(d.path(), &sc_rel, &serde_json::to_vec(&pres).unwrap());
    let ak_path = d.path().join("app.akdesign");
    let ak_src = std::fs::read_to_string(&ak_path).unwrap();
    let patched = ak_src
        .lines()
        .map(|ln| {
            if ln.contains("\"First\"") {
                ln.replacen("w=40 ", "w=140 ", 1)
            } else {
                ln.into()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(ak_src.trim_end(), patched.trim_end());
    std::fs::write(&ak_path, patched).unwrap();
    let out_art = eng.compile_to_fig("app.akdesign", None, None).unwrap();
    let out_fig = read_f(&d.path().join(&out_art.path));
    let out_doc = import_fig(&out_fig).unwrap().0;
    let dep = out_doc.nodes.values().find(|n| n.name == "Dep").unwrap();
    assert!((dep.transform.m02 - 150.0).abs() < 0.5);
    let msg = decode_fig_property(&out_fig);
    let got = find_node_change(&msg, keep_guid)
        .get("derivedTextData")
        .and_then(|dt| dt.get("layoutSize"))
        .unwrap();
    assert_eq!(got, &kiwi_to_property(&sentinel_layout));
}

#[test]
fn f170_production_engine_render_to_diff_transition_budget() {
    let d = TempDir::new().unwrap();
    let asset = png_rgba(256, 256, |x, y| {
        let v = x.wrapping_mul(37).wrapping_add(y.wrapping_mul(91)) ^ (x * y);
        [v as u8, (v >> 3) as u8, (v >> 7) as u8, 255]
    });
    let h = sha256_hex(&asset);
    wf(d.path(), &format!("assets/{h}.png"), &asset);
    let src = format!(
        "design \"A\" version=1 {{ page \"P\" id=\"p\" {{\
         frame \"H\" id=\"hero\" x=0 y=0 w=512 h=512 fill=#223344 {{\
         frame \"I\" id=\"hi\" x=0 y=0 w=32 h=32 {{ fill image \"{h}\" }} }} }} }}"
    );
    wf(d.path(), "photo.akdesign", src.as_bytes());
    let fs = JailedFs::new(d.path()).unwrap();
    let eng = DesignEngine::new(d.path()).unwrap();
    let req = RenderRequest::default();
    let target_png = eng
        .render("photo.akdesign", Some("hero"), &req)
        .unwrap()
        .output
        .png_bytes;
    wf(d.path(), "target.png", &target_png);
    let (rb, db, ab) = (Rmb::new(64 << 20), Rmb::new(64 << 20), Rmb::new(64 << 20));
    eng.render_with_budget("photo.akdesign", Some("hero"), &req, &rb)
        .unwrap();
    eng.diff_png_files("target.png", "target.png", DiffOptions::default(), &db)
        .unwrap();
    let (render_peak, diff_peak, s_bytes) = (rb.peak_bytes(), db.peak_bytes(), 512usize * 512 * 4);
    let doc = load_doc(&fs, "photo.akdesign");
    let _s = WorkspaceAssetStore::load_referenced_from_fs(&fs, &doc, &DesignLimits::default(), &ab)
        .unwrap();
    let tight = render_peak.max(diff_peak) + target_png.len() + (64 << 10);
    assert!(tight < diff_peak + s_bytes && tight < diff_peak + ab.current_bytes());
    let pt: ParityTarget = serde_json::from_value(json!({
        "name": "hero", "source": "photo.akdesign", "node_id": "hero", "target_png": "target.png",
        "scale": 1.0, "max_diff_pct": 2.0, "color_threshold": 0.1, "min_ssim": 0.99, "ignore_aa": true
    }))
    .unwrap();
    let tight_eng = engine_with_peak(d.path(), tight);
    let params = VerifyDesignParams::DiffPixels {
        target: "target.png".to_owned(),
        node_id: Some("hero".to_owned()),
        scale: None,
        threshold: None,
        ignore_aa: true,
        include_diff_image: false,
    };
    let sc = verify(&tight_eng, "photo.akdesign", &params).unwrap();
    match sc.structured_content() {
        McpStructuredContent::VerifyDiffPixels(sc) => {
            assert!(sc.changed_pixels == 0 && sc.diff_pct == 0.0);
        }
        other => panic!("expected VerifyDiffPixels structured content, got {other:?}"),
    }
    assert!(RC::render_and_compare(&tight_eng, &pt).unwrap().passed);
    let low_eng = engine_with_peak(d.path(), diff_peak / 2);
    assert_peak(verify(&low_eng, "photo.akdesign", &params));
    assert_peak(RC::render_and_compare(&low_eng, &pt));
}
