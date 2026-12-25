//! Lines that help to place layers and are never drawn: columns, rows and grids of a frame, and its rulers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::{ColorRgba, normalize_f32};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuideKind {
    Columns,
    Rows,
    Grid,
}

/// Where the columns or rows of a guide begin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuideFrom {
    Stretch,
    Start,
    Center,
    End,
}

impl GuideFrom {
    /// The words of the language, and the names in the file.
    pub(crate) const WORDS: [(Self, &str, &str); 4] = [
        (Self::Stretch, "stretch", "STRETCH"),
        (Self::Start, "start", "MIN"),
        (Self::Center, "center", "CENTER"),
        (Self::End, "end", "MAX"),
    ];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutGuide {
    pub kind: GuideKind,
    pub from: GuideFrom,
    /// `None`: as many as fit.
    pub count: Option<u32>,
    pub offset: f32,
    pub size: f32,
    pub gutter: f32,
    pub color: ColorRgba,
    pub visible: bool,
    /// The tokens behind `count`, `offset`, `size` and `gutter`, by these words.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tokens: BTreeMap<String, String>,
}

impl LayoutGuide {
    /// What Figma gives a new guide.
    pub fn new(kind: GuideKind) -> Self {
        Self {
            kind,
            from: GuideFrom::Stretch,
            count: Some(5),
            offset: 0.0,
            size: 10.0,
            gutter: 20.0,
            color: ColorRgba::new(1.0, 0.0, 0.0, 0.1),
            visible: true,
            tokens: BTreeMap::new(),
        }
    }

    /// The word for `offset`: a guide that stretches has a margin on both sides.
    pub(crate) fn offset_word(&self) -> &'static str {
        if self.from == GuideFrom::Stretch {
            "margin"
        } else {
            "offset"
        }
    }

    pub fn normalize(&mut self) {
        for value in [&mut self.offset, &mut self.size, &mut self.gutter] {
            *value = normalize_f32(*value);
        }
    }
}

/// A line across a frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Ruler {
    X(f32),
    Y(f32),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Guides {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<LayoutGuide>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rulers: Vec<Ruler>,
}

impl Guides {
    pub fn is_empty(&self) -> bool {
        self.layout.is_empty() && self.rulers.is_empty()
    }

    pub fn normalize(&mut self) {
        self.layout.iter_mut().for_each(LayoutGuide::normalize);
        for ruler in &mut self.rulers {
            let (Ruler::X(at) | Ruler::Y(at)) = ruler;
            *at = normalize_f32(*at);
        }
    }
}
