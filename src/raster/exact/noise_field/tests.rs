use super::*;

#[test]
fn switch_is_off_by_default_and_scoped_guard_restores() {
    const { assert!(!DRAW_NOISE_AND_TEXTURE) };
    assert!(!noise_and_texture_enabled());
    let inside = with_noise_and_texture_enabled(true, || {
        assert!(noise_and_texture_enabled());
        with_noise_and_texture_enabled(false, || {
            assert!(!noise_and_texture_enabled());
            42
        })
    });
    assert_eq!(inside, 42);
    assert!(!noise_and_texture_enabled());
}

#[test]
fn committed_seed_numbers_returns_none_and_hook_resolves_seed_plus_channel() {
    for s in [0, 1, 2, 3, 4, 100] {
        for oct in 0..NOISE_OCTAVES as u32 {
            assert_eq!(
                seed_numbers(s, oct),
                None,
                "committed code must not embed measured seed numbers"
            );
        }
    }

    // Synthetic test triples (not measured values) verifying S = seed + ch and unknown-seed fallback.
    let entries: Vec<(u32, u32, [f32; 3])> = (0..5_u32)
        .flat_map(|s| {
            (0..3_u32).map(move |oct| {
                (
                    s,
                    oct,
                    [
                        ((s * 31 + oct * 17 + 11) % 255 + 1) as f32 / 256.0,
                        ((s * 73 + oct * 41 + 19) % 1023 + 1) as f32 / 1024.0,
                        0.05 + 0.03 * (s * 3 + oct) as f32,
                    ],
                )
            })
        })
        .collect();

    with_seed_numbers(&entries, || {
        let (s0, r0) = NoiseGradientSource::for_seed(0, 4);
        assert_eq!(r0, SeedResolution::Exact);
        let d0 = r0.diagnostic("noise effect", None);
        assert_eq!(d0.code, "NoiseEffectApproximated");
        assert!(
            d0.message.contains("few pixels in a hundred")
                && d0.message.contains("64 lattice cells"),
            "unexpected seed 0 approximation message: {d0:?}"
        );
        let (s1, r1) = NoiseGradientSource::for_seed(1, 4);
        assert_eq!(r1, SeedResolution::Exact);
        // S = seed + ch: seed 0 channel G/B/A equals seed 1 channel R/G/B identically.
        for oct in 0..NOISE_OCTAVES as u32 {
            for j in [-129, -1, 0, 1, 129] {
                for i in [-129, -1, 0, 1, 129] {
                    assert_eq!(s0.grad(i, j, CH_G, oct), s1.grad(i, j, CH_R, oct));
                    assert_eq!(s0.grad(i, j, CH_B, oct), s1.grad(i, j, CH_G, oct));
                    assert_eq!(s0.grad(i, j, CH_A, oct), s1.grad(i, j, CH_B, oct));
                }
            }
        }
        // Unknown seed falls back to seed 0 and emits a diagnostic naming the seed.
        let (s7, r7) = NoiseGradientSource::for_seed(7, 4);
        assert_eq!(r7, SeedResolution::UnknownSeedUsingSeedZero(7));
        assert_eq!(s7, s0);
        let diag = r7.diagnostic("noise effect", None);
        assert!(
            diag.message.contains("7"),
            "diagnostic must name seed: {diag:?}"
        );
        assert!(
            diag.message.contains("seed 0"),
            "diagnostic must note seed 0 fallback: {diag:?}"
        );
    });
}

#[test]
fn formula_gradients_are_unit_origin_is_diag_and_non_periodic() {
    let (src, _) = NoiseGradientSource::for_seed(0, 4);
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
    let (src, _) = NoiseGradientSource::for_seed(0, 4);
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
    let (src, _) = NoiseGradientSource::for_seed(0, 4);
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
    let (src, _) = NoiseGradientSource::for_seed(0, 4);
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
fn lattice_clamp_detector_flags_512_at_min_size_and_unclipped_texture_reach() {
    assert!(noise_extent_exceeds_lattice_limit(
        [512.0, 512.0],
        [0.0001, 0.0001],
        0.0
    ));
    assert!(!noise_extent_exceeds_lattice_limit(
        [32.0, 32.0],
        [0.0001, 0.0001],
        0.0
    ));
    assert!(!noise_extent_exceeds_lattice_limit(
        [400.0, 400.0],
        [0.0001, 0.0001],
        0.0
    ));
    assert!(noise_extent_exceeds_lattice_limit(
        [400.0, 400.0],
        [0.0001, 0.0001],
        (TEXTURE_REACH_FACTOR * 16.0) as f32
    ));
    let diag = noise_lattice_clamped_diag("noise effect");
    assert_eq!(diag.code, "NoiseEffectClamped");
    assert!(diag.message.contains("lattice"));
}
