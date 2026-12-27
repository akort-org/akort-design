//! The adjustments of an image fill, such as its exposure, on the colour that a pass reads.
//!
//! They work on linear light, a plain power of 2.2, in three steps: contrast, temperature and tint move the
//! colour in Lab, then exposure, highlights and shadows add up to one exposure, and the saturation comes last.
//! Measured on 90 flat colours with six strengths of each and six combinations, on an image that the Export
//! button filters: every colour is within one level. Assumed for images that are read texel by texel.
//!
//! Powers and roots are made of sums and products only, so that the shader (`adjusted` in adjust.wgsl) gives
//! the same bits.

use crate::ir::ImageFilters;
use crate::raster::exact::store;

/// Figma's slider of the contrast goes to 1 and its file says 0.3.
const CONTRAST_PER_UNIT: f32 = 0.3;
/// What is less counts as black.
const LEAST: f32 = 1e-12;
/// Steps of Newton's method that bring a root to the precision of f32.
const ROOT_STEPS: usize = 5;
/// `2 * log2(10)`: an exposure of 1 is a factor of 100.
const EXPOSURE_STOPS: f32 = 6.643_856;
/// Linear light of a middle grey.
const MIDDLE: f32 = 0.217_637_64;
/// How much of its range the light around the middle moves.
const LIGHT_SHARE: f32 = 0.75;

const LUMINANCE: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// From linear light to parts of the white D65, and back.
const TO_WHITE: [[f32; 3]; 3] = [
    [0.433_949_95, 0.376_209_77, 0.189_840_29],
    [0.212_672_88, 0.715_152_14, 0.072_174_99],
    [0.017_756_583, 0.109_467_96, 0.872_775_44],
];
const FROM_WHITE: [[f32; 3]; 3] = [
    [3.079_955, -1.537_139, -0.542_816_1],
    [-0.921_258_6, 1.876_011_1, 0.045_247_51],
    [0.052_887_4, -0.204_025_87, 1.151_138_5],
];

/// The adjustments that change something.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Adjustments {
    pub exposure: f32,
    /// As a file says it.
    pub contrast: f32,
    pub saturation: f32,
    pub temperature: f32,
    pub tint: f32,
    pub highlights: f32,
    pub shadows: f32,
}

impl Adjustments {
    /// `None` for those that leave every colour as it is.
    pub fn new(filters: ImageFilters) -> Option<Self> {
        let within = |value: f32| value.clamp(-1.0, 1.0);
        let new = Self {
            exposure: within(filters.exposure),
            contrast: within(filters.contrast) * CONTRAST_PER_UNIT,
            saturation: within(filters.saturation),
            temperature: within(filters.temperature),
            tint: within(filters.tint),
            highlights: within(filters.highlights),
            shadows: within(filters.shadows),
        };
        new.values()
            .iter()
            .any(|value| *value != 0.0)
            .then_some(new)
    }

    /// As the shader gets them.
    pub fn values(&self) -> [f32; 7] {
        [
            self.exposure,
            self.contrast,
            self.saturation,
            self.temperature,
            self.tint,
            self.highlights,
            self.shadows,
        ]
    }

    /// The other way round from [`Self::values`].
    pub fn of_values(values: [f32; 7]) -> Self {
        let [
            exposure,
            contrast,
            saturation,
            temperature,
            tint,
            highlights,
            shadows,
        ] = values;
        Self {
            exposure,
            contrast,
            saturation,
            temperature,
            tint,
            highlights,
            shadows,
        }
    }

    /// The straight colour from 0 to 1 that Figma draws for another one.
    pub fn color(&self, color: [f32; 3]) -> [f32; 3] {
        let photo = linear(color);
        let mut light = photo;
        if [self.contrast, self.temperature, self.tint] != [0.0; 3] {
            light = within(shifted(light, self.contrast, [self.tint, self.temperature]));
        }
        if [self.exposure, self.highlights, self.shadows] != [0.0; 3] {
            // What counts as light or as shadow is asked of the photo itself.
            let from_middle = luminance(photo) - MIDDLE;
            let lights = share(from_middle, self.highlights) + share(-from_middle, self.shadows);
            light = within(exposed(light, luminance(light), self.exposure + lights));
        }
        if self.saturation != 0.0 {
            light = within(saturated(light, self.saturation));
        }
        encoded(light)
    }

    /// The same for a straight texel.
    pub fn texel(&self, [red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
        let color = self.color([red, green, blue].map(|channel| f32::from(channel) / 255.0));
        let [red, green, blue] = color.map(store);
        [red, green, blue, alpha]
    }
}

fn within(light: [f32; 3]) -> [f32; 3] {
    light.map(|channel| channel.clamp(0.0, 1.0))
}

/// `value^(-1/n)`, first from the bits of the number, whose exponent is nearly its logarithm.
fn inverse_root(value: f32, n: u32) -> f32 {
    let one = 1.0_f32.to_bits();
    let mut root = f32::from_bits(one + one / n - value.to_bits() / n);
    let part = 1.0 / n as f32;
    for _ in 0..ROOT_STEPS {
        let power = (0..n).fold(value, |power, _| power * root);
        root *= (1.0 + part) - power * part;
    }
    root
}

/// `value^2.2`
fn linear(color: [f32; 3]) -> [f32; 3] {
    color.map(|value| {
        if value < LEAST {
            return 0.0;
        }
        let root = inverse_root(value, 5);
        let square = root * root;
        value * value * value * (square * square)
    })
}

/// `value^(1/2.2)`
fn encoded(light: [f32; 3]) -> [f32; 3] {
    light.map(|value| {
        if value < LEAST {
            return 0.0;
        }
        let root = inverse_root(value, 11);
        let square = root * root;
        value * (square * square * square)
    })
}

fn cube_root(value: f32) -> f32 {
    if value < LEAST {
        return 0.0;
    }
    let root = inverse_root(value, 3);
    value * (root * root)
}

/// `2^value` for small values.
fn power_of_two(value: f32) -> f32 {
    /// Of `2^x` around 0.
    const TERMS: [f32; 7] = [
        1.525_273_4e-5,
        1.540_353e-4,
        1.333_355_8e-3,
        9.618_129e-3,
        5.550_411e-2,
        0.240_226_5,
        std::f32::consts::LN_2,
    ];
    let whole = (value + 0.5).floor();
    let rest = value - whole;
    let part = TERMS.iter().fold(0.0, |sum, term| sum * rest + term) * rest + 1.0;
    part * f32::from_bits(((whole as i32 + 127) as u32) << 23)
}

fn dot(row: [f32; 3], [x, y, z]: [f32; 3]) -> f32 {
    row[0] * x + row[1] * y + row[2] * z
}

fn luminance(light: [f32; 3]) -> f32 {
    dot(LUMINANCE, light)
}

/// The exposure of a colour that lies so far on the side of the highlights or of the shadows.
fn share(distance: f32, amount: f32) -> f32 {
    let distance = distance.max(0.0);
    LIGHT_SHARE * amount * (distance / (1.0 + 4.0 * (distance * distance)).sqrt())
}

/// Lightens or darkens a colour of luminance `own` along a curve that keeps black and nearly white.
fn exposed(light: [f32; 3], own: f32, exposure: f32) -> [f32; 3] {
    let gain = power_of_two(EXPOSURE_STOPS * exposure);
    let grown = gain - 1.0;
    // Colours are drawn towards their grey before the curve and pushed away again after it.
    let greyer = light.map(|channel| 0.25 * channel + 0.75 * own);
    if exposure >= 0.0 {
        let below = 1.0 + grown * own;
        return [0, 1, 2].map(|c: usize| {
            let lit = gain * (light[c] + (grown * own) * greyer[c]);
            lit / (below * (1.0 + grown * greyer[c]))
        });
    }
    let slope = 1.0 + exposure * 0.0625;
    let curve = |x: f32| (gain * slope) * x / (1.0 + (grown * slope) * x);
    let grey = curve(own);
    let five = -5.0 * exposure;
    let fades = 0.75 * five / (1.0 + five);
    let push = 4.0 * (1.0 - fades * (own * own));
    greyer.map(|channel| grey + push * (curve(channel) - grey))
}

fn saturated(light: [f32; 3], amount: f32) -> [f32; 3] {
    /// Keeps the quotients of a grey finite.
    const GUARD: f32 = 1e-6;
    const MOST: f32 = 2.0;
    let own = luminance(light);
    let factor = if amount < 0.0 {
        1.0 + amount
    } else {
        let [red, green, blue] = light;
        let to_black = own / (own - red.min(green).min(blue) + GUARD);
        let to_white = (1.0 - own).max(0.0) / (red.max(green).max(blue) - own + GUARD);
        (1.0 + amount * (to_black.min(to_white) - 1.0)).min(MOST)
    };
    light.map(|channel| own + factor * (channel - own))
}

/// Moves a colour in CIE Lab without the straight piece near black: its lightness by the contrast, and `[a, b]`.
fn shifted(light: [f32; 3], contrast: f32, [tint, temperature]: [f32; 2]) -> [f32; 3] {
    /// Of `a` or `b` for the whole range of a slider.
    const MOST_SHIFT: f32 = 30.0;
    let [x, y, z] = TO_WHITE.map(|row| cube_root(dot(row, light)));
    let lightness = 116.0 * y - 16.0;
    let lightness = if contrast < 0.0 {
        50.0 + (1.0 + 0.8 * contrast) * (lightness - 50.0)
    } else {
        let u = ((lightness - 20.0) * (1.0 / 60.0)).clamp(0.0, 1.0);
        let step = u * u * u * (u * (6.0 * u - 15.0) + 10.0);
        lightness + contrast * (100.0 * step - lightness)
    };
    let moved = (lightness + 16.0) * (1.0 / 116.0);
    let across = (x - y) + tint * (MOST_SHIFT / 500.0);
    let down = (y - z) + temperature * (MOST_SHIFT / 200.0);
    let parts = [moved + across, moved, moved - down].map(|side| side * side * side);
    FROM_WHITE.map(|row| dot(row, parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(set: impl Fn(&mut ImageFilters)) -> Adjustments {
        let mut filters = ImageFilters::default();
        set(&mut filters);
        Adjustments::new(filters).unwrap()
    }

    #[test]
    fn roots_and_powers_are_as_good_as_f32() {
        let is_near = |found: f32, exact: f64| (f64::from(found) - exact).abs() < 1e-6 * exact;
        for step in 1..=4096 {
            let value = step as f32 / 4096.0;
            let exact = f64::from(value);
            assert!(is_near(linear([value; 3])[0], exact.powf(2.2)), "{value}");
            assert!(
                is_near(encoded([value; 3])[0], exact.powf(1.0 / 2.2)),
                "{value}"
            );
            assert!(is_near(cube_root(value), exact.cbrt()), "{value}");
            let power = (value - 0.5) * 14.0;
            assert!(
                is_near(power_of_two(power), f64::from(power).exp2()),
                "{power}"
            );
        }
        assert_eq!((linear([0.0; 3]), encoded([0.0; 3])), ([0.0; 3], [0.0; 3]));
    }

    #[test]
    fn half_a_slider_gives_the_colours_of_figma() {
        // Flat places of the cells `adj-*` at 2x: the photo there and what Figma makes of it.
        type Set = fn(&mut ImageFilters, f32);
        let cases: [(Set, f32, [f32; 3], [f32; 3]); 14] = [
            (
                |f, v| f.exposure = v,
                0.5,
                [39.7, 12.7, 0.0],
                [109.0, 37.0, 13.0],
            ),
            (
                |f, v| f.exposure = v,
                -0.5,
                [166.3, 49.3, 255.0],
                [66.0, 12.0, 111.0],
            ),
            (
                |f, v| f.contrast = v,
                0.5,
                [156.7, 60.8, 0.0],
                [147.0, 54.0, 0.0],
            ),
            (
                |f, v| f.contrast = v,
                -0.5,
                [39.7, 12.7, 0.0],
                [52.0, 22.0, 11.0],
            ),
            (
                |f, v| f.saturation = v,
                0.5,
                [183.7, 67.0, 203.2],
                [194.0, 49.0, 215.0],
            ),
            (
                |f, v| f.saturation = v,
                -0.5,
                [151.7, 49.3, 0.0],
                [124.0, 69.0, 61.0],
            ),
            (
                |f, v| f.temperature = v,
                0.5,
                [49.3, 65.3, 255.0],
                [101.0, 60.0, 228.0],
            ),
            (
                |f, v| f.temperature = v,
                -0.5,
                [193.3, 49.3, 255.0],
                [172.0, 57.0, 255.0],
            ),
            (
                |f, v| f.tint = v,
                0.5,
                [156.7, 49.3, 0.0],
                [174.0, 12.0, 13.0],
            ),
            (
                |f, v| f.tint = v,
                -0.5,
                [151.7, 49.3, 0.0],
                [135.0, 65.0, 0.0],
            ),
            (
                |f, v| f.highlights = v,
                0.5,
                [118.3, 172.7, 255.0],
                [136.0, 187.0, 255.0],
            ),
            (
                |f, v| f.highlights = v,
                -0.5,
                [150.3, 172.7, 255.0],
                [134.0, 156.0, 240.0],
            ),
            (
                |f, v| f.shadows = v,
                0.5,
                [71.7, 12.7, 0.0],
                [83.0, 15.0, 3.0],
            ),
            (
                |f, v| f.shadows = v,
                -0.5,
                [49.3, 12.7, 255.0],
                [44.0, 7.0, 237.0],
            ),
        ];
        for (index, (set, value, photo, figma)) in cases.into_iter().enumerate() {
            let adjustments = only(|filters| set(filters, value));
            let found = adjustments
                .color(photo.map(|v| v / 255.0))
                .map(|v| v * 255.0);
            for (found, figma) in found.into_iter().zip(figma) {
                assert!((found - figma).abs() <= 1.0, "{index}: {found} {figma}");
            }
        }
    }

    #[test]
    fn other_strengths_and_several_at_once_give_the_colours_of_figma() {
        // Flat squares of the cells `aj-saturation+0.25`, `aj-saturation+1`, `aj2-exp-con`, `aj2-dashstack` and `aj2-all` at 1x.
        const PHOTO: [[u8; 3]; 3] = [[64, 64, 128], [192, 128, 192], [192, 128, 64]];
        let saturated = |saturation| ImageFilters {
            saturation,
            ..ImageFilters::default()
        };
        let cases = [
            (
                saturated(0.25),
                [[56, 56, 163], [210, 115, 210], [194, 127, 56]],
            ),
            (
                saturated(1.0),
                [[56, 56, 164], [225, 101, 225], [201, 125, 1]],
            ),
            (
                ImageFilters {
                    exposure: 0.25,
                    contrast: 0.5,
                    ..ImageFilters::default()
                },
                [[89, 91, 181], [239, 191, 238], [240, 188, 141]],
            ),
            (
                ImageFilters {
                    exposure: -0.330_508_5,
                    contrast: 1.0,
                    saturation: -0.703_389_8,
                    ..ImageFilters::default()
                },
                [[26, 27, 38], [110, 94, 110], [103, 86, 77]],
            ),
            (
                ImageFilters {
                    exposure: 0.25,
                    contrast: 0.25,
                    saturation: 0.25,
                    temperature: 0.25,
                    tint: 0.25,
                    highlights: 0.25,
                    shadows: 0.25,
                },
                [[145, 83, 201], [252, 184, 229], [250, 182, 130]],
            ),
        ];
        for (filters, figma) in cases {
            let adjustments = Adjustments::new(filters).unwrap();
            for (photo, figma) in PHOTO.into_iter().zip(figma) {
                let found = adjustments.color(photo.map(|v| f32::from(v) / 255.0));
                let is_near =
                    |(found, figma): (f32, i32)| (found * 255.0 - figma as f32).abs() < 1.0;
                assert!(
                    found.into_iter().zip(figma).all(is_near),
                    "{filters:?} {photo:?}: {found:?} {figma:?}"
                );
            }
        }
        assert_eq!(Adjustments::new(ImageFilters::default()), None);
    }
}
