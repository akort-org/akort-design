use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;
use crate::ir::paint::ColorRgba;
use crate::ir::text_link::TextLink;
use crate::ir::text_list::LineList;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontSpec {
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub italic: bool,
}

impl Default for FontSpec {
    fn default() -> Self {
        Self {
            family: "Inter".to_owned(),
            style: "Regular".to_owned(),
            weight: 400,
            italic: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum LineHeight {
    #[default]
    Auto,
    Pixels(f32),
    Percent(f32),
}

impl LineHeight {
    pub fn normalize(&mut self) {
        match self {
            Self::Auto => {}
            Self::Pixels(v) | Self::Percent(v) => *v = normalize_f32(*v),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum LetterSpacing {
    Pixels(f32),
    Percent(f32),
}

impl Default for LetterSpacing {
    fn default() -> Self {
        Self::Pixels(0.0)
    }
}

impl LetterSpacing {
    pub fn normalize(&mut self) {
        match self {
            Self::Pixels(v) | Self::Percent(v) => *v = normalize_f32(*v),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TextAlignVertical {
    #[default]
    Top,
    Center,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TextAutoResize {
    #[default]
    None,
    WidthAndHeight,
    Height,
    /// A fixed box whose text ends with an ellipsis where it does not fit.
    Truncate,
    /// Like `Height`, up to the maximum of lines or height; then an ellipsis.
    TruncateHeight,
    /// Like `WidthAndHeight`, up to the maximum of lines, width or height; then an ellipsis.
    TruncateWidthAndHeight,
}

/// Which sides of its box a text sets by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextGrowth {
    None,
    WidthAndHeight,
    Height,
}

impl TextAutoResize {
    pub fn new(growth: TextGrowth, truncates: bool) -> Self {
        match (growth, truncates) {
            (TextGrowth::None, false) => Self::None,
            (TextGrowth::None, true) => Self::Truncate,
            (TextGrowth::WidthAndHeight, false) => Self::WidthAndHeight,
            (TextGrowth::WidthAndHeight, true) => Self::TruncateWidthAndHeight,
            (TextGrowth::Height, false) => Self::Height,
            (TextGrowth::Height, true) => Self::TruncateHeight,
        }
    }

    pub fn growth(self) -> TextGrowth {
        match self {
            Self::None | Self::Truncate => TextGrowth::None,
            Self::WidthAndHeight | Self::TruncateWidthAndHeight => TextGrowth::WidthAndHeight,
            Self::Height | Self::TruncateHeight => TextGrowth::Height,
        }
    }

    pub fn truncates(self) -> bool {
        matches!(
            self,
            Self::Truncate | Self::TruncateHeight | Self::TruncateWidthAndHeight
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TextCase {
    #[default]
    Original,
    Upper,
    Lower,
    Title,
    SmallCaps,
    SmallCapsForced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TextDecoration {
    #[default]
    None,
    Underline,
    Strikethrough,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DecorationStyle {
    #[default]
    Solid,
    Dotted,
    Wavy,
}

/// A length of a decoration; a percentage is of the font size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DecorationLength {
    Pixels(f32),
    Percent(f32),
}

impl DecorationLength {
    pub fn in_pixels(self, font_size: f32) -> f32 {
        match self {
            Self::Pixels(value) => value,
            Self::Percent(value) => value / 100.0 * font_size,
        }
    }
}

/// How the line of a decorated text looks; `None` leaves the choice to Figma.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct DecorationLook {
    pub style: DecorationStyle,
    pub thickness: Option<DecorationLength>,
    /// From the baseline down to an underline.
    pub offset: Option<DecorationLength>,
    /// The color of the letters without one.
    pub color: Option<ColorRgba>,
    /// Whether an underline leaves gaps around descenders; Figma draws none where the file says nothing.
    pub skip_ink: Option<bool>,
}

impl DecorationLook {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn normalize(&mut self) {
        for length in [&mut self.thickness, &mut self.offset] {
            if let Some(DecorationLength::Pixels(v) | DecorationLength::Percent(v)) = length {
                *v = normalize_f32(*v);
            }
        }
        if let Some(color) = &mut self.color {
            color.normalize();
        }
    }
}

/// Where the box of a text begins and ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LeadingTrim {
    /// With the first line and the last.
    #[default]
    None,
    /// At the top of the capitals of the first line and at the baseline of the last.
    CapHeight,
}

impl LeadingTrim {
    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    pub font: FontSpec,
    /// Axes of a variable font by tag. The weight is in `font`; it is here only where it is no whole number.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub font_axes: BTreeMap<String, f32>,
    pub font_size: f32,
    pub line_height: LineHeight,
    pub letter_spacing: LetterSpacing,
    pub color: Option<ColorRgba>,
    pub color_token: Option<String>,
    pub text_case: TextCase,
    pub decoration: TextDecoration,
    #[serde(default, skip_serializing_if = "DecorationLook::is_default")]
    pub decoration_look: DecorationLook,
    #[serde(default, skip_serializing_if = "LeadingTrim::is_none")]
    pub leading_trim: LeadingTrim,
    pub opentype_features: BTreeMap<String, u32>,
    /// Where the text leads when it is clicked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<TextLink>,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: FontSpec::default(),
            font_axes: BTreeMap::new(),
            font_size: 14.0,
            line_height: LineHeight::Auto,
            letter_spacing: LetterSpacing::default(),
            color: None,
            color_token: None,
            text_case: TextCase::Original,
            decoration: TextDecoration::None,
            decoration_look: DecorationLook::default(),
            leading_trim: LeadingTrim::None,
            opentype_features: BTreeMap::new(),
            link: None,
        }
    }
}

/// Features that are off where nothing is said, and that a file only names to turn them on.
const OFF_BY_DEFAULT: [&str; 14] = [
    "lnum", "onum", "pnum", "tnum", "frac", "afrc", "smcp", "c2sc", "pcap", "c2pc", "unic", "titl",
    "subs", "sups",
];

/// Sets an OpenType feature by its lower-case tag; one that is off anyway is left out.
pub fn set_opentype_feature(features: &mut BTreeMap<String, u32>, tag: &str, value: u32) {
    let tag = tag.to_ascii_lowercase();
    if value == 0 && OFF_BY_DEFAULT.contains(&tag.as_str()) {
        features.remove(&tag);
    } else {
        features.insert(tag, value);
    }
}

/// The tag of the axis that `FontSpec::weight` stands for.
pub const WEIGHT_AXIS: &str = "wght";

/// Sets one axis of the variable font of `style`.
pub fn set_font_axis(style: &mut TextStyle, tag: &str, value: f32) {
    if tag == WEIGHT_AXIS {
        style.font.weight = value.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        if value == f32::from(style.font.weight) {
            style.font_axes.remove(tag);
            return;
        }
    }
    style.font_axes.insert(tag.to_owned(), value);
}

impl TextStyle {
    pub fn normalize(&mut self) {
        for value in self.font_axes.values_mut() {
            *value = normalize_f32(*value);
        }
        for (tag, value) in std::mem::take(&mut self.opentype_features) {
            set_opentype_feature(&mut self.opentype_features, &tag, value);
        }
        self.font_size = normalize_f32(self.font_size);
        self.line_height.normalize();
        self.letter_spacing.normalize();
        self.decoration_look.normalize();
        if let Some(color) = &mut self.color {
            color.normalize();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TextRun {
    /// Inclusive UTF-8 byte offset into `TextData::content` (`[start..end]`), matching Rust `str` slicing and Kiwi UTF-16/UTF-8 conversion boundaries.
    pub start: usize,
    /// Exclusive UTF-8 byte offset into `TextData::content` (`[start..end]`), matching Rust `str` slicing and Kiwi UTF-16/UTF-8 conversion boundaries.
    pub end: usize,
    pub style: TextStyle,
}

impl TextRun {
    pub fn normalize(&mut self) {
        self.style.normalize();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TextData {
    pub content: String,
    pub default_style: TextStyle,
    pub runs: Vec<TextRun>,
    pub align: TextAlign,
    pub align_vertical: TextAlignVertical,
    pub auto_resize: TextAutoResize,
    pub paragraph_spacing: f32,
    pub paragraph_indent: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hanging_punctuation: bool,
    /// The list of each line; the last entry holds for the lines behind it, and a plain text has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list: Vec<LineList>,
    pub max_lines: Option<u32>,
    /// `fill=none`; without it a text that states no paint is black.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_fill: bool,
}

impl TextData {
    pub fn normalize(&mut self) {
        self.default_style.normalize();
        for run in &mut self.runs {
            run.normalize();
        }
        self.paragraph_spacing = normalize_f32(self.paragraph_spacing);
        self.paragraph_indent = normalize_f32(self.paragraph_indent);
    }
}
