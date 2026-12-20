use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;
use crate::ir::paint::ColorRgba;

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
    Truncate,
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
pub enum ListStyle {
    #[default]
    None,
    Ordered,
    Unordered,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    pub font: FontSpec,
    pub font_size: f32,
    pub line_height: LineHeight,
    pub letter_spacing: LetterSpacing,
    pub color: Option<ColorRgba>,
    pub color_token: Option<String>,
    pub text_case: TextCase,
    pub decoration: TextDecoration,
    pub opentype_features: BTreeMap<String, u32>,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: FontSpec::default(),
            font_size: 14.0,
            line_height: LineHeight::Auto,
            letter_spacing: LetterSpacing::default(),
            color: None,
            color_token: None,
            text_case: TextCase::Original,
            decoration: TextDecoration::None,
            opentype_features: BTreeMap::new(),
        }
    }
}

impl TextStyle {
    pub fn normalize(&mut self) {
        self.font_size = normalize_f32(self.font_size);
        self.line_height.normalize();
        self.letter_spacing.normalize();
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
    pub list_style: ListStyle,
    pub max_lines: Option<u32>,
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
