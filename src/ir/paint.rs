use serde::{Deserialize, Serialize};

use crate::ir::node::Transform2D;
use crate::ir::wire_types::{UnknownEffectRaw, UnknownPaintRaw};
use crate::ir::{WireGuid, normalize_f32};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Default for ColorRgba {
    fn default() -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }
    }
}

impl ColorRgba {
    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: normalize_f32(r),
            g: normalize_f32(g),
            b: normalize_f32(b),
            a: normalize_f32(a),
        }
    }

    pub fn normalize(&mut self) {
        self.r = normalize_f32(self.r);
        self.g = normalize_f32(self.g);
        self.b = normalize_f32(self.b);
        self.a = normalize_f32(self.a);
    }

    pub fn to_hex_string(&self) -> String {
        let to_u8 = |c: f32| -> u8 { (c.clamp(0.0, 1.0) * 255.0).round() as u8 };
        let r = to_u8(self.r);
        let g = to_u8(self.g);
        let b = to_u8(self.b);
        let a = to_u8(self.a);
        if a == u8::MAX {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.strip_prefix('#').unwrap_or(hex);
        let bytes = s.as_bytes();
        let hex_nibble = |b: u8| -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            }
        };
        let hex_byte =
            |hi: u8, lo: u8| -> Option<u8> { Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?) };
        let (r, g, b, a) = match bytes.len() {
            3 => {
                let r = hex_nibble(bytes[0])? * 17;
                let g = hex_nibble(bytes[1])? * 17;
                let b = hex_nibble(bytes[2])? * 17;
                (r, g, b, u8::MAX)
            }
            4 => {
                let r = hex_nibble(bytes[0])? * 17;
                let g = hex_nibble(bytes[1])? * 17;
                let b = hex_nibble(bytes[2])? * 17;
                let a = hex_nibble(bytes[3])? * 17;
                (r, g, b, a)
            }
            6 => {
                let r = hex_byte(bytes[0], bytes[1])?;
                let g = hex_byte(bytes[2], bytes[3])?;
                let b = hex_byte(bytes[4], bytes[5])?;
                (r, g, b, u8::MAX)
            }
            8 => {
                let r = hex_byte(bytes[0], bytes[1])?;
                let g = hex_byte(bytes[2], bytes[3])?;
                let b = hex_byte(bytes[4], bytes[5])?;
                let a = hex_byte(bytes[6], bytes[7])?;
                (r, g, b, a)
            }
            _ => return None,
        };
        Some(Self::new(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(a) / 255.0,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GradientStop {
    pub position: f32,
    pub color: ColorRgba,
    pub token_ref: Option<String>,
}

impl GradientStop {
    pub fn normalize(&mut self) {
        self.position = normalize_f32(self.position);
        self.color.normalize();
    }
}

/// The colour space in which a gradient mixes its stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum InterpolationSpace {
    /// The space of the document.
    #[default]
    Default,
    Oklab,
    Oklch,
    Hsl,
    SrgbLinear,
}

/// Which way around the circle the hue goes in a space that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum HueMethod {
    #[default]
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct GradientInterpolation {
    pub space: InterpolationSpace,
    pub hue: HueMethod,
}

/// Each space with its name in a `.fig` and in the language.
pub(crate) const INTERPOLATION_SPACES: [(InterpolationSpace, &str, &str); 5] = [
    (InterpolationSpace::Default, "DEFAULT", "default"),
    (InterpolationSpace::Oklab, "OKLAB", "oklab"),
    (InterpolationSpace::Oklch, "OKLCH", "oklch"),
    (InterpolationSpace::Hsl, "HSL", "hsl"),
    (InterpolationSpace::SrgbLinear, "SRGB_LINEAR", "srgb-linear"),
];

/// Each way with its name in a `.fig` and in the language.
pub(crate) const HUE_METHODS: [(HueMethod, &str, &str); 4] = [
    (HueMethod::Shorter, "SHORTER", "shorter"),
    (HueMethod::Longer, "LONGER", "longer"),
    (HueMethod::Increasing, "INCREASING", "increasing"),
    (HueMethod::Decreasing, "DECREASING", "decreasing"),
];

/// The names of `value` in a `.fig` and in the language.
pub(crate) fn names_of<T: PartialEq + Copy>(
    value: T,
    table: &[(T, &'static str, &'static str)],
) -> (&'static str, &'static str) {
    let row = table.iter().find(|(known, ..)| *known == value);
    row.map_or(("", ""), |(_, wire, word)| (wire, word))
}

impl GradientInterpolation {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ImageScaleMode {
    #[default]
    Fill,
    Fit,
    Crop,
    Tile,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct ImageFilters {
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub temperature: f32,
    pub tint: f32,
    pub highlights: f32,
    pub shadows: f32,
}

impl ImageFilters {
    pub fn normalize(&mut self) {
        self.exposure = normalize_f32(self.exposure);
        self.contrast = normalize_f32(self.contrast);
        self.saturation = normalize_f32(self.saturation);
        self.temperature = normalize_f32(self.temperature);
        self.tint = normalize_f32(self.tint);
        self.highlights = normalize_f32(self.highlights);
        self.shadows = normalize_f32(self.shadows);
    }
}

/// How the tiles of a pattern are staggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternTileType {
    #[default]
    Rectangular,
    /// Every other row is shifted by half a column.
    HorizontalHexagonal,
    /// Every other column is shifted by half a row.
    VerticalHexagonal,
}

/// Which edge of the filled box one tile is flush with, along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternAlignment {
    #[default]
    Start,
    Center,
    End,
}

/// The typed view of [`PaintKind::Pattern`], decoded on demand; the raw paint stays the only stored form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatternPaint {
    /// The node whose subtree is one tile.
    pub source: Option<WireGuid>,
    pub tile_type: PatternTileType,
    pub scaling_factor: f32,
    /// Gap between tiles as a fraction of the tile size, for x and y.
    pub spacing: [f32; 2],
    pub horizontal_alignment: PatternAlignment,
    pub vertical_alignment: PatternAlignment,
    /// The paint also carries a rotation or a transform, which no known file uses.
    pub has_transform: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PaintKind {
    Solid {
        color: ColorRgba,
        token_ref: Option<String>,
    },
    GradientLinear {
        stops: Vec<GradientStop>,
        transform: Transform2D,
        #[serde(default, skip_serializing_if = "GradientInterpolation::is_default")]
        interpolation: GradientInterpolation,
    },
    GradientRadial {
        stops: Vec<GradientStop>,
        transform: Transform2D,
        #[serde(default, skip_serializing_if = "GradientInterpolation::is_default")]
        interpolation: GradientInterpolation,
    },
    GradientAngular {
        stops: Vec<GradientStop>,
        transform: Transform2D,
        #[serde(default, skip_serializing_if = "GradientInterpolation::is_default")]
        interpolation: GradientInterpolation,
    },
    GradientDiamond {
        stops: Vec<GradientStop>,
        transform: Transform2D,
        #[serde(default, skip_serializing_if = "GradientInterpolation::is_default")]
        interpolation: GradientInterpolation,
    },
    Image {
        asset_hash: String,
        scale_mode: ImageScaleMode,
        image_transform: Option<Transform2D>,
        scaling_factor: f32,
        filters: Option<ImageFilters>,
        /// In degrees, as Figma turns an image inside its box, in steps of 90.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f32,
    },
    Pattern {
        raw: UnknownPaintRaw,
    },
    Video {
        video_hash: String,
        poster_hash: Option<String>,
    },
    Custom {
        kind: String,
        raw: UnknownPaintRaw,
    },
}

impl Default for PaintKind {
    fn default() -> Self {
        Self::Solid {
            color: ColorRgba::default(),
            token_ref: None,
        }
    }
}

impl PaintKind {
    /// How a gradient mixes its stops; `None` for any other paint.
    pub fn interpolation(&self) -> Option<GradientInterpolation> {
        match self {
            Self::GradientLinear { interpolation, .. }
            | Self::GradientRadial { interpolation, .. }
            | Self::GradientAngular { interpolation, .. }
            | Self::GradientDiamond { interpolation, .. } => Some(*interpolation),
            _ => None,
        }
    }

    /// The stops of a gradient; none for another paint.
    pub(crate) fn stops(&self) -> &[GradientStop] {
        match self {
            Self::GradientLinear { stops, .. }
            | Self::GradientRadial { stops, .. }
            | Self::GradientAngular { stops, .. }
            | Self::GradientDiamond { stops, .. } => stops,
            _ => &[],
        }
    }

    pub(crate) fn stops_mut(&mut self) -> &mut [GradientStop] {
        match self {
            Self::GradientLinear { stops, .. }
            | Self::GradientRadial { stops, .. }
            | Self::GradientAngular { stops, .. }
            | Self::GradientDiamond { stops, .. } => stops,
            _ => &mut [],
        }
    }

    pub fn interpolation_mut(&mut self) -> Option<&mut GradientInterpolation> {
        match self {
            Self::GradientLinear { interpolation, .. }
            | Self::GradientRadial { interpolation, .. }
            | Self::GradientAngular { interpolation, .. }
            | Self::GradientDiamond { interpolation, .. } => Some(interpolation),
            _ => None,
        }
    }

    pub fn normalize(&mut self) {
        match self {
            Self::Solid { color, .. } => color.normalize(),
            Self::GradientLinear {
                stops, transform, ..
            }
            | Self::GradientRadial {
                stops, transform, ..
            }
            | Self::GradientAngular {
                stops, transform, ..
            }
            | Self::GradientDiamond {
                stops, transform, ..
            } => {
                for stop in stops {
                    stop.normalize();
                }
                transform.normalize();
            }
            Self::Image {
                image_transform,
                scaling_factor,
                filters,
                rotation,
                ..
            } => {
                *rotation = normalize_f32(*rotation);
                if let Some(t) = image_transform {
                    t.normalize();
                }
                *scaling_factor = normalize_f32(*scaling_factor);
                if let Some(f) = filters {
                    f.normalize();
                }
            }
            Self::Pattern { raw } | Self::Custom { raw, .. } => raw.normalize(),
            Self::Video { .. } => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paint {
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub kind: PaintKind,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::default(),
        }
    }
}

impl Paint {
    pub fn normalize(&mut self) {
        self.opacity = normalize_f32(self.opacity);
        self.kind.normalize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum StrokeAlign {
    #[default]
    Inside,
    Center,
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum StrokeCap {
    #[default]
    None,
    Round,
    Square,
    LineArrow,
    TriangleArrow,
    /// A triangle that points back along the line.
    TriangleFilled,
    Diamond,
    Circle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum StrokeJoin {
    #[default]
    Miter,
    Bevel,
    Round,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct StrokeWeights {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl StrokeWeights {
    pub fn normalize(&mut self) {
        self.top = normalize_f32(self.top);
        self.right = normalize_f32(self.right);
        self.bottom = normalize_f32(self.bottom);
        self.left = normalize_f32(self.left);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    pub paint: Paint,
    pub weight: f32,
    pub align: StrokeAlign,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub miter_limit: f32,
    pub dash_pattern: Vec<f32>,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            paint: Paint::default(),
            weight: 1.0,
            align: StrokeAlign::Inside,
            cap: StrokeCap::None,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: Vec::new(),
        }
    }
}

impl Stroke {
    pub fn normalize(&mut self) {
        self.paint.normalize();
        self.weight = normalize_f32(self.weight);
        self.miter_limit = normalize_f32(self.miter_limit);
        for d in &mut self.dash_pattern {
            *d = normalize_f32(*d);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EffectKind {
    DropShadow {
        color: ColorRgba,
        offset_x: f32,
        offset_y: f32,
        radius: f32,
        spread: f32,
        show_shadow_behind_node: bool,
    },
    InnerShadow {
        color: ColorRgba,
        offset_x: f32,
        offset_y: f32,
        radius: f32,
        spread: f32,
    },
    LayerBlur {
        radius: f32,
    },
    BackgroundBlur {
        radius: f32,
    },
    Exotic {
        kind: String,
        raw: UnknownEffectRaw,
    },
}

/// The largest blur radius that is drawn, in units: the longest side of a picture.
pub const MAX_BLUR_RADIUS: f32 = 16_384.0;

impl EffectKind {
    /// Whether its blur radius is above [`MAX_BLUR_RADIUS`].
    pub(crate) fn exceeds_blur_limit(&self) -> bool {
        match self {
            Self::DropShadow { radius, .. }
            | Self::InnerShadow { radius, .. }
            | Self::LayerBlur { radius }
            | Self::BackgroundBlur { radius } => *radius > MAX_BLUR_RADIUS,
            Self::Exotic { .. } => crate::ir::ProgressiveBlur::of(self)
                .is_some_and(|pb| pb.max_radius() > MAX_BLUR_RADIUS),
        }
    }

    pub(crate) fn limit_blur(&mut self) {
        match self {
            Self::DropShadow { radius, .. }
            | Self::InnerShadow { radius, .. }
            | Self::LayerBlur { radius }
            | Self::BackgroundBlur { radius } => {
                if *radius > MAX_BLUR_RADIUS {
                    *radius = MAX_BLUR_RADIUS;
                }
            }
            Self::Exotic { .. } => {
                if let Some(mut pb) = crate::ir::ProgressiveBlur::of(self)
                    && pb.max_radius() > MAX_BLUR_RADIUS
                {
                    pb.start_radius = pb.start_radius.min(MAX_BLUR_RADIUS);
                    pb.end_radius = pb.end_radius.min(MAX_BLUR_RADIUS);
                    *self = pb.into_effect();
                }
            }
        }
    }

    pub fn normalize(&mut self) {
        match self {
            Self::DropShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
                ..
            }
            | Self::InnerShadow {
                color,
                offset_x,
                offset_y,
                radius,
                spread,
            } => {
                color.normalize();
                *offset_x = normalize_f32(*offset_x);
                *offset_y = normalize_f32(*offset_y);
                *radius = normalize_f32(*radius);
                *spread = normalize_f32(*spread);
            }
            Self::LayerBlur { radius } | Self::BackgroundBlur { radius } => {
                *radius = normalize_f32(*radius);
            }
            Self::Exotic { raw, .. } => raw.normalize(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub visible: bool,
    pub blend_mode: BlendMode,
    pub kind: EffectKind,
    /// The variable that gives a drop or inner shadow its colour; without meaning for other kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_token: Option<String>,
}

impl Effect {
    pub fn normalize(&mut self) {
        self.kind.normalize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BlendMode {
    #[default]
    PassThrough,
    Normal,
    Darken,
    Multiply,
    LinearBurn,
    ColorBurn,
    Lighten,
    Screen,
    LinearDodge,
    ColorDodge,
    Overlay,
    SoftLight,
    HardLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CornerRadii {
    pub fn uniform(r: f32) -> Self {
        let r = normalize_f32(r);
        Self {
            top_left: r,
            top_right: r,
            bottom_right: r,
            bottom_left: r,
        }
    }

    pub fn normalize(&mut self) {
        self.top_left = normalize_f32(self.top_left);
        self.top_right = normalize_f32(self.top_right);
        self.bottom_right = normalize_f32(self.bottom_right);
        self.bottom_left = normalize_f32(self.bottom_left);
    }
}
