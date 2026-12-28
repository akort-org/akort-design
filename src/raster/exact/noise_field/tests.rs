use super::*;

#[test]
fn switch_is_on_by_default_and_scoped_guard_restores() {
    const { assert!(DRAW_NOISE_AND_TEXTURE) };
    assert!(noise_and_texture_enabled());
    let inside = with_noise_and_texture_enabled(false, || {
        assert!(!noise_and_texture_enabled());
        with_noise_and_texture_enabled(true, || {
            assert!(noise_and_texture_enabled());
            42
        })
    });
    assert_eq!(inside, 42);
    assert!(noise_and_texture_enabled());
}

#[test]
fn seed_law_matches_lead_check_and_handles_large_seeds_above_2_24() {
    // Verify exact CPU FMA matches IEEE f32::mul_add bit-for-bit on SPEC values and edge cases.
    for &(a, b, c) in &[
        (0.0_f32, 91.3458, 12.345),
        (1.0, 91.3458, 69.468),
        (100.0, 91.3458, 126.591),
        (2133.0, 91.3458, 12.345),
        (16_777_216.0, 91.3458, 12.345),
        (1.000_000_1, 1.000_000_1, -1.0),
    ] {
        assert_eq!(
            fma_cpu_f32(a, b, c).to_bits(),
            a.mul_add(b, c).to_bits(),
            "fma_cpu_f32 mismatch for ({a}, {b}, {c})"
        );
    }

    // Verify lead_check.py values for seed 2133, layer 0 on both Variant A and Variant B.
    let a = seed_layer_params(2133, 0, ReferenceSineVariant::OneStepCycleReduction);
    let b = seed_layer_params(2133, 0, ReferenceSineVariant::Exact);
    assert!((a.h - 0.406).abs() < 0.001, "variant A H={}", a.h);
    assert!((a.h1 - 0.789).abs() < 0.001, "variant A h1={}", a.h1);
    assert!((a.h2 - 0.367).abs() < 0.001, "variant A h2={}", a.h2);
    assert!((b.h - 0.699).abs() < 0.001, "variant B H={}", b.h);
    assert!((b.h1 - 0.775).abs() < 0.001, "variant B h1={}", b.h1);
    assert!((b.h2 - 0.234).abs() < 0.001, "variant B h2={}", b.h2);

    // Reference sine matches f64 math within 0-1 ULP across both variants.
    let inv_tau = f32::from_bits(0x3e22_f983);
    for &theta in &[
        0.0_f32, 12.345, 69.468, 126.591, 254.7, 433.2, 194_852.94, 1.0e7,
    ] {
        let got_b = reference_sine(theta, ReferenceSineVariant::Exact);
        let want_b = f64::from(theta).sin() as f32;
        assert!(
            got_b.to_bits().abs_diff(want_b.to_bits()) <= 1,
            "variant B mismatch at {theta}: got={got_b} want={want_b}"
        );
        let turns = theta * inv_tau;
        let frac = turns - turns.floor();
        let got_a = reference_sine(theta, ReferenceSineVariant::OneStepCycleReduction);
        let want_a = (std::f64::consts::TAU * f64::from(frac)).sin() as f32;
        assert!(
            got_a.to_bits().abs_diff(want_a.to_bits()) <= 1,
            "variant A mismatch at {theta}: got={got_a} want={want_a}"
        );
    }

    // Above 2^24: S = seed + ch rounds in f32 (S=2^24 and S=2^24+1 collide), stays finite and deterministic.
    let hi = NoiseGradientSource::for_seed(MAX_EXACT_SEED_F32 as u32);
    assert_eq!(hi.params[0], hi.params[1]);
    let max_seed = NoiseGradientSource::for_seed(u32::MAX);
    for ch in &max_seed.params {
        for oct in ch {
            assert!(oct.iter().all(|v| v.is_finite()));
        }
    }

    let diag = noise_approximated_diag("noise effect", None);
    assert_eq!(diag.code, "NoiseEffectApproximated");
    assert!(diag.message.contains("Figma's formula"));

    // Variant C (RTX 4090 MUFU.SIN) is default, odd bit-for-bit, finite, and zero once turns >= 2^23.
    assert_eq!(DEFAULT_REFERENCE_SINE, ReferenceSineVariant::Rtx4090Mufu);
    assert_eq!(rtx4090_sin::mufu_sin_rtx4090(0.0).to_bits(), 0);
    assert_eq!(
        rtx4090_sin::mufu_sin_rtx4090(-0.0).to_bits(),
        (-0.0_f32).to_bits()
    );
    for &theta in &[1.0e-7_f32, 0.5, 12.345, 69.468, 126.591, 194_852.94, 1.0e7] {
        let pos = rtx4090_sin::mufu_sin_rtx4090(theta);
        let neg = rtx4090_sin::mufu_sin_rtx4090(-theta);
        assert_eq!(pos.to_bits(), (-neg).to_bits(), "odd symmetry at {theta}");
        assert!(pos.is_finite() && pos.abs() <= 1.0);
    }
    // At theta = 6.0e7, turns = theta / (2*pi) > 2^23, so fract(turns) = 0 and MUFU.SIN returns 0.
    assert_eq!(rtx4090_sin::mufu_sin_rtx4090(6.0e7_f32), 0.0);
    let c0 = seed_layer_params(0, 0, ReferenceSineVariant::Rtx4090Mufu);
    assert!(
        c0.h >= 0.0 && c0.h < 1.0 && c0.h1 >= 0.0 && c0.h1 < 1.0 && c0.h2 >= 0.0 && c0.h2 < 1.0
    );
}

#[test]
fn formula_gradients_are_unit_origin_is_diag_and_non_periodic() {
    let src = NoiseGradientSource::for_seed(0);
    assert_eq!(src.grad(0, 0, CH_R, 0), normalize_exact(-1.0, -1.0));
    // Must not wrap modulo 128 like the old placeholder table did.
    assert_ne!(src.grad(1, 0, CH_R, 0), src.grad(129, 0, CH_R, 0));
    assert_ne!(src.grad(0, 1, CH_R, 0), src.grad(0, 129, CH_R, 0));
    for ch in 0..NOISE_CHANNELS as u32 {
        for oct in 0..NOISE_OCTAVES as u32 {
            for j in [-1024, -130, -1, 0, 1, 63, 129, 1024] {
                for i in [-1024, -130, -1, 0, 1, 63, 129, 1024] {
                    let [gx, gy] = src.grad(i, j, ch, oct);
                    let len = (gx * gx + gy * gy).sqrt();
                    assert!(
                        (len - 1.0).abs() < 1e-6,
                        "non-unit grad at ({i},{j},{ch},{oct}): {len}"
                    );
                }
            }
        }
    }
}

#[test]
fn portable_fma_and_sin_match_double_precision_closely() {
    let mut max_sin_err = 0.0_f64;
    for k in -2000..=2000 {
        let x = (k as f32) * 3.17;
        let got = f64::from(sin_exact_f32(x));
        let want = f64::from(x).sin();
        max_sin_err = max_sin_err.max((got - want).abs());
    }
    assert!(
        max_sin_err < 2.0e-7,
        "sin_exact_f32 error too large: {max_sin_err:.3e}"
    );
    // Exact FMA check on large lattice coordinates (N2/N3 range) with Figma's 5-decimal pi literal.
    #[allow(clippy::approx_constant)]
    let pi = 3.14159_f32;
    let inv_pi = 1.0_f32 / pi;
    for &(i, j) in &[(1024, 528), (-768, 1024), (528, -1024)] {
        let xf = i as f32;
        let yf = j as f32;
        let dt_got = fma_exact_f32(12.9898_f32, xf, 78.233_f32 * yf);
        let dt_ref = (f64::from(12.9898_f32) * f64::from(xf) + f64::from(78.233_f32 * yf)) as f32;
        assert_eq!(dt_got.to_bits(), dt_ref.to_bits());
        let q = (dt_got * inv_pi).floor();
        let sn_got = fma_exact_f32(-pi, q, dt_got);
        let sn_ref = (f64::from(dt_got) - f64::from(pi) * f64::from(q)) as f32;
        assert_eq!(sn_got.to_bits(), sn_ref.to_bits());
    }
}

#[test]
fn perlin_vanishes_at_integer_lattice_points_and_stays_bounded() {
    let src = NoiseGradientSource::for_seed(0);
    for ch in 0..NOISE_CHANNELS as u32 {
        for j in -4..=4 {
            for i in -4..=4 {
                assert_eq!(perlin_3oct(&src, i as f32, j as f32, ch), 0.0);
                assert_eq!(noise_channel(&src, i as f32, j as f32, ch), 0.5);
            }
        }
    }
    let mut max_abs = 0.0_f32;
    for y in -40..=40 {
        for x in -40..=40 {
            let v = perlin_3oct(&src, x as f32 * 0.13, y as f32 * 0.17, CH_R);
            assert!(v.is_finite());
            max_abs = max_abs.max(v.abs());
        }
    }
    assert!(max_abs > 0.3 && max_abs < TEXTURE_REACH_FACTOR as f32);
}

#[test]
fn coord_map_is_translation_invariant_like_nz_twin() {
    let translate = |x, y| Transform2D {
        m02: x,
        m12: y,
        ..Transform2D::identity()
    };
    let base = NoiseCoordMap::new(translate(40.0, 80.0), [96.0, 96.0], [8.0, 8.0]).unwrap();
    let twin = NoiseCoordMap::new(translate(1240.0, 880.0), [96.0, 96.0], [8.0, 8.0]).unwrap();
    for ly in 0..16 {
        for lx in 0..16 {
            for pass in 0..PASS_COUNT {
                let off = canvas_sample_offset(pass);
                let uv_base = base.sample_uv([40 + lx, 80 + ly], off);
                let uv_twin = twin.sample_uv([1240 + lx, 880 + ly], off);
                assert_eq!(uv_base.map(f32::to_bits), uv_twin.map(f32::to_bits));
            }
        }
    }
    assert!(NoiseCoordMap::new(Transform2D::identity(), [10.0, 10.0], [0.0, 2.0]).is_none());
    assert!(NoiseCoordMap::new(Transform2D::identity(), [10.0, 10.0], [-1.0, 2.0]).is_none());
    assert!(NoiseCoordMap::new(Transform2D::identity(), [10.0, 10.0], [f32::NAN, 2.0]).is_none());
}

#[test]
fn thresholds_obey_duo_mono_identity_and_density_monotonicity() {
    let src = NoiseGradientSource::for_seed(0);
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);
    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let mono = NoiseEvalParams {
        kind: NoiseKind::Monotone,
        density: 0.5,
        color: black,
        secondary_color: red,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    };
    let duo = NoiseEvalParams {
        kind: NoiseKind::Duotone,
        ..mono
    };
    let mono_low = NoiseEvalParams {
        density: 0.1,
        ..mono
    };
    let mono_high = NoiseEvalParams {
        density: 1.0,
        ..mono
    };
    let mono_zero = NoiseEvalParams {
        density: 0.0,
        ..mono
    };
    for y in -20..=20 {
        for x in -20..=20 {
            let (u, v) = (x as f32 * 0.19, y as f32 * 0.23);
            let cm = eval_noise_color(&src, u, v, &mono);
            let cd = eval_noise_color(&src, u, v, &duo);
            // Duotone lower threshold (`L < d/2`) selects `secondary_color` on the exact same mask as monotone.
            assert_eq!(cm[3] > 0.0, cd[0] > 0.5 && cd[3] > 0.0);
            let c_lo = eval_noise_color(&src, u, v, &mono_low);
            let c_hi = eval_noise_color(&src, u, v, &mono_high);
            if c_lo[3] > 0.0 {
                assert!(cm[3] > 0.0);
            }
            if cm[3] > 0.0 {
                assert!(c_hi[3] > 0.0);
            }
            assert_eq!(eval_noise_color(&src, u, v, &mono_zero), [0.0; 4]);
        }
    }
}

#[test]
fn lattice_extents_stay_exact_and_safe_at_extremes() {
    let src = NoiseGradientSource::for_seed(0);
    for coord in [
        0.0,
        1_048_576.0_f32 + 0.25,
        -1_048_576.0_f32 - 0.75,
        MAX_LATTICE_COORD,
        -MAX_LATTICE_COORD,
        1.0e20,
        -1.0e20,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        let v = perlin_3oct(&src, coord, -coord, CH_R);
        assert!(v.is_finite(), "non-finite perlin at {coord}");
        assert!(v.abs() < TEXTURE_REACH_FACTOR as f32);
    }
}

#[test]
fn blend_atop_preserves_layer_alpha_and_handles_modes() {
    let white_half = [128, 128, 128, 128];
    let black = [0.0, 0.0, 0.0, 1.0];
    assert_eq!(
        blend_atop(BlendMode::Normal, black, white_half, FigmaRounding::Export),
        [0, 0, 0, 128]
    );
    assert_eq!(
        blend_atop(
            BlendMode::Normal,
            black,
            [0, 0, 0, 0],
            FigmaRounding::Export
        ),
        [0, 0, 0, 0]
    );
    let blue = [102, 153, 204, 255];
    assert_eq!(
        blend_atop(BlendMode::Multiply, black, blue, FigmaRounding::Export),
        [0, 0, 0, 255]
    );
    assert_eq!(
        blend_atop(BlendMode::Normal, [0.0; 4], blue, FigmaRounding::Export),
        blue
    );
}

#[test]
fn lattice_clamp_detector_uses_painted_area_including_far_children_and_reach() {
    let id = Transform2D::identity();
    let map_512 = NoiseCoordMap::new(id, [512.0, 512.0], [0.0001, 0.0001]).unwrap();
    assert!(map_512.area_exceeds_lattice_limit([0, 0], [512, 512]));
    // Painted center 32x32 of a 512x512 node stays well inside the lattice limit.
    assert!(!map_512.area_exceeds_lattice_limit([240, 240], [32, 32]));
    // Tiny 10x10 node with a painted area at x=300..320 (e.g. unclipped group child) exceeds the limit.
    let map_10 = NoiseCoordMap::new(id, [10.0, 10.0], [0.0001, 0.0001]).unwrap();
    assert!(!map_10.area_exceeds_lattice_limit([0, 0], [10, 10]));
    assert!(map_10.area_exceeds_lattice_limit([300, 0], [20, 16]));
    // Unclipped texture reach beyond a 400x400 box.
    let map_400 = NoiseCoordMap::new(id, [400.0, 400.0], [0.0001, 0.0001]).unwrap();
    assert!(!map_400.area_exceeds_lattice_limit([0, 0], [400, 400]));
    assert!(map_400.area_exceeds_lattice_limit([-20, -20], [440, 440]));
    let diag = noise_lattice_clamped_diag("noise effect");
    assert_eq!(diag.code, "NoiseEffectClamped");
    assert!(diag.message.contains("lattice"));
}

#[test]
fn rtx4090_theta0_rounds_product_before_adding_base_unlike_amd_spec() {
    // At k = 0 for S = 101 and S = 102, rounding S * 91.3458 before + 12.345 differs by 1 ULP from fused SPEC.md (AMD).
    for s in [101_u64, 102_u64] {
        let sf = s as f32;
        let rtx_theta0 = unfused1(unfused1(sf * 91.3458_f32) + 12.345_f32);
        let amd_theta0 = fma_cpu_f32(sf, 91.3458_f32, 12.345_f32);
        assert_eq!(
            rtx_theta0.to_bits().abs_diff(amd_theta0.to_bits()),
            1,
            "S={s}, k=0 must differ by 1 ULP between RTX 4090 (unfused + 12.345) and AMD SPEC (fused)"
        );
        let got = seed_layer_params(s, 0, ReferenceSineVariant::Rtx4090Mufu);
        let expected_h = {
            let p = unfused1(rtx4090_sin::mufu_sin_rtx4090(rtx_theta0) * 43_758.547_f32);
            unfused1(p - p.floor())
        };
        let amd_order_h = {
            let p = unfused1(rtx4090_sin::mufu_sin_rtx4090(amd_theta0) * 43_758.547_f32);
            unfused1(p - p.floor())
        };
        assert_eq!(got.h.to_bits(), expected_h.to_bits());
        assert_ne!(got.h.to_bits(), amd_order_h.to_bits());
    }
}

#[test]
fn closed_form_seed_law_distinct_seeds_and_channel_shift_without_hook() {
    let s0 = NoiseGradientSource::for_seed(0);
    let s1 = NoiseGradientSource::for_seed(1);
    let s7 = NoiseGradientSource::for_seed(7);
    assert_ne!(s0, s1, "seed 1 must not fall back to seed 0");
    assert_ne!(s0, s7, "seed 7 must not fall back to seed 0");
    for oct in 0..NOISE_OCTAVES as u32 {
        for j in [-17, -1, 1, 17] {
            for i in [-17, -1, 1, 17] {
                assert_eq!(s0.grad(i, j, CH_G, oct), s1.grad(i, j, CH_R, oct));
                assert_eq!(s0.grad(i, j, CH_B, oct), s1.grad(i, j, CH_G, oct));
                assert_eq!(s0.grad(i, j, CH_A, oct), s1.grad(i, j, CH_B, oct));
            }
        }
    }
}

#[test]
#[allow(clippy::approx_constant)]
fn o6_noise_rules_dot_ph_luminance_and_multitone_abs_threshold() {
    // 1. Luminance weights are 0.213, 0.715, 0.072 (proved on oracle6 N6-noise).
    assert_eq!(noise_luminance(1.0, 0.0, 0.0), 0.213_f32);
    assert_eq!(noise_luminance(0.0, 1.0, 0.0), 0.715_f32);
    assert_eq!(noise_luminance(0.0, 0.0, 1.0), 0.072_f32);

    // 2. Gradient dot scales lattice coords by h1/h2 before dotting with (12.42, 78.23)/(-19.98, 31.21).
    let src = NoiseGradientSource::for_seed(2133);
    let p = src.params[0][2];
    let spatial = corner_spatial(192, -192);
    let got = grad_from_spatial(spatial, p);
    let [u_val, xf, yf] = spatial;
    let [h1, h2, h_scalar] = p;
    let dx = fma_exact_f32(
        78.23,
        unfused1(yf * h1),
        unfused1(12.42 * unfused1(xf * h1)),
    );
    let dy = fma_exact_f32(
        31.21,
        unfused1(yf * h2),
        unfused1(-19.98 * unfused1(xf * h2)),
    );
    let sx = rtx4090_sin::mufu_sin_rtx4090(unfused1(unfused1(dx * 0.25) * 0.25));
    let sy = rtx4090_sin::mufu_sin_rtx4090(unfused1(unfused1(dy * 0.25) * 0.25));
    let hu = unfused1(h_scalar * u_val);
    let mx = unfused1(unfused1(unfused1(hu * 1.61803) + 18.345) + 312.0);
    let my = unfused1(unfused1(unfused1(hu * 0.61803) + 21.543) + 312.0);
    let hx = unfused1(unfused1(mx * sx) - unfused1(mx * sx).floor());
    let hy = unfused1(unfused1(my * sy) - unfused1(my * sy).floor());
    let want = normalize_exact(
        unfused1(unfused1(2.0 * hx) - 1.0),
        unfused1(unfused1(2.0 * hy) - 1.0),
    );
    assert_eq!(got, want);

    // 3. MULTITONE tests |na| < 0.5 * density so samples with na < -0.5 * density do not draw.
    let s2133 = NoiseGradientSource::for_seed(2133);
    let mut found_neg = false;
    let params = NoiseEvalParams {
        kind: NoiseKind::Multitone,
        density: 0.5,
        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        secondary_color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
    };
    for off in SAMPLE_OFFSETS_16 {
        let uu = (41.0 - 48.0 + off[0]) / 8.0;
        let vv = (12.0 - 48.0 + off[1]) / 8.0;
        let na = noise_channel(&s2133, uu, vv, CH_A);
        if na < -0.25 {
            found_neg = true;
            assert_eq!(
                eval_noise_color(&s2133, uu, vv, &params),
                [0.0; 4],
                "na={na} < -0.25 must not trigger MULTITONE at density=0.5"
            );
        }
    }
    assert!(found_neg, "expected at least one sample with na < -0.25");
}

#[test]
#[allow(clippy::approx_constant)]
fn branchless_sfu_sq_k19_and_fma_const_match_bit_for_bit() {
    for dx in 0..(1_u32 << 17) {
        let mut ref_sq = 0_u32;
        for i in 2_u32..17 {
            if ((dx >> i) & 1) != 0 {
                if 2 * i >= 19 {
                    ref_sq += 1_u32 << (2 * i - 19);
                }
                let min_j = (18 - i).max(i + 1);
                if min_j < 17 {
                    ref_sq += (dx >> min_j) << (i + min_j + 1 - 19);
                }
            }
        }
        assert_eq!(rtx4090_sin::sfu_sq_k19(dx), ref_sq, "dx={dx}");
    }
    let cases = [
        (78.233_f32, 78.21875, 0.014251709, -192.0, 2494.0416),
        (-3.14159_f32, -3.1416016, 1.1444092e-5, 1234.0, 3878.2),
        (438.5453_f32, 438.5, 0.045288086, -0.73125, 1.73205),
        (78.23_f32, 78.21875, 0.011253357, 137.42, -512.1),
        (31.21_f32, 31.210938, -0.0009384155, -88.75, 401.3),
    ];
    for (a, a_hi, a_lo, b, c) in cases {
        assert_eq!(
            formula::fma_const_f32(a, a_hi, a_lo, b, c).to_bits(),
            fma_exact_f32(a, b, c).to_bits(),
            "a={a} b={b} c={c}"
        );
    }
}
