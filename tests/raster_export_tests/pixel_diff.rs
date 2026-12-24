use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, BlendMode, ColorRgba, DiffOptions, GradientStop, NodeId, NodeKind, Paint,
    PaintKind, ResolvedView, RgbaImage, Transform2D,
};
use akort_design::limits::{MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, ReservationHandle};
use akort_design::raster::{
    DefaultPixelComparator, DiffBounds, RasterOptions, Rasterizer, RequestMemoryBudget,
    diff_rgba_with_bounds, diff_rgba_with_budget,
};
use akort_design::traits::PixelComparator;

use crate::common::{MockAssets, MockIcons, MockTextShaper, make_node, pixel_at};

#[test]
fn pixel_diff_exact_zero_tolerance_catches_1lsb_alpha() {
    let w = 16;
    let h = 16;
    let base = vec![120_u8; (w * h * 4) as usize];
    let a = RgbaImage {
        width: w,
        height: h,
        pixels: base.clone(),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let mut b_pixels = base;
    let target_idx = ((3 * w + 4) * 4) as usize;
    b_pixels[target_idx + 3] = 119;
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let cmp = DefaultPixelComparator;
    let identical = cmp
        .diff_rgba(
            &a,
            &a,
            DiffOptions {
                threshold: 0.0,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("identical diff");
    assert_eq!(identical.changed_pixels, 0);
    assert_eq!(identical.ssim, 1.0);

    let budget = RequestMemoryBudget::default();
    let (report, bounds) = diff_rgba_with_bounds(
        &a,
        &b,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: true,
        },
        &budget,
    )
    .expect("exact diff");

    assert_eq!(report.changed_pixels, 1);
    assert_eq!(
        bounds,
        Some(DiffBounds {
            min_x: 4,
            min_y: 3,
            max_x: 4,
            max_y: 3,
        })
    );
    let diff_png = report.diff_png.as_deref().expect("diff png present");
    assert!(diff_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let reserved = report.budget_guard.reserved_bytes();
    assert!(reserved >= diff_png.len());
    assert_eq!(budget.current_bytes(), reserved);
    drop(report);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn pixel_diff_perceptual_yiq_aa_and_ssim() {
    let w = 16_u32;
    let h = 16_u32;
    let mut a_px = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let val = if x < 7 {
                0_u8
            } else if x == 7 {
                120_u8
            } else {
                255_u8
            };
            a_px[idx..idx + 4].copy_from_slice(&[val, val, val, 255]);
        }
    }
    let mut b_px = a_px.clone();
    let aa_idx = ((8 * w + 7) * 4) as usize;
    b_px[aa_idx..aa_idx + 4].copy_from_slice(&[200, 200, 200, 255]);

    let a = RgbaImage {
        width: w,
        height: h,
        pixels: a_px,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_px,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let cmp = DefaultPixelComparator;
    let with_aa_ignored = cmp
        .diff_rgba(
            &a,
            &b,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: true,
                include_diff_image: true,
            },
        )
        .expect("aa ignored diff");
    assert_eq!(with_aa_ignored.changed_pixels, 0);
    assert!(with_aa_ignored.ssim > 0.95);

    let without_aa_ignored = cmp
        .diff_rgba(
            &a,
            &b,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("aa not ignored diff");
    assert_eq!(without_aa_ignored.changed_pixels, 1);

    let black_5x5 = RgbaImage {
        width: 5,
        height: 5,
        pixels: [0_u8, 0, 0, 255].repeat(25),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let white_5x5 = RgbaImage {
        width: 5,
        height: 5,
        pixels: [255_u8, 255, 255, 255].repeat(25),
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };
    let inv_report = cmp
        .diff_rgba(
            &black_5x5,
            &white_5x5,
            DiffOptions {
                threshold: 0.1,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("small image ssim");
    assert_eq!(inv_report.changed_pixels, 25);
    assert!(inv_report.ssim < 0.5);
}

#[test]
fn f49_pixel_diff_white_alpha_blending_and_complete_window_ssim() {
    let w = 16_u32;
    let h = 16_u32;
    let pixel_count = (w * h) as usize;

    let white_opaque = RgbaImage {
        width: w,
        height: h,
        pixels: vec![255_u8; pixel_count * 4],
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let mut transparent_pixels = Vec::with_capacity(pixel_count * 4);
    for i in 0..pixel_count {
        if i.is_multiple_of(2) {
            transparent_pixels.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            transparent_pixels.extend_from_slice(&[42, 180, 99, 0]);
        }
    }
    let transparent = RgbaImage {
        width: w,
        height: h,
        pixels: transparent_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let cmp = DefaultPixelComparator;
    for threshold in [0.1_f32, 0.0_f32] {
        let report = cmp
            .diff_rgba(
                &white_opaque,
                &transparent,
                DiffOptions {
                    threshold,
                    ignore_aa: true,
                    include_diff_image: false,
                },
            )
            .expect("white vs transparent diff");
        assert_eq!(
            report.changed_pixels, 0,
            "transparent over white must match opaque white at threshold={threshold}"
        );
        assert!(
            (report.ssim - 1.0).abs() < 1e-12,
            "expected SSIM == 1.0 at threshold={threshold}, got {}",
            report.ssim
        );
    }

    let mut corner_black_pixels = vec![255_u8; pixel_count * 4];
    corner_black_pixels[0] = 0;
    corner_black_pixels[1] = 0;
    corner_black_pixels[2] = 0;
    corner_black_pixels[3] = 255;
    let corner_black = RgbaImage {
        width: w,
        height: h,
        pixels: corner_black_pixels,
        budget_guard: akort_design::limits::ReservationHandle::default(),
    };

    let corner_report = cmp
        .diff_rgba(
            &white_opaque,
            &corner_black,
            DiffOptions {
                threshold: 0.0,
                ignore_aa: false,
                include_diff_image: false,
            },
        )
        .expect("single corner black pixel diff");
    assert_eq!(corner_report.changed_pixels, 1);

    let n = 121.0_f64;
    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);
    let mu_a = 255.0_f64;
    let mu_b = (120.0 * 255.0) / n;
    let var_b = (120.0 * 255.0 * 255.0) / n - mu_b * mu_b;
    let ssim_corner =
        ((2.0 * mu_a * mu_b + c1) * c2) / ((mu_a * mu_a + mu_b * mu_b + c1) * (var_b + c2));
    let expected_ssim = (35.0 + ssim_corner) / 36.0;

    assert!(
        (corner_report.ssim - expected_ssim).abs() < 1e-9,
        "expected complete 11x11 36-window SSIM {expected_ssim:.12}, got {:.12}",
        corner_report.ssim
    );
}

#[test]
fn f50_pixel_diff_rejects_images_exceeding_128mib_or_max_edge() {
    let budget = RequestMemoryBudget::default();

    let wide = RgbaImage {
        width: MAX_IMAGE_EDGE + 1,
        height: 1,
        pixels: Vec::new(),
        budget_guard: ReservationHandle::default(),
    };
    let edge_err = diff_rgba_with_bounds(&wide, &wide, DiffOptions::default(), &budget)
        .expect_err("width > MAX_IMAGE_EDGE must be rejected");
    assert!(matches!(
        edge_err,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE",
            ..
        }
    ));

    let oversized = RgbaImage {
        width: 8192,
        height: 4097,
        pixels: Vec::new(),
        budget_guard: ReservationHandle::default(),
    };
    const { assert!(8192 * 4097 * 4 > MAX_IMAGE_DECODED_BYTES) };
    let bytes_err = diff_rgba_with_bounds(&oversized, &oversized, DiffOptions::default(), &budget)
        .expect_err(
            "RGBA dimensions over 128 MiB must be rejected before checking pixels or allocating",
        );
    assert!(matches!(
        bytes_err,
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            ..
        }
    ));
    assert_eq!(budget.current_bytes(), 0);
    assert_eq!(budget.peak_bytes(), 0);
}

#[test]
fn f66_diff_output_allocation_budget_and_gradient_pixel_accuracy() {
    let bytes = 32 * 32 * 4;
    let img = RgbaImage {
        width: 32,
        height: 32,
        pixels: vec![128_u8; bytes],
        budget_guard: ReservationHandle::default(),
    };
    let tight_budget = RequestMemoryBudget::new(2 * bytes + 1024);
    let report = diff_rgba_with_budget(
        &img,
        &img,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: false,
        },
        &tight_budget,
    )
    .expect("include_diff_image=false fits 2*bytes + margin");
    assert_eq!(report.changed_pixels, 0);
    drop(report);
    assert_eq!(tight_budget.current_bytes(), 0);

    let diff_err = diff_rgba_with_budget(
        &img,
        &img,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: true,
        },
        &tight_budget,
    )
    .expect_err("include_diff_image=true must fail when budget cannot fit diff_pixels");
    assert!(matches!(
        diff_err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    assert_eq!(tight_budget.current_bytes(), 0);

    let shaper = MockTextShaper::new();
    let assets = MockAssets::new();
    let icons = MockIcons;
    let resolved = ResolvedView::default();
    let stops = vec![
        GradientStop {
            position: 0.0,
            color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
        GradientStop {
            position: 1.0,
            color: ColorRgba::new(0.0, 0.0, 1.0, 1.0),
            token_ref: None,
        },
    ];
    let render_grad = |kind: PaintKind| {
        let mut doc = AkDesignDocument::default();
        let mut rect = make_node("g", NodeKind::Rectangle, 0.0, 0.0, 64.0, 64.0);
        rect.fills.push(Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind,
        });
        doc.nodes.insert(rect.id.clone(), rect);
        Rasterizer::new(&doc, &resolved, &assets, &shaper, &icons)
            .render_node(&NodeId::new("g"), &RasterOptions::default())
            .expect("render gradient")
    };

    let lin = render_grad(PaintKind::GradientLinear {
        stops: stops.clone(),
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    });
    let lin_left = pixel_at(&lin.image, 2, 32);
    let lin_mid = pixel_at(&lin.image, 32, 32);
    let lin_right = pixel_at(&lin.image, 61, 32);
    assert!(lin_left[0] > 230 && lin_left[2] < 25 && lin_left[3] == 255);
    assert!(lin_mid[0] > 105 && lin_mid[0] < 150 && lin_mid[2] > 105 && lin_mid[2] < 150);
    assert!(lin_right[2] > 230 && lin_right[0] < 25 && lin_right[3] == 255);

    let rad = render_grad(PaintKind::GradientRadial {
        stops: stops.clone(),
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    });
    let rad_center = pixel_at(&rad.image, 32, 32);
    let rad_mid = pixel_at(&rad.image, 48, 32);
    let rad_corner = pixel_at(&rad.image, 2, 2);
    assert!(rad_center[0] > 230 && rad_center[2] < 25);
    assert!(rad_mid[0] > 80 && rad_mid[2] > 80);
    assert!(rad_corner[2] > 230 && rad_corner[0] < 25);

    let ang = render_grad(PaintKind::GradientAngular {
        stops: stops.clone(),
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    });
    let ang_start = pixel_at(&ang.image, 60, 32);
    let ang_half = pixel_at(&ang.image, 4, 32);
    let ang_end = pixel_at(&ang.image, 60, 30);
    assert!(ang_start[0] > 235 && ang_start[2] < 20);
    assert!(ang_half[0] > 105 && ang_half[0] < 150 && ang_half[2] > 105 && ang_half[2] < 150);
    assert!(ang_end[2] > 235 && ang_end[0] < 20);

    let dia = render_grad(PaintKind::GradientDiamond {
        stops,
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    });
    let dia_center = pixel_at(&dia.image, 32, 32);
    let dia_mid = pixel_at(&dia.image, 48, 32);
    let dia_corner = pixel_at(&dia.image, 2, 2);
    assert!(dia_center[0] > 235 && dia_center[2] < 20);
    assert!(dia_mid[0] > 100 && dia_mid[0] < 150 && dia_mid[2] > 100 && dia_mid[2] < 155);
    assert_eq!(dia_corner, [0, 0, 255, 255]);
}

#[test]
fn f104_pixel_diff_yiq_and_multistrip_ssim_match_python_order() {
    let w = 24_u32;
    let h = 140_u32;
    let mut a_px = vec![0_u8; (w * h * 4) as usize];
    let mut b_px = vec![0_u8; (w * h * 4) as usize];

    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let r1 = ((x * 11 + y * 3) & 0xFF) as u8;
            let g1 = ((x * 5 + y * 7) & 0xFF) as u8;
            let b1 = ((x * 13 + y * 2) & 0xFF) as u8;
            let a1 = if !(x + y).is_multiple_of(3) {
                255_u8
            } else {
                (64 + ((x * 17 + y * 9) % 191)) as u8
            };
            a_px[idx..idx + 4].copy_from_slice(&[r1, g1, b1, a1]);
            if (x + y).is_multiple_of(5) {
                let r2 = r1.wrapping_add(40);
                let g2 = g1.wrapping_add(20);
                let b2 = b1.wrapping_add(15);
                let a2 = if a1 == 255 {
                    255
                } else {
                    a1.saturating_sub(32)
                };
                b_px[idx..idx + 4].copy_from_slice(&[r2, g2, b2, a2]);
            } else {
                b_px[idx..idx + 4].copy_from_slice(&[r1, g1, b1, a1]);
            }
        }
    }

    let a = RgbaImage {
        width: w,
        height: h,
        pixels: a_px,
        budget_guard: ReservationHandle::default(),
    };
    let b = RgbaImage {
        width: w,
        height: h,
        pixels: b_px,
        budget_guard: ReservationHandle::default(),
    };

    let expected_ssim = 0.908_632_785_429_613_7_f64;
    let budget = RequestMemoryBudget::default();

    let (report, _) = diff_rgba_with_bounds(
        &a,
        &b,
        DiffOptions {
            threshold: 0.1,
            ignore_aa: false,
            include_diff_image: false,
        },
        &budget,
    )
    .expect("perceptual multistrip diff");
    assert_eq!(report.changed_pixels, 608);
    assert!(report.ssim > 0.0 && report.ssim < 1.0);
    assert!(
        (report.ssim - expected_ssim).abs() < 1e-12,
        "expected golden Python compare.py SSIM {expected_ssim:.15}, got {:.15}",
        report.ssim
    );

    let (exact_report, _) = diff_rgba_with_bounds(
        &a,
        &b,
        DiffOptions {
            threshold: 0.0,
            ignore_aa: false,
            include_diff_image: false,
        },
        &budget,
    )
    .expect("exact multistrip diff");
    assert_eq!(exact_report.changed_pixels, 672);
    assert!((exact_report.ssim - expected_ssim).abs() < 1e-12);
    assert_eq!(budget.current_bytes(), 0);
}
