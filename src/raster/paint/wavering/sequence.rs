//! C++11 `std::mt19937` wavering stroke sequence `u_k = d[6 + 4*(k - 1)]` in `[-1, 1]`.

const N: usize = 624;
const M: usize = 397;
const MATRIX_A: u32 = 0x9908_b0df;
const UPPER_MASK: u32 = 0x8000_0000;
const LOWER_MASK: u32 = 0x7fff_ffff;

/// Standard C++11 `std::mt19937` generator (32-bit Mersenne Twister).
pub(super) struct Mt19937 {
    state: [u32; N],
    idx: usize,
}

impl Mt19937 {
    pub(super) fn new(seed: u32) -> Self {
        let mut state = [0_u32; N];
        state[0] = seed;
        for i in 1..N {
            let prev = state[i - 1];
            state[i] = 1_812_433_253_u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, idx: N }
    }

    fn twist(&mut self) {
        for k in 0..N {
            let y = (self.state[k] & UPPER_MASK) | (self.state[(k + 1) % N] & LOWER_MASK);
            let mut next = self.state[(k + M) % N] ^ (y >> 1);
            if y & 1 != 0 {
                next ^= MATRIX_A;
            }
            self.state[k] = next;
        }
        self.idx = 0;
    }

    pub(super) fn next_u32(&mut self) -> u32 {
        if self.idx >= N {
            self.twist();
        }
        let mut y = self.state[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// C++11 `std::uniform_real_distribution<double>(-1.0, 1.0)` from two `u32` draws.
    fn next_uniform_neg1_1(&mut self) -> f64 {
        let r0 = self.next_u32();
        let r1 = self.next_u32();
        let u01 = (f64::from(r0) + f64::from(r1) * 4_294_967_296.0) / 18_446_744_073_709_551_616.0;
        -1.0 + 2.0 * u01
    }
}

/// Streaming wavering displacement sequence yielding `u_k = d[6 + 4*(k - 1)]` for `k = 1, 2, ...`.
pub(super) struct WaveSequence {
    rng: Mt19937,
}

impl WaveSequence {
    pub(super) fn new(seed: u32) -> Self {
        let mut rng = Mt19937::new(seed);
        // Skip d[0..3] (6 u32 draws); next_u skips 3 unused doubles before each u_k.
        for _ in 0..6 {
            let _ = rng.next_u32();
        }
        Self { rng }
    }

    pub(super) fn next_u(&mut self) -> f64 {
        for _ in 0..6 {
            let _ = self.rng.next_u32();
        }
        self.rng.next_uniform_neg1_1()
    }
}

#[cfg(test)]
mod tests {
    use super::{Mt19937, WaveSequence};

    #[test]
    fn mt19937_seed_5489_matches_published_10000th_output() {
        let mut rng = Mt19937::new(5489);
        let mut last = 0_u32;
        for _ in 0..10_000 {
            last = rng.next_u32();
        }
        assert_eq!(last, 4_123_659_995);
    }

    #[test]
    fn wave_sequence_matches_reference_u_k_and_separates_seeds() {
        let mut s0 = WaveSequence::new(0);
        let got0 = [s0.next_u(), s0.next_u(), s0.next_u()];
        let want0 = [
            -0.404_930_789_285_531_6,
            0.624_337_453_298_142_7,
            -0.325_207_676_705_421_83,
        ];
        for (a, b) in got0.iter().zip(want0.iter()) {
            assert!((a - b).abs() <= 1e-15, "got {a}, want {b}");
        }

        let mut s1 = WaveSequence::new(1);
        let mut s2 = WaveSequence::new(2);
        let u1 = s1.next_u();
        let u2 = s2.next_u();
        assert!((-1.0..=1.0).contains(&u1) && (-1.0..=1.0).contains(&u2));
        assert_ne!(u1, got0[0]);
        assert_ne!(u2, got0[0]);
        assert_ne!(u1, u2);
    }
}
