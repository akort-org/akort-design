use akort_design::assets::{
    RECOMMENDED_MAX_IMAGE_DECODED_BYTES, WorkspaceAssetStore, canonical_assets_digest,
    collect_asset_references, find_orphan_assets, strict_asset_limits, validate_project_assets,
    validate_project_assets_with_budget, verify_image_bytes, verify_image_bytes_with_budget,
};
use akort_design::error::DesignError;
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AssetStore, ImageScaleMode, InstanceOverride, LintSeverity, NodeKind, OverrideValue, Paint,
    PaintKind, SharedStyle, Stroke,
};
use akort_design::limits::{
    DesignLimits, ImageDecodeFormat, RequestMemoryBudget, estimate_image_decode_total_bytes,
};
use akort_design::traits::AssetLookup;

use crate::common::{
    crafted_png_header, crafted_progressive_jpeg_header, crafted_vp8x_alpha_webp_header,
    encode_jpeg_rgb, encode_png_rgb16_with_trns, encode_png_rgba, encode_png_rgba16,
    encode_webp_rgb, encode_webp_rgba, node, simple_doc,
};

#[test]
fn image_limits_roundtrip_and_sha_mismatch() {
    let limits = strict_asset_limits();
    assert_eq!(
        limits.max_image_decoded_bytes,
        RECOMMENDED_MAX_IMAGE_DECODED_BYTES
    );

    let wide_png = crafted_png_header(17_000, 1);
    let err = verify_image_bytes(&wide_png, None, &limits).expect_err("17000px width must fail");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 17_000,
            ..
        }
    ));

    let bomb_png = crafted_png_header(8_192, 8_192);
    let err = verify_image_bytes(&bomb_png, None, &limits)
        .expect_err("8192x8192 fits after a 2x reduction but the header-only file is truncated");
    assert!(matches!(err, DesignError::Validation(_)), "{err}");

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
fn oversized_images_that_cannot_be_reduced_are_still_rejected() {
    let limits = strict_asset_limits();
    let mut adam7 = crafted_png_header(8_192, 8_192);
    adam7[28] = 1;
    let crc = crc32fast::hash(&adam7[12..29]);
    adam7[29..33].copy_from_slice(&crc.to_be_bytes());

    let bombs = [
        ("adam7 png", adam7),
        ("jpeg", crafted_progressive_jpeg_header(8_192, 8_192)),
        ("webp", crafted_vp8x_alpha_webp_header(8_192, 8_192, true)),
    ];
    for (name, bytes) in bombs {
        let err = verify_image_bytes(&bytes, None, &limits).expect_err(name);
        assert!(
            matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "max_image_decoded_bytes",
                    actual: 268_435_456,
                    max: 134_217_728,
                }
            ),
            "{name}: {err}"
        );
    }

    let err = verify_image_bytes(&crafted_png_header(16_385, 16_385), None, &limits)
        .expect_err("an edge over 16384 must fail even when a reduction would fit");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "max_image_edge",
            actual: 16_385,
            max: 16_384,
        }
    ));

    let hopeless = DesignLimits {
        max_image_decoded_bytes: 3,
        ..limits
    };
    let err = verify_image_bytes(&encode_png_rgba(16, 16), None, &hopeless)
        .expect_err("not even one RGBA8 pixel fits in 3 bytes");
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            actual: 1_024,
            max: 3,
        }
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
            rotation: 0.0,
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
                rotation: 0.0,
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
                rotation: 0.0,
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
                    rotation: 0.0,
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
    let streamed = verify_image_bytes(&png16, None, &tight_limits)
        .expect("RGBA16 PNG over the native cap is streamed because its RGBA8 output fits");
    assert_eq!((streamed.width, streamed.height), (Some(16), Some(16)));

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
    let streamed = verify_image_bytes(&png_rgb16_trns, None, &rgb16_limits)
        .expect("RGB16 + tRNS PNG over the native cap is streamed because its RGBA8 output fits");
    assert_eq!((streamed.width, streamed.height), (Some(16), Some(16)));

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
