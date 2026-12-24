//! What the alpha of an image's texels allows its draws to leave out.

/// Texels looked at before the search may end early.
const RUN: usize = 1024;

/// The alpha bytes that occur in an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::raster::gpu) enum ImageAlpha {
    /// 255 alone.
    Opaque,
    /// 0, maybe beside 255.
    Binary,
    /// Any other byte.
    Partial,
}

impl ImageAlpha {
    pub(super) fn of(rgba: &[u8]) -> Self {
        let mut has_clear = false;
        for run in rgba.as_chunks::<4>().0.chunks(RUN) {
            let mut has_partial = false;
            for [_, _, _, alpha] in run {
                has_clear |= *alpha == 0;
                has_partial |= !matches!(alpha, 0 | 255);
            }
            if has_partial {
                return Self::Partial;
            }
        }
        if has_clear {
            Self::Binary
        } else {
            Self::Opaque
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_texel_anywhere_decides_the_class() {
        const TEXELS: usize = 2 * RUN + 37;
        let class = |alphas: &[(usize, u8)]| {
            // Colour bytes must not count.
            let mut rgba = [0, 7, 255, 255].repeat(TEXELS);
            for &(texel, alpha) in alphas {
                rgba[4 * texel + 3] = alpha;
            }
            ImageAlpha::of(&rgba)
        };
        assert_eq!(class(&[]), ImageAlpha::Opaque);
        for texel in [0, RUN - 1, RUN, TEXELS - 1] {
            assert_eq!(class(&[(texel, 0)]), ImageAlpha::Binary, "{texel}");
            for alpha in [1, 128, 254] {
                let classes = [&[(texel, alpha)][..], &[(5, 0), (texel, alpha)]].map(class);
                assert_eq!(classes, [ImageAlpha::Partial; 2], "{alpha} at {texel}");
            }
        }
    }
}
