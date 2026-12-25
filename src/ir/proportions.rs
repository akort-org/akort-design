//! How a layer keeps the proportion of its sides when it is resized.

use serde::{Deserialize, Serialize};

use crate::ir::{AkDesignDocument, CapabilityDiagnostic, NodeKind, SizingMode, normalize_f32};

/// Width to height, in the numbers that the file states.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AspectRatio {
    pub width: f32,
    pub height: f32,
}

impl AspectRatio {
    /// `None` unless both sides are finite and above zero.
    pub fn new(width: f32, height: f32) -> Option<Self> {
        let is_side = |side: f32| side.is_finite() && side > 0.0;
        (is_side(width) && is_side(height)).then_some(Self { width, height })
    }

    fn normalize(&mut self) {
        self.width = normalize_f32(self.width);
        self.height = normalize_f32(self.height);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Proportions {
    /// The lock beside the size fields: it guides a resize by hand and changes no layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Where one side fills its parent, the other follows by this ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<AspectRatio>,
}

impl Proportions {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalize(&mut self) {
        if let Some(ratio) = &mut self.ratio {
            ratio.normalize();
        }
    }
}

/// What an instance says about the ratio of a layer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum RatioOverride {
    None,
    To(AspectRatio),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct ProportionsOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<RatioOverride>,
}

impl ProportionsOverride {
    pub fn normalize(&mut self) {
        if let Some(RatioOverride::To(ratio)) = &mut self.ratio {
            ratio.normalize();
        }
    }

    pub fn apply_to(self, own: &mut Proportions) {
        if let Some(locked) = self.locked {
            own.locked = locked;
        }
        match self.ratio {
            Some(RatioOverride::To(ratio)) => own.ratio = Some(ratio),
            Some(RatioOverride::None) => own.ratio = None,
            None => {}
        }
    }

    pub fn float_values(&self) -> impl Iterator<Item = f32> {
        let ratio = match self.ratio {
            Some(RatioOverride::To(ratio)) => Some([ratio.width, ratio.height]),
            _ => None,
        };
        ratio.into_iter().flatten()
    }
}

/// Layers whose ratio meets a case that no file of Figma has shown yet; the layout takes the way that the message names.
pub(crate) fn assumed_ratios(
    doc: &AkDesignDocument,
) -> impl Iterator<Item = CapabilityDiagnostic> + '_ {
    let nodes = doc.nodes.values();
    let nodes = nodes.filter(|node| node.proportions.ratio.is_some());
    nodes.filter_map(|node| {
        let sizing = [node.layout_sizing_h, node.layout_sizing_v];
        let message = match (sizing, node.kind) {
            (_, NodeKind::Text) => "the ratio of a text is kept, but changes no size",
            ([SizingMode::Fill, SizingMode::Fill], _) => {
                "both sides of a layer with a ratio fill its parent; the one along the layout is taken to lead"
            }
            ([SizingMode::Hug, other] | [other, SizingMode::Hug], _)
                if other != SizingMode::Fill =>
            {
                "a layer with a ratio hugs its content; the ratio is taken to change no size"
            }
            _ => return None,
        };
        Some(CapabilityDiagnostic {
            code: "AspectRatioAssumed".to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message: message.to_owned(),
        })
    })
}
