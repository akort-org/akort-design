use super::*;
use crate::raster::exact::resolve::{PASS_COUNT, blend_passes, pass_store};
use crate::raster::exact::store::over;

fn base_params() -> GlassParams {
    GlassParams {
        size: [84.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.8,
        dispersion: 0.0,
        light: 0.0,
        angle_deg: 45.0,
        frost: 0.0,
        bevel: 0.0,
        reflection: 0.0,
    }
}

#[test]
fn portable_math_matches_ieee_and_handles_extremes() {
    for &v in &[1.0_f32, 0.25, 0.5, 2.0, 3.0, 16.0, 1e-20, 1e20, 0.999_999] {
        let exact = sqrt_exact(v);
        let ieee = v.sqrt();
        assert_eq!(exact.to_bits(), ieee.to_bits(), "sqrt({v})");
    }
    assert_eq!(sqrt_exact(0.0), 0.0);
    assert_eq!(sqrt_exact(-4.0), 0.0);
    assert_eq!(sqrt_exact(1e-40), 0.0);

    for &(n, d) in &[(1.0_f32, 3.0), (5.0, 20.0), (0.3, 0.7), (1e-10, 1.0)] {
        let r = ratio_exact(n, d);
        assert!((r - (n / d)).abs() <= 1e-6, "ratio({n}, {d}) = {r}");
    }
    assert_eq!(ratio_exact(0.0, 10.0), 0.0);
    assert_eq!(ratio_exact(20.0, 10.0), 1.0);
    assert_eq!(ratio_exact(5.0, 0.0), 0.0);

    assert!((hypot_exact(3.0, 4.0) - 5.0).abs() < 1e-6);
    assert!((hypot_exact(3e20, 4e20) - 5e20).abs() < 1e15);
    assert_eq!(hypot_exact(0.0, 0.0), 0.0);
}

#[test]
fn lattice_params_match_verify_all() {
    let cases = [
        (
            "gl-plain", 84.0, 72.0, 20.0, 0.0, 0.0, 0.0, 256, 508, 504, 0.992188, 1.968750,
        ),
        (
            "gl3-d10", 84.0, 72.0, 10.0, 0.8, 0.0, 0.0, 256, 478, 449, 0.933594, 1.753906,
        ),
        (
            "gl-refract",
            84.0,
            72.0,
            20.0,
            0.8,
            0.0,
            0.0,
            512,
            904,
            809,
            1.765625,
            3.160156,
        ),
        (
            "gl-depth60",
            84.0,
            72.0,
            60.0,
            0.8,
            0.0,
            0.0,
            512,
            831,
            699,
            1.623047,
            2.730469,
        ),
        (
            "gl-frost", 84.0, 72.0, 20.0, 0.0, 0.0, 8.0, 256, 482, 455, 7.531250, 14.218750,
        ),
        (
            "gl-all", 84.0, 72.0, 20.0, 0.6, 0.3, 3.0, 512, 909, 817, 5.326172, 9.574219,
        ),
    ];
    for (name, w, h, depth, refr, ca, frost, n_cap, m1, m2, r1, r2) in cases {
        let p = GlassParams {
            size: [w, h],
            depth,
            refraction: refr,
            dispersion: ca,
            frost,
            ..base_params()
        };
        let l1 = GlassLattice::new(p, 2.0);
        let l2 = GlassLattice::new(p, 4.0);
        assert_eq!((l1.n_cap, l1.m_2n), (n_cap, m1), "{name} @1x");
        assert_eq!((l2.n_cap, l2.m_2n), (n_cap, m2), "{name} @2x");
        assert!(
            (l1.r_tent - r1).abs() < 1e-5,
            "{name} @1x r_tent={}",
            l1.r_tent
        );
        assert!(
            (l2.r_tent - r2).abs() < 1e-5,
            "{name} @2x r_tent={}",
            l2.r_tent
        );
    }
}

#[test]
fn sdf_normal_refraction_and_light_match_verify_all() {
    let p = GlassParams {
        light: 0.5,
        angle_deg: 45.0,
        ..base_params()
    };
    let light_dir = p.light_dir();
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let pts = [
        (0.5, 36.0, -0.5, 0.5, [-1.0, 0.0], 14.643_205, 0.016_804_8),
        (5.0, 36.0, -5.0, 5.0, [-1.0, 0.0], 5.845_671_7, 0.009_943_7),
        (19.5, 36.0, -19.5, 19.5, [-1.0, 0.0], 0.000_039_5, 0.000_011),
        (25.0, 36.0, -25.0, 25.0, [0.0, 0.0], 0.0, 0.0),
        (4.0, 4.0, 4.284_271_2, 0.0, [-s2, -s2], 16.0, 0.0),
        (
            10.0,
            10.0,
            -4.201_01,
            4.201_01,
            [-s2, -s2],
            7.009_993_6,
            0.0,
        ),
        (42.0, 36.0, -36.0, 36.0, [0.0, 0.0], 0.0, 0.0),
        (80.0, 68.0, 4.284_271_2, 0.0, [s2, s2], 16.0, 0.0),
    ];
    for (x, y, exp_sdf, exp_d, exp_n, exp_mag, exp_lt) in pts {
        let (sdf, d, n) = sdf_and_out_normal(x, y, 84.0, 72.0, 24.0, 24.0);
        assert!((sdf - exp_sdf).abs() < 1e-5, "({x},{y}) sdf={sdf}");
        assert!((d - exp_d).abs() < 1e-5, "({x},{y}) d={d}");
        assert!((n[0] - exp_n[0]).abs() < 1e-5 && (n[1] - exp_n[1]).abs() < 1e-5);
        let mag = refraction_magnitude(d, 20.0, 0.8, 0.0);
        assert!((mag - exp_mag).abs() < 1e-4, "({x},{y}) mag={mag}");
        let lt = specular_light(d, 20.0, 0.0, n, 0.5, light_dir);
        assert!((lt - exp_lt).abs() < 1e-5, "({x},{y}) lt={lt}");
    }

    // Sharp box (r=0) keeps rounded outward normal with R_n = D = 20.
    let (sdf, d, n) = sdf_and_out_normal(5.0, 5.0, 84.0, 72.0, 0.0, 20.0);
    assert!((sdf + 5.0).abs() < 1e-5 && (d - 5.0).abs() < 1e-5);
    assert!((n[0] + s2).abs() < 1e-5 && (n[1] + s2).abs() < 1e-5);

    // Bevel B=10, D=20, refr=0.8.
    for (d_val, exp_mag) in [
        (0.0, 3.2),
        (2.0, 3.2),
        (3.0, 3.2),
        (6.5, 9.6),
        (10.0, 16.0),
        (15.0, 5.8456715),
        (30.0, 0.0),
    ] {
        let mag = refraction_magnitude(d_val, 20.0, 0.8, 10.0);
        assert!((mag - exp_mag).abs() < 1e-4, "bevel d={d_val}: {mag}");
    }
}

#[test]
fn dispersion_spectrum_sums_to_one_per_channel() {
    let mut sums = [0.0_f64; 4];
    for tap in &DISPERSION_SPECTRUM {
        for c in 0..4 {
            sums[c] += f64::from(tap.weights[c]);
        }
    }
    for (c, sum) in sums.iter().enumerate() {
        assert!((sum - 1.0).abs() < 1e-6, "channel {c} sum = {sum}");
    }
    assert!((DISPERSION_SPECTRUM[0].factor + 0.18).abs() < 1e-6);
    assert!((DISPERSION_SPECTRUM[9].factor).abs() < 1e-6);
    assert!((DISPERSION_SPECTRUM[18].factor - 0.18).abs() < 1e-6);
}

#[test]
fn direct_blur_keeps_flat_colour_and_reproduces_step_edge() {
    let p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [0.0; 4],
        depth: 20.0,
        refraction: 0.0,
        frost: 8.0,
        ..base_params()
    };
    let lattice = GlassLattice::new(p, 4.0);
    let taps_h = lattice.tent_taps();
    let taps_v = lattice.tent_taps_v();
    let color = [200, 100, 37, 255];
    let src = vec![color; 128 * 128];
    let half = blur_direct_h(
        &src,
        [128, 128],
        [0, 0],
        [128, 128],
        [24, 0],
        [12, 64],
        &taps_h,
        FigmaRounding::Export,
    );
    let out = blur_direct_v(
        &half,
        [12, 64],
        0,
        64,
        24,
        12,
        &taps_v,
        FigmaRounding::Export,
    );
    assert!(out.iter().all(|&px| px == color));

    // Step edge from black to white at x = 64 produces a smooth monotone ramp.
    let mut step = vec![[0, 0, 0, 255]; 128 * 4];
    for y in 0..4 {
        for x in 64..128 {
            step[y * 128 + x] = [255, 255, 255, 255];
        }
    }
    let blurred = blur_direct_h(
        &step,
        [128, 4],
        [0, 0],
        [128, 4],
        [16, 0],
        [32, 2],
        &taps_h,
        FigmaRounding::Export,
    );
    let row = &blurred[0..32];
    assert_eq!(row[0][0], 0);
    assert_eq!(row[31][0], 255);
    assert!(row.windows(2).all(|w| w[0][0] <= w[1][0]));
}

#[test]
fn end_to_end_1d_bars_matches_gl_refract_at_1x() {
    // Reproduces gl-refract @1x (x=276, y=834, w=84, h=72, r=24, fill=white 10%).
    let p = base_params();
    let lattice = GlassLattice::new(p, 2.0);
    let taps = lattice.tent_taps();
    let (x0, y0) = (276_i32, 834_i32);
    let xform = GlassTransform {
        inv_row0: [0.5, 0.0, -(x0 as f32)],
        inv_row1: [0.0, 0.5, -(y0 as f32)],
        fwd_linear: [2.0, 0.0, 0.0, 2.0],
    };
    let bar_color = |x_des: f64| -> [u8; 4] {
        let lx = x_des - f64::from(x0);
        if !(-6.0..90.0).contains(&lx) {
            return [255, 255, 255, 255];
        }
        match ((lx - 2.0) / 8.0).floor() as i64 % 4 {
            1 | -3 => [0, 0, 0, 255],
            3 | -1 => [255, 0, 0, 255],
            _ => [255, 255, 255, 255],
        }
    };
    // Check mid-height x=276+2 (inside left refraction rim: should pull black bar from right).
    let px_x = x0 + 2;
    let px_y = y0 + 36;
    let fill = [25, 25, 25, 25];
    let mut pass_rgb = [[0_u8; PASS_COUNT]; 3];
    for pass in 0..PASS_COUNT {
        let mut sub = [[0_u8; 4]; 3];
        for (i, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            let rx = 2 * px_x + dx;
            let ry = 2 * px_y + dy;
            let tx = rx.div_euclid(512);
            let ty = ry.div_euclid(512);
            let [scale, shift] = lattice.placement(i64::from(tx), 0, pass);
            let side = lattice.picture_side() as usize;
            let six = f64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][0]) / 16.0;
            let mut row_src = Vec::with_capacity(side * 2);
            for _ in 0..2 {
                for q in 0..side {
                    let x_canvas = (q as f64 + six - shift) / scale;
                    row_src.push(bar_color(x_canvas / 2.0));
                }
            }
            let h_out = blur_direct_h(
                &row_src,
                [side, 2],
                [0, 0],
                [side as i32, 2],
                [0, 0],
                [lattice.n_cells as usize, 1],
                &taps,
                FigmaRounding::Export,
            );
            let sample = evaluate_glass_sample(
                [rx, ry],
                [tx, ty],
                pass,
                &p,
                lattice,
                xform,
                &h_out,
                [lattice.n_cells as usize, 1],
                [0, 0],
                FigmaRounding::Export,
            );
            // Notice: tile y is constant in 1D scene, so cell_origin y = cy would sample row 0.
            let _ = sample;
            // Use cell_origin y so row 0 is hit at any cy.
            let cy = tile_sample_coord(
                ry,
                ty,
                0.0,
                lattice.inv_cell_size_f32(),
                lattice.half_n_minus_half(),
            )
            .unwrap()
            .0;
            let s2 = evaluate_glass_sample(
                [rx, ry],
                [tx, ty],
                pass,
                &p,
                lattice,
                xform,
                &h_out,
                [lattice.n_cells as usize, 1],
                [0, cy],
                FigmaRounding::Export,
            );
            let comp = over(fill, s2);
            for ch in 0..3 {
                sub[ch][i] = comp[ch];
            }
        }
        for ch in 0..3 {
            pass_rgb[ch][pass] = pass_store(sub[ch], FigmaRounding::Export);
        }
    }
    let final_rgb = pass_rgb.map(blend_passes);
    // At x=278 (gl-refract @1x left rim), Figma has [25, 25, 25] (refracted black bar + 10% white).
    assert_eq!(final_rgb, [25, 25, 25]);
}

#[test]
fn backdrop_reach_and_limit_clamping_diagnostics() {
    let normal = base_params();
    assert!(normal.clamped_limit_reason().is_none());
    assert!(normal.backdrop_reach_canvas(2.0) > normal.backdrop_reach_design(Some(1.0)) * 2.0);

    let mut huge_frost = normal;
    huge_frost.frost = MAX_GLASS_RADIUS + 1.0;
    assert!(huge_frost.clamped_limit_reason().is_some());
    assert_eq!(huge_frost.effective_frost(), MAX_GLASS_RADIUS);

    let mut nan_depth = normal;
    nan_depth.depth = f32::NAN;
    assert!(nan_depth.clamped_limit_reason().is_some());
    assert_eq!(nan_depth.effective_depth(), 0.0);

    let mut huge_reach = normal;
    huge_reach.size = [40_000.0, 40_000.0];
    huge_reach.depth = 10_000.0;
    huge_reach.refraction = 5.0;
    assert!(huge_reach.clamped_limit_reason().is_some());
    assert!(huge_reach.backdrop_reach_design(Some(1.0)) <= f64::from(MAX_GLASS_RADIUS));

    // Downscales expand design-space reach as canvas lattice cells widen; scales >= 1 stay unchanged.
    let frost_only = GlassParams {
        size: [100.0, 112.0],
        corner_radii: [0.0; 4],
        depth: 0.0,
        refraction: 0.0,
        dispersion: 0.0,
        light: 0.0,
        angle_deg: 45.0,
        frost: 1.0,
        bevel: 0.0,
        reflection: 0.0,
    };
    let at_1 = frost_only.backdrop_reach_design(Some(1.0));
    let at_4 = frost_only.backdrop_reach_design(Some(4.0));
    let at_0125 = frost_only.backdrop_reach_design(Some(0.125));
    let at_001 = frost_only.backdrop_reach_design(Some(0.01));
    let unknown = frost_only.backdrop_reach_design(None);
    assert_eq!(at_1, 1.0);
    assert_eq!(at_4, at_1);
    assert!(at_0125 >= 41.0, "scale 0.125 reach too small: {at_0125}");
    assert!(at_001 > at_0125);
    assert!(unknown >= at_001 && unknown <= f64::from(MAX_GLASS_RADIUS));

    // High reflectionDistance (gv-reflect: r_ref = 20) stays bounded by one 512-texel tile's lattice span.
    let mut reflect = normal;
    reflect.reflection = 20.0;
    assert!(reflect.backdrop_reach_canvas(6.0) < 700.0);
    assert!(reflect.backdrop_reach_canvas(8.0) < 750.0);
}

#[test]
fn huge_finite_glass_optics_do_not_overflow_cell_coord() {
    let p = GlassParams {
        size: [10_000.0, 10_000.0],
        corner_radii: [16.0; 4],
        depth: 4_096.0,
        refraction: 16_384.0,
        dispersion: 16_384.0,
        light: 0.0,
        angle_deg: 45.0,
        frost: 2.0,
        bevel: 0.0,
        reflection: 0.0,
    };
    let lattice = GlassLattice::new(p, 4.0);
    let vp = Transform2D {
        m00: 4.0,
        m11: 4.0,
        ..Transform2D::identity()
    };
    let node_ts = Transform2D {
        m02: 16.0,
        m12: 16.0,
        ..Transform2D::identity()
    };
    let xform = GlassTransform::from_canvas_ts(vp, node_ts).unwrap();
    let cells = vec![[200, 100, 50, 255]; 16 * 16];
    // Rim at local (2, 50) -> root (72, 264) in tile (0, 0), where u exceeds i32::MAX.
    let out = evaluate_glass_sample(
        [72, 264],
        [0, 0],
        0,
        &p,
        lattice,
        xform,
        &cells,
        [16, 16],
        [0, 0],
        FigmaRounding::Export,
    );
    assert_eq!(out, [0, 0, 0, 0]);
    for disp in [
        1.0e12_f32,
        -1.0e12,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        assert_eq!(
            tile_sample_coord(
                256,
                0,
                disp,
                lattice.inv_cell_size_f32(),
                lattice.half_n_minus_half()
            ),
            None
        );
    }
}

#[test]
fn transformed_displacement_and_rounded_tile_cap_cover_reachable_cells() {
    let p = GlassParams {
        size: [56.0, 24.0],
        corner_radii: [4.0; 4],
        depth: 12.0,
        refraction: 1.5,
        dispersion: 0.5,
        light: 0.0,
        angle_deg: 45.0,
        frost: 2.0,
        bevel: 0.0,
        reflection: 0.0,
    };
    let vp = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    let scaled_node = Transform2D {
        m00: 4.0,
        m11: 4.0,
        ..Transform2D::identity()
    };
    let xform = GlassTransform::from_canvas_ts(vp, scaled_node).unwrap();
    let lattice = GlassLattice::new(p, 2.0);
    let disp = p.max_displacement_canvas_axes(lattice, xform.fwd_linear);
    let unscaled = p.max_displacement_canvas(2.0);
    assert!(
        disp[0] >= unscaled * 3.9 && disp[1] >= unscaled * 3.9,
        "4x scaled node should expand displacement ~4x: disp={disp:?}, unscaled={unscaled}"
    );
    let reach_scaled = p.backdrop_reach_canvas_axes(2.0, vp, scaled_node);
    let reach_unscaled = p.backdrop_reach_canvas(2.0);
    assert!(
        reach_scaled[0] > reach_unscaled * 3.0,
        "scaled backdrop reach should reflect 4x node transform: {reach_scaled:?} vs {reach_unscaled}"
    );

    // When raw_m rounds down (p_c = 1000, n_cap = 256 -> raw_m = 104.356 -> m_2n = 104),
    // the rounded lattice spans more than the nominal TILE_TEXELS + p_c.
    let rounded = GlassParams {
        size: [200.0, 200.0],
        corner_radii: [0.0; 4],
        depth: 10.0,
        refraction: 0.5,
        dispersion: 0.0,
        light: 0.0,
        angle_deg: 0.0,
        frost: 995.0,
        bevel: 0.0,
        reflection: 200.0,
    };
    let r_lattice = GlassLattice::new(rounded, 1.0);
    assert_eq!(r_lattice.n_cap, 256);
    assert_eq!(r_lattice.m_2n, 104);
    let nominal_cap = 512.0 + rounded.padding_design();
    assert!(
        r_lattice.max_tile_displacement() > nominal_cap,
        "rounded lattice span {} must exceed nominal {}",
        r_lattice.max_tile_displacement(),
        nominal_cap
    );
    let far = (r_lattice.max_tile_displacement() - 1.0) as f32;
    let coord = tile_sample_coord(
        0,
        0,
        far,
        r_lattice.inv_cell_size_f32(),
        r_lattice.half_n_minus_half(),
    );
    assert!(
        coord.is_some(),
        "far={far} should still land inside lattice"
    );
    let cell = coord.unwrap().0;
    let covered = r_lattice.cell_range(0, 0..1, r_lattice.max_tile_displacement());
    assert!(
        covered.contains(&cell),
        "cell_range {covered:?} must include reachable cell {cell}"
    );
}

#[test]
fn specular_light_does_not_invent_alpha_on_clear_backdrop() {
    let p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.0,
        dispersion: 0.0,
        light: 0.8,
        angle_deg: 45.0,
        frost: 0.0,
        bevel: 0.0,
        reflection: 0.0,
    };
    let lattice = GlassLattice::new(p, 2.0);
    let vp = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    let xform = GlassTransform::from_canvas_ts(vp, Transform2D::identity()).unwrap();
    let clear = vec![[0_u8; 4]; 64 * 64];
    // Left rim pixel (lx=2, ly=36 -> root=(4, 72)): positive specular light over empty backdrop must stay transparent.
    let out = evaluate_glass_sample(
        [4, 72],
        [0, 0],
        0,
        &p,
        lattice,
        xform,
        &clear,
        [64, 64],
        [0, 0],
        FigmaRounding::Export,
    );
    assert_eq!(
        out,
        [0, 0, 0, 0],
        "clear backdrop with specular light must remain transparent"
    );
    // Semi-transparent backdrop (premultiplied [100, 100, 100, 200]) keeps alpha=200 under positive specular light.
    let semi = vec![[100_u8, 100, 100, 200]; 64 * 64];
    let cell_origin = [
        tile_sample_coord(
            4,
            0,
            0.0,
            lattice.inv_cell_size_f32(),
            lattice.half_n_minus_half(),
        )
        .unwrap()
        .0 - 8,
        tile_sample_coord(
            72,
            0,
            0.0,
            lattice.inv_cell_size_f32(),
            lattice.half_n_minus_half(),
        )
        .unwrap()
        .0 - 8,
    ];
    let out_semi = evaluate_glass_sample(
        [4, 72],
        [0, 0],
        0,
        &p,
        lattice,
        xform,
        &semi,
        [64, 64],
        cell_origin,
        FigmaRounding::Export,
    );
    assert_eq!(
        out_semi[3], 200,
        "semi-transparent backdrop must preserve alpha under specular light, got {out_semi:?}"
    );
    assert!(
        out_semi[0] > 100,
        "lit rim should brighten premultiplied RGB: {out_semi:?}"
    );
}

#[test]
fn lattice_switches_at_inclusive_refraction_reach_ten() {
    let p10 = GlassParams {
        depth: 20.0,
        refraction: 0.45,
        frost: 0.0,
        ..base_params()
    };
    let p11 = GlassParams {
        depth: 20.0,
        refraction: 0.50,
        frost: 0.0,
        ..base_params()
    };
    let p12 = GlassParams {
        depth: 20.0,
        refraction: 0.55,
        frost: 0.0,
        ..base_params()
    };
    let frost16 = GlassParams {
        depth: 20.0,
        refraction: 0.0,
        frost: 16.0,
        ..base_params()
    };
    assert_eq!(p10.lattice_cells(), GLASS_SMALL_CELLS);
    assert_eq!(p11.lattice_cells(), GLASS_LARGE_CELLS);
    assert_eq!(p12.lattice_cells(), GLASS_LARGE_CELLS);
    assert_eq!(frost16.lattice_cells(), GLASS_SMALL_CELLS);
}

#[test]
fn vertical_frost_blur_of_thin_horizontal_line_is_unimodal_without_comb() {
    let p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [0.0; 4],
        depth: 20.0,
        refraction: 0.0,
        frost: 8.0,
        ..base_params()
    };
    let lattice = GlassLattice::new(p, 2.0);
    let taps_h = lattice.tent_taps();
    let taps_v = lattice.tent_taps_v();
    // 1-texel-tall horizontal white line (as in gl5-vfrost8 passes where 1 design px hits 1-2 2n texels).
    let mut src = vec![[0_u8, 0, 0, 255]; 128 * 128];
    for x in 0..128 {
        src[64 * 128 + x] = [255, 255, 255, 255];
    }
    let half = blur_direct_h(
        &src,
        [128, 128],
        [0, 0],
        [128, 128],
        [24, 0],
        [16, 64],
        &taps_h,
        FigmaRounding::Export,
    );
    let out = blur_direct_v(
        &half,
        [16, 64],
        0,
        64,
        16,
        32,
        &taps_v,
        FigmaRounding::Export,
    );
    let col: Vec<u8> = (0..32).map(|y| out[y * 16 + 8][0]).collect();
    let peak_idx = col
        .iter()
        .enumerate()
        .max_by_key(|&(_, v)| v)
        .map(|(i, _)| i)
        .unwrap();
    assert!(col[peak_idx] > 10, "expected visible blurred peak: {col:?}");
    assert!(
        col[..=peak_idx].windows(2).all(|w| w[0] <= w[1]),
        "rising slope must be monotone without comb: {col:?}"
    );
    assert!(
        col[peak_idx..].windows(2).all(|w| w[0] >= w[1]),
        "falling slope must be monotone without comb: {col:?}"
    );
}

#[test]
fn bevel_refraction_drops_to_zero_inside_flat_core() {
    let p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.8,
        bevel: 20.0,
        ..base_params()
    };
    let (disp_out, _, n_out_edge) = eval_geometry(23.5, 36.0, &p);
    assert_eq!(n_out_edge, [-1.0, 0.0]);
    assert!(
        disp_out[0] > 5.0,
        "outside inner core (d=23.5 < r_n=24) must refract: {disp_out:?}"
    );
    let (disp_core, _, n_out_core) = eval_geometry(24.5, 36.0, &p);
    assert_eq!(
        n_out_core,
        [0.0, 0.0],
        "inside inner core (|px|<=hw-r_n, |py|<=hh-r_n) normal must vanish"
    );
    assert_eq!(
        disp_core,
        [0.0, 0.0],
        "inside inner core bevel displacement must vanish"
    );
}

#[test]
fn specular_light_clamps_negative_rotates_in_canvas_space_and_highlights_bevel() {
    let vp = Transform2D {
        m00: 2.0,
        m11: 2.0,
        ..Transform2D::identity()
    };
    let gray = vec![[128_u8, 128, 128, 255]; 64 * 64];
    let sample_at = |p: GlassParams, node_ts: Transform2D, root: [i32; 2]| -> u8 {
        let lattice = GlassLattice::new(p, 2.0);
        let xform = GlassTransform::from_canvas_ts(vp, node_ts).unwrap();
        let origin = [
            tile_sample_coord(
                root[0],
                0,
                0.0,
                lattice.inv_cell_size_f32(),
                lattice.half_n_minus_half(),
            )
            .unwrap()
            .0 - 8,
            tile_sample_coord(
                root[1],
                0,
                0.0,
                lattice.inv_cell_size_f32(),
                lattice.half_n_minus_half(),
            )
            .unwrap()
            .0 - 8,
        ];
        evaluate_glass_sample(
            root,
            [0, 0],
            0,
            &p,
            lattice,
            xform,
            &gray,
            [64, 64],
            origin,
            FigmaRounding::Export,
        )[0]
    };

    // 1. Negative light clamps to 0 (gl5-neg-light).
    let neg_p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.0,
        light: -0.5,
        angle_deg: 45.0,
        ..base_params()
    };
    assert_eq!(
        sample_at(neg_p, Transform2D::identity(), [2, 72]),
        128,
        "negative specularIntensity must clamp to 0"
    );

    // 2. Rotated +45 deg glass with angle_deg=45: local +x points SE (dot with canvas SW light is 0),
    // while local +y points SW (dot = +1, brightest!).
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let rot45 = Transform2D {
        m00: s2,
        m01: -s2,
        m02: 80.0,
        m10: s2,
        m11: s2,
        m12: 20.0,
    };
    let rot_p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.0,
        light: 0.8,
        angle_deg: 45.0,
        ..base_params()
    };
    // Local (40, 70) is near bottom edge (n_local=(0,+1) -> canvas SW -> dot=+1, bright).
    let sw_x = ((rot45.m00 * 40.0 + rot45.m01 * 70.0 + rot45.m02) * 2.0) as i32;
    let sw_y = ((rot45.m10 * 40.0 + rot45.m11 * 70.0 + rot45.m12) * 2.0) as i32;
    let sw_val = sample_at(rot_p, rot45, [sw_x, sw_y]);
    // Local (78, 36) is near right edge (n_local=(+1,0) -> canvas SE -> dot=0, neutral 128).
    let se_x = ((rot45.m00 * 78.0 + rot45.m01 * 36.0 + rot45.m02) * 2.0) as i32;
    let se_y = ((rot45.m10 * 78.0 + rot45.m11 * 36.0 + rot45.m12) * 2.0) as i32;
    let se_val = sample_at(rot_p, rot45, [se_x, se_y]);
    assert!(
        sw_val >= 136 && (i32::from(se_val) - 128).abs() <= 1,
        "45-deg rotated glass must light canvas SW ({sw_val}) and keep SE neutral ({se_val})"
    );

    // 3. Bevel light (gl5-bevel-light): B=10, D=20, I=0.8, angle=45 brightens both left (~206) and right (~238) rims.
    let bevel_p = GlassParams {
        size: [80.0, 72.0],
        corner_radii: [24.0; 4],
        depth: 20.0,
        refraction: 0.0,
        light: 0.8,
        angle_deg: 45.0,
        bevel: 10.0,
        ..base_params()
    };
    let left_rim = sample_at(bevel_p, Transform2D::identity(), [2, 72]);
    let right_rim = sample_at(bevel_p, Transform2D::identity(), [157, 72]);
    assert!(
        (i32::from(left_rim) - 206).abs() <= 2 && (i32::from(right_rim) - 238).abs() <= 2,
        "bevel rim highlight expected left~206 right~238, got left={left_rim} right={right_rim}"
    );
}

#[test]
fn tile_edge_blur_clamps_2n_and_covers_rounded_padding() {
    let p = base_params(); // D=20, refr=0.8, frost=0 -> P_des=17, P_c=34, m_2n=904
    let lattice = GlassLattice::new(p, 2.0);
    assert_eq!(lattice.m_2n, 904);
    // 580 * 904 / 2048 = 256.0156 -> requires 514 cells (picture_side = 1028), not 512 (1024).
    assert_eq!(
        lattice.picture_side(),
        1028,
        "rounded-up m_2n=904 must expand tile cells to 514 (picture_side 1028)"
    );
    // Blurring an all-opaque 2n tile at k=0 must clamp to edge (alpha=255), not fade to ~195.
    let taps_h = lattice.tent_taps();
    let opaque = vec![[128_u8, 64, 32, 255]; 32 * 4];
    let half = blur_direct_h(
        &opaque,
        [32, 4],
        [0, 0],
        [32, 4],
        [0, 0],
        [16, 2],
        &taps_h,
        FigmaRounding::Export,
    );
    assert_eq!(
        half[0][3], 255,
        "blur_direct_h at tile edge k=0 must clamp to edge instead of zero-padding, got {:?}",
        half[0]
    );
}
