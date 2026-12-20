#![forbid(unsafe_code)]

use akort_design::assets::{
    RECOMMENDED_MAX_IMAGE_DECODED_BYTES, ValidationMode, WorkspaceAssetStore,
    canonical_assets_digest, check_document, find_orphan_assets, find_orphan_assets_in_store,
    is_placeholder_name, is_valid_kebab_filename, is_valid_pascal_case, strict_asset_limits,
    validate_document, validate_filename, validate_project_assets, verify_image_bytes,
};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, ImageScaleMode, LintSeverity, ModuleKind, NodeId,
    NodeKind, NodeRecord, PageMeta, Paint, PaintKind, SharedStyle, SourceId, VariableCollection,
    VariableDef, VariableType,
};
use akort_design::limits::DesignLimits;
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
    mid.children.push(NodeId::new("leaf"));
    let leaf = node("leaf", "Leaf", NodeKind::Rectangle);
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
