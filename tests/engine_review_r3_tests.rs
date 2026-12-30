#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use akort_design::engine::*;
use akort_design::error::{DesignError as DE, DesignResult};
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::*;
use akort_design::kiwi::import_fig;
use akort_design::limits::RequestMemoryBudget as Rmb;
use akort_design::linker::{
    estimate_sidecar_json_parse_peak_bytes, load_preservation_sidecar_with_budget,
    single_file_sidecar_path,
};
use tempfile::TempDir;

fn wf(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * img.width + x) * 4) as usize;
    img.pixels[idx..idx + 4].try_into().unwrap()
}

struct MockPreflightFs {
    reported_len: u64,
    payload: Vec<u8>,
    extra_capacity: usize,
    read_calls: AtomicUsize,
}

impl MockPreflightFs {
    fn new(reported_len: u64, payload: Vec<u8>, extra_capacity: usize) -> Self {
        Self {
            reported_len,
            payload,
            extra_capacity,
            read_calls: AtomicUsize::new(0),
        }
    }

    fn read_calls(&self) -> usize {
        self.read_calls.load(Ordering::SeqCst)
    }
}

impl WorkspaceFs for MockPreflightFs {
    fn root_display(&self) -> String {
        "<mock-preflight>".to_owned()
    }

    fn read_bytes(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        let mut buf = Vec::with_capacity(self.payload.len() + self.extra_capacity);
        buf.extend_from_slice(&self.payload);
        Ok(buf)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        let bytes = self.read_bytes(rel_path, max_bytes)?;
        String::from_utf8(bytes)
            .map_err(|err| DE::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err)))
    }

    fn exists(&self, _rel_path: &str) -> DesignResult<bool> {
        Ok(true)
    }

    fn list_dir(&self, _rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        Ok(Vec::new())
    }

    fn write_atomic(&self, _rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
        Err(DE::ReadOnlyViolation("mock fs is read-only".to_owned()))
    }

    fn stat_digest(&self, _rel_path: &str) -> DesignResult<FileDigest> {
        Ok(FileDigest {
            len: self.reported_len,
            mtime_nanos: 0,
            sha256: String::new(),
        })
    }
}

#[test]
fn f171_sidecar_shape_preflight_bounds_compact_arrays_and_allows_large_strings() {
    let dir = TempDir::new().unwrap();
    let fs = JailedFs::new(dir.path()).unwrap();
    let sc_rel = single_file_sidecar_path("app.akdesign");

    let compact_elems = std::iter::repeat_n(r#""""#, 12_000)
        .collect::<Vec<_>>()
        .join(",");
    let valid_compact = format!(r#"{{"mode_order":{{"m":[{compact_elems}]}}}}"#);
    let compact_bytes = valid_compact.as_bytes();
    let tight_budget_bytes = 256 << 10;
    assert!(
        compact_bytes.len() * 7 < tight_budget_bytes,
        "compact array must fit under old 6x heuristic so this test proves shape preflight"
    );

    let parsed_unbounded: PreservedFigData = serde_json::from_slice(compact_bytes).unwrap();
    let actual_estimated = parsed_unbounded.estimated_heap_bytes();
    assert!(actual_estimated > tight_budget_bytes);

    let preflight_compact = estimate_sidecar_json_parse_peak_bytes(compact_bytes);
    assert!(preflight_compact >= actual_estimated as u64);
    assert!(preflight_compact > tight_budget_bytes as u64);

    // Invalid trailing syntax proves rejection happens in preflight BEFORE serde_json::from_slice.
    let malformed_compact = format!(r#"{{"mode_order":{{"m":[{compact_elems}]}}BROKEN"#);
    let tight = Rmb::new(tight_budget_bytes);
    for raw in [malformed_compact.as_bytes(), compact_bytes] {
        wf(dir.path(), &sc_rel, raw);
        let err = load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&tight)).unwrap_err();
        assert!(matches!(
            err,
            DE::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ));
        assert_eq!(tight.current_bytes(), 0);
    }

    let legacy_elems = std::iter::repeat_n("0", 12_000)
        .collect::<Vec<_>>()
        .join(",");
    let legacy_compact = format!(r#"{{"raw_node_changes":{{"0:1":[{legacy_elems}]}}}}"#);
    let legacy_malformed = format!(r#"{{"raw_node_changes":{{"0:1":[{legacy_elems}]}}BROKEN"#);
    assert!(legacy_compact.len() * 7 < tight_budget_bytes);
    let legacy_prop: PropertyValue = serde_json::from_str(&format!("[{legacy_elems}]")).unwrap();
    let legacy_estimated = legacy_prop.estimated_heap_bytes();
    assert!(legacy_estimated > tight_budget_bytes);
    let preflight_legacy = estimate_sidecar_json_parse_peak_bytes(legacy_compact.as_bytes());
    assert!(preflight_legacy >= legacy_estimated as u64);
    assert!(preflight_legacy > tight_budget_bytes as u64);
    for raw in [legacy_malformed.as_bytes(), legacy_compact.as_bytes()] {
        wf(dir.path(), &sc_rel, raw);
        let err = load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&tight)).unwrap_err();
        assert!(matches!(
            err,
            DE::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ));
        assert_eq!(tight.current_bytes(), 0);
    }

    let mut string_heavy = PreservedFigData::default();
    string_heavy.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: "a".repeat(64),
            bytes_b64: "B".repeat(400 << 10),
        },
    );
    let string_bytes = serde_json::to_vec(&string_heavy).unwrap();
    let budget_2mib = 2 << 20;
    assert!(
        string_bytes.len() * 6 > budget_2mib,
        "400 KiB string envelope must exceed old 6x multiplier under 2 MiB budget"
    );
    let preflight_str = estimate_sidecar_json_parse_peak_bytes(&string_bytes);
    assert!(preflight_str <= (string_bytes.len() as u64) * 2 + 16_384);

    wf(dir.path(), &sc_rel, &string_bytes);
    let budget = Rmb::new(budget_2mib);
    let (loaded, _digest, raw_len) =
        load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&budget))
            .unwrap()
            .unwrap();
    assert_eq!(raw_len, string_bytes.len());
    assert_eq!(loaded.extra_blobs[&0].bytes_b64.len(), 400 << 10);
    assert!(budget.peak_bytes() <= budget_2mib);
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn f172_mode_promotion_preserves_fallback_for_third_pinned_sparse_mode() {
    let dir = TempDir::new().unwrap();
    let src = "design \"SparseModes\" version=1 {\
      tokens \"palette\" modes=[light, dark, high_contrast] default=light {\
        color bg = #ffffff dark=#111111 \
        color bg_alias = alias(\"palette\", \"bg\") }\
      page \"P\" id=\"p\" {\
        frame \"HC\" id=\"box.hc\" x=0 y=0 w=32 h=32 mode=\"palette:high_contrast\" fill=$palette.bg {}\
        frame \"HCA\" id=\"box.hc-alias\" x=40 y=0 w=32 h=32 mode=\"palette:high_contrast\" fill=$palette.bg_alias {}\
        frame \"Def\" id=\"box.def\" x=80 y=0 w=32 h=32 fill=$palette.bg {} } }";
    wf(dir.path(), "app.akdesign", src.as_bytes());

    let eng = DesignEngine::new(dir.path()).unwrap();
    let mut overlay = ThemeOverlay::default();
    overlay
        .active_modes
        .insert("palette".to_owned(), "dark".to_owned());

    let art = eng
        .compile_to_fig("app.akdesign", Some(&overlay), None)
        .unwrap();
    let fig_bytes = std::fs::read(dir.path().join(&art.path)).unwrap();
    let (reimported, _) = import_fig(&fig_bytes).unwrap();
    let pal = &reimported.collections["palette"];
    assert_eq!(pal.default_mode, "dark");

    let light_bg = VariableValue::Color(ColorRgba::from_hex("#ffffff").unwrap());
    let bg_alias = VariableValue::Alias {
        collection: "palette".to_owned(),
        name: "bg".to_owned(),
    };
    assert_eq!(
        pal.variables["bg"].values_by_mode.get("high_contrast"),
        Some(&light_bg)
    );
    assert_eq!(
        pal.variables["bg_alias"]
            .values_by_mode
            .get("high_contrast"),
        Some(&bg_alias)
    );
    assert_eq!(
        pal.variables["bg_alias"].values_by_mode.get("dark"),
        Some(&bg_alias)
    );

    // DesignEngine::render runs compile_to_fig -> import_fig -> resolve(None) -> rasterize.
    let req = RenderRequest {
        overlay: Some(overlay),
        ..Default::default()
    };
    let hc_render = eng.render("app.akdesign", Some("box.hc"), &req).unwrap();
    let hc_alias_render = eng
        .render("app.akdesign", Some("box.hc-alias"), &req)
        .unwrap();
    let def_render = eng.render("app.akdesign", Some("box.def"), &req).unwrap();

    assert_eq!(
        px(&hc_render.output.image, 16, 16),
        [0xff, 0xff, 0xff, 0xff]
    );
    assert_eq!(
        px(&hc_alias_render.output.image, 16, 16),
        [0xff, 0xff, 0xff, 0xff]
    );
    assert_eq!(
        px(&def_render.output.image, 16, 16),
        [0x11, 0x11, 0x11, 0xff]
    );
}

#[test]
fn f173_default_fixed_cap_preflights_metadata_before_read() {
    let oversized = MockPreflightFs::new(4096, vec![0xaa; 4096], 0);
    let err = oversized.read_bytes_fixed_cap("big.bin", 1024).unwrap_err();
    assert!(matches!(
        err,
        DE::LimitExceeded {
            limit: "read_bytes_fixed_cap",
            actual: 4096,
            max: 1024,
        }
    ));
    assert_eq!(oversized.read_calls(), 0);

    let growing = MockPreflightFs::new(512, vec![0xbb; 1200], 0);
    let err_grow = growing.read_bytes_fixed_cap("grow.bin", 1024).unwrap_err();
    assert!(matches!(
        err_grow,
        DE::LimitExceeded {
            limit: "read_bytes_fixed_cap",
            actual: 1200,
            max: 1024,
        }
    ));
    assert_eq!(growing.read_calls(), 1);

    let spare_cap = MockPreflightFs::new(512, vec![0xcc; 512], 4096);
    let buf = spare_cap.read_bytes_fixed_cap("spare.bin", 1024).unwrap();
    assert_eq!(buf.len(), 512);
    assert!(buf.capacity() <= 1024);
    assert_eq!(spare_cap.read_calls(), 1);
}

#[test]
fn f174_sidecar_preflight_and_retained_cover_btree_leaves_and_escaped_strings() {
    let dir = TempDir::new().unwrap();
    let fs = JailedFs::new(dir.path()).unwrap();
    let sc_rel = single_file_sidecar_path("objs.akdesign");

    // 400 1-entry nested maps: each allocates a ~632B BTreeMap first leaf in Rust 1.100.1.
    let ns_entries: Vec<String> = (0..400u32)
        .map(|i| format!(r#""n{i}":{{"a":"1"}}"#))
        .collect();
    let obj_json = format!(
        r#"{{"shared_plugin_data":{{"0:1":{{{}}}}}}}"#,
        ns_entries.join(",")
    );
    let obj_bytes = obj_json.as_bytes();
    let parsed_objs: PreservedFigData = serde_json::from_slice(obj_bytes).unwrap();
    let retained_objs = parsed_objs.estimated_heap_bytes();
    let preflight_objs = estimate_sidecar_json_parse_peak_bytes(obj_bytes);
    assert!(
        retained_objs >= 400 * 632,
        "retained estimate ({retained_objs}) must cover 400 BTreeMap first leaves"
    );
    assert!(
        preflight_objs >= retained_objs as u64,
        "preflight ({preflight_objs}) must bound retained estimate ({retained_objs})"
    );

    // Budget sized below the 400-object BTreeMap leaf footprint rejects in preflight.
    let tight = Rmb::new(260 << 10);
    wf(dir.path(), &sc_rel, obj_bytes);
    let err = load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&tight)).unwrap_err();
    assert!(matches!(
        err,
        DE::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight.current_bytes(), 0);

    let legacy_elems = std::iter::repeat_n(r#"{"a":1}"#, 400)
        .collect::<Vec<_>>()
        .join(",");
    let legacy_obj_json = format!(r#"{{"raw_node_changes":{{"0:1":[{legacy_elems}]}}}}"#);
    wf(dir.path(), &sc_rel, legacy_obj_json.as_bytes());
    let err_legacy = load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&tight)).unwrap_err();
    assert!(matches!(
        err_legacy,
        DE::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight.current_bytes(), 0);

    // Escaped string charges 4x bytes (scratch Vec + owned String coexistence) vs 2x for plain.
    let plain_json = format!(r#"{{"preserved_videos":{{"v":"{}"}}}}"#, "x".repeat(4096));
    let escaped_json = format!(
        r#"{{"preserved_videos":{{"v":"{}"}}}}"#,
        r#"\n"#.repeat(2048)
    );
    let preflight_plain = estimate_sidecar_json_parse_peak_bytes(plain_json.as_bytes());
    let preflight_escaped = estimate_sidecar_json_parse_peak_bytes(escaped_json.as_bytes());
    assert!(
        preflight_escaped >= preflight_plain + 4096,
        "escaped string preflight ({preflight_escaped}) must reserve scratch+owned headroom above plain ({preflight_plain})"
    );
}

#[test]
fn f175_compiler_version_r3_invalidates_r2_cache() {
    use akort_design::lang::AkDesignParser;
    use akort_design::linker::{
        build_cache_key_for_project, link_project, load_project_graph_with_budget,
    };

    assert!(COMPILER_VERSION.ends_with("-r61"));
    let d = TempDir::new().unwrap();
    let src = br##"design "K" version=1 { page "P" id="p" { frame "F" id="f" w=32 h=32 fill=#123456 {} } }"##;
    wf(d.path(), "a.akdesign", src);
    let fs = JailedFs::new(d.path()).unwrap();
    let p = AkDesignParser::new();
    let g = load_project_graph_with_budget(&fs, &p, "a.akdesign", ParseMode::LosslessImport, None)
        .unwrap();
    let linked = link_project(g).unwrap();
    let r3_key = compute_project_cache_key(&linked, None, None, None).unwrap();
    let r2_ver = concat!("akort-design-", env!("CARGO_PKG_VERSION"), "-r2");
    let r2_key =
        build_cache_key_for_project(&linked, r2_ver, SCHEMA_VERSION, None, None, None).unwrap();
    assert_ne!(r3_key, r2_key);
    wf(d.path(), &cache_rel_path(&r2_key), b"stale-r2-artifact");
    assert!(lookup_cached_fig(&fs, &r3_key).unwrap().is_none());
}

#[test]
fn f176_retained_estimate_covers_unmodeled_fields_and_field_presence_leaves() {
    let dir = TempDir::new().unwrap();
    let fs = JailedFs::new(dir.path()).unwrap();

    // 250 nodes with 1-entry RawWireField maps (~632B leaf) and field-presence sets (~280B leaf).
    let mut unmodeled = Vec::with_capacity(250);
    let mut presence = Vec::with_capacity(250);
    for i in 0..250u32 {
        unmodeled.push(format!(r#""1:{i}":{{"a":{{"kiwi_bytes":"AQ=="}}}}"#));
        presence.push(format!(
            r#""1:{i}":{{"present_fields":["x"],"omitted_fields":["y"]}}"#
        ));
    }
    let json = format!(
        r#"{{"node_unmodeled_fields":{{{}}},"node_field_presence":{{{}}}}}"#,
        unmodeled.join(","),
        presence.join(",")
    );
    let bytes = json.as_bytes();
    let parsed: PreservedFigData = serde_json::from_slice(bytes).unwrap();
    let retained = parsed.estimated_heap_bytes();
    let preflight = estimate_sidecar_json_parse_peak_bytes(bytes);

    // Must cover 250 * 632B map leaves + 500 * 280B set leaves = 298_000B minimum.
    let min_leaves = 250 * 632 + 500 * 280;
    assert!(
        retained >= min_leaves,
        "retained estimate ({retained}) must cover unmodeled map and field-presence set leaves ({min_leaves})"
    );
    assert!(
        preflight >= retained as u64,
        "preflight ({preflight}) must bound retained estimate ({retained})"
    );

    let sc_rel = single_file_sidecar_path("presence.akdesign");
    wf(dir.path(), &sc_rel, bytes);
    let budget = Rmb::new(2 << 20);
    let (loaded, _digest, _len) =
        load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&budget))
            .unwrap()
            .unwrap();
    assert!(
        budget.current_bytes() >= min_leaves,
        "post-resize retained charge ({}) must keep leaf footprint ({min_leaves}) reserved",
        budget.current_bytes()
    );
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn f177_retained_estimate_charges_vec_and_string_backing_capacity() {
    let dir = TempDir::new().unwrap();
    let fs = JailedFs::new(dir.path()).unwrap();

    // 1,000 one-element arrays: each Vec<String> retains capacity(>=4) * size_of::<String>().
    let entries: Vec<String> = (0..1_000u32).map(|i| format!(r#""m{i}":["a"]"#)).collect();
    let json = format!(r#"{{"mode_order":{{{}}}}}"#, entries.join(","));
    let bytes = json.as_bytes();
    let parsed: PreservedFigData = serde_json::from_slice(bytes).unwrap();
    let retained = parsed.estimated_heap_bytes();
    let preflight = estimate_sidecar_json_parse_peak_bytes(bytes);

    let min_backing = 1_000 * 4 * std::mem::size_of::<String>();
    assert!(
        retained >= min_backing,
        "retained estimate ({retained}) must cover 1,000 Vec<String> backing capacities ({min_backing})"
    );
    assert!(
        preflight >= retained as u64,
        "preflight ({preflight}) must bound retained estimate ({retained})"
    );

    let sc_rel = single_file_sidecar_path("arrays.akdesign");
    wf(dir.path(), &sc_rel, bytes);
    let budget = Rmb::new(2 << 20);
    let (loaded, _digest, _len) =
        load_preservation_sidecar_with_budget(&fs, &sc_rel, Some(&budget))
            .unwrap()
            .unwrap();
    assert!(
        budget.current_bytes() >= min_backing,
        "post-resize retained charge ({}) must cover array backing capacity ({min_backing})",
        budget.current_bytes()
    );
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);

    // Also verify NodeId key capacity and spare capacities across binary wire store fields.
    let mut cap_doc = PreservedFigData::default();
    let mut s2w_key = String::with_capacity(64 << 10);
    s2w_key.push('a');
    cap_doc
        .source_to_wire
        .insert(NodeId::new(s2w_key), WireGuid::new(1, 1));
    let mut bnd_key = String::with_capacity(64 << 10);
    bnd_key.push('b');
    let mut bnd_val = String::with_capacity(32 << 10);
    bnd_val.push('c');
    cap_doc
        .baseline_node_digests
        .insert(NodeId::new(bnd_key), bnd_val);
    let mut modes = Vec::with_capacity(1024);
    modes.push(String::with_capacity(16 << 10));
    cap_doc.mode_order.insert("col".to_owned(), modes);
    let mut recs = Vec::with_capacity(256);
    recs.push(PluginDataRecord {
        plugin_id: String::with_capacity(8 << 10),
        key: "k".to_owned(),
        value: "v".to_owned(),
    });
    cap_doc.plugin_data.insert(WireGuid::new(1, 2), recs);
    cap_doc.wire_store.message_deflated = Vec::with_capacity(16 << 10);
    cap_doc.wire_store.blob_slices = Vec::with_capacity(256);
    let mut unmodeled_key = String::with_capacity(16 << 10);
    unmodeled_key.push('k');
    cap_doc.node_unmodeled_fields.insert(
        WireGuid::new(1, 3),
        BTreeMap::from([(
            unmodeled_key,
            RawWireField {
                kiwi_bytes: Vec::with_capacity(16 << 10),
            },
        )]),
    );
    cap_doc.derived_text.insert(
        WireGuid::new(1, 4),
        DerivedTextData {
            glyphs: Vec::with_capacity(128),
            glyph_blobs: Vec::with_capacity(256),
            raw_kiwi_bytes: Vec::with_capacity(8 << 10),
            truncation_start_index: None,
            is_blank_layout: false,
            ..DerivedTextData::default()
        },
    );
    cap_doc.extra_blobs.insert(
        0,
        RawBlobRef {
            index: 0,
            sha256: String::with_capacity(4 << 10),
            bytes_b64: String::with_capacity(8 << 10),
        },
    );
    let expected_min = (64 << 10)
        + (64 << 10)
        + (32 << 10)
        + (16 << 10)
        + (8 << 10)
        + (16 << 10)
        + (16 << 10)
        + (16 << 10)
        + (8 << 10)
        + (4 << 10)
        + (8 << 10)
        + 1024 * std::mem::size_of::<String>()
        + 256 * std::mem::size_of::<PluginDataRecord>()
        + 256 * std::mem::size_of::<WireBlobSlice>()
        + 128 * std::mem::size_of::<DerivedTextGlyph>()
        + 256 * std::mem::size_of::<u32>();
    assert!(
        cap_doc.estimated_heap_bytes() >= expected_min,
        "estimated_heap_bytes ({}) must charge NodeId key, Vec, and String backing capacities (>= {expected_min})",
        cap_doc.estimated_heap_bytes()
    );
}

#[test]
fn f186_f188_compile_diagnostics_propagate_on_fresh_and_cached_render() {
    assert!(COMPILER_VERSION.ends_with("-r61"));
    let dir = TempDir::new().unwrap();
    let src = r##"design "MissingFont" version=1 {
  page "P" id="p" {
    frame "Root" id="root" x=0 y=0 w=200 h=60 fill=#ffffff {
      text "Hello" id="txt.missing" x=8 y=8 w=160 h=32 font="MissingFontFamilyF186" size=16 color=#111111
    }
  }
}"##;
    wf(dir.path(), "app.akdesign", src.as_bytes());

    let eng = DesignEngine::new(dir.path()).unwrap();
    let req = RenderRequest::default();

    let first = eng.render("app.akdesign", None, &req).unwrap();
    assert!(!first.artifact.cache_hit);
    assert!(
        first.output.diagnostics.iter().any(|d| {
            d.code == "FontFamilyFallback" && d.message.contains("MissingFontFamilyF186")
        }),
        "fresh compile render must report FontFamilyFallback, got: {:?}",
        first.output.diagnostics
    );

    let diag_rel = first
        .artifact
        .path
        .strip_suffix(".fig")
        .map(|prefix| format!("{prefix}.diag.json"))
        .expect("cached fig path ends with .fig");
    assert!(dir.path().join(&diag_rel).exists());

    let second = eng.render("app.akdesign", None, &req).unwrap();
    assert!(second.artifact.cache_hit);
    assert!(
        second.output.diagnostics.iter().any(|d| {
            d.code == "FontFamilyFallback" && d.message.contains("MissingFontFamilyF186")
        }),
        "cached fig render must preserve FontFamilyFallback, got: {:?}",
        second.output.diagnostics
    );

    wf(dir.path(), &diag_rel, b"{corrupt-json");
    let third = eng.render("app.akdesign", None, &req).unwrap();
    assert!(third.artifact.cache_hit);
    assert!(
        third
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "CompileCacheDiagnosticsCorrupt"),
        "corrupt cached diagnostics sidecar must emit CompileCacheDiagnosticsCorrupt, got: {:?}",
        third.output.diagnostics
    );
}

#[test]
fn f193_size_and_opacity_overrides_win_over_component_variable_bindings() {
    use akort_design::layout::materialize_node_bindings;
    use akort_design::scene::expand_scene;
    use akort_design::variables::{resolve_document_bindings, resolve_view_bindings};

    let page_id = NodeId::new("page-1");
    let comp_inner_id = NodeId::new("comp-inner");
    let comp_outer_id = NodeId::new("comp-outer");
    let inst_inner_id = NodeId::new("inst-inner");
    let inst_outer_override_id = NodeId::new("inst-outer-override");
    let inst_outer_default_id = NodeId::new("inst-outer-default");

    let comp_inner = NodeRecord {
        id: comp_inner_id.clone(),
        kind: NodeKind::Component,
        name: "Inner".to_owned(),
        width: 80.0,
        height: 40.0,
        opacity: 1.0,
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([
                ("width".to_owned(), "$metrics.w".to_owned()),
                ("height".to_owned(), "$metrics.h".to_owned()),
                ("opacity".to_owned(), "$metrics.alpha".to_owned()),
            ]),
        },
        ..NodeRecord::default()
    };

    let inst_inner = NodeRecord {
        id: inst_inner_id.clone(),
        parent: Some(comp_outer_id.clone()),
        kind: NodeKind::Instance,
        name: "InnerInst".to_owned(),
        component_id: Some(comp_inner_id.clone()),
        variable_bindings: VariableBindings {
            fields: BTreeMap::from([
                ("WIDTH".to_owned(), "$metrics.w".to_owned()),
                ("HEIGHT".to_owned(), "$metrics.h".to_owned()),
                ("OPACITY".to_owned(), "$metrics.alpha".to_owned()),
            ]),
        },
        ..NodeRecord::default()
    };

    let comp_outer = NodeRecord {
        id: comp_outer_id.clone(),
        kind: NodeKind::Component,
        name: "Outer".to_owned(),
        children: vec![inst_inner_id.clone()],
        width: 300.0,
        height: 200.0,
        ..NodeRecord::default()
    };

    let inst_outer_override = NodeRecord {
        id: inst_outer_override_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Instance,
        name: "OuterOverride".to_owned(),
        component_id: Some(comp_outer_id.clone()),
        instance_overrides: vec![
            InstanceOverride {
                target_path: inst_inner_id.as_str().to_owned(),
                value: OverrideValue::Size {
                    width: 64.0,
                    height: 32.0,
                },
            },
            InstanceOverride {
                target_path: inst_inner_id.as_str().to_owned(),
                value: OverrideValue::Opacity(0.8),
            },
        ],
        ..NodeRecord::default()
    };

    let inst_outer_default = NodeRecord {
        id: inst_outer_default_id.clone(),
        parent: Some(page_id.clone()),
        kind: NodeKind::Instance,
        name: "OuterDefault".to_owned(),
        component_id: Some(comp_outer_id.clone()),
        ..NodeRecord::default()
    };

    let float_var = |name: &str, v: f32| VariableDef {
        name: name.to_owned(),
        var_type: VariableType::Float,
        values_by_mode: BTreeMap::from([("default".to_owned(), VariableValue::Float(v))]),
        description: None,
        semantic: None,
        usage: None,
    };
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background_token: None,
            root_children: vec![
                inst_outer_override_id.clone(),
                inst_outer_default_id.clone(),
            ],
            ..PageMeta::default()
        }],
        nodes: BTreeMap::from([
            (comp_inner_id, comp_inner),
            (inst_inner_id.clone(), inst_inner),
            (comp_outer_id, comp_outer),
            (inst_outer_override_id.clone(), inst_outer_override),
            (inst_outer_default_id.clone(), inst_outer_default),
        ]),
        collections: BTreeMap::from([(
            "metrics".to_owned(),
            VariableCollection {
                name: "metrics".to_owned(),
                default_mode: "default".to_owned(),
                modes: vec![VariableMode {
                    id: "default".to_owned(),
                    name: "default".to_owned(),
                }],
                variables: BTreeMap::from([
                    ("w".to_owned(), float_var("w", 240.0)),
                    ("h".to_owned(), float_var("h", 120.0)),
                    ("alpha".to_owned(), float_var("alpha", 0.25)),
                ]),
            },
        )]),
        ..AkDesignDocument::default()
    };

    let instances = expand_scene(&doc, &page_id).unwrap();
    let occ_override =
        OccurrenceId::new(inst_outer_override_id.as_str()).child(inst_inner_id.as_str());
    let occ_default =
        OccurrenceId::new(inst_outer_default_id.as_str()).child(inst_inner_id.as_str());

    let (view_tokens, view_bindings) = resolve_view_bindings(&doc, &instances, None).unwrap();
    let view = ResolvedView {
        active_modes: view_tokens.active_modes.clone(),
        tokens: view_tokens,
        bindings: view_bindings,
        instances: instances.clone(),
        ..ResolvedView::default()
    };

    let (doc_tokens, doc_bindings) = resolve_document_bindings(&doc, None).unwrap();
    assert!(
        doc_bindings
            .node_values
            .contains_key(&OccurrenceId::new(inst_inner_id.as_str())),
        "fallback key must carry bound width/height/opacity to exercise fallback gating"
    );
    let doc_view = ResolvedView {
        active_modes: doc_tokens.active_modes.clone(),
        tokens: doc_tokens,
        bindings: doc_bindings,
        instances,
        ..ResolvedView::default()
    };

    for resolved in [&view, &doc_view] {
        let ov_inst = &resolved.instances[&occ_override];
        assert!(ov_inst.effective_node.variable_bindings.fields.is_empty());
        let mat_ov = materialize_node_bindings(
            &ov_inst.effective_node,
            &occ_override,
            Some(&ov_inst.source_node_id),
            resolved,
        );
        assert!((mat_ov.width - 64.0).abs() < 1e-4);
        assert!((mat_ov.height - 32.0).abs() < 1e-4);
        assert!((mat_ov.opacity - 0.8).abs() < 1e-4);

        let def_inst = &resolved.instances[&occ_default];
        let mat_def = materialize_node_bindings(
            &def_inst.effective_node,
            &occ_default,
            Some(&def_inst.source_node_id),
            resolved,
        );
        assert!((mat_def.width - 240.0).abs() < 1e-4);
        assert!((mat_def.height - 120.0).abs() < 1e-4);
        assert!((mat_def.opacity - 0.25).abs() < 1e-4);
    }
}

#[test]
fn f196_edited_dashed_frame_stroke_ignores_and_omits_stale_baked_outline() {
    use akort_design::assets::WorkspaceAssetStore;
    use akort_design::fixtures::KIWI_SCHEMA_BIN;
    use akort_design::kiwi::{
        FIG_KIWI_DEFAULT_VERSION, FigContainerKind, KiwiValue as K, compile_fig_with_budget,
        decode_binary_schema, encode_fig_container, encode_message, import_fig_with_budget,
    };
    use akort_design::raster::{RasterOptions, Rasterizer};

    let (u, f, en) = (K::Uint, K::Float, K::enum_named);
    let st = |s: &str| K::String(s.into());
    let kv = |e: Vec<(&str, K)>| K::Object(e.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
    let g = |a, b| kv(vec![("sessionID", u(a)), ("localID", u(b))]);
    let pi = |a, b| kv(vec![("guid", g(a, b)), ("position", st("!"))]);
    let nc = |a, b, ty, nm| {
        vec![
            ("guid", g(a, b)),
            ("phase", en("CREATED")),
            ("type", en(ty)),
            ("name", st(nm)),
        ]
    };
    let blue = kv(vec![
        ("type", en("SOLID")),
        ("opacity", f(1.0)),
        (
            "color",
            kv(vec![
                ("r", f(0.0)),
                ("g", f(0.0)),
                ("b", f(1.0)),
                ("a", f(1.0)),
            ]),
        ),
    ]);
    // Centered marker rectangle (40..60, 20..40) distinguishes baked outline from perimeter stroke.
    let mut marker = Vec::with_capacity(37);
    for (op, x, y) in [
        (1_u8, 40.0_f32, 20.0_f32),
        (2, 60.0, 20.0),
        (2, 60.0, 40.0),
        (2, 40.0, 40.0),
    ] {
        marker.push(op);
        marker.extend_from_slice(&x.to_le_bytes());
        marker.extend_from_slice(&y.to_le_bytes());
    }
    marker.push(0);

    let mut page = nc(1, 1, "CANVAS", "Page");
    page.push(("parentIndex", pi(0, 0)));
    let mut card = nc(1, 2, "FRAME", "DashedCard");
    let sg = kv(vec![("windingRule", en("NONZERO")), ("commandsBlob", u(0))]);
    card.extend([
        ("parentIndex", pi(1, 1)),
        ("size", kv(vec![("x", f(100.0)), ("y", f(60.0))])),
        ("cornerRadius", f(8.0)),
        ("strokePaints", K::Array(vec![blue])),
        ("strokeWeight", f(2.0)),
        ("strokeAlign", en("INSIDE")),
        ("dashPattern", K::Array(vec![f(4.0), f(4.0)])),
        ("strokeGeometry", K::Array(vec![sg])),
    ]);
    let ncs = K::Array(vec![kv(nc(0, 0, "DOCUMENT", "Doc")), kv(page), kv(card)]);
    let blobs = K::Array(vec![kv(vec![("bytes", K::Bytes(marker))])]);
    let msg = kv(vec![
        ("type", en("NODE_CHANGES")),
        ("sessionID", u(0)),
        ("ackID", u(0)),
        ("blobs", blobs),
        ("nodeChanges", ncs),
    ]);
    let schema = decode_binary_schema(KIWI_SCHEMA_BIN).unwrap();
    let raw_msg = encode_message(&schema, "Message", &msg).unwrap();
    let kind = FigContainerKind::Design;
    let fig_bytes =
        encode_fig_container(kind, FIG_KIWI_DEFAULT_VERSION, KIWI_SCHEMA_BIN, &raw_msg).unwrap();

    let mem = Rmb::default();
    let (base_doc, base_assets) = import_fig_with_budget(&fig_bytes, &mem).unwrap();
    let find_card = |d: &AkDesignDocument| {
        d.nodes
            .values()
            .find(|n| n.name == "DashedCard")
            .unwrap()
            .id
            .clone()
    };
    let card_id = find_card(&base_doc);
    let base_vd = base_doc.nodes[&card_id].vector.as_ref().unwrap();
    assert_eq!(base_vd.baked_stroke_paths.len(), 1);

    let ws = TempDir::new().unwrap();
    let eng = DesignEngine::new(ws.path()).unwrap();
    let render_card = |doc: &AkDesignDocument, id: &NodeId| -> RgbaImage {
        let resolved = eng.resolve_linked_view(doc, None, None).unwrap();
        let store = WorkspaceAssetStore::new();
        let rast =
            Rasterizer::new_with_cosmic_shaper(doc, &resolved, &store, eng.shaper(), eng.icons());
        rast.render_node(id, &RasterOptions::default())
            .unwrap()
            .image
    };
    let is_blue = |c: [u8; 4]| c[2] > 200 && c[0] < 40 && c[3] > 200;
    let top_blue = |im: &RgbaImage, w: u32, h: u32, y_off: u32| -> usize {
        let (dx, dy) = ((im.width - w) / 2, (im.height - h) / 2);
        (12..w - 12)
            .filter(|&x| is_blue(px(im, dx + x, dy + y_off)))
            .count()
    };
    let center = |im: &RgbaImage, w: u32, h: u32| -> [u8; 4] {
        px(im, (im.width - w) / 2 + 50, (im.height - h) / 2 + 30)
    };

    // Unmodified imported dashed frame retains and renders its baked stroke paths.
    let orig_im = render_card(&base_doc, &card_id);
    assert!(is_blue(center(&orig_im, 100, 60)), "unmodified baked path");
    assert_eq!(top_blue(&orig_im, 100, 60, 1), 0);

    // Editing stroke geometry (hidden first stroke too), size, or radii invalidates baked paths.
    type StrokeInvalidationCase = (&'static str, fn(&mut NodeRecord), u32, usize);
    let cases: [StrokeInvalidationCase; 7] = [
        (
            "dash_pattern",
            |n| n.strokes[0].dash_pattern = vec![40.0, 2.0],
            1,
            50,
        ),
        ("stroke.weight", |n| n.strokes[0].weight = 8.0, 5, 20),
        (
            "hidden_first_stroke",
            |n| {
                let vis = n.strokes[0].clone();
                n.strokes[0].paint.visible = false;
                n.strokes[0].weight = 8.0;
                n.strokes.push(vis);
            },
            1,
            20,
        ),
        ("width", |n| n.width = 140.0, 1, 20),
        ("height", |n| n.height = 80.0, 1, 20),
        (
            "corner_radius",
            |n| n.corner_radii = CornerRadii::uniform(16.0),
            1,
            20,
        ),
        (
            "corner_radii",
            |n| n.corner_radii.bottom_right = 20.0,
            1,
            20,
        ),
    ];
    for (label, mutate, check_y, min_px) in cases {
        let mut edited = base_doc.clone();
        let card = edited.nodes.get_mut(&card_id).unwrap();
        mutate(card);
        let (w, h) = (card.width as u32, card.height as u32);
        let direct_im = render_card(&edited, &card_id);
        assert_eq!(center(&direct_im, w, h)[3], 0, "{label}: stale outline");
        assert!(
            top_blue(&direct_im, w, h, check_y) > min_px,
            "{label}: miss"
        );

        let fig = compile_fig_with_budget(&edited, &base_assets, None, &mem).unwrap();
        let (reimp, _) = import_fig_with_budget(&fig, &mem).unwrap();
        let rid = find_card(&reimp);
        let has_baked = reimp.nodes[&rid]
            .vector
            .as_ref()
            .is_some_and(|v| !v.baked_stroke_paths.is_empty());
        assert!(
            !has_baked,
            "{label}: compiled .fig kept stale strokeGeometry"
        );
        let reimp_im = render_card(&reimp, &rid);
        assert_eq!(center(&reimp_im, w, h)[3], 0, "{label}: reimp outline");
        assert!(
            top_blue(&reimp_im, w, h, check_y) > min_px,
            "{label}: reimp"
        );
    }
}
