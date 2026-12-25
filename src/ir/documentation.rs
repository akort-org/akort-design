//! What a design system says about its components, styles and variables.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Data for people only: nothing here is drawn, cleaned or fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Documentation {
    /// `None` on an instance: what its component says. An empty text says that there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The formatted copy, only if it says more than `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// Like `text`, `None` and empty differ on an instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<String>>,
}

impl Documentation {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What a layer states with nothing to follow: empty words are the same as none.
    pub(crate) fn stated(mut self) -> Option<Box<Self>> {
        self.text = self.text.filter(|text| !text.is_empty());
        self.html = self.html.filter(|html| !html.is_empty());
        self.links = self.links.filter(|links| !links.is_empty());
        (!self.is_empty()).then(|| Box::new(self))
    }

    /// `own` of an instance, whose component says `component`, with what the component decides.
    pub(crate) fn resolved(own: Option<&Self>, component: Option<&Self>) -> Option<Box<Self>> {
        let mut all = own.cloned().unwrap_or_default();
        if let Some(component) = component {
            if all.text.is_none() && all.html.is_none() {
                all.text.clone_from(&component.text);
                all.html.clone_from(&component.html);
            }
            if all.links.is_none() {
                all.links.clone_from(&component.links);
            }
        }
        all.stated()
    }

    /// The opposite of [`Self::resolved`]: only what `own` says otherwise than `component`.
    pub(crate) fn beside(own: Option<&Self>, component: Option<&Self>) -> Option<Box<Self>> {
        let none = Self::default();
        let (own, component) = (own.unwrap_or(&none), component.unwrap_or(&none));
        let mut beside = Self::default();
        if (&own.text, &own.html) != (&component.text, &component.html) {
            beside.text = Some(own.text.clone().unwrap_or_default());
            beside.html.clone_from(&own.html);
        }
        if own.links != component.links {
            beside.links = Some(own.links.clone().unwrap_or_default());
        }
        (!beside.is_empty()).then(|| Box::new(beside))
    }
}

/// Words for the fields that a variable is offered for, and their names in the file.
pub(crate) const VARIABLE_SCOPES: [(&str, &str); 24] = [
    ("all", "ALL_SCOPES"),
    ("text-content", "TEXT_CONTENT"),
    ("corner-radius", "CORNER_RADIUS"),
    ("width-height", "WIDTH_HEIGHT"),
    ("gap", "GAP"),
    ("all-fills", "ALL_FILLS"),
    ("frame-fill", "FRAME_FILL"),
    ("shape-fill", "SHAPE_FILL"),
    ("text-fill", "TEXT_FILL"),
    ("stroke", "STROKE"),
    ("stroke-width", "STROKE_FLOAT"),
    ("effect-size", "EFFECT_FLOAT"),
    ("effect-color", "EFFECT_COLOR"),
    ("opacity", "OPACITY"),
    ("font-style", "FONT_STYLE"),
    ("font-family", "FONT_FAMILY"),
    ("font-size", "FONT_SIZE"),
    ("line-height", "LINE_HEIGHT"),
    ("letter-spacing", "LETTER_SPACING"),
    ("paragraph-spacing", "PARAGRAPH_SPACING"),
    ("paragraph-indent", "PARAGRAPH_INDENT"),
    ("font-variations", "FONT_VARIATIONS"),
    ("transform", "TRANSFORM"),
    ("color-opacity", "COLOR_OPACITY"),
];

/// Where a variable has a name in code: the key in the language and the name in the file.
pub(crate) const CODE_PLATFORMS: [(&str, &str); 3] = [
    ("code-web", "WEB"),
    ("code-android", "ANDROID"),
    ("code-ios", "iOS"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VariableUsage {
    /// By their names in the file; `None` offers the variable everywhere and an empty list nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// By the names of the platforms in the file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub code: BTreeMap<String, String>,
}

impl VariableUsage {
    pub(crate) fn stated(self) -> Option<Box<Self>> {
        (self != Self::default()).then(|| Box::new(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str, link: &str) -> Documentation {
        Documentation {
            text: Some(text.to_owned()),
            html: None,
            links: Some(vec![link.to_owned()]),
        }
    }

    #[test]
    fn an_instance_says_only_what_its_component_does_not() {
        let component = said("Use it", "https://a.b");
        let beside = |own| Documentation::beside(own, Some(&component));
        assert_eq!(beside(Some(&component)), None);
        let other = said("Not here", "https://a.b");
        let own = beside(Some(&other)).unwrap();
        assert_eq!((own.text.as_deref(), &own.links), (Some("Not here"), &None));
        for all in [Some(&other), None] {
            let own = beside(all);
            let back = Documentation::resolved(own.as_deref(), Some(&component));
            assert_eq!(back.as_deref(), all);
        }
    }
}
