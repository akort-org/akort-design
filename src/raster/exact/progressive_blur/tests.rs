use super::reference::evaluate_texel;
use super::*;
use crate::ir::FigmaRounding;

/// Both stages over the whole table, as the renderer runs them.
fn blur_cells(
    src: &[[u8; 4]],
    axis: &ProgressiveAxis,
    table: &ProgressiveTable,
    limits: Option<&BoxLimits>,
    mode: FigmaRounding,
) -> Vec<[u8; 4]> {
    let plan = BlurPlan::new(axis, table, limits, None);
    let (mut across, mut out) = (vec![[0; 4]; src.len()], vec![[0; 4]; src.len()]);
    blur_stage_into(src, &mut across, axis, table, &plan, limits, (0, 0), mode);
    blur_stage_into(&across, &mut out, axis, table, &plan, limits, (1, 0), mode);
    out
}

#[test]
fn lattice_m_matches_oracle3_eval_all_table() {
    let check =
        |w: f64, h: f64, s_off: [f64; 2], e_off: [f64; 2], r_max_px: f64, want: [i64; 4]| {
            for (i, scale) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
                let start = [s_off[0] * w * 2.0 * scale, s_off[1] * h * 2.0 * scale];
                let end = [e_off[0] * w * 2.0 * scale, e_off[1] * h * 2.0 * scale];
                let axis =
                    ProgressiveAxis::new(start, end, 0.0, 2.0 * r_max_px * scale, BlurKernel::Tent);
                assert_eq!(axis.inside, want[i], "scale {}x", i + 1);
            }
        };
    check(
        112.0,
        96.0,
        [0.5, 0.0],
        [0.5, 1.0],
        16.0,
        [910, 512, 341, 256],
    );
    check(
        112.0,
        96.0,
        [0.5, 0.0],
        [0.5, 1.0],
        8.0,
        [964, 910, 683, 512],
    );
    check(
        112.0,
        96.0,
        [0.0, 0.0],
        [1.0, 1.0],
        16.0,
        [871, 512, 341, 256],
    );
    check(
        72.0,
        68.0,
        [0.0, 0.0],
        [1.0, 1.0],
        12.0,
        [904, 683, 455, 341],
    );
    check(
        96.0,
        80.0,
        [0.0, 0.0],
        [1.0, 1.0],
        12.0,
        [905, 683, 455, 341],
    );
}

#[test]
fn sharp_blend_weight_matches_p5_rational_law() {
    let cases = [
        (0.0_f32, 1.0_f32),
        (0.5, 1.0),
        (1.0, 1.0),
        (1.25, 1.0 / 1.81),
        (1.5, 9.0 / 34.0),
        (2.0, 0.1),
        (3.0, 9.0 / 265.0),
        (4.0, 4.0 / 229.0),
        (6.0, 9.0 / 1234.0),
        (16.0, 256.0 / (256.0 + 4.0 * 255.0 * 255.0)),
    ];
    for (r, want) in cases {
        let got = sharp_blend_weight(r);
        assert!((got - want).abs() <= 1e-6, "r={r}: got {got}, want {want}");
    }
}

#[test]
fn tile_sharp_trigger_follows_m_below_512_and_corner_bounds() {
    let axis_2x = ProgressiveAxis::new([0.0, 0.0], [0.0, 200.0], 0.0, 64.0, BlurKernel::Tent);
    assert_eq!(axis_2x.inside, 512);
    assert_eq!(axis_2x.tile_sharp_mask(0, 0), 0);

    let axis_4x = ProgressiveAxis::new([0.0, 100.0], [0.0, 600.0], 0.0, 128.0, BlurKernel::Tent);
    assert_eq!(axis_4x.inside, 256);
    assert_eq!(axis_4x.tile_sharp_mask(0, 0), 0b1111);
    assert_eq!(axis_4x.tile_sharp_mask(0, 1), 0);

    let axis_start8 =
        ProgressiveAxis::new([0.0, 100.0], [0.0, 600.0], 64.0, 128.0, BlurKernel::Tent);
    assert_eq!(axis_start8.inside, 256);
    assert_eq!(axis_start8.tile_sharp_mask(0, 0), 0);

    // pf5-ramp32 at 4x (m=128, h=4): ty=3 spans r in [9, 13] (ON), ty=4 spans r in [13, 17] (OFF).
    let ramp32 = ProgressiveAxis::new([0.0, 384.0], [0.0, 8576.0], 0.0, 256.0, BlurKernel::Tent);
    assert_eq!(ramp32.inside, 128);
    assert_eq!(ramp32.tile_sharp_mask(0, 3), 0b1111);
    assert_eq!(ramp32.tile_sharp_mask(0, 4), 0);
    assert!(ramp32.box_needs_sharp([[0.0, 100.0], [1536.0, 2560.0]]));
    assert!(!ramp32.box_needs_sharp([[0.0, 100.0], [2048.0, 2560.0]]));
}

#[test]
fn zero_length_axis_and_huge_radius_stay_bounded() {
    let zero = ProgressiveAxis::new([50.0, 50.0], [50.0, 50.0], 16.0, 32.0, BlurKernel::Tent);
    assert!(zero.is_upright);
    assert_eq!(zero.s_theta, 1.0);
    assert!((zero.radius_at(100.0, 200.0) - 16.0 / zero.cell_texels()).abs() < 1e-6);

    let huge = ProgressiveAxis::new([0.0, 0.0], [100.0, 100.0], 0.0, 1e6, BlurKernel::Tent);
    assert_eq!(huge.inside, 1);
    assert!(huge.max_taps <= MAX_TAPS as u32);
}

#[test]
fn gaussian_lut_matches_exp_and_stays_monotonic() {
    for i in 0..=128 {
        let u = i as f32 / 128.0;
        let want = (-4.5_f64 * f64::from(u) * f64::from(u)).exp() as f32;
        assert!((gaussian_weight(u) - want).abs() < 1e-6, "i={i}");
        if i > 0 {
            assert!(GAUSSIAN_LUT[i] <= GAUSSIAN_LUT[i - 1]);
        }
    }
}

/// Builds a synthetic 16x16 table where `r(cy) = 0.5 + 4.0 * cy / 15` matches the eval_all.py probe.
fn synthetic_table(v_perp: [f32; 2], v_par: [f32; 2]) -> (ProgressiveAxis, ProgressiveTable) {
    let is_upright = v_par[0] == 0.0 || v_par[1] == 0.0;
    let axis = ProgressiveAxis {
        start: [0.0, 0.0],
        proj: [0.0, 1.0 / 15.0],
        v_par,
        v_perp,
        s_theta: (f64::from(v_par[0].abs()) + f64::from(v_par[1].abs())),
        is_upright,
        horiz_grad: false,
        rc_start: 0.5,
        rc_end: 4.5,
        rc_max: 4.5,
        inside: 512,
        cells: 1024,
        reach: 8,
        max_taps: 4,
        r_start_cells: 0.5,
        r_delta_cells: 4.0,
        kernel: BlurKernel::Tent,
    };
    let row_u: Vec<[f32; PASS_COUNT]> = (0..16).map(|y| [y as f32 / 15.0; PASS_COUNT]).collect();
    let table = ProgressiveTable {
        size: [16, 16],
        col_u: vec![[0.0; PASS_COUNT]; 16],
        row_u,
        col_bounds: vec![[0, 16]; 16],
        row_bounds: vec![[0, 16]; 16],
    };
    (axis, table)
}

#[test]
fn layer_blur_matches_eval_all_upright_and_slanted() {
    let mut src = vec![[0_u8; 4]; 16 * 16];
    for y in 0..16 {
        for x in 8..16 {
            src[y * 16 + x] = [255; 4];
        }
    }
    let (axis, table) = synthetic_table([1.0, 0.0], [0.0, 1.0]);
    let out = blur_cells(&src, &axis, &table, None, FigmaRounding::Plugin);
    let row = |y: usize| -> Vec<u8> { (4..12).map(|x| out[y * 16 + x][3]).collect() };
    assert_eq!(row(2), [0, 0, 0, 9, 246, 255, 255, 255]);
    assert_eq!(row(8), [0, 0, 21, 80, 175, 233, 255, 255]);
    assert_eq!(row(14), [2, 14, 39, 76, 126, 164, 188, 201]);

    let (axis_s, table_s) = synthetic_table([-0.8, 0.6], [0.6, 0.8]);
    let out_s = blur_cells(&src, &axis_s, &table_s, None, FigmaRounding::Plugin);
    let got_s: Vec<u8> = (4..12).map(|x| out_s[8 * 16 + x][3]).collect();
    let want_s: [u8; 8] = [0, 5, 26, 82, 169, 231, 252, 255];
    for (i, (&g, &w)) in got_s.iter().zip(&want_s).enumerate() {
        assert!(
            g.abs_diff(w) <= 1,
            "slanted col {}: got {g}, want {w}",
            i + 4
        );
    }
}

#[test]
fn bg_blur_matches_eval_all_upright_and_slanted() {
    let mut bg = vec![[255_u8; 4]; 16 * 16];
    for y in 0..16 {
        for x in 0..8 {
            bg[y * 16 + x] = [0, 0, 0, 255];
        }
    }
    let limits = [
        vec![[[(3.25 * 256.0) as i32, (12.75 * 256.0) as i32]; PASS_COUNT]; 16],
        vec![[[(2.5 * 256.0) as i32, (13.5 * 256.0) as i32]; PASS_COUNT]; 16],
    ];
    let (axis, table) = synthetic_table([1.0, 0.0], [0.0, 1.0]);
    let out = blur_cells(&bg, &axis, &table, Some(&limits), FigmaRounding::Plugin);
    let got: Vec<u8> = (3..13).map(|x| out[8 * 16 + x][0]).collect();
    assert_eq!(got, [0, 0, 0, 21, 80, 175, 233, 255, 255, 255]);

    let (axis_s, table_s) = synthetic_table([-0.8, 0.6], [0.6, 0.8]);
    let out_s = blur_cells(&bg, &axis_s, &table_s, Some(&limits), FigmaRounding::Plugin);
    let got_s: Vec<u8> = (3..13).map(|x| out_s[8 * 16 + x][0]).collect();
    let want_s: [u8; 10] = [0, 0, 5, 26, 82, 169, 231, 252, 255, 255];
    for (i, (&g, &w)) in got_s.iter().zip(&want_s).enumerate() {
        assert!(
            g.abs_diff(w) <= 1,
            "slanted bg col {}: got {g}, want {w}",
            i + 3
        );
    }
}

#[test]
fn gaussian_progressive_blur_keeps_flat_colour_and_blurs_step() {
    let flat = vec![[180, 90, 30, 255]; 16 * 16];
    let (mut axis, table) = synthetic_table([1.0, 0.0], [0.0, 1.0]);
    axis.kernel = BlurKernel::Gaussian;
    let out = blur_cells(&flat, &axis, &table, None, FigmaRounding::Export);
    assert_eq!(out[8 * 16 + 8], [180, 90, 30, 255]);

    let mut step = vec![[0_u8; 4]; 16 * 16];
    for y in 0..16 {
        for x in 8..16 {
            step[y * 16 + x] = [255; 4];
        }
    }
    let out_step = blur_cells(&step, &axis, &table, None, FigmaRounding::Export);
    assert!(out_step[8 * 16 + 7][3] > 20 && out_step[8 * 16 + 7][3] < 200);
    assert!(out_step[8 * 16 + 8][3] > out_step[8 * 16 + 7][3]);
}

#[test]
fn progressive_bg_backdrop_reach_grows_on_downscale_and_bounds_unknown_scale() {
    let s = std::f64::consts::SQRT_2;
    let at_1 = progressive_bg_backdrop_reach_design(7.0, s, Some(1.0));
    let at_thumb = progressive_bg_backdrop_reach_design(7.0, s, Some(0.1));
    let at_tiny = progressive_bg_backdrop_reach_design(7.0, s, Some(1.0 / 128.0));
    let unknown = progressive_bg_backdrop_reach_design(7.0, s, None);
    let inactive = progressive_bg_backdrop_reach_design(7.0, s, Some(1.0 / 256.0));

    assert!(at_1 >= 3.0, "scale 1x: {at_1}");
    assert!(at_thumb > at_1, "thumb {at_thumb} <= 1x {at_1}");
    assert!(at_tiny >= 64.0, "scale 1/128: {at_tiny}");
    assert!(
        unknown >= at_tiny && unknown >= at_thumb && unknown >= at_1,
        "unknown {unknown} must bound all active scales ({at_tiny}, {at_thumb}, {at_1})"
    );
    assert_eq!(inactive, 0.0, "inactive scale 1/256 for r=7 must return 0");
}

#[test]
fn evaluate_texel_clamps_sharp_samples_to_512_tile_bounds() {
    let check_axis = |vertical_seam: bool, seam: i32| {
        let (start, end, seen) = if vertical_seam {
            ([0.0, 0.0], [0.0, 2048.0], [seam - 2..seam + 2, 0..2])
        } else {
            ([0.0, 0.0], [2048.0, 0.0], [0..2, seam - 2..seam + 2])
        };
        let axis = ProgressiveAxis::new(start, end, 0.0, 128.0, BlurKernel::Tent);
        assert_eq!(axis.inside, 256);
        let axes = axis.picture_axes(&seen);
        let sharp = ProgressiveSharpGrid::new(&axis, &axes, &seen);
        assert!(sharp.any_sharp);
        let cells = vec![[0_u8; 4]; axes[0].cells as usize * axes[1].cells as usize];
        let stride = axes[0].cells as usize;
        for (row, cy) in seen[1].clone().enumerate() {
            for (col, cx) in seen[0].clone().enumerate() {
                let tx = cx.div_euclid(512);
                let ty = cy.div_euclid(512);
                let got = evaluate_texel(
                    &cells,
                    stride,
                    &axis,
                    &axes,
                    &sharp,
                    col,
                    row,
                    [cx, cy],
                    0,
                    FigmaRounding::Export,
                    |dx, dy| {
                        let sx = cx + dx;
                        let sy = cy + dy;
                        assert_eq!(
                            sx.div_euclid(512),
                            tx,
                            "sharp_at crossed x tile border at ({cx},{cy})+{dx}"
                        );
                        assert_eq!(
                            sy.div_euclid(512),
                            ty,
                            "sharp_at crossed y tile border at ({cx},{cy})+{dy}"
                        );
                        let side = if vertical_seam {
                            sx >= seam
                        } else {
                            sy >= seam
                        };
                        if side { [255; 4] } else { [0, 0, 0, 255] }
                    },
                );
                let on_high = if vertical_seam {
                    cx >= seam
                } else {
                    cy >= seam
                };
                let want_rgb = if on_high { 1.0_f32 } else { 0.0_f32 };
                assert!(
                    (got[0] - want_rgb).abs() < 1e-6 && (got[3] - 1.0).abs() < 1e-6,
                    "seam={seam} vert={vertical_seam} at ({cx},{cy}): got {got:?}, want {want_rgb}"
                );
            }
        }
    };
    check_axis(true, 512);
    check_axis(true, 0);
    check_axis(false, 512);
    check_axis(false, 0);
}

#[test]
fn sharp_read_range_respects_512_tile_edges_and_interior_seams() {
    assert_eq!(sharp_read_range(&(0..512)), [0, 512]);
    assert_eq!(sharp_read_range(&(512..1024)), [512, 1024]);
    assert_eq!(sharp_read_range(&(-512..0)), [-512, 0]);
    assert_eq!(sharp_read_range(&(0..300)), [0, 301]);
    assert_eq!(sharp_read_range(&(300..512)), [299, 512]);
    assert_eq!(sharp_read_range(&(511..513)), [510, 514]);
}

#[test]
fn sharp_trigger_follows_per_pass_jitter_and_rmax_16() {
    // pf5-plat-0.5 at 4x (m=128, h=4): on ty=2 (y=1024..1536), passes 0-1 have r_min=1 (ON), passes 2-3 have r_min>1 and r_max>16 (OFF).
    let plat05 = ProgressiveAxis::new([0.0, 1024.0], [0.0, 1664.0], 4.0, 256.0, BlurKernel::Tent);
    assert_eq!(plat05.inside, 128);
    let seen = [0..2, 1024..1026];
    let axes = plat05.picture_axes(&seen);
    let sharp = ProgressiveSharpGrid::new(&plat05, &axes, &seen);
    let cells = vec![[0_u8; 4]; axes[0].cells as usize * axes[1].cells as usize];
    let stride = axes[0].cells as usize;
    let eval = |pass: usize| {
        evaluate_texel(
            &cells,
            stride,
            &plat05,
            &axes,
            &sharp,
            0,
            0,
            [0, 1024],
            pass,
            FigmaRounding::Export,
            |_, _| [255; 4],
        )[0]
    };
    assert!(eval(0) > 0.5 && eval(1) > 0.5, "passes 0-1 must use sharp");
    assert_eq!(eval(2), 0.0, "pass 2 must not use sharp");
    assert_eq!(eval(3), 0.0, "pass 3 must not use sharp");

    // pf5-plat-3 at 4x (m=128, h=4): plateau tile ty=1 has r_max<=16 (ON), ramp tile ty=2 has r in [6,52] (OFF).
    let plat3 = ProgressiveAxis::new([0.0, 1024.0], [0.0, 1664.0], 24.0, 256.0, BlurKernel::Tent);
    let seen_plat = [0..2, 600..602];
    let axes_plat = plat3.picture_axes(&seen_plat);
    let sharp_plat = ProgressiveSharpGrid::new(&plat3, &axes_plat, &seen_plat);
    assert!(sharp_plat.any_sharp, "r_max=6 <= 16 must enable sharp");
    let seen_ramp = [0..2, 1100..1102];
    let axes_ramp = plat3.picture_axes(&seen_ramp);
    let sharp_ramp = ProgressiveSharpGrid::new(&plat3, &axes_ramp, &seen_ramp);
    assert!(
        !sharp_ramp.any_sharp,
        "ramp tile with r_min=6 and r_max>16 must disable sharp"
    );
}

#[test]
fn picture_axes_bytes_pre_estimate_matches_allocated_and_max_loads_bounds_all_msaa_samples() {
    let axis = ProgressiveAxis::new([0.0, 0.0], [10.0, 0.0], 0.0, 32.0, BlurKernel::Tent);
    let seen = [-10..700, 0..512];
    let axes = axis.picture_axes(&seen);
    assert_eq!(
        ProgressiveAxis::estimate_picture_axes_bytes(&seen),
        axes_bytes(&axes)
    );
    let table = ProgressiveTable::new(&axis, &axes);
    let p0 = &axes[0].parts[0];
    let p1 = &axes[1].parts[0];
    let rx = p0.table().start as u32;
    let rw = p0.table().len() as u32;
    let ry = p1.table().start as u32;
    let rh = p1.table().len() as u32;
    let (loads, submit) = table.max_loads_in_rect(&axis, [rx, ry, rw, rh]);
    for pass in 0..PASS_COUNT {
        for cx in [rx as usize, (rx + rw - 1) as usize] {
            for cy in [ry as usize, (ry + rh - 1) as usize] {
                let r = table.radius_at_cell(&axis, cx, cy, pass);
                let expected = if r <= 1.0 {
                    1
                } else {
                    1 + 2 * u64::from(((r.ceil() as u32).saturating_sub(1)).min(axis.max_taps))
                };
                assert!(loads >= expected && submit >= expected);
            }
        }
    }
}
