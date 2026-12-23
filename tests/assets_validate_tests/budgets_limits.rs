use akort_design::assets::store::read_to_end_peak_capacity;
use akort_design::assets::{
    RECOMMENDED_MAX_IMAGE_DECODED_BYTES, ValidationMode, WorkspaceAssetStore, strict_asset_limits,
    validate_document, validate_project_assets, verify_image_bytes, verify_image_bytes_with_budget,
};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{ColorRgba, NodeId, NodeKind, Paint, PaintKind};
use akort_design::limits::{
    DesignLimits, HARD_MAX_AST_DEPTH, HARD_MAX_IMAGE_DECODED_BYTES, HARD_MAX_IMAGE_EDGE,
    ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_ENCODED_BYTES, RequestMemoryBudget,
    estimate_image_decode_total_bytes,
};
use akort_design::traits::AssetLookup;
use sha2::{Digest, Sha256};

use crate::common::{
    CountingFs, crafted_png_header, crafted_progressive_jpeg_header,
    crafted_vp8x_alpha_webp_header, encode_jpeg_rgb, encode_png_rgba, encode_webp_rgba, node,
    simple_doc,
};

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
fn caller_image_edge_above_hard_cap_still_enforces_16384_ceiling() {
    let png_16385 = crafted_png_header(16_385, 1);
    let high_edge_limits = DesignLimits {
        max_image_edge: 32_768,
        ..strict_asset_limits()
    };
    let ceiling_err = verify_image_bytes(&png_16385, None, &high_edge_limits)
        .expect_err("caller max_image_edge above 16384 must still enforce hard cap");
    assert!(matches!(
        ceiling_err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 16_385,
            max: 16_384,
        }
    ));

    let png_65 = crafted_png_header(65, 1);
    let low_edge_limits = DesignLimits {
        max_image_edge: 64,
        ..strict_asset_limits()
    };
    let low_err = verify_image_bytes(&png_65, None, &low_edge_limits)
        .expect_err("caller max_image_edge below 16384 must still be enforced");
    assert!(matches!(
        low_err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 65,
            max: 64,
        }
    ));
}

#[test]
fn validate_document_and_assets_clamp_to_hard_ceilings() {
    let chain_len = HARD_MAX_AST_DEPTH + 1;
    let mut nodes = Vec::with_capacity(chain_len);
    for i in 0..chain_len {
        let id = format!("n{i}");
        let mut n = node(&id, &format!("Node{i}"), NodeKind::Frame);
        if i > 0 {
            n.parent = Some(NodeId::new(format!("n{}", i - 1)));
        }
        if i + 1 < chain_len {
            n.children.push(NodeId::new(format!("n{}", i + 1)));
        }
        nodes.push(n);
    }
    let deep_doc = simple_doc(nodes, vec!["n0"]);
    let high_depth_limits = DesignLimits {
        max_ast_depth: HARD_MAX_AST_DEPTH + 64,
        ..DesignLimits::large_file()
    };
    assert!(matches!(
        validate_document(&deep_doc, ValidationMode::LosslessImport, &high_depth_limits),
        Err(DesignError::LimitExceeded { limit: "max_ast_depth", actual, max })
            if actual == chain_len as u64 && max == HARD_MAX_AST_DEPTH as u64
    ));

    let over_hard_image_limits = DesignLimits {
        max_image_edge: 32_768,
        max_image_decoded_bytes: 512 * 1024 * 1024,
        ..DesignLimits::large_file()
    };
    let png_16385 = crafted_png_header(16_385, 1);
    // Interlaced, because an oversized non-interlaced PNG is reduced instead of rejected.
    let mut bomb_png = crafted_png_header(8_192, 8_192);
    bomb_png[28] = 1;
    let crc = crc32fast::hash(&bomb_png[12..29]);
    bomb_png[29..33].copy_from_slice(&crc.to_be_bytes());
    let cases = [
        (
            "img.edge",
            &png_16385,
            "max_image_edge",
            16_385_u64,
            u64::from(HARD_MAX_IMAGE_EDGE),
        ),
        (
            "img.bomb",
            &bomb_png,
            "max_image_decoded_bytes",
            268_435_456_u64,
            HARD_MAX_IMAGE_DECODED_BYTES as u64,
        ),
    ];
    for (id, bytes, expected_limit, expected_actual, expected_max) in cases {
        assert!(matches!(
            verify_image_bytes(bytes, None, &over_hard_image_limits),
            Err(DesignError::LimitExceeded { limit, actual, max })
                if limit == expected_limit && actual == expected_actual && max == expected_max
        ));
        let dir = tempfile::tempdir().expect("tempdir");
        let fs = JailedFs::new(dir.path()).expect("jailed fs");
        let hash = hex::encode(Sha256::digest(bytes));
        fs.write_atomic(&format!("assets/{hash}.png"), bytes)
            .expect("write png header");
        let mut img = node(id, "HardCapImage", NodeKind::Image);
        img.image_asset = Some(format!("assets/{hash}.png"));
        let doc = simple_doc(vec![img], vec![id]);
        assert!(matches!(
            validate_project_assets(&fs, &doc, false, &over_hard_image_limits),
            Err(DesignError::LimitExceeded { limit, actual, max })
                if limit == expected_limit && actual == expected_actual && max == expected_max
        ));
    }
}
