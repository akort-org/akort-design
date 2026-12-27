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
fn placeholder_gradients_are_unit_and_exact_in_storage_bytes() {
    let src = NoiseGradientSource::global();
    assert!(src.is_placeholder());
    assert_eq!(src.width(), PLACEHOLDER_TILE_SIDE);
    assert_eq!(src.height(), PLACEHOLDER_TILE_SIDE);
    assert_eq!(src.grad(0, 0, CH_R, 0), normalize_exact(-1.0, -1.0));
    for ch in 0..NOISE_CHANNELS as u32 {
        for oct in 0..NOISE_OCTAVES as u32 {
            for j in [-130, -1, 0, 1, 63, 127, 255] {
                for i in [-130, -1, 0, 1, 63, 127, 255] {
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
    let bytes = src.to_storage_bytes();
    assert_eq!(bytes.len(), src.storage_bytes_len());
    assert_eq!(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        src.width()
    );
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        src.height()
    );
    assert_eq!(
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        src.width() - 1
    );
    assert_eq!(
        u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        src.height() - 1
    );
    let gx0 = f32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let gy0 = f32::from_le_bytes(bytes[20..24].try_into().unwrap());
    assert_eq!(
        [gx0.to_bits(), gy0.to_bits()],
        src.grad(0, 0, 0, 0).map(f32::to_bits)
    );
}

#[test]
fn perlin_vanishes_at_integer_lattice_points_and_stays_bounded() {
    let src = NoiseGradientSource::global();
    for ch in 0..NOISE_CHANNELS as u32 {
        for j in -4..=4 {
            for i in -4..=4 {
                assert_eq!(perlin_3oct(src, i as f32, j as f32, ch), 0.0);
                assert_eq!(noise_channel(src, i as f32, j as f32, ch), 0.5);
            }
        }
    }
    let mut max_abs = 0.0_f32;
    for y in -40..=40 {
        for x in -40..=40 {
            let v = perlin_3oct(src, x as f32 * 0.13, y as f32 * 0.17, CH_R);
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
    let src = NoiseGradientSource::global();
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
            let cm = eval_noise_color(src, u, v, &mono);
            let cd = eval_noise_color(src, u, v, &duo);
            // Duotone lower threshold (`L < d/2`) selects `secondary_color` on the exact same mask as monotone.
            assert_eq!(cm[3] > 0.0, cd[0] > 0.5 && cd[3] > 0.0);
            let c_lo = eval_noise_color(src, u, v, &mono_low);
            let c_hi = eval_noise_color(src, u, v, &mono_high);
            if c_lo[3] > 0.0 {
                assert!(cm[3] > 0.0);
            }
            if cm[3] > 0.0 {
                assert!(c_hi[3] > 0.0);
            }
            assert_eq!(eval_noise_color(src, u, v, &mono_zero), [0.0; 4]);
        }
    }
}

#[test]
fn lattice_extents_stay_exact_and_safe_at_extremes() {
    let src = NoiseGradientSource::global();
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
        let v = perlin_3oct(src, coord, -coord, CH_R);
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
