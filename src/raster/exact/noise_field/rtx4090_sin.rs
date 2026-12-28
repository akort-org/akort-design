//! Portable pure-`u32` bit-exact model of NVIDIA RTX 4090 (Ada SM 8.9) `FMUL.RZ(x, 0x3e22f983)` + `MUFU.SIN`.

/// 64-segment fixed-point quadratic LUT `(C0 @ 2^-25, C1 @ 2^-20, C2 @ 2^-22)` measured on RTX 4090.
const MUFU_SIN_LUT: [(u32, u32, u32); 64] = [
    (0, 25737, 14),
    (823_463, 25730, 48),
    (1_646_436, 25706, 76),
    (2_468_414, 25668, 110),
    (3_288_906, 25613, 137),
    (4_107_418, 25544, 171),
    (4_923_453, 25459, 201),
    (5_736_526, 25358, 229),
    (6_546_141, 25243, 262),
    (7_351_816, 25112, 292),
    (8_153_060, 24966, 322),
    (8_949_394, 24805, 352),
    (9_740_335, 24629, 381),
    (10_525_413, 24438, 410),
    (11_304_145, 24233, 441),
    (12_076_070, 24013, 470),
    (12_840_725, 23778, 497),
    (13_597_643, 23529, 525),
    (14_346_367, 23266, 553),
    (15_086_452, 22989, 581),
    (15_817_450, 22698, 608),
    (16_538_916, 22394, 637),
    (17_250_422, 22076, 664),
    (17_951_542, 21744, 688),
    (18_641_840, 21400, 715),
    (19_320_916, 21042, 738),
    (19_988_350, 20672, 763),
    (20_643_746, 20290, 790),
    (21_286_703, 19895, 812),
    (21_916_841, 19489, 839),
    (22_533_776, 19070, 859),
    (23_137_138, 18640, 881),
    (23_726_565, 18199, 904),
    (24_301_698, 17747, 926),
    (24_862_194, 17284, 946),
    (25_407_711, 16811, 967),
    (25_937_924, 16328, 988),
    (26_452_518, 15834, 1004),
    (26_951_170, 15332, 1025),
    (27_433_593, 14820, 1043),
    (27_899_488, 14299, 1059),
    (28_348_583, 13769, 1074),
    (28_780_594, 13232, 1093),
    (29_195_273, 12686, 1107),
    (29_592_364, 12133, 1123),
    (29_971_632, 11572, 1136),
    (30_332_846, 11004, 1148),
    (30_675_788, 10430, 1162),
    (31_000_253, 9849, 1172),
    (31_306_042, 9263, 1185),
    (31_592_974, 8671, 1196),
    (31_860_879, 8073, 1203),
    (32_109_590, 7471, 1213),
    (32_338_961, 6864, 1220),
    (32_548_845, 6254, 1230),
    (32_739_132, 5639, 1236),
    (32_909_694, 5021, 1242),
    (33_060_432, 4400, 1247),
    (33_191_257, 3776, 1250),
    (33_302_087, 3151, 1258),
    (33_392_857, 2523, 1260),
    (33_463_517, 1893, 1260),
    (33_514_014, 1263, 1263),
    (33_544_326, 632, 1265),
];

/// Exact round-toward-zero IEEE-754 `f32` multiply `a * b` for non-negative finite `a, b`.
#[inline]
pub fn mul_rz_f32_nonneg(a: f32, b: f32) -> f32 {
    let p = f64::from(a) * f64::from(b);
    let pf = p as f32;
    if f64::from(pf) > p {
        f32::from_bits(pf.to_bits() - 1)
    } else {
        pf
    }
}

/// Truncated symmetric squarer (`K = 19`) on 17-bit intra-segment offset `dx`, pure `u32` matching WGSL.
#[inline]
fn sfu_sq_k19(dx: u32) -> u32 {
    let mut sq = 0_u32;
    let mut i = 2_u32;
    while i < 17 {
        if ((dx >> i) & 1) != 0 {
            if 2 * i >= 19 {
                sq += 1_u32 << (2 * i - 19);
            }
            let min_j = if 18 - i > i + 1 { 18 - i } else { i + 1 };
            if min_j < 17 {
                sq += (dx >> min_j) << (i + min_j + 1 - 19);
            }
        }
        i += 1;
    }
    sq
}

/// Pure-`u32` evaluation of RTX 4090 `MUFU.SIN` on quadrant phase `t23 in 0..2^23`, mirroring `noise_core.wgsl`.
#[inline]
pub fn mufu_sin_quadrant_rtx4090(t23: u32) -> u32 {
    if t23 == 0 {
        return 0;
    }
    let seg = (t23 >> 17) as usize;
    let dx = t23 & 0x1_ffff;
    let (c0, c1, c2) = MUFU_SIN_LUT[seg];
    let sq = sfu_sq_k19(dx);
    let c0_hi = c0 >> 4;
    let c0_lo = (c0 & 0xf) << 12;
    let p1 = c1.wrapping_mul(dx);
    let p1_hi = p1 >> 16;
    let p1_lo = p1 & 0xffff;
    let p2 = c2.wrapping_mul(sq);
    let p2_hi = p2 >> 16;
    let p2_lo = p2 & 0xffff;
    let sum_lo = c0_lo + p1_lo;
    let sum_hi = c0_hi + p1_hi + (sum_lo >> 16);
    let sum_lo_16 = sum_lo & 0xffff;
    let borrow = u32::from(sum_lo_16 < p2_lo);
    let acc_lo = (sum_lo_16 + (borrow << 16)) - p2_lo;
    let acc_hi = sum_hi - p2_hi - borrow;
    if acc_hi == 0 && acc_lo == 0 {
        return 0;
    }
    let bit_len = if acc_hi == 0 {
        32 - acc_lo.leading_zeros()
    } else {
        16 + (32 - acc_hi.leading_zeros())
    };
    let exp = bit_len + 89;
    let mant = if bit_len >= 24 {
        let sh = bit_len - 24;
        (acc_hi << (16 - sh)) | (acc_lo >> sh)
    } else {
        ((acc_hi << 16) | acc_lo) << (24 - bit_len)
    };
    (exp << 23) | (mant & 0x007f_ffff)
}

/// Portable pure-`u32` bit-exact emulation of RTX 4090 WGSL `sin(theta)` (`FMUL.RZ(x, 0x3e22f983)` + `MUFU.SIN`).
#[inline]
pub fn mufu_sin_rtx4090(theta: f32) -> f32 {
    let raw = theta.to_bits();
    let sign_bit = raw & 0x8000_0000;
    let ax_bits = raw & 0x7fff_ffff;
    let exp_x = ax_bits >> 23;
    if exp_x == 0 || exp_x == 0xff {
        return if exp_x == 0 {
            f32::from_bits(sign_bit)
        } else {
            0.0
        };
    }
    let sig_x = (ax_bits & 0x007f_ffff) | 0x0080_0000;
    let x_hi = sig_x >> 12;
    let x_lo = sig_x & 0xfff;
    // Exact 24x24->48 bit integer multiply by significand 0x00a2f983 of 0x3e22f983 (1 / 2pi).
    let p0 = x_lo * 0x0983;
    let p1 = x_hi * 0x0983 + x_lo * 0x0a2f + (p0 >> 12);
    let p2 = x_hi * 0x0a2f + (p1 >> 12);
    let (sig_p, exp_p) = if (p2 >> 23) != 0 {
        (p2, (exp_x as i32) - 129)
    } else {
        ((p2 << 1) | ((p1 >> 11) & 1), (exp_x as i32) - 130)
    };
    if exp_p >= 23 {
        return f32::from_bits(sign_bit);
    }
    let shift = exp_p + 2;
    let u25 = if shift >= 0 {
        (sig_p << (shift as u32)) & 0x01ff_ffff
    } else if shift <= -24 {
        0
    } else {
        (sig_p >> ((-shift) as u32)) & 0x01ff_ffff
    };
    let q = u25 >> 23;
    let t23 = u25 & 0x007f_ffff;
    let folded = if (q & 1) != 0 { t23 ^ 0x007f_ffff } else { t23 };
    let mag_bits = mufu_sin_quadrant_rtx4090(folded);
    let out_sign = sign_bit ^ ((q & 2) << 30);
    f32::from_bits(out_sign | mag_bits)
}
