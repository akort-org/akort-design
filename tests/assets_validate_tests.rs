#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};

use akort_design::assets::store::read_to_end_peak_capacity;
use akort_design::assets::{
    RECOMMENDED_MAX_IMAGE_DECODED_BYTES, ValidationMode, WorkspaceAssetStore,
    canonical_assets_digest, check_document, check_project_strict, collect_asset_references,
    find_orphan_assets, find_orphan_assets_in_store, inspect_asset_inventory, is_placeholder_name,
    is_valid_kebab_filename, is_valid_pascal_case, strict_asset_limits, validate_document,
    validate_filename, validate_module_filenames, validate_project_assets,
    validate_project_assets_with_budget, validate_project_strict, verify_image_bytes,
    verify_image_bytes_with_budget,
};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{DirEntryMeta, FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, ImageScaleMode, InstanceOverride, LintSeverity,
    ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint, PaintKind,
    SharedStyle, SourceId, Stroke, VariableCollection, VariableDef, VariableType,
};
use akort_design::limits::{
    DesignLimits, ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_ENCODED_BYTES,
    RequestMemoryBudget, estimate_image_decode_total_bytes,
};
use akort_design::traits::AssetLookup;
use crc32fast::hash as crc32_hash;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder};

fn encode_png_rgba(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![120_u8; (width * height * 4) as usize];
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&pixels, width, height, ExtendedColorType::Rgba8)
        .expect("encode png");
    out
}

fn encode_png_rgba16(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0x80_u8; (width * height * 8) as usize];
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&pixels, width, height, ExtendedColorType::Rgba16)
        .expect("encode rgba16 png");
    out
}

fn encode_png_rgb16_with_trns(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0x80_u8; (width * height * 6) as usize];
    let mut encoded = Vec::new();
    PngEncoder::new(&mut encoded)
        .write_image(&pixels, width, height, ExtendedColorType::Rgb16)
        .expect("encode rgb16 png");

    let mut idat_offset = None;
    let mut pos = 8usize;
    while pos + 8 <= encoded.len() {
        let chunk_len = u32::from_be_bytes([
            encoded[pos],
            encoded[pos + 1],
            encoded[pos + 2],
            encoded[pos + 3],
        ]) as usize;
        if &encoded[pos + 4..pos + 8] == b"IDAT" {
            idat_offset = Some(pos);
            break;
        }
        pos += 8 + chunk_len + 4;
    }
    let insert_at = idat_offset.expect("encoded PNG must contain IDAT chunk");

    let mut trns_chunk = Vec::with_capacity(18);
    trns_chunk.extend_from_slice(&6_u32.to_be_bytes());
    let trns_body = [b't', b'R', b'N', b'S', 0, 0, 0, 0, 0, 0];
    trns_chunk.extend_from_slice(&trns_body);
    trns_chunk.extend_from_slice(&crc32_hash(&trns_body).to_be_bytes());

    let mut out = Vec::with_capacity(encoded.len() + trns_chunk.len());
    out.extend_from_slice(&encoded[..insert_at]);
    out.extend_from_slice(&trns_chunk);
    out.extend_from_slice(&encoded[insert_at..]);
    out
}

fn encode_jpeg_rgb(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![180_u8; (width * height * 3) as usize];
    let mut out = Vec::new();
    JpegEncoder::new(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

fn encode_webp_rgba(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![200_u8; (width * height * 4) as usize];
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgba8)
        .expect("encode webp");
    out
}

fn encode_webp_rgb(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![160_u8; (width * height * 3) as usize];
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, width, height, ExtendedColorType::Rgb8)
        .expect("encode opaque webp");
    out
}

/// Crafts a signature + IHDR header-only PNG to prove oversized dimensions fail before decoding.
fn crafted_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace

    let mut chunk_data = Vec::with_capacity(4 + ihdr.len());
    chunk_data.extend_from_slice(b"IHDR");
    chunk_data.extend_from_slice(&ihdr);

    out.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
    out.extend_from_slice(&chunk_data);
    out.extend_from_slice(&crc32_hash(&chunk_data).to_be_bytes());
    out
}

fn node(id: &str, name: &str, kind: NodeKind) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        name: name.to_owned(),
        kind,
        width: 100.0,
        height: 100.0,
        ..NodeRecord::default()
    }
}

fn simple_doc(nodes: Vec<NodeRecord>, root_ids: Vec<&str>) -> AkDesignDocument {
    let mut doc = AkDesignDocument {
        name: "demo".to_owned(),
        version: 1,
        ..AkDesignDocument::default()
    };
    let page = PageMeta {
        id: NodeId::new("page.main"),
        name: "Main".to_owned(),
        background: None,
        root_children: root_ids.into_iter().map(NodeId::new).collect(),
    };
    doc.pages.push(page);
    for n in nodes {
        doc.nodes.insert(n.id.clone(), n);
    }
    doc
}

#[test]
fn strict_vs_lossless_validation_and_naming_rules() {
    assert!(is_valid_kebab_filename("primary-button.akdesign"));
    assert!(!is_valid_kebab_filename("PrimaryButton.akdesign"));
    assert!(!is_valid_kebab_filename("button.fig"));
    assert!(!is_valid_kebab_filename("1button.akdesign"));

    assert!(is_valid_pascal_case("PrimaryButton"));
    assert!(!is_valid_pascal_case("primaryButton"));
    assert!(!is_valid_pascal_case("Primary_Button"));

    assert!(is_placeholder_name("Frame 1"));
    assert!(is_placeholder_name("Rectangle 2"));
    assert!(is_placeholder_name("Group 3"));
    assert!(is_placeholder_name("Text 4"));
    assert!(is_placeholder_name("Artboard 12"));
    assert!(!is_placeholder_name("Header Frame"));
    assert!(!is_placeholder_name("Frame1"));

    assert!(validate_filename("home.akdesign", ModuleKind::SingleFile).is_ok());
    assert!(validate_filename("components/primary-button.akdesign", ModuleKind::Component).is_ok());
    assert!(validate_filename("tokens/palette.akdesign", ModuleKind::Token).is_ok());
    assert!(validate_filename("themes/dark.akdesign", ModuleKind::Theme).is_ok());
    assert!(validate_filename("screens/checkout.akdesign", ModuleKind::Screen).is_ok());
    assert!(validate_filename("pages/overview.akdesign", ModuleKind::Page).is_ok());
    assert!(validate_filename("components/PrimaryButton.akdesign", ModuleKind::Component).is_err());
    assert!(validate_filename("screens/primary-button.akdesign", ModuleKind::Component).is_err());
    assert!(validate_filename("../components/button.akdesign", ModuleKind::Component).is_err());

    let mut bad_doc = simple_doc(
        vec![
            node("1:2", "Frame 1", NodeKind::Frame),
            node("rect.one", "Rectangle 2", NodeKind::Rectangle),
            node("group.one", "Group 3", NodeKind::Group),
            node("text.one", "Text 4", NodeKind::Text),
            node("comp.btn", "primary_button", NodeKind::Component),
        ],
        vec!["1:2"],
    );
    let mut bad_col = VariableCollection {
        name: "Brand".to_owned(),
        ..VariableCollection::default()
    };
    bad_col.variables.insert(
        "Primary Color".to_owned(),
        VariableDef {
            name: "Primary Color".to_owned(),
            var_type: VariableType::Color,
            ..VariableDef::default()
        },
    );
    bad_doc.collections.insert("brand".to_owned(), bad_col);
    bad_doc.styles.insert(
        "Heading/Large".to_owned(),
        SharedStyle {
            name: "Heading/Large".to_owned(),
            ..SharedStyle::default()
        },
    );

    let limits = DesignLimits::default();
    let strict_issues = validate_document(&bad_doc, ValidationMode::StrictAuthoring, &limits)
        .expect("strict validation should return issues");
    let rules: Vec<&str> = strict_issues
        .iter()
        .filter(|i| i.severity == LintSeverity::Error)
        .map(|i| i.rule.as_str())
        .collect();
    assert!(rules.contains(&"strict-node-id"));
    assert!(rules.contains(&"no-placeholder-name"));
    assert!(rules.contains(&"component-pascal-case"));
    assert!(rules.contains(&"token-name-format"));
    assert!(rules.contains(&"style-name-format"));
    assert!(check_document(&bad_doc, ValidationMode::StrictAuthoring, &limits).is_err());

    let lossless_issues = validate_document(&bad_doc, ValidationMode::LosslessImport, &limits)
        .expect("lossless validation should preserve imported names and ids");
    assert!(lossless_issues.is_empty());

    let mut good_comp = node("comp.primary-button", "PrimaryButton", NodeKind::Component);
    good_comp.source_id = Some(SourceId::new("comp.primary-button").expect("valid source id"));
    let mut good_doc = simple_doc(vec![good_comp], vec!["comp.primary-button"]);
    let mut good_col = VariableCollection {
        name: "brand".to_owned(),
        ..VariableCollection::default()
    };
    good_col.variables.insert(
        "color.bg.primary".to_owned(),
        VariableDef {
            name: "color.bg.primary".to_owned(),
            var_type: VariableType::Color,
            ..VariableDef::default()
        },
    );
    good_doc.collections.insert("brand".to_owned(), good_col);
    good_doc.styles.insert(
        "text.heading.lg".to_owned(),
        SharedStyle {
            name: "text.heading.lg".to_owned(),
            ..SharedStyle::default()
        },
    );
    assert!(check_document(&good_doc, ValidationMode::StrictAuthoring, &limits).is_ok());
}

#[test]
fn image_limits_roundtrip_and_sha_mismatch() {
    let limits = strict_asset_limits();
    assert_eq!(
        limits.max_image_decoded_bytes,
        RECOMMENDED_MAX_IMAGE_DECODED_BYTES
    );

    let wide_png = crafted_png_header(9_000, 1);
    let err = verify_image_bytes(&wide_png, None, &limits).expect_err("9000px width must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 9_000,
            ..
        }
    ));

    let bomb_png = crafted_png_header(4_096, 4_096);
    let err = verify_image_bytes(&bomb_png, None, &limits).expect_err("64 MiB RGBA must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual: 67_108_864,
            max: 16_777_216,
        }
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let mut store = WorkspaceAssetStore::new();

    let png_bytes = encode_png_rgba(4, 3);
    let jpg_bytes = encode_jpeg_rgb(4, 3);
    let webp_bytes = encode_webp_rgba(4, 3);

    let png_snap = store.put_asset(&fs, &png_bytes, &limits).expect("put png");
    let jpg_snap = store.put_asset(&fs, &jpg_bytes, &limits).expect("put jpg");
    let webp_snap = store
        .put_asset(&fs, &webp_bytes, &limits)
        .expect("put webp");
    assert_eq!(png_snap.ext, "png");
    assert_eq!(jpg_snap.ext, "jpg");
    assert_eq!(webp_snap.ext, "webp");
    assert_eq!(
        store.get_asset(&png_snap.sha256),
        Some(png_bytes.as_slice())
    );
    assert_eq!(
        store.get_asset(&format!("assets/{}.webp", webp_snap.sha256)),
        Some(webp_bytes.as_slice())
    );

    let loaded = WorkspaceAssetStore::load_from_fs(&fs, &limits).expect("reload store");
    assert_eq!(
        loaded.get_asset(&png_snap.sha256),
        Some(png_bytes.as_slice())
    );
    assert_eq!(
        loaded.get_asset(&jpg_snap.sha256),
        Some(jpg_bytes.as_slice())
    );
    assert_eq!(
        loaded.get_asset(&webp_snap.sha256),
        Some(webp_bytes.as_slice())
    );

    let bogus_name = format!("assets/{}.png", "0".repeat(64));
    fs.write_atomic(&bogus_name, &png_bytes)
        .expect("write mismatched file");
    let mismatch_err =
        WorkspaceAssetStore::load_from_fs(&fs, &limits).expect_err("sha mismatch must fail");
    assert!(matches!(mismatch_err, DesignError::Validation(_)));
}

#[test]
fn orphan_detection_and_missing_asset_reporting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();
    let mut store = WorkspaceAssetStore::new();

    let used_direct = store
        .put_asset(&fs, &encode_png_rgba(2, 2), &limits)
        .expect("put used direct");
    let used_fill = store
        .put_asset(&fs, &encode_png_rgba(3, 2), &limits)
        .expect("put used fill");
    let orphan = store
        .put_asset(&fs, &encode_png_rgba(2, 3), &limits)
        .expect("put orphan");

    let mut img_node = node("img.hero", "HeroImage", NodeKind::Image);
    img_node.image_asset = Some(format!("assets/{}.png", used_direct.sha256));
    let mut fill_node = node("rect.banner", "Banner", NodeKind::Rectangle);
    fill_node.fills.push(Paint {
        kind: PaintKind::Image {
            asset_hash: used_fill.sha256,
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
        ..Paint::default()
    });
    let mut missing_node = node("img.missing", "MissingImage", NodeKind::Image);
    missing_node.image_asset = Some("f".repeat(64));
    let doc = simple_doc(
        vec![img_node, fill_node, missing_node],
        vec!["img.hero", "rect.banner", "img.missing"],
    );

    let expected_orphan = format!("assets/{}.png", orphan.sha256);
    assert_eq!(
        find_orphan_assets(&fs, &doc).expect("orphans"),
        vec![expected_orphan.clone()]
    );
    assert_eq!(
        find_orphan_assets_in_store(store.as_asset_store(), &doc),
        vec![expected_orphan]
    );

    let strict_issues =
        validate_project_assets(&fs, &doc, false, &limits).expect("validate assets");
    assert_eq!(strict_issues.len(), 2);
    assert!(
        strict_issues
            .iter()
            .any(|i| i.rule == "missing-asset" && i.severity == LintSeverity::Error)
    );
    assert!(
        strict_issues
            .iter()
            .any(|i| i.rule == "orphan-asset" && i.severity == LintSeverity::Error)
    );

    let warn_issues = validate_project_assets(&fs, &doc, true, &limits).expect("validate assets");
    assert_eq!(warn_issues.len(), 2);
    assert!(
        warn_issues
            .iter()
            .any(|i| i.rule == "missing-asset" && i.severity == LintSeverity::Error)
    );
    assert!(
        warn_issues
            .iter()
            .any(|i| i.rule == "orphan-asset" && i.severity == LintSeverity::Warning)
    );
}

#[cfg(unix)]
#[test]
fn jailed_fs_denies_traversal_and_symlink_escape() {
    let outside = tempfile::tempdir().expect("outside tempdir");
    let outside_file = outside.path().join("secret.png");
    let sample_png = encode_png_rgba(1, 1);
    let sample_snap =
        verify_image_bytes(&sample_png, None, &strict_asset_limits()).expect("verify png");
    std::fs::write(&outside_file, &sample_png).expect("write outside");

    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let assets_dir = workspace.path().join("assets");
    std::fs::create_dir_all(&assets_dir).expect("create assets");
    let link_name = format!("{}.png", sample_snap.sha256);
    std::os::unix::fs::symlink(&outside_file, assets_dir.join(&link_name)).expect("symlink");

    let fs = JailedFs::new(workspace.path()).expect("jailed fs");
    assert!(matches!(
        fs.read_bytes("../secret.png", 1024),
        Err(DesignError::PathOutsideRoot { .. })
    ));
    assert!(matches!(
        fs.read_bytes(&format!("assets/{link_name}"), 1024),
        Err(DesignError::PathOutsideRoot { .. })
    ));
    let loaded = WorkspaceAssetStore::load_from_fs(&fs, &strict_asset_limits())
        .expect("symlink outside jail must not be loaded");
    assert!(loaded.as_asset_store().blobs.is_empty());
}

#[test]
fn dos_limits_and_non_finite_floats() {
    let limits = DesignLimits {
        max_nodes: 3,
        max_artboards: 2,
        max_ast_depth: 2,
        ..DesignLimits::default()
    };

    let too_many_nodes = simple_doc(
        vec![
            node("a", "A", NodeKind::Rectangle),
            node("b", "B", NodeKind::Rectangle),
            node("c", "C", NodeKind::Rectangle),
            node("d", "D", NodeKind::Rectangle),
        ],
        vec!["a"],
    );
    assert!(matches!(
        validate_document(&too_many_nodes, ValidationMode::LosslessImport, &limits),
        Err(DesignError::LimitExceeded {
            limit: "max_nodes",
            ..
        })
    ));

    let too_many_artboards = simple_doc(
        vec![
            node("a", "A", NodeKind::Frame),
            node("b", "B", NodeKind::Frame),
            node("c", "C", NodeKind::Frame),
        ],
        vec!["a", "b", "c"],
    );
    assert!(matches!(
        validate_document(&too_many_artboards, ValidationMode::LosslessImport, &limits),
        Err(DesignError::LimitExceeded {
            limit: "max_artboards",
            ..
        })
    ));

    let mut root = node("root", "Root", NodeKind::Frame);
    root.children.push(NodeId::new("mid"));
    let mut mid = node("mid", "Mid", NodeKind::Frame);
    mid.parent = Some(NodeId::new("root"));
    mid.children.push(NodeId::new("leaf"));
    let mut leaf = node("leaf", "Leaf", NodeKind::Rectangle);
    leaf.parent = Some(NodeId::new("mid"));
    let too_deep = simple_doc(vec![root, mid, leaf], vec!["root"]);
    assert!(matches!(
        validate_document(&too_deep, ValidationMode::LosslessImport, &limits),
        Err(DesignError::LimitExceeded {
            limit: "max_ast_depth",
            ..
        })
    ));

    let mut nan_node = node("nan.node", "Nan", NodeKind::Rectangle);
    nan_node.width = f32::NAN;
    let nan_doc = simple_doc(vec![nan_node], vec!["nan.node"]);
    assert!(matches!(
        validate_document(
            &nan_doc,
            ValidationMode::LosslessImport,
            &DesignLimits::default()
        ),
        Err(DesignError::Validation(_))
    ));

    let mut inf_node = node("inf.node", "Inf", NodeKind::Rectangle);
    inf_node.fills.push(Paint {
        kind: PaintKind::Solid {
            color: ColorRgba {
                r: f32::INFINITY,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            token_ref: None,
        },
        ..Paint::default()
    });
    let inf_doc = simple_doc(vec![inf_node], vec!["inf.node"]);
    assert!(matches!(
        validate_document(
            &inf_doc,
            ValidationMode::LosslessImport,
            &DesignLimits::default()
        ),
        Err(DesignError::Validation(_))
    ));
}

#[test]
fn canonical_assets_digest_is_insertion_order_invariant() {
    let limits = strict_asset_limits();
    let a = encode_png_rgba(2, 2);
    let b = encode_png_rgba(3, 3);
    let sa = verify_image_bytes(&a, None, &limits).expect("verify a");
    let sb = verify_image_bytes(&b, None, &limits).expect("verify b");

    let mut store1 = AssetStore::new();
    store1.insert(sa.sha256.clone(), a.clone(), sa.clone());
    store1.insert(sb.sha256.clone(), b.clone(), sb.clone());

    let mut store2 = AssetStore::new();
    store2.insert(sb.sha256.clone(), b, sb);
    store2.insert(sa.sha256.clone(), a, sa);

    let d1 = canonical_assets_digest(&store1);
    let d2 = canonical_assets_digest(&store2);
    assert_eq!(d1.len(), 64);
    assert_eq!(d1, d2);
    assert_ne!(d1, canonical_assets_digest(&AssetStore::new()));
}

#[test]
fn budget_exhaustion_fails_closed_for_encoded_and_decoded_assets() {
    assert_eq!(RECOMMENDED_MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_DECODED_BYTES);
    let limits = strict_asset_limits();
    let png_a = encode_png_rgba(16, 16);
    let webp_b = encode_webp_rgba(16, 16);
    let png_a_decode_total =
        estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, png_a.len())
            .expect("png decode total");
    let webp_b_decode_total = estimate_image_decode_total_bytes(
        ImageDecodeFormat::WebP { has_alpha: true },
        16,
        16,
        webp_b.len(),
    )
    .expect("webp decode total");

    let tight_decode_budget = RequestMemoryBudget::new(png_a_decode_total - 1);
    let err = verify_image_bytes_with_budget(&png_a, None, &limits, &tight_decode_budget)
        .expect_err("decoded RGBA + scratch exceeding shared budget must fail closed");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == png_a_decode_total as u64 && max == (png_a_decode_total - 1) as u64
    ));
    assert_eq!(tight_decode_budget.current_bytes(), 0);

    let exact_decode_budget = RequestMemoryBudget::new(png_a_decode_total);
    verify_image_bytes_with_budget(&png_a, None, &limits, &exact_decode_budget)
        .expect("exact decode budget should succeed");
    assert_eq!(exact_decode_budget.current_bytes(), 0);
    assert_eq!(exact_decode_budget.peak_bytes(), png_a_decode_total);

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");

    let put_budget = RequestMemoryBudget::new(512 * 1024);
    let mut put_store = WorkspaceAssetStore::new();
    let snap_a = put_store
        .put_asset_with_budget(&fs, &png_a, &limits, &put_budget)
        .expect("put png_a with budget");
    assert_eq!(put_budget.current_bytes(), png_a.len());
    let snap_b = put_store
        .put_asset_with_budget(&fs, &webp_b, &limits, &put_budget)
        .expect("put webp_b with budget");
    let total_encoded = png_a.len() + webp_b.len();
    assert_eq!(put_budget.current_bytes(), total_encoded);
    drop(put_store);
    assert_eq!(put_budget.current_bytes(), 0);

    let mut load_order = [
        (&snap_a.sha256, png_a.len(), png_a_decode_total),
        (&snap_b.sha256, webp_b.len(), webp_b_decode_total),
    ];
    load_order.sort_by_key(|(sha, _, _)| *sha);
    let (first_len, first_decode_total) = (load_order[0].1, load_order[0].2);
    let (second_len, second_decode_total) = (load_order[1].1, load_order[1].2);
    let first_read_peak = read_to_end_peak_capacity(first_len).expect("first read peak");
    let second_read_peak = read_to_end_peak_capacity(second_len).expect("second read peak");

    let encoded_too_small = RequestMemoryBudget::new(first_read_peak - 1);
    let encoded_err =
        WorkspaceAssetStore::load_from_fs_with_budget(&fs, &limits, &encoded_too_small)
            .expect_err("read_to_end reservation exceeding shared budget must fail closed");
    assert!(matches!(
        encoded_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(encoded_too_small.current_bytes(), 0);

    let first_peak = first_read_peak.max(first_len + first_decode_total);
    let second_peak =
        (first_len + second_read_peak).max(first_len + second_len + second_decode_total);
    let peak_needed = first_peak.max(second_peak);
    let combined_too_small = RequestMemoryBudget::new(peak_needed - 1);
    let combined_err =
        WorkspaceAssetStore::load_from_fs_with_budget(&fs, &limits, &combined_too_small)
            .expect_err("retained + transient decode exceeding shared budget must fail closed");
    assert!(matches!(
        combined_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(combined_too_small.current_bytes(), 0);

    let exact_load_budget = RequestMemoryBudget::new(peak_needed);
    let loaded = WorkspaceAssetStore::load_from_fs_with_budget(&fs, &limits, &exact_load_budget)
        .expect("exact combined budget should succeed");
    assert_eq!(exact_load_budget.peak_bytes(), peak_needed);
    assert_eq!(exact_load_budget.current_bytes(), total_encoded);
    drop(loaded);
    assert_eq!(exact_load_budget.current_bytes(), 0);

    let into_parts_budget = RequestMemoryBudget::new(peak_needed);
    let loaded_again =
        WorkspaceAssetStore::load_from_fs_with_budget(&fs, &limits, &into_parts_budget)
            .expect("reload with budget");
    assert_eq!(into_parts_budget.current_bytes(), total_encoded);
    let (inner_store, reservations) = loaded_again.into_parts();
    assert_eq!(inner_store.blobs.len(), 2);
    assert!(reservations.is_empty());
    assert_eq!(inner_store.budget_guard.reserved_bytes(), total_encoded);
    assert_eq!(into_parts_budget.current_bytes(), total_encoded);
    drop(inner_store);
    assert_eq!(into_parts_budget.current_bytes(), 0);

    let demand_budget = RequestMemoryBudget::new(png_a.len() + png_a_decode_total);
    let mut demand_store = WorkspaceAssetStore::new();
    let loaded_bytes = demand_store
        .load_asset_on_demand(&fs, &snap_a.sha256, &limits, &demand_budget)
        .expect("on-demand load should succeed");
    assert_eq!(loaded_bytes, Some(png_a.as_slice()));
    assert_eq!(demand_budget.current_bytes(), png_a.len());
    let cached_bytes = demand_store
        .load_asset_on_demand(&fs, &snap_a.sha256, &limits, &demand_budget)
        .expect("cached on-demand load should succeed");
    assert_eq!(cached_bytes, Some(png_a.as_slice()));
    assert_eq!(demand_budget.current_bytes(), png_a.len());
    drop(demand_store);
    assert_eq!(demand_budget.current_bytes(), 0);
}

#[test]
fn max_image_encoded_bytes_enforced_before_decode() {
    let limits = DesignLimits {
        max_project_total_bytes: MAX_IMAGE_ENCODED_BYTES * 2,
        ..strict_asset_limits()
    };
    let oversized = vec![0_u8; MAX_IMAGE_ENCODED_BYTES + 1];
    let expected_actual = (MAX_IMAGE_ENCODED_BYTES + 1) as u64;
    let expected_max = MAX_IMAGE_ENCODED_BYTES as u64;

    let err =
        verify_image_bytes_with_budget(&oversized, None, &limits, &RequestMemoryBudget::default())
            .expect_err("payload over MAX_IMAGE_ENCODED_BYTES must fail before sniff/decode");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual,
            max,
        } if actual == expected_actual && max == expected_max
    ));

    let err_default = verify_image_bytes(&oversized, None, &limits)
        .expect_err("verify_image_bytes must enforce MAX_IMAGE_ENCODED_BYTES");
    assert!(matches!(
        err_default,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            ..
        }
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let rel_path = format!("assets/{}.png", "a".repeat(64));
    fs.write_atomic(&rel_path, &oversized)
        .expect("write oversized asset");

    let tiny_budget = RequestMemoryBudget::new(1024);
    let load_err = WorkspaceAssetStore::load_from_fs_with_budget(&fs, &limits, &tiny_budget)
        .expect_err("oversized file on disk must fail before reading/reserving");
    assert!(matches!(
        load_err,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            actual,
            max,
        } if actual == expected_actual && max == expected_max
    ));
    assert_eq!(tiny_budget.peak_bytes(), 0);
    assert_eq!(tiny_budget.current_bytes(), 0);
}

#[test]
fn load_referenced_from_fs_skips_corrupt_orphan_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let used_png = encode_png_rgba(4, 4);
    let mut writer = WorkspaceAssetStore::new();
    let used_snap = writer
        .put_asset(&fs, &used_png, &limits)
        .expect("put valid referenced png");

    let corrupt_orphan = format!("assets/{}.png", "b".repeat(64));
    fs.write_atomic(&corrupt_orphan, b"definitely-not-a-png-header")
        .expect("write corrupt orphan");
    fs.write_atomic("assets/stray-notes.txt", b"unreferenced non-image")
        .expect("write stray file");

    let mut img_node = node("img.hero", "HeroImage", NodeKind::Image);
    img_node.image_asset = Some(format!("assets/{}.png", used_snap.sha256));
    let doc = simple_doc(vec![img_node], vec!["img.hero"]);

    assert!(WorkspaceAssetStore::load_from_fs(&fs, &limits).is_err());

    let budget = RequestMemoryBudget::new(512 * 1024);
    let loaded = WorkspaceAssetStore::load_referenced_from_fs(&fs, &doc, &limits, &budget)
        .expect("load_referenced_from_fs must skip corrupt and non-image orphans");
    assert_eq!(loaded.as_asset_store().blobs.len(), 1);
    assert_eq!(
        loaded.get_asset(&used_snap.sha256),
        Some(used_png.as_slice())
    );
    assert_eq!(budget.current_bytes(), used_png.len());
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);

    let validate_budget = RequestMemoryBudget::new(512 * 1024);
    let issues = validate_project_assets_with_budget(&fs, &doc, true, &limits, &validate_budget)
        .expect("validate_project_assets_with_budget should not decode corrupt orphans");
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().any(|issue| {
        issue.rule == "malformed-asset-filename"
            && issue.severity == LintSeverity::Error
            && issue.file.as_deref() == Some("assets/stray-notes.txt")
    }));
    assert!(issues.iter().any(|issue| {
        issue.rule == "orphan-asset"
            && issue.severity == LintSeverity::Warning
            && issue.file.as_deref() == Some(corrupt_orphan.as_str())
    }));
}

#[test]
fn malformed_asset_references_reported_before_missing_and_orphans() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let mut writer = WorkspaceAssetStore::new();
    let orphan_snap = writer
        .put_asset(&fs, &encode_png_rgba(2, 2), &limits)
        .expect("put orphan png");
    let expected_orphan = format!("assets/{}.png", orphan_snap.sha256);

    let mut bad_direct = node("img.bad-direct", "BadDirect", NodeKind::Image);
    bad_direct.image_asset = Some("not-a-hash".to_owned());

    let mut bad_fill = node("rect.bad-fill", "BadFill", NodeKind::Rectangle);
    bad_fill.fills.push(Paint {
        kind: PaintKind::Image {
            asset_hash: "../escape.png".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
        },
        ..Paint::default()
    });

    let mut bad_stroke = node("rect.bad-stroke", "BadStroke", NodeKind::Rectangle);
    bad_stroke.strokes.push(Stroke {
        paint: Paint {
            kind: PaintKind::Image {
                asset_hash: "short123".to_owned(),
                scale_mode: ImageScaleMode::Fit,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
            },
            ..Paint::default()
        },
        ..Stroke::default()
    });

    let mut bad_override = node("inst.bad-override", "BadOverride", NodeKind::Instance);
    bad_override.instance_overrides.push(InstanceOverride {
        target_path: "avatar".to_owned(),
        value: OverrideValue::ImageAsset("bad-override-img".to_owned()),
    });
    bad_override.instance_overrides.push(InstanceOverride {
        target_path: "bg".to_owned(),
        value: OverrideValue::Fills(vec![Paint {
            kind: PaintKind::Image {
                asset_hash: "bad-override-fill".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                filters: None,
            },
            ..Paint::default()
        }]),
    });

    let missing_hash = "e".repeat(64);
    let mut missing_valid = node("img.missing-valid", "MissingValid", NodeKind::Image);
    missing_valid.image_asset = Some(missing_hash.clone());

    let mut doc = simple_doc(
        vec![
            bad_direct,
            bad_fill,
            bad_stroke,
            bad_override,
            missing_valid,
        ],
        vec![
            "img.bad-direct",
            "rect.bad-fill",
            "rect.bad-stroke",
            "inst.bad-override",
            "img.missing-valid",
        ],
    );
    doc.styles.insert(
        "bad-image".to_owned(),
        SharedStyle {
            name: "bad-image".to_owned(),
            paints: vec![Paint {
                kind: PaintKind::Image {
                    asset_hash: "assets/invalid.gif".to_owned(),
                    scale_mode: ImageScaleMode::Fill,
                    image_transform: None,
                    scaling_factor: 1.0,
                    filters: None,
                },
                ..Paint::default()
            }],
            ..SharedStyle::default()
        },
    );

    let refs = collect_asset_references(&doc);
    assert_eq!(refs.len(), 7);
    assert_eq!(
        refs.iter().filter(|r| r.normalized_hash.is_none()).count(),
        6
    );

    let issues = validate_project_assets(&fs, &doc, false, &limits)
        .expect("validate_project_assets should return malformed, missing, and orphan issues");
    assert_eq!(issues.len(), 8);

    for issue in &issues[..6] {
        assert_eq!(issue.rule, "malformed-asset-reference");
        assert_eq!(issue.severity, LintSeverity::Error);
    }
    assert!(issues[..6].iter().any(|i| {
        i.node_id.as_deref() == Some("img.bad-direct")
            && i.file.as_deref() == Some("not-a-hash")
            && i.message.contains("image_asset")
    }));
    assert!(issues[..6].iter().any(|i| {
        i.node_id.as_deref() == Some("rect.bad-fill")
            && i.file.as_deref() == Some("../escape.png")
            && i.message.contains("fills[0]")
    }));
    assert!(issues[..6].iter().any(|i| {
        i.node_id.as_deref() == Some("rect.bad-stroke")
            && i.file.as_deref() == Some("short123")
            && i.message.contains("strokes[0]")
    }));
    assert!(issues[..6].iter().any(|i| {
        i.node_id.as_deref() == Some("inst.bad-override")
            && i.file.as_deref() == Some("bad-override-img")
            && i.message.contains("instance_overrides[0]")
    }));
    assert!(issues[..6].iter().any(|i| {
        i.node_id.as_deref() == Some("inst.bad-override")
            && i.file.as_deref() == Some("bad-override-fill")
            && i.message.contains("instance_overrides[1].fills[0]")
    }));
    assert!(issues[..6].iter().any(|i| {
        i.node_id.is_none()
            && i.file.as_deref() == Some("assets/invalid.gif")
            && i.message.contains("style.bad-image.paints[0]")
    }));

    assert_eq!(issues[6].rule, "missing-asset");
    assert_eq!(issues[6].severity, LintSeverity::Error);
    assert_eq!(issues[6].node_id.as_deref(), Some("img.missing-valid"));
    assert_eq!(
        issues[6].file.as_deref(),
        Some(format!("assets/{missing_hash}").as_str())
    );

    assert_eq!(issues[7].rule, "orphan-asset");
    assert_eq!(issues[7].severity, LintSeverity::Error);
    assert_eq!(issues[7].file.as_deref(), Some(expected_orphan.as_str()));
}

#[test]
fn document_validation_rejects_shared_children_bad_parent_pointers_and_missing_source_id() {
    let limits = DesignLimits::default();

    let mut parent_a = node("frame.a", "ParentA", NodeKind::Frame);
    parent_a.children.push(NodeId::new("rect.shared"));
    let mut parent_b = node("frame.b", "ParentB", NodeKind::Frame);
    parent_b.children.push(NodeId::new("rect.shared"));
    let mut shared = node("rect.shared", "Shared", NodeKind::Rectangle);
    shared.parent = Some(NodeId::new("frame.a"));
    let shared_two_parents =
        simple_doc(vec![parent_a, parent_b, shared], vec!["frame.a", "frame.b"]);
    assert!(matches!(
        validate_document(&shared_two_parents, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));

    let mut holder = node("frame.holder", "Holder", NodeKind::Frame);
    holder.children.push(NodeId::new("rect.both"));
    let mut both = node("rect.both", "Both", NodeKind::Rectangle);
    both.parent = Some(NodeId::new("frame.holder"));
    let root_and_child = simple_doc(vec![holder, both], vec!["frame.holder", "rect.both"]);
    assert!(matches!(
        validate_document(&root_and_child, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));

    let mut two_pages = simple_doc(
        vec![node("frame.shared-root", "SharedRoot", NodeKind::Frame)],
        vec!["frame.shared-root"],
    );
    two_pages.pages.push(PageMeta {
        id: NodeId::new("page.second"),
        name: "Second".to_owned(),
        background: None,
        root_children: vec![NodeId::new("frame.shared-root")],
    });
    assert!(matches!(
        validate_document(&two_pages, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));

    let mut p = node("frame.parent", "Parent", NodeKind::Frame);
    p.children.push(NodeId::new("rect.child"));
    let c_missing_parent = node("rect.child", "Child", NodeKind::Rectangle);
    let missing_parent_ptr = simple_doc(vec![p, c_missing_parent], vec!["frame.parent"]);
    assert!(matches!(
        validate_document(&missing_parent_ptr, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));

    let mut dangling_parent = node("rect.orphan", "Orphan", NodeKind::Rectangle);
    dangling_parent.parent = Some(NodeId::new("frame.nonexistent"));
    let dangling_parent_doc = simple_doc(vec![dangling_parent], vec![]);
    assert!(matches!(
        validate_document(
            &dangling_parent_doc,
            ValidationMode::LosslessImport,
            &limits
        ),
        Err(DesignError::Validation(_))
    ));

    let mut bad_root_parent = node("frame.root", "Root", NodeKind::Frame);
    bad_root_parent.parent = Some(NodeId::new("page.other"));
    let bad_root_parent_doc = simple_doc(vec![bad_root_parent], vec!["frame.root"]);
    assert!(matches!(
        validate_document(
            &bad_root_parent_doc,
            ValidationMode::LosslessImport,
            &limits
        ),
        Err(DesignError::Validation(_))
    ));

    let mut good_root_parent = node("frame.root", "Root", NodeKind::Frame);
    good_root_parent.parent = Some(NodeId::new("page.main"));
    let good_root_parent_doc = simple_doc(vec![good_root_parent], vec!["frame.root"]);
    assert!(
        validate_document(
            &good_root_parent_doc,
            ValidationMode::LosslessImport,
            &limits
        )
        .is_ok()
    );

    let no_source_id_doc = simple_doc(
        vec![node("card.hero", "HeroCard", NodeKind::Frame)],
        vec!["card.hero"],
    );
    let strict_issues =
        validate_document(&no_source_id_doc, ValidationMode::StrictAuthoring, &limits)
            .expect("strict validation returns lint issues for missing source_id");
    assert!(strict_issues.iter().any(|i| {
        i.rule == "missing-source-id"
            && i.severity == LintSeverity::Error
            && i.node_id.as_deref() == Some("card.hero")
    }));
    let lossless_issues =
        validate_document(&no_source_id_doc, ValidationMode::LosslessImport, &limits)
            .expect("lossless validation allows missing source_id");
    assert!(lossless_issues.is_empty());

    let mut n1 = node("n1", "N1", NodeKind::Frame);
    n1.children.push(NodeId::new("n2"));
    let mut n2 = node("n2", "N2", NodeKind::Frame);
    n2.parent = Some(NodeId::new("n1"));
    n2.children.push(NodeId::new("n3"));
    let mut n3 = node("n3", "N3", NodeKind::Frame);
    n3.parent = Some(NodeId::new("n2"));
    n3.children.push(NodeId::new("n4"));
    let mut n4 = node("n4", "N4", NodeKind::Rectangle);
    n4.parent = Some(NodeId::new("n3"));
    let chain = simple_doc(vec![n1, n2, n3, n4], vec!["n1"]);

    let depth_4_limits = DesignLimits {
        max_ast_depth: 4,
        ..DesignLimits::default()
    };
    assert!(validate_document(&chain, ValidationMode::LosslessImport, &depth_4_limits).is_ok());

    let depth_3_limits = DesignLimits {
        max_ast_depth: 3,
        ..DesignLimits::default()
    };
    assert!(matches!(
        validate_document(&chain, ValidationMode::LosslessImport, &depth_3_limits),
        Err(DesignError::LimitExceeded {
            limit: "max_ast_depth",
            actual: 4,
            max: 3,
        })
    ));
}

#[test]
fn jpeg_budget_accounts_for_input_copy_and_decoded_bytes() {
    let limits = strict_asset_limits();
    let jpg = encode_jpeg_rgb(16, 16);
    let transient_needed = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: false },
        16,
        16,
        jpg.len(),
    )
    .expect("baseline jpeg decode total");

    let tight_budget = RequestMemoryBudget::new(transient_needed - 1);
    let err = verify_image_bytes_with_budget(&jpg, None, &limits, &tight_budget)
        .expect_err("JPEG decode + scratch + input copy exceeding shared budget must fail closed");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == transient_needed as u64 && max == (transient_needed - 1) as u64
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
    assert_eq!(tight_budget.peak_bytes(), 0);

    let exact_budget = RequestMemoryBudget::new(transient_needed);
    let snap = verify_image_bytes_with_budget(&jpg, None, &limits, &exact_budget)
        .expect("exact JPEG transient budget should succeed");
    assert_eq!(snap.ext, "jpg");
    assert_eq!(snap.width, Some(16));
    assert_eq!(snap.height, Some(16));
    assert_eq!(exact_budget.peak_bytes(), transient_needed);
    assert_eq!(exact_budget.current_bytes(), 0);
}

#[test]
fn rgba16_png_enforces_eight_bytes_per_pixel_against_limits_and_budget() {
    let png16 = encode_png_rgba16(16, 16);
    let expected_decoded_bytes = 16 * 16 * 8;
    let expected_budget =
        estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, png16.len())
            .expect("png decode total")
            + (expected_decoded_bytes - 16 * 16 * 4);

    let tight_limits = DesignLimits {
        max_image_decoded_bytes: expected_decoded_bytes - 1,
        ..strict_asset_limits()
    };
    let limit_err = verify_image_bytes(&png16, None, &tight_limits)
        .expect_err("RGBA16 PNG must enforce 8 bytes/px against max_image_decoded_bytes");
    assert!(matches!(
        limit_err,
        DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual,
            max,
        } if actual == expected_decoded_bytes as u64 && max == (expected_decoded_bytes - 1) as u64
    ));

    let exact_limits = DesignLimits {
        max_image_decoded_bytes: expected_decoded_bytes,
        ..strict_asset_limits()
    };
    let tight_budget = RequestMemoryBudget::new(expected_budget - 1);
    let budget_err = verify_image_bytes_with_budget(&png16, None, &exact_limits, &tight_budget)
        .expect_err("RGBA16 PNG must reserve 8 bytes/px + scratch against RequestMemoryBudget");
    assert!(matches!(
        budget_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == expected_budget as u64 && max == (expected_budget - 1) as u64
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let exact_budget = RequestMemoryBudget::new(expected_budget);
    let snap = verify_image_bytes_with_budget(&png16, None, &exact_limits, &exact_budget)
        .expect("exact 8 bytes/px limit and budget should succeed for RGBA16 PNG");
    assert_eq!(snap.ext, "png");
    assert_eq!(snap.width, Some(16));
    assert_eq!(snap.height, Some(16));
    assert_eq!(exact_budget.peak_bytes(), expected_budget);
    assert_eq!(exact_budget.current_bytes(), 0);
}

#[test]
fn multi_budget_store_and_into_parts_preserve_per_budget_accounting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let png_a = encode_png_rgba(4, 4);
    let webp_b = encode_webp_rgba(5, 4);

    let budget_a = RequestMemoryBudget::new(512 * 1024);
    let budget_b = RequestMemoryBudget::new(512 * 1024);
    let mut put_store = WorkspaceAssetStore::new();
    let snap_a = put_store
        .put_asset_with_budget(&fs, &png_a, &limits, &budget_a)
        .expect("put png_a on budget_a");
    let snap_b = put_store
        .put_asset_with_budget(&fs, &webp_b, &limits, &budget_b)
        .expect("put webp_b on budget_b");
    assert_eq!(budget_a.current_bytes(), png_a.len());
    assert_eq!(budget_b.current_bytes(), webp_b.len());
    drop(put_store);
    assert_eq!(budget_a.current_bytes(), 0);
    assert_eq!(budget_b.current_bytes(), 0);

    let demand_a = RequestMemoryBudget::new(512 * 1024);
    let demand_b = RequestMemoryBudget::new(512 * 1024);
    let mut demand_store = WorkspaceAssetStore::new();
    assert_eq!(
        demand_store
            .load_asset_on_demand(&fs, &snap_a.sha256, &limits, &demand_a)
            .expect("load snap_a on demand_a"),
        Some(png_a.as_slice())
    );
    assert_eq!(
        demand_store
            .load_asset_on_demand(&fs, &snap_b.sha256, &limits, &demand_b)
            .expect("load snap_b on demand_b"),
        Some(webp_b.as_slice())
    );
    assert_eq!(demand_a.current_bytes(), png_a.len());
    assert_eq!(demand_b.current_bytes(), webp_b.len());

    let (raw_store, reservations) = demand_store.into_parts();
    assert_eq!(raw_store.blobs.len(), 2);
    assert!(reservations.is_empty());
    assert_eq!(
        raw_store.budget_guard.reserved_bytes(),
        png_a.len() + webp_b.len()
    );
    assert_eq!(demand_a.current_bytes(), png_a.len());
    assert_eq!(demand_b.current_bytes(), webp_b.len());

    drop(raw_store);
    assert_eq!(demand_a.current_bytes(), 0);
    assert_eq!(demand_b.current_bytes(), 0);
}

#[test]
fn video_poster_references_tracked_across_fills_strokes_overrides_and_styles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let mut writer = WorkspaceAssetStore::new();
    let fill_poster = writer
        .put_asset(&fs, &encode_png_rgba(2, 2), &limits)
        .expect("put fill poster");
    let stroke_poster = writer
        .put_asset(&fs, &encode_png_rgba(3, 2), &limits)
        .expect("put stroke poster");
    let override_poster = writer
        .put_asset(&fs, &encode_png_rgba(2, 3), &limits)
        .expect("put override poster");
    let style_poster = writer
        .put_asset(&fs, &encode_png_rgba(3, 3), &limits)
        .expect("put style poster");

    let mut fill_node = node("rect.video-fill", "VideoFill", NodeKind::Rectangle);
    fill_node.fills.push(Paint {
        kind: PaintKind::Video {
            video_hash: "vid-1".to_owned(),
            poster_hash: Some(format!("assets/{}.png", fill_poster.sha256)),
        },
        ..Paint::default()
    });
    fill_node.fills.push(Paint {
        kind: PaintKind::Video {
            video_hash: "vid-2".to_owned(),
            poster_hash: Some("bad-fill-poster".to_owned()),
        },
        ..Paint::default()
    });

    let mut stroke_node = node("rect.video-stroke", "VideoStroke", NodeKind::Rectangle);
    stroke_node.strokes.push(Stroke {
        paint: Paint {
            kind: PaintKind::Video {
                video_hash: "vid-3".to_owned(),
                poster_hash: Some(stroke_poster.sha256.clone()),
            },
            ..Paint::default()
        },
        ..Stroke::default()
    });
    stroke_node.strokes.push(Stroke {
        paint: Paint {
            kind: PaintKind::Video {
                video_hash: "vid-4".to_owned(),
                poster_hash: Some("bad-stroke-poster".to_owned()),
            },
            ..Paint::default()
        },
        ..Stroke::default()
    });

    let mut override_node = node("inst.video-override", "VideoOverride", NodeKind::Instance);
    override_node.instance_overrides.push(InstanceOverride {
        target_path: "hero".to_owned(),
        value: OverrideValue::Fills(vec![
            Paint {
                kind: PaintKind::Video {
                    video_hash: "vid-5".to_owned(),
                    poster_hash: Some(override_poster.sha256.clone()),
                },
                ..Paint::default()
            },
            Paint {
                kind: PaintKind::Video {
                    video_hash: "vid-6".to_owned(),
                    poster_hash: Some("bad-override-poster".to_owned()),
                },
                ..Paint::default()
            },
        ]),
    });

    let mut doc = simple_doc(
        vec![fill_node, stroke_node, override_node],
        vec![
            "rect.video-fill",
            "rect.video-stroke",
            "inst.video-override",
        ],
    );
    doc.styles.insert(
        "video-style".to_owned(),
        SharedStyle {
            name: "video-style".to_owned(),
            paints: vec![
                Paint {
                    kind: PaintKind::Video {
                        video_hash: "vid-7".to_owned(),
                        poster_hash: Some(style_poster.sha256.clone()),
                    },
                    ..Paint::default()
                },
                Paint {
                    kind: PaintKind::Video {
                        video_hash: "vid-8".to_owned(),
                        poster_hash: Some("bad-style-poster".to_owned()),
                    },
                    ..Paint::default()
                },
            ],
            ..SharedStyle::default()
        },
    );

    let loaded = WorkspaceAssetStore::load_referenced_from_fs(
        &fs,
        &doc,
        &limits,
        &RequestMemoryBudget::default(),
    )
    .expect("load referenced video posters");
    assert_eq!(loaded.as_asset_store().blobs.len(), 4);
    assert!(loaded.get_asset(&fill_poster.sha256).is_some());
    assert!(loaded.get_asset(&stroke_poster.sha256).is_some());
    assert!(loaded.get_asset(&override_poster.sha256).is_some());
    assert!(loaded.get_asset(&style_poster.sha256).is_some());
    assert!(find_orphan_assets(&fs, &doc).expect("orphans").is_empty());

    let issues = validate_project_assets(&fs, &doc, false, &limits)
        .expect("validate video poster references");
    assert_eq!(issues.len(), 4);
    for issue in &issues {
        assert_eq!(issue.rule, "malformed-asset-reference");
        assert_eq!(issue.severity, LintSeverity::Error);
    }
    assert!(issues.iter().any(|i| {
        i.node_id.as_deref() == Some("rect.video-fill")
            && i.file.as_deref() == Some("bad-fill-poster")
            && i.message.contains("fills[1].poster")
    }));
    assert!(issues.iter().any(|i| {
        i.node_id.as_deref() == Some("rect.video-stroke")
            && i.file.as_deref() == Some("bad-stroke-poster")
            && i.message.contains("strokes[1].poster")
    }));
    assert!(issues.iter().any(|i| {
        i.node_id.as_deref() == Some("inst.video-override")
            && i.file.as_deref() == Some("bad-override-poster")
            && i.message.contains("instance_overrides[0].fills[1].poster")
    }));
    assert!(issues.iter().any(|i| {
        i.node_id.is_none()
            && i.file.as_deref() == Some("bad-style-poster")
            && i.message.contains("style.video-style.paints[1].poster")
    }));
}

#[test]
fn validate_project_assets_preserves_malformed_diagnostics_alongside_corrupt_referenced_asset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let mut writer = WorkspaceAssetStore::new();
    let good_snap = writer
        .put_asset(&fs, &encode_png_rgba(2, 2), &limits)
        .expect("put good png");
    let orphan_snap = writer
        .put_asset(&fs, &encode_png_rgba(3, 2), &limits)
        .expect("put orphan png");
    let expected_orphan = format!("assets/{}.png", orphan_snap.sha256);

    let corrupt_hash = "c".repeat(64);
    let corrupt_path = format!("assets/{corrupt_hash}.png");
    fs.write_atomic(&corrupt_path, b"corrupt-referenced-payload")
        .expect("write corrupt referenced asset");

    let missing_hash = "d".repeat(64);

    let mut malformed_node = node("img.malformed", "Malformed", NodeKind::Image);
    malformed_node.image_asset = Some("not-a-valid-ref".to_owned());

    let mut corrupt_node = node("img.corrupt", "Corrupt", NodeKind::Image);
    corrupt_node.image_asset = Some(corrupt_hash);

    let mut missing_node = node("img.missing", "Missing", NodeKind::Image);
    missing_node.image_asset = Some(missing_hash.clone());

    let mut good_node = node("img.good", "Good", NodeKind::Image);
    good_node.image_asset = Some(good_snap.sha256);

    let doc = simple_doc(
        vec![malformed_node, corrupt_node, missing_node, good_node],
        vec!["img.malformed", "img.corrupt", "img.missing", "img.good"],
    );

    let budget = RequestMemoryBudget::new(512 * 1024);
    let issues = validate_project_assets_with_budget(&fs, &doc, false, &limits, &budget).expect(
        "corrupt referenced image must become invalid-asset instead of dropping diagnostics",
    );
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(issues.len(), 4);

    assert_eq!(issues[0].rule, "malformed-asset-reference");
    assert_eq!(issues[0].severity, LintSeverity::Error);
    assert_eq!(issues[0].node_id.as_deref(), Some("img.malformed"));
    assert_eq!(issues[0].file.as_deref(), Some("not-a-valid-ref"));

    assert_eq!(issues[1].rule, "invalid-asset");
    assert_eq!(issues[1].severity, LintSeverity::Error);
    assert_eq!(issues[1].node_id.as_deref(), Some("img.corrupt"));
    assert_eq!(issues[1].file.as_deref(), Some(corrupt_path.as_str()));

    assert_eq!(issues[2].rule, "missing-asset");
    assert_eq!(issues[2].severity, LintSeverity::Error);
    assert_eq!(issues[2].node_id.as_deref(), Some("img.missing"));
    assert_eq!(
        issues[2].file.as_deref(),
        Some(format!("assets/{missing_hash}").as_str())
    );

    assert_eq!(issues[3].rule, "orphan-asset");
    assert_eq!(issues[3].severity, LintSeverity::Error);
    assert_eq!(issues[3].file.as_deref(), Some(expected_orphan.as_str()));
}

#[test]
fn duplicate_jpeg_extensions_count_physical_bytes_against_project_total() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let base_limits = strict_asset_limits();

    let jpg_bytes = encode_jpeg_rgb(4, 4);
    let snap = verify_image_bytes(&jpg_bytes, None, &base_limits).expect("verify jpeg");
    fs.write_atomic(&format!("assets/{}.jpg", snap.sha256), &jpg_bytes)
        .expect("write .jpg");
    fs.write_atomic(&format!("assets/{}.jpeg", snap.sha256), &jpg_bytes)
        .expect("write .jpeg");

    let physical_total = jpg_bytes.len() * 2;
    let tight_limits = DesignLimits {
        max_project_total_bytes: physical_total - 1,
        ..base_limits
    };
    let err = WorkspaceAssetStore::load_from_fs(&fs, &tight_limits)
        .expect_err("duplicate .jpg + .jpeg physical bytes must enforce max_project_total_bytes");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            actual,
            max,
        } if actual == physical_total as u64 && max == (physical_total - 1) as u64
    ));

    let exact_limits = DesignLimits {
        max_project_total_bytes: physical_total,
        ..base_limits
    };
    let budget = RequestMemoryBudget::new(512 * 1024);
    let loaded = WorkspaceAssetStore::load_from_fs_with_budget(&fs, &exact_limits, &budget)
        .expect("exact physical total limit should succeed");
    assert_eq!(loaded.as_asset_store().blobs.len(), 1);
    assert_eq!(budget.current_bytes(), jpg_bytes.len());
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn rgb16_png_with_trns_enforces_eight_bytes_per_pixel_against_limits_and_budget() {
    let png_rgb16_trns = encode_png_rgb16_with_trns(16, 16);
    let rgb16_bytes = 16 * 16 * 6;
    let rgba16_bytes = 16 * 16 * 8;
    let expected_budget =
        estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, png_rgb16_trns.len())
            .expect("png decode total")
            + (rgba16_bytes - 16 * 16 * 4);

    let rgb16_limits = DesignLimits {
        max_image_decoded_bytes: rgb16_bytes,
        ..strict_asset_limits()
    };
    let limit_err = verify_image_bytes(&png_rgb16_trns, None, &rgb16_limits)
        .expect_err("RGB16 + tRNS PNG expands to RGBA16 and must fail at 6 bytes/px limit");
    assert!(matches!(
        limit_err,
        DesignError::LimitExceeded {
            limit: "max_image_decoded_bytes",
            actual,
            max,
        } if actual == rgba16_bytes as u64 && max == rgb16_bytes as u64
    ));

    let rgba16_limits = DesignLimits {
        max_image_decoded_bytes: rgba16_bytes,
        ..strict_asset_limits()
    };
    let tight_budget = RequestMemoryBudget::new(expected_budget - 1);
    let budget_err =
        verify_image_bytes_with_budget(&png_rgb16_trns, None, &rgba16_limits, &tight_budget)
            .expect_err(
                "RGB16 + tRNS PNG must reserve 8 bytes/px + scratch against RequestMemoryBudget",
            );
    assert!(matches!(
        budget_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == expected_budget as u64 && max == (expected_budget - 1) as u64
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
    assert_eq!(tight_budget.peak_bytes(), 0);

    let exact_budget = RequestMemoryBudget::new(expected_budget);
    let snap = verify_image_bytes_with_budget(&png_rgb16_trns, None, &rgba16_limits, &exact_budget)
        .expect("exact 8 bytes/px limit and budget should succeed for RGB16 + tRNS PNG");
    assert_eq!(snap.ext, "png");
    assert_eq!(snap.width, Some(16));
    assert_eq!(snap.height, Some(16));
    assert_eq!(exact_budget.peak_bytes(), expected_budget);
    assert_eq!(exact_budget.current_bytes(), 0);
}

#[test]
fn opaque_lossless_webp_reserves_seven_bytes_per_pixel_for_intermediate_and_output() {
    let limits = strict_asset_limits();
    let webp = encode_webp_rgb(16, 16);
    assert_eq!(&webp[12..16], b"VP8L");
    let vp8l_header = u32::from_le_bytes([webp[21], webp[22], webp[23], webp[24]]);
    assert_eq!((vp8l_header >> 28) & 1, 0);

    let four_bpp = 16 * 16 * 4;
    let expected_budget = estimate_image_decode_total_bytes(
        ImageDecodeFormat::WebP { has_alpha: false },
        16,
        16,
        webp.len(),
    )
    .expect("opaque webp decode total");

    let four_bpp_budget = RequestMemoryBudget::new(four_bpp);
    let four_err = verify_image_bytes_with_budget(&webp, None, &limits, &four_bpp_budget)
        .expect_err("opaque lossless WebP must not pass with only 4 bytes/px budget");
    assert!(matches!(
        four_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == expected_budget as u64 && max == four_bpp as u64
    ));
    assert_eq!(four_bpp_budget.current_bytes(), 0);
    assert_eq!(four_bpp_budget.peak_bytes(), 0);

    let tight_budget = RequestMemoryBudget::new(expected_budget - 1);
    let tight_err = verify_image_bytes_with_budget(&webp, None, &limits, &tight_budget)
        .expect_err("opaque lossless WebP must fail closed at expected decode total - 1");
    assert!(matches!(
        tight_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual,
            max,
        } if actual == expected_budget as u64 && max == (expected_budget - 1) as u64
    ));
    assert_eq!(tight_budget.current_bytes(), 0);
    assert_eq!(tight_budget.peak_bytes(), 0);

    let exact_budget = RequestMemoryBudget::new(expected_budget);
    let snap = verify_image_bytes_with_budget(&webp, None, &limits, &exact_budget)
        .expect("exact decode budget should succeed for opaque lossless WebP");
    assert_eq!(snap.ext, "webp");
    assert_eq!(snap.width, Some(16));
    assert_eq!(snap.height, Some(16));
    assert_eq!(exact_budget.peak_bytes(), expected_budget);
    assert_eq!(exact_budget.current_bytes(), 0);
}

struct CountingFs<'a> {
    inner: &'a JailedFs,
    read_calls: AtomicUsize,
}

impl<'a> CountingFs<'a> {
    fn new(inner: &'a JailedFs) -> Self {
        Self {
            inner,
            read_calls: AtomicUsize::new(0),
        }
    }

    fn read_calls(&self) -> usize {
        self.read_calls.load(Ordering::SeqCst)
    }
}

impl WorkspaceFs for CountingFs<'_> {
    fn root_display(&self) -> String {
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.read_bytes(rel_path, max_bytes)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        self.inner.read_to_string(rel_path, max_bytes)
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        self.inner.exists(rel_path)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.inner.list_dir(rel_path)
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.inner.write_atomic(rel_path, contents)
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.inner.stat_digest(rel_path)
    }
}

fn crafted_progressive_jpeg_header(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xC2];
    out.extend_from_slice(&17_u16.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.push(3);
    out.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out
}

fn crafted_vp8x_alpha_webp_header(width: u32, height: u32, set_alpha_flag: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"VP8X");
    body.extend_from_slice(&10_u32.to_le_bytes());
    let flags: u8 = if set_alpha_flag { 0x10 } else { 0x00 };
    body.extend_from_slice(&[flags, 0, 0, 0]);
    let w_minus_1 = (width - 1).to_le_bytes();
    let h_minus_1 = (height - 1).to_le_bytes();
    body.extend_from_slice(&w_minus_1[..3]);
    body.extend_from_slice(&h_minus_1[..3]);
    body.extend_from_slice(b"ALPH");
    body.extend_from_slice(&4_u32.to_le_bytes());
    body.extend_from_slice(&[0, 0, 0, 0]);
    body.extend_from_slice(b"VP8 ");
    body.extend_from_slice(&10_u32.to_le_bytes());
    body.extend_from_slice(&[0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a]);
    body.extend_from_slice(&(width as u16).to_le_bytes());
    body.extend_from_slice(&(height as u16).to_le_bytes());

    let riff_size = (4 + body.len()) as u32;
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    out
}

#[test]
fn progressive_jpeg_and_lossy_alpha_webp_reserve_codec_scratch() {
    let limits = strict_asset_limits();

    let prog_jpg = crafted_progressive_jpeg_header(16, 16);
    let baseline_est = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: false },
        16,
        16,
        prog_jpg.len(),
    )
    .expect("baseline jpeg estimate");
    let prog_est = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: true },
        16,
        16,
        prog_jpg.len(),
    )
    .expect("progressive jpeg estimate");
    assert!(prog_est > baseline_est);

    for max in [baseline_est, prog_est - 1] {
        let budget = RequestMemoryBudget::new(max);
        let err = verify_image_bytes_with_budget(&prog_jpg, None, &limits, &budget)
            .expect_err("progressive JPEG must fail closed below progressive scratch estimate");
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual,
                max: err_max,
            } if actual == prog_est as u64 && err_max == max as u64
        ));
        assert_eq!(budget.current_bytes(), 0);
        assert_eq!(budget.peak_bytes(), 0);
    }

    for set_alpha_flag in [true, false] {
        let webp = crafted_vp8x_alpha_webp_header(16, 16, set_alpha_flag);
        let opaque_est = estimate_image_decode_total_bytes(
            ImageDecodeFormat::WebP { has_alpha: false },
            16,
            16,
            webp.len(),
        )
        .expect("opaque webp estimate");
        let alpha_est = estimate_image_decode_total_bytes(
            ImageDecodeFormat::WebP { has_alpha: true },
            16,
            16,
            webp.len(),
        )
        .expect("alpha webp estimate");
        assert!(alpha_est > opaque_est);

        for max in [opaque_est, alpha_est - 1] {
            let budget = RequestMemoryBudget::new(max);
            let err = verify_image_bytes_with_budget(&webp, None, &limits, &budget)
                .expect_err("lossy alpha WebP must fail closed below alpha scratch estimate");
            assert!(matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    actual,
                    max: err_max,
                } if actual == alpha_est as u64 && err_max == max as u64
            ));
            assert_eq!(budget.current_bytes(), 0);
            assert_eq!(budget.peak_bytes(), 0);
        }
    }

    let valid_jpg = encode_jpeg_rgb(16, 16);
    let valid_jpg_est = estimate_image_decode_total_bytes(
        ImageDecodeFormat::Jpeg { progressive: false },
        16,
        16,
        valid_jpg.len(),
    )
    .expect("valid baseline jpeg estimate");
    let tight_jpg_budget = RequestMemoryBudget::new(valid_jpg_est - 1);
    assert!(matches!(
        verify_image_bytes_with_budget(&valid_jpg, None, &limits, &tight_jpg_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    let exact_jpg_budget = RequestMemoryBudget::new(valid_jpg_est);
    verify_image_bytes_with_budget(&valid_jpg, None, &limits, &exact_jpg_budget)
        .expect("valid baseline JPEG should succeed at exact estimate");
    assert_eq!(exact_jpg_budget.current_bytes(), 0);
    assert_eq!(exact_jpg_budget.peak_bytes(), valid_jpg_est);

    let alpha_webp = encode_webp_rgba(16, 16);
    let alpha_webp_est = estimate_image_decode_total_bytes(
        ImageDecodeFormat::WebP { has_alpha: true },
        16,
        16,
        alpha_webp.len(),
    )
    .expect("valid alpha webp estimate");
    let tight_webp_budget = RequestMemoryBudget::new(alpha_webp_est - 1);
    assert!(matches!(
        verify_image_bytes_with_budget(&alpha_webp, None, &limits, &tight_webp_budget),
        Err(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        })
    ));
    let exact_webp_budget = RequestMemoryBudget::new(alpha_webp_est);
    verify_image_bytes_with_budget(&alpha_webp, None, &limits, &exact_webp_budget)
        .expect("valid alpha WebP should succeed at exact estimate");
    assert_eq!(exact_webp_budget.current_bytes(), 0);
    assert_eq!(exact_webp_budget.peak_bytes(), alpha_webp_est);
}

#[test]
fn put_asset_routes_through_budget_and_duplicate_write_does_not_clone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let img1 = encode_png_rgba(8, 8);
    let img2 = encode_png_rgba(9, 8);
    let img3 = encode_png_rgba(10, 8);

    let mut store = WorkspaceAssetStore::new();
    store.put_asset(&fs, &img1, &limits).expect("put img1");
    store.put_asset(&fs, &img2, &limits).expect("put img2");
    let retained = img1.len() + img2.len();
    assert_eq!(
        store.as_asset_store().budget_guard.reserved_bytes(),
        retained
    );

    let tight_total_limits = DesignLimits {
        max_project_total_bytes: retained + img3.len() - 1,
        ..limits
    };
    let total_err = store
        .put_asset(&fs, &img3, &tight_total_limits)
        .expect_err("put_asset over max_project_total_bytes must fail closed");
    assert!(matches!(
        total_err,
        DesignError::LimitExceeded {
            limit: "max_project_total_bytes",
            ..
        }
    ));
    assert_eq!(
        store.as_asset_store().budget_guard.reserved_bytes(),
        retained
    );
    assert_eq!(store.as_asset_store().blobs.len(), 2);

    let tight_peak_limits = DesignLimits {
        max_peak_request_bytes: retained + img3.len() - 1,
        ..limits
    };
    let peak_err = store
        .put_asset(&fs, &img3, &tight_peak_limits)
        .expect_err("put_asset over max_peak_request_bytes must fail closed");
    assert!(matches!(
        peak_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(
        store.as_asset_store().budget_guard.reserved_bytes(),
        retained
    );
    assert_eq!(store.as_asset_store().blobs.len(), 2);

    let img = encode_png_rgba(16, 16);
    let decode_total = estimate_image_decode_total_bytes(ImageDecodeFormat::Png, 16, 16, img.len())
        .expect("png decode total");
    let budget = RequestMemoryBudget::new(img.len() + decode_total);
    let mut dup_store = WorkspaceAssetStore::new();
    let snap = dup_store
        .put_asset_with_budget(&fs, &img, &limits, &budget)
        .expect("initial put");
    let orig_ptr = dup_store
        .get_asset(&snap.sha256)
        .expect("stored asset")
        .as_ptr();
    assert_eq!(budget.current_bytes(), img.len());
    assert_eq!(
        dup_store.as_asset_store().budget_guard.reserved_bytes(),
        img.len()
    );

    let dup_snap = dup_store
        .put_asset_with_budget(&fs, &img, &limits, &budget)
        .expect("duplicate put should reuse existing blob");
    assert_eq!(dup_snap.sha256, snap.sha256);
    assert_eq!(budget.current_bytes(), img.len());
    assert_eq!(
        dup_store.as_asset_store().budget_guard.reserved_bytes(),
        img.len()
    );
    assert_eq!(
        dup_store
            .get_asset(&snap.sha256)
            .expect("stored asset")
            .as_ptr(),
        orig_ptr
    );

    let inner = dup_store.into_inner();
    assert_eq!(budget.current_bytes(), img.len());
    assert_eq!(inner.budget_guard.reserved_bytes(), img.len());
    drop(inner);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn strict_inventory_reports_malformed_and_stray_asset_entries_without_reading_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();

    let mut writer = WorkspaceAssetStore::new();
    let ref_snap = writer
        .put_asset(&fs, &encode_png_rgba(2, 2), &limits)
        .expect("put referenced png");
    let orphan_snap = writer
        .put_asset(&fs, &encode_png_rgba(3, 2), &limits)
        .expect("put orphan png");
    let expected_orphan = format!("assets/{}.png", orphan_snap.sha256);

    let uppercase_entry = format!("assets/{}.png", "A".repeat(64));
    fs.write_atomic("assets/logo.png", b"renamed")
        .expect("write renamed image");
    fs.write_atomic("assets/notes.txt", b"stray text")
        .expect("write stray file");
    fs.write_atomic(&uppercase_entry, b"uppercase")
        .expect("write uppercase hash");
    fs.write_atomic("assets/sub/nested.png", b"nested")
        .expect("write nested file");

    let mut img_node = node("img.hero", "HeroImage", NodeKind::Image);
    img_node.image_asset = Some(format!("assets/{}.png", ref_snap.sha256));
    let doc = simple_doc(vec![img_node], vec!["img.hero"]);

    let counting_fs = CountingFs::new(&fs);
    let expected_malformed = vec![
        uppercase_entry.clone(),
        "assets/logo.png".to_owned(),
        "assets/notes.txt".to_owned(),
        "assets/sub".to_owned(),
    ];

    let inventory = inspect_asset_inventory(&counting_fs, &doc).expect("inspect inventory");
    assert_eq!(counting_fs.read_calls(), 0);
    assert_eq!(inventory.orphans, vec![expected_orphan.clone()]);
    let malformed_paths: Vec<String> = inventory
        .malformed_entries
        .iter()
        .map(|entry| entry.rel_path.clone())
        .collect();
    assert_eq!(malformed_paths, expected_malformed);

    let mut all_expected = expected_malformed.clone();
    all_expected.push(expected_orphan.clone());
    all_expected.sort();
    let orphans = find_orphan_assets(&counting_fs, &doc).expect("find orphans");
    assert_eq!(counting_fs.read_calls(), 0);
    assert_eq!(orphans, all_expected);

    let budget = RequestMemoryBudget::new(512 * 1024);
    let issues = validate_project_assets_with_budget(&counting_fs, &doc, true, &limits, &budget)
        .expect("validate project assets");
    assert_eq!(counting_fs.read_calls(), 1);
    assert_eq!(issues.len(), 5);
    for path in &expected_malformed {
        assert!(issues.iter().any(|issue| {
            issue.rule == "malformed-asset-filename"
                && issue.severity == LintSeverity::Error
                && issue.file.as_deref() == Some(path.as_str())
        }));
    }
    assert!(issues.iter().any(|issue| {
        issue.rule == "orphan-asset"
            && issue.severity == LintSeverity::Warning
            && issue.file.as_deref() == Some(expected_orphan.as_str())
    }));
}

#[test]
fn load_single_asset_reserves_read_to_end_capacity_and_compacts_buffer() {
    assert_eq!(read_to_end_peak_capacity(1024), Some(2048));

    let limits = strict_asset_limits();
    let raw_dir = tempfile::tempdir().expect("raw tempdir");
    let raw_fs = JailedFs::new(raw_dir.path()).expect("raw jailed fs");
    let raw_path = format!("assets/{}.png", "d".repeat(64));
    raw_fs
        .write_atomic(&raw_path, &vec![0_u8; 1024])
        .expect("write 1024-byte file");

    let counting_fs = CountingFs::new(&raw_fs);
    let small_budget = RequestMemoryBudget::new(1024);
    let err = WorkspaceAssetStore::load_from_fs_with_budget(&counting_fs, &limits, &small_budget)
        .expect_err("read_to_end peak capacity must fail closed before reading bytes");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: 2048,
            max: 1024,
        }
    ));
    assert_eq!(counting_fs.read_calls(), 0);
    assert_eq!(small_budget.current_bytes(), 0);

    let png_dir = tempfile::tempdir().expect("png tempdir");
    let png_fs = JailedFs::new(png_dir.path()).expect("png jailed fs");
    let png = encode_png_rgba(16, 16);
    let mut writer = WorkspaceAssetStore::new();
    let snap = writer.put_asset(&png_fs, &png, &limits).expect("put png");

    let budget = RequestMemoryBudget::default();
    let loaded = WorkspaceAssetStore::load_from_fs_with_budget(&png_fs, &limits, &budget)
        .expect("load valid png");
    let blob = loaded
        .as_asset_store()
        .blobs
        .get(&snap.sha256)
        .expect("loaded blob");
    assert_eq!(blob.capacity(), blob.len());
    assert_eq!(budget.current_bytes(), blob.capacity());
    assert_eq!(
        loaded.as_asset_store().budget_guard.reserved_bytes(),
        blob.capacity()
    );
    drop(loaded);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn strict_project_validation_enforces_module_filenames_and_preserves_lossless_import() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let limits = strict_asset_limits();
    let budget = RequestMemoryBudget::default();

    let mut writer = WorkspaceAssetStore::new();
    let snap = writer
        .put_asset(&fs, &encode_png_rgba(4, 4), &limits)
        .expect("put referenced png");

    let mut img_node = node("img.hero", "HeroImage", NodeKind::Image);
    img_node.source_id = Some(SourceId::new("img.hero").expect("valid source id"));
    img_node.image_asset = Some(format!("assets/{}.png", snap.sha256));
    let doc = simple_doc(vec![img_node], vec!["img.hero"]);

    let bad_modules = &[("components/PrimaryButton.akdesign", ModuleKind::Component)];
    let strict_fn_issues = validate_module_filenames(bad_modules, ValidationMode::StrictAuthoring);
    assert_eq!(strict_fn_issues.len(), 1);
    assert_eq!(strict_fn_issues[0].rule, "module-filename");
    assert_eq!(strict_fn_issues[0].severity, LintSeverity::Error);
    assert_eq!(
        strict_fn_issues[0].file.as_deref(),
        Some("components/PrimaryButton.akdesign")
    );

    let strict_res = validate_project_strict(
        &fs,
        &doc,
        bad_modules,
        ValidationMode::StrictAuthoring,
        false,
        &limits,
        &budget,
    )
    .expect("strict project validation");
    assert!(strict_res.has_errors());
    assert_eq!(strict_res.error_count(), 1);
    assert!(
        strict_res.issues.iter().any(|issue| {
            issue.rule == "module-filename" && issue.severity == LintSeverity::Error
        })
    );

    let strict_err = check_project_strict(
        &fs,
        &doc,
        bad_modules,
        ValidationMode::StrictAuthoring,
        false,
        &limits,
        &budget,
    )
    .expect_err("strict project check must reject non-kebab module filename");
    assert!(matches!(strict_err, DesignError::Validation(_)));

    assert!(validate_module_filenames(bad_modules, ValidationMode::LosslessImport).is_empty());
    let lossless_res = validate_project_strict(
        &fs,
        &doc,
        bad_modules,
        ValidationMode::LosslessImport,
        false,
        &limits,
        &budget,
    )
    .expect("lossless project validation");
    assert!(!lossless_res.has_errors());
    assert!(
        check_project_strict(
            &fs,
            &doc,
            bad_modules,
            ValidationMode::LosslessImport,
            false,
            &limits,
            &budget,
        )
        .is_ok()
    );

    let good_modules = &[("components/primary-button.akdesign", ModuleKind::Component)];
    assert!(
        check_project_strict(
            &fs,
            &doc,
            good_modules,
            ValidationMode::StrictAuthoring,
            false,
            &limits,
            &budget,
        )
        .is_ok()
    );
}

#[test]
fn validation_rejects_node_record_id_mismatch_against_map_key() {
    let limits = DesignLimits::default();

    let mut mismatched = node("card.other", "HeroCard", NodeKind::Frame);
    mismatched.source_id = Some(SourceId::new("card.root").expect("valid source id"));
    let mut doc = simple_doc(vec![], vec!["card.root"]);
    doc.nodes.insert(NodeId::new("card.root"), mismatched);

    assert!(matches!(
        validate_document(&doc, ValidationMode::StrictAuthoring, &limits),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        validate_document(&doc, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        check_document(&doc, ValidationMode::StrictAuthoring, &limits),
        Err(DesignError::Validation(_))
    ));
    assert!(matches!(
        check_document(&doc, ValidationMode::LosslessImport, &limits),
        Err(DesignError::Validation(_))
    ));

    let mut source_mismatch = node("card.root", "HeroCard", NodeKind::Frame);
    source_mismatch.source_id = Some(SourceId::new("card.other").expect("valid source id"));
    let source_mismatch_doc = simple_doc(vec![source_mismatch], vec!["card.root"]);
    let strict_issues = validate_document(
        &source_mismatch_doc,
        ValidationMode::StrictAuthoring,
        &limits,
    )
    .expect("strict validation should report source-id-mismatch");
    assert!(strict_issues.iter().any(|issue| {
        issue.rule == "source-id-mismatch"
            && issue.severity == LintSeverity::Error
            && issue.node_id.as_deref() == Some("card.root")
    }));

    let mut matching = node("card.root", "HeroCard", NodeKind::Frame);
    matching.source_id = Some(SourceId::new("card.root").expect("valid source id"));
    let matching_doc = simple_doc(vec![matching], vec!["card.root"]);
    assert!(check_document(&matching_doc, ValidationMode::StrictAuthoring, &limits).is_ok());
}

#[test]
fn caller_image_edge_above_hard_cap_still_enforces_8192_ceiling() {
    let png_8193 = crafted_png_header(8_193, 1);
    let high_edge_limits = DesignLimits {
        max_image_edge: 16_384,
        ..strict_asset_limits()
    };
    let ceiling_err = verify_image_bytes(&png_8193, None, &high_edge_limits)
        .expect_err("caller max_image_edge above 8192 must still enforce hard cap");
    assert!(matches!(
        ceiling_err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 8_193,
            max: 8_192,
        }
    ));

    let png_65 = crafted_png_header(65, 1);
    let low_edge_limits = DesignLimits {
        max_image_edge: 64,
        ..strict_asset_limits()
    };
    let low_err = verify_image_bytes(&png_65, None, &low_edge_limits)
        .expect_err("caller max_image_edge below 8192 must still be enforced");
    assert!(matches!(
        low_err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 65,
            max: 64,
        }
    ));
}
