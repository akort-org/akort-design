//! What Figma's Export section offers for a node.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;

/// File types by their name in a `.fig`; the language has them in lower case.
pub const EXPORT_FORMATS: [&str; 9] = [
    "PNG",
    "JPEG",
    "SVG",
    "PDF",
    "MP4",
    "GIF",
    "WEBM",
    "LOTTIE",
    "DOTLOTTIE",
];

/// How the size of the file follows from the size of the node.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportSize {
    Scale(f32),
    Width(f32),
    Height(f32),
}

impl ExportSize {
    /// The wire name, the name in the language and the number.
    pub const fn parts(self) -> (&'static str, &'static str, f32) {
        match self {
            Self::Scale(value) => ("CONTENT_SCALE", "scale", value),
            Self::Width(value) => ("CONTENT_WIDTH", "width", value),
            Self::Height(value) => ("CONTENT_HEIGHT", "height", value),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportValue {
    Bool(bool),
    Int(i32),
    Float(f32),
    /// One of the words of the option.
    Word(String),
    Ratio(u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportValueKind {
    Bool,
    Int,
    Float,
    Words(&'static [&'static str]),
    Ratio,
}

/// A setting that not every preset states.
#[derive(Debug)]
pub struct ExportOption {
    /// Name in a `.fig`.
    pub wire: &'static str,
    pub name: &'static str,
    pub kind: ExportValueKind,
    /// The formats for which Figma always writes it, and the value of a new preset.
    default: Option<(OptionScope, ExportDefault)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionScope {
    All,
    Svg,
}

#[derive(Debug, Clone, Copy)]
enum ExportDefault {
    Bool(bool),
    Word(&'static str),
}

const fn option(
    wire: &'static str,
    name: &'static str,
    kind: ExportValueKind,
    default: Option<(OptionScope, ExportDefault)>,
) -> ExportOption {
    ExportOption {
        wire,
        name,
        kind,
        default,
    }
}

const fn switch(
    wire: &'static str,
    name: &'static str,
    scope: OptionScope,
    default: bool,
) -> ExportOption {
    let default = Some((scope, ExportDefault::Bool(default)));
    option(wire, name, ExportValueKind::Bool, default)
}

const COLOR_PROFILES: &[&str] = &["DOCUMENT", "SRGB", "DISPLAY_P3_V4", "CMYK"];

/// The defaults are what the presets in files of Figma hold.
pub const EXPORT_OPTIONS: [ExportOption; 18] = [
    switch("contentsOnly", "contents-only", OptionScope::All, true),
    switch(
        "useAbsoluteBounds",
        "absolute-bounds",
        OptionScope::All,
        false,
    ),
    option(
        "colorProfile",
        "color-profile",
        ExportValueKind::Words(COLOR_PROFILES),
        Some((OptionScope::All, ExportDefault::Word("DOCUMENT"))),
    ),
    switch("useBicubicSampler", "bicubic", OptionScope::All, true),
    option("quality", "quality", ExportValueKind::Float, None),
    switch("svgOutlineText", "outline-text", OptionScope::Svg, true),
    switch("svgDataName", "data-names", OptionScope::Svg, false),
    option(
        "svgIDMode",
        "ids",
        ExportValueKind::Words(&["IF_NEEDED", "ALWAYS"]),
        Some((OptionScope::Svg, ExportDefault::Word("IF_NEEDED"))),
    ),
    switch(
        "svgForceStrokeMasks",
        "stroke-masks",
        OptionScope::Svg,
        false,
    ),
    switch("svgAnimated", "animated", OptionScope::Svg, false),
    option("pdfPrint", "print", ExportValueKind::Bool, None),
    option(
        "cropMarksEnabled",
        "crop-marks",
        ExportValueKind::Bool,
        None,
    ),
    option("frameRate", "frame-rate", ExportValueKind::Int, None),
    option(
        "frameRateRatio",
        "frame-rate-ratio",
        ExportValueKind::Ratio,
        None,
    ),
    option("loopCount", "loop-count", ExportValueKind::Int, None),
    option("duration", "duration", ExportValueKind::Float, None),
    option(
        "backgroundType",
        "background",
        ExportValueKind::Words(&["SOLID", "TRANSPARENT", "GRID"]),
        None,
    ),
    option(
        "mp4VideoCodecFamily",
        "codec",
        ExportValueKind::Words(&["H264", "AV1", "VP9"]),
        None,
    ),
];

impl ExportOption {
    /// What a preset of this format holds unless it says otherwise.
    pub fn default_for(&self, format: &str) -> Option<ExportValue> {
        let (scope, value) = self.default?;
        let applies = scope == OptionScope::All || format == "SVG";
        applies.then(|| match value {
            ExportDefault::Bool(on) => ExportValue::Bool(on),
            ExportDefault::Word(word) => ExportValue::Word(word.to_owned()),
        })
    }

    /// What a file means that leaves the option out although Figma writes it.
    pub fn zero(&self) -> ExportValue {
        match self.kind {
            ExportValueKind::Bool => ExportValue::Bool(false),
            ExportValueKind::Int => ExportValue::Int(0),
            ExportValueKind::Float => ExportValue::Float(0.0),
            ExportValueKind::Words(words) => ExportValue::Word(words[0].to_owned()),
            ExportValueKind::Ratio => ExportValue::Ratio(0, 0),
        }
    }
}

/// One row of the Export section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPreset {
    /// One of [`EXPORT_FORMATS`].
    pub format: String,
    pub size: ExportSize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suffix: String,
    /// Values other than the default, by the wire name of the option.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, ExportValue>,
}

impl ExportPreset {
    pub fn new(format: impl Into<String>) -> Self {
        Self {
            format: format.into(),
            size: ExportSize::Scale(1.0),
            suffix: String::new(),
            options: BTreeMap::new(),
        }
    }

    /// States an option; a default is what a preset has anyway.
    pub fn set(&mut self, option: &ExportOption, value: ExportValue) {
        if option.default_for(&self.format).as_ref() == Some(&value) {
            self.options.remove(option.wire);
        } else {
            self.options.insert(option.wire.to_owned(), value);
        }
    }

    pub fn get(&self, option: &ExportOption) -> Option<ExportValue> {
        let stated = self.options.get(option.wire).cloned();
        stated.or_else(|| option.default_for(&self.format))
    }

    pub fn normalize(&mut self) {
        let (ExportSize::Scale(value) | ExportSize::Width(value) | ExportSize::Height(value)) =
            &mut self.size;
        *value = normalize_f32(*value);
        for value in self.options.values_mut() {
            if let ExportValue::Float(value) = value {
                *value = normalize_f32(*value);
            }
        }
    }
}

/// A word of a `.fig` as the language spells it.
pub fn export_word(wire: &str) -> String {
    wire.to_ascii_lowercase().replace('_', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_none_hides_a_size() {
        let mut names: Vec<_> = EXPORT_OPTIONS.iter().map(|option| option.name).collect();
        names.extend(["scale", "width", "height", "suffix"]);
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn a_default_is_not_stated_and_svg_has_its_own() {
        let (contents, outline) = (&EXPORT_OPTIONS[0], &EXPORT_OPTIONS[5]);
        let mut png = ExportPreset::new("PNG");
        png.set(contents, ExportValue::Bool(false));
        assert_eq!(png.options.len(), 1);
        png.set(contents, ExportValue::Bool(true));
        assert_eq!(png, ExportPreset::new("PNG"));
        assert_eq!(png.get(outline), None);
        let svg = ExportPreset::new("SVG");
        assert_eq!(svg.get(outline), Some(ExportValue::Bool(true)));
    }
}
