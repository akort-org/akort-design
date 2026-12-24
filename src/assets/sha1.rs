//! SHA-1, by which Figma names the images in a file. It proves nothing about their content; that stays SHA-256.

const BLOCK_BYTES: usize = 64;
const LENGTH_BYTES: usize = 8;

pub(crate) struct Sha1 {
    state: [u32; 5],
    block: [u8; BLOCK_BYTES],
    byte_len: u64,
}

impl Sha1 {
    pub(crate) fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xefcd_ab89,
                0x98ba_dcfe,
                0x1032_5476,
                0xc3d2_e1f0,
            ],
            block: [0; BLOCK_BYTES],
            byte_len: 0,
        }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let at = (self.byte_len % BLOCK_BYTES as u64) as usize;
            self.block[at] = byte;
            self.byte_len += 1;
            if at + 1 == BLOCK_BYTES {
                self.compress();
            }
        }
    }

    pub(crate) fn finish_hex(mut self) -> String {
        let bit_len = self.byte_len * 8;
        self.update(&[0x80]);
        while self.byte_len % BLOCK_BYTES as u64 != (BLOCK_BYTES - LENGTH_BYTES) as u64 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        self.state
            .iter()
            .map(|word| format!("{word:08x}"))
            .collect()
    }

    fn compress(&mut self) {
        let mut words = [0_u32; 80];
        for (word, bytes) in words.iter_mut().zip(self.block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for at in 16..words.len() {
            let mixed = words[at - 3] ^ words[at - 8] ^ words[at - 14] ^ words[at - 16];
            words[at] = mixed.rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (at, word) in words.into_iter().enumerate() {
            let (choice, constant) = match at {
                0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = [choice, e, constant, word]
                .into_iter()
                .fold(a.rotate_left(5), u32::wrapping_add);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (word, add) in self.state.iter_mut().zip([a, b, c, d, e]) {
            *word = word.wrapping_add(add);
        }
    }
}

/// The name that Figma gives an image with these bytes.
pub fn figma_image_name(bytes: &[u8]) -> String {
    let mut hash = Sha1::new();
    hash.update(bytes);
    hash.finish_hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        let mut hash = Sha1::new();
        hash.update(bytes);
        hash.finish_hex()
    }

    /// The examples of FIPS 180 and RFC 3174, and every length around the padding.
    #[test]
    fn known_digests() {
        for (text, digest) in [
            (&b""[..], "da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            (b"abc", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "84983e441c3bd26ebaae4aa1f95129e5e54670f1",
            ),
            (
                &[b'a'; 1_000_000],
                "34aa973cd4c4daa4f61eeb2bdbad27316534016f",
            ),
        ] {
            assert_eq!(hex(text), digest);
        }
        let digests = [
            "c1c8bbdc22796e28c0e15163d20899b65621d65a",
            "c2db330f6083854c99d4b5bfb6e8f29f201be699",
            "0098ba824b5c16427bd7a1122a5a442a25ec644d",
        ];
        for (length, digest) in [55, 56, 64].into_iter().zip(digests) {
            assert_eq!(hex(&vec![b'a'; length]), digest, "{length}");
        }
    }

    #[test]
    fn pieces_hash_like_the_whole() {
        let bytes: Vec<u8> = (0..500_u32).map(|v| (v * 7) as u8).collect();
        let mut hash = Sha1::new();
        for piece in bytes.chunks(37) {
            hash.update(piece);
        }
        assert_eq!(hash.finish_hex(), hex(&bytes));
    }
}
