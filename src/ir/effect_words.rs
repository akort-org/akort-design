//! Effects that the language says in words but that have no type of their own yet. They live in the metadata of the raw effect.

use std::collections::BTreeMap;

use crate::ir::{ColorRgba, EffectKind, PropertyValue, UnknownEffectRaw};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum EffectValue {
    Float(f32),
    Bool(bool),
    Color(ColorRgba),
    Point([f32; 2]),
}

/// One attribute of an effect.
#[derive(Debug)]
pub(crate) struct EffectField {
    /// Name in a `.fig`.
    wire: &'static str,
    pub(crate) name: &'static str,
    /// What an effect has that does not say it, which shows its type as well.
    pub(crate) default: EffectValue,
    /// Whether Figma writes the default too. A field that it may leave out is written only if the text says it.
    is_always_written: bool,
}

/// An effect of the language.
#[derive(Debug)]
pub(crate) struct EffectWord {
    pub(crate) word: &'static str,
    /// What follows the word, as in `noise duo`.
    pub(crate) variant: Option<&'static str>,
    wire_type: &'static str,
    /// The enum in a `.fig` that tells the variant.
    wire_variant: Option<(&'static str, &'static str)>,
    /// In messages.
    pub(crate) name: &'static str,
    pub(crate) fields: &'static [EffectField],
}

const BLACK: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

const fn field(wire: &'static str, name: &'static str, default: EffectValue) -> EffectField {
    EffectField {
        wire,
        name,
        default,
        is_always_written: true,
    }
}

const fn optional(wire: &'static str, name: &'static str, default: EffectValue) -> EffectField {
    EffectField {
        wire,
        name,
        default,
        is_always_written: false,
    }
}

/// The blur grows from `start` to `end`, points of the box from 0 to 1; `end-radius` is the plain number after the word.
const PROGRESSIVE: &[EffectField] = &[
    field("radius", END_RADIUS, EffectValue::Float(0.0)),
    field("startRadius", "start-radius", EffectValue::Float(0.0)),
    field("startOffset", "start", EffectValue::Point([0.5, 0.0])),
    field("endOffset", "end", EffectValue::Point([0.5, 1.0])),
];
pub(crate) const END_RADIUS: &str = "radius";

const NOISE_SIZE: EffectField = field("noiseSize", "size", EffectValue::Point([1.0; 2]));
const DENSITY: EffectField = field("density", "density", EffectValue::Float(0.5));
const NOISE_COLOR: EffectField = field("color", "color", EffectValue::Color(BLACK));

const PROGRESSIVE_TYPE: Option<(&str, &str)> = Some(("blurOpType", "PROGRESSIVE"));

/// Read from files that Figma opened.
pub(crate) const EFFECT_WORDS: [EffectWord; 7] = [
    EffectWord {
        word: "blur",
        variant: None,
        wire_type: "FOREGROUND_BLUR",
        wire_variant: PROGRESSIVE_TYPE,
        name: "progressive layer blur",
        fields: PROGRESSIVE,
    },
    EffectWord {
        word: "backdrop-blur",
        variant: None,
        wire_type: "BACKGROUND_BLUR",
        wire_variant: PROGRESSIVE_TYPE,
        name: "progressive background blur",
        fields: PROGRESSIVE,
    },
    EffectWord {
        word: "noise",
        variant: Some("mono"),
        wire_type: "NOISE",
        wire_variant: Some(("noiseType", "MONOTONE")),
        name: "noise effect",
        fields: &[NOISE_SIZE, DENSITY, NOISE_COLOR],
    },
    EffectWord {
        word: "noise",
        variant: Some("duo"),
        wire_type: "NOISE",
        wire_variant: Some(("noiseType", "DUOTONE")),
        name: "noise effect",
        fields: &[
            NOISE_SIZE,
            DENSITY,
            NOISE_COLOR,
            field("secondaryColor", "secondary-color", EffectValue::Color(RED)),
        ],
    },
    EffectWord {
        word: "noise",
        variant: Some("multi"),
        wire_type: "NOISE",
        wire_variant: Some(("noiseType", "MULTITONE")),
        name: "noise effect",
        fields: &[
            NOISE_SIZE,
            DENSITY,
            NOISE_COLOR,
            field("opacity", "opacity", EffectValue::Float(1.0)),
        ],
    },
    EffectWord {
        word: "texture",
        variant: None,
        wire_type: "GRAIN",
        wire_variant: None,
        name: "texture effect",
        fields: &[
            NOISE_SIZE,
            field("radius", "radius", EffectValue::Float(4.0)),
            field("clipToShape", "clip", EffectValue::Bool(true)),
        ],
    },
    EffectWord {
        word: "glass",
        variant: None,
        wire_type: "GLASS",
        wire_variant: None,
        name: "glass effect",
        fields: &[
            field("refractionRadius", "depth", EffectValue::Float(20.0)),
            field("refractionIntensity", "refraction", EffectValue::Float(0.8)),
            field("specularIntensity", "light", EffectValue::Float(0.5)),
            field("specularAngle", "angle", EffectValue::Float(45.0)),
            field("chromaticAberration", "dispersion", EffectValue::Float(0.5)),
            field("radius", "frost", EffectValue::Float(0.0)),
            optional("bevelSize", "bevel", EffectValue::Float(0.0)),
            optional("reflectionDistance", "reflection", EffectValue::Float(0.0)),
        ],
    },
];

fn float(value: f32) -> PropertyValue {
    PropertyValue::Float(f64::from(value))
}

fn object<const N: usize>(fields: [(&str, f32); N]) -> PropertyValue {
    let fields = fields.map(|(name, value)| (name.to_owned(), float(value)));
    PropertyValue::Object(fields.into())
}

fn number(value: &PropertyValue) -> Option<f32> {
    match value {
        PropertyValue::Float(value) => Some(*value as f32),
        PropertyValue::Int(value) => Some(*value as f32),
        PropertyValue::Uint(value) => Some(*value as f32),
        _ => None,
    }
}

impl EffectValue {
    fn into_property(self) -> PropertyValue {
        match self {
            Self::Float(value) => float(value),
            Self::Bool(value) => PropertyValue::Bool(value),
            Self::Color(color) => object([
                ("a", color.a),
                ("b", color.b),
                ("g", color.g),
                ("r", color.r),
            ]),
            Self::Point([x, y]) => object([("x", x), ("y", y)]),
        }
    }

    /// Reads a value of the same type as `self`, if the language can say exactly this one.
    fn read(self, value: &PropertyValue) -> Option<Self> {
        let part = |name: &str| match value {
            PropertyValue::Object(fields) => number(fields.get(name)?),
            _ => None,
        };
        Some(match self {
            Self::Float(_) => Self::Float(number(value).filter(|value| value.is_finite())?),
            Self::Bool(_) => match value {
                PropertyValue::Bool(value) => Self::Bool(*value),
                _ => return None,
            },
            Self::Point(_) => Self::Point([part("x")?, part("y")?]),
            Self::Color(_) => {
                let color = ColorRgba::new(part("r")?, part("g")?, part("b")?, part("a")?);
                let said = ColorRgba::from_hex(&color.to_hex_string());
                Self::Color(said.filter(|said| *said == color)?)
            }
        })
    }
}

impl EffectWord {
    /// The effect with these values by the name of their field, and the default of every other.
    pub(crate) fn effect(&self, stated: &[(&'static str, EffectValue)]) -> EffectKind {
        let mut fields = BTreeMap::new();
        if let Some((name, value)) = self.wire_variant {
            fields.insert(name.to_owned(), PropertyValue::String(value.to_owned()));
        }
        for field in self.fields {
            let own = stated.iter().rev().find(|(name, _)| *name == field.name);
            let default = field.is_always_written.then_some(field.default);
            if let Some(value) = own.map(|(_, value)| *value).or(default) {
                fields.insert(field.wire.to_owned(), value.into_property());
            }
        }
        EffectKind::Exotic {
            kind: self.wire_type.to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        }
    }

    /// The word for a raw effect and the values that differ from their default; `None` unless words say all of it.
    pub(crate) fn of(
        kind: &str,
        raw: &UnknownEffectRaw,
    ) -> Option<(&'static Self, Vec<(&'static str, EffectValue)>)> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let Some(PropertyValue::Object(fields)) = &raw.metadata else {
            return None;
        };
        let is_variant = |word: &&Self| {
            let same = |(name, value): (&str, &str)| matches!(fields.get(name), Some(PropertyValue::String(own)) if own == value);
            word.wire_type == kind && word.wire_variant.is_none_or(same)
        };
        let word = EFFECT_WORDS.iter().find(is_variant)?;
        let mut values = Vec::new();
        let mut known = usize::from(word.wire_variant.is_some());
        for field in word.fields {
            let Some(value) = fields.get(field.wire) else {
                if field.is_always_written {
                    return None;
                }
                continue;
            };
            known += 1;
            let value = field.default.read(value)?;
            if value != field.default || !field.is_always_written {
                values.push((field.name, value));
            }
        }
        (known == fields.len()).then_some((word, values))
    }
}

/// Decoded view of a progressive layer or background blur stored in [`EffectKind::Exotic`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressiveBlur {
    pub is_background: bool,
    pub start_radius: f32,
    pub end_radius: f32,
    pub start_offset: [f32; 2],
    pub end_offset: [f32; 2],
}

impl ProgressiveBlur {
    /// Reads a progressive blur from its raw effect metadata; `None` for any other effect.
    pub fn of(kind: &EffectKind) -> Option<Self> {
        let EffectKind::Exotic { kind, raw } = kind else {
            return None;
        };
        let (word, values) = EffectWord::of(kind, raw)?;
        let is_background = match word.word {
            "blur" => false,
            "backdrop-blur" => true,
            _ => return None,
        };
        let float_of = |name: &str, default: f32| match values.iter().find(|(n, _)| *n == name) {
            Some((_, EffectValue::Float(v))) => *v,
            _ => default,
        };
        let point_of = |name: &str, default: [f32; 2]| match values.iter().find(|(n, _)| *n == name) {
            Some((_, EffectValue::Point(p))) => *p,
            _ => default,
        };
        Some(Self {
            is_background,
            start_radius: float_of("start-radius", 0.0),
            end_radius: float_of(END_RADIUS, 0.0),
            start_offset: point_of("start", [0.5, 0.0]),
            end_offset: point_of("end", [0.5, 1.0]),
        })
    }

    pub fn max_radius(self) -> f32 {
        let clean = |r: f32| if r.is_finite() { r.max(0.0) } else { 0.0 };
        clean(self.start_radius).max(clean(self.end_radius))
    }

    pub fn into_effect(self) -> EffectKind {
        let word = &EFFECT_WORDS[usize::from(self.is_background)];
        word.effect(&[
            (END_RADIUS, EffectValue::Float(self.end_radius)),
            ("start-radius", EffectValue::Float(self.start_radius)),
            ("start", EffectValue::Point(self.start_offset)),
            ("end", EffectValue::Point(self.end_offset)),
        ])
    }
}

pub(crate) const PROGRESSIVE_APPROXIMATED: &str = "ProgressiveBlurApproximated";
pub(crate) const PROGRESSIVE_APPROXIMATED_MESSAGE: &str =
    "a progressive blur is approximated by an even blur with the radius of its end";

/// The even blur that stands for a progressive one until renderers draw it; `None` for any other effect.
pub(crate) fn even_blur(kind: &EffectKind) -> Option<EffectKind> {
    let EffectKind::Exotic { kind, raw } = kind else {
        return None;
    };
    let (word, values) = EffectWord::of(kind, raw)?;
    let radius = match values.iter().find(|(name, _)| *name == END_RADIUS) {
        Some((_, EffectValue::Float(radius))) => *radius,
        _ => 0.0,
    };
    match word.word {
        "blur" => Some(EffectKind::LayerBlur { radius }),
        "backdrop-blur" => Some(EffectKind::BackgroundBlur { radius }),
        _ => None,
    }
}

/// Decoded fields of a Figma `GLASS` effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassEffect {
    pub depth: f32,
    pub refraction: f32,
    pub light: f32,
    pub angle_deg: f32,
    pub dispersion: f32,
    pub frost: f32,
    pub bevel: f32,
    pub reflection: f32,
}

impl Default for GlassEffect {
    fn default() -> Self {
        Self {
            depth: 20.0,
            refraction: 0.8,
            light: 0.5,
            angle_deg: 45.0,
            dispersion: 0.5,
            frost: 0.0,
            bevel: 0.0,
            reflection: 0.0,
        }
    }
}

impl GlassEffect {
    /// Decodes a `GLASS` effect whose fields live directly in `raw.metadata`.
    pub(crate) fn from_metadata(raw: &UnknownEffectRaw) -> Option<Self> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let PropertyValue::Object(fields) = raw.metadata.as_ref()? else {
            return None;
        };
        let get = |wire: &str, default: f32| {
            fields
                .get(wire)
                .and_then(number)
                .filter(|v| v.is_finite())
                .unwrap_or(default)
        };
        let d = Self::default();
        Some(Self {
            depth: get("refractionRadius", d.depth),
            refraction: get("refractionIntensity", d.refraction),
            light: get("specularIntensity", d.light),
            angle_deg: get("specularAngle", d.angle_deg),
            dispersion: get("chromaticAberration", d.dispersion),
            frost: get("radius", d.frost),
            bevel: get("bevelSize", d.bevel),
            reflection: get("reflectionDistance", d.reflection),
        })
    }
}

/// Whether an effect kind is Figma's `GLASS` effect.
pub fn is_glass_effect(kind: &EffectKind) -> bool {
    matches!(kind, EffectKind::Exotic { kind, .. } if kind == "GLASS")
}

/// What to call an effect without a type of its own in a message.
pub(crate) fn exotic_effect_name(kind: &str, raw: &UnknownEffectRaw) -> String {
    match EffectWord::of(kind, raw) {
        Some((word, _)) => word.name.to_owned(),
        None => format!("exotic effect `{kind}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_says_every_field_or_nothing() {
        for word in &EFFECT_WORDS {
            let stated: Vec<_> = word.fields.iter().map(|f| (f.name, f.default)).collect();
            let EffectKind::Exotic { kind, mut raw } = word.effect(&stated) else {
                panic!("not raw");
            };
            let (found, values) = EffectWord::of(&kind, &raw).unwrap();
            assert_eq!((found.word, found.variant), (word.word, word.variant));
            let optional = word.fields.iter().filter(|field| !field.is_always_written);
            assert_eq!(values.len(), optional.count());

            let Some(PropertyValue::Object(fields)) = &mut raw.metadata else {
                panic!("no fields");
            };
            fields.insert("seed".to_owned(), PropertyValue::Uint(3));
            assert!(EffectWord::of(&kind, &raw).is_none());
        }
    }

    #[test]
    fn a_colour_between_two_hex_values_has_no_words() {
        let color = ColorRgba::new(0.5, 0.0, 0.0, 1.0);
        assert_eq!(
            EffectValue::Color(BLACK).read(&EffectValue::Color(color).into_property()),
            None
        );
        assert_eq!(
            EffectValue::Color(BLACK).read(&EffectValue::Color(RED).into_property()),
            Some(EffectValue::Color(RED))
        );
    }
}
