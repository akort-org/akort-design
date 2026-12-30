use akort_design::assets::{
    ValidationMode, WorkspaceAssetStore, check_document, check_project_strict, find_orphan_assets,
    find_orphan_assets_in_store, inspect_asset_inventory, is_placeholder_name,
    is_valid_kebab_filename, is_valid_pascal_case, strict_asset_limits, validate_document,
    validate_filename, validate_module_filenames, validate_project_assets,
    validate_project_assets_with_budget, validate_project_strict, verify_image_bytes,
};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    ImageScaleMode, LintSeverity, ModuleKind, NodeId, NodeKind, PageMeta, Paint, PaintKind,
    SharedStyle, SourceId, VariableCollection, VariableDef, VariableType,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};

use crate::common::{CountingFs, encode_png_rgba, node, simple_doc};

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
            rotation: 0.0,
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
        background_token: None,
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
