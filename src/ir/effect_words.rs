//! Effects that the language says in words but that have no type of their own yet. They live in the metadata of the raw effect.

use std::collections::BTreeMap;

use crate::ir::{ColorRgba, Effect, EffectKind, PropertyValue, UnknownEffectRaw};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum EffectValue {
    Float(f32),
    Uint(u32),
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
const NOISE_SEED: EffectField = optional("seed", "seed", EffectValue::Uint(0));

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
        fields: &[NOISE_SIZE, DENSITY, NOISE_COLOR, NOISE_SEED],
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
            NOISE_SEED,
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
            NOISE_SEED,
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
            NOISE_SEED,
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
            Self::Uint(value) => PropertyValue::Uint(u64::from(value)),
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
            Self::Uint(_) => match value {
                PropertyValue::Uint(value) => Self::Uint(u32::try_from(*value).ok()?),
                PropertyValue::Int(value) => Self::Uint(u32::try_from(*value).ok()?),
                _ => return None,
            },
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
        let point_of = |name: &str, default: [f32; 2]| match values.iter().find(|(n, _)| *n == name)
        {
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

/// Decoded `GLASS` effect together with any present wire fields whose malformed value fell back to a default.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DecodedGlass {
    pub(crate) effect: GlassEffect,
    pub(crate) defaulted_fields: Vec<&'static str>,
}

impl GlassEffect {
    /// Decodes a `GLASS` effect from `raw.metadata`, recording any present field that was malformed and defaulted.
    pub(crate) fn from_metadata_checked(raw: &UnknownEffectRaw) -> Option<DecodedGlass> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let PropertyValue::Object(fields) = raw.metadata.as_ref()? else {
            return None;
        };
        let mut defaulted_fields = Vec::new();
        let mut get = |wire: &'static str, default: f32| match fields.get(wire) {
            None => default,
            Some(val) => match number(val).filter(|v| v.is_finite()) {
                Some(v) => v,
                None => {
                    defaulted_fields.push(wire);
                    default
                }
            },
        };
        let d = Self::default();
        Some(DecodedGlass {
            effect: Self {
                depth: get("refractionRadius", d.depth),
                refraction: get("refractionIntensity", d.refraction),
                light: get("specularIntensity", d.light),
                angle_deg: get("specularAngle", d.angle_deg),
                dispersion: get("chromaticAberration", d.dispersion),
                frost: get("radius", d.frost),
                bevel: get("bevelSize", d.bevel),
                reflection: get("reflectionDistance", d.reflection),
            },
            defaulted_fields,
        })
    }

    /// Decodes a `GLASS` effect whose fields live directly in `raw.metadata`.
    pub(crate) fn from_metadata(raw: &UnknownEffectRaw) -> Option<Self> {
        Self::from_metadata_checked(raw).map(|decoded| decoded.effect)
    }
}

/// Whether an effect kind is Figma's `GLASS` effect.
pub fn is_glass_effect(kind: &EffectKind) -> bool {
    matches!(kind, EffectKind::Exotic { kind, .. } if kind == "GLASS")
}

/// Whether `effects` hold a glass that is not hidden.
pub(crate) fn has_visible_glass(effects: &[Effect]) -> bool {
    let mut effects = effects.iter();
    effects.any(|effect| effect.visible && is_glass_effect(&effect.kind))
}

/// Variant of Figma's `NOISE` effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseEffectKind {
    Monotone,
    Duotone,
    Multitone,
}

/// Decoded fields of a Figma `NOISE` effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseEffect {
    pub kind: NoiseEffectKind,
    pub size: [f32; 2],
    pub density: f32,
    pub color: ColorRgba,
    pub secondary_color: ColorRgba,
    pub opacity: f32,
    pub seed: Option<u32>,
    /// True when the raw `seed` field was non-integral, out of `u32` range, or non-numeric and had to be adjusted.
    pub seed_adjusted: bool,
}

/// Decoded fields of a Figma `GRAIN` (`TEXTURE`) effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureEffect {
    pub size: [f32; 2],
    pub radius: f32,
    pub clip_to_shape: bool,
    pub seed: Option<u32>,
    /// True when the raw `seed` field was non-integral, out of `u32` range, or non-numeric and had to be adjusted.
    pub seed_adjusted: bool,
}

fn read_prop_point(
    fields: &BTreeMap<String, PropertyValue>,
    key: &str,
    default: [f32; 2],
) -> [f32; 2] {
    let Some(PropertyValue::Object(obj)) = fields.get(key) else {
        return default;
    };
    let x = obj.get("x").and_then(number).unwrap_or(default[0]);
    let y = obj.get("y").and_then(number).unwrap_or(default[1]);
    [x, y]
}

fn read_prop_color(
    fields: &BTreeMap<String, PropertyValue>,
    key: &str,
    default: ColorRgba,
) -> ColorRgba {
    let Some(PropertyValue::Object(obj)) = fields.get(key) else {
        return default;
    };
    ColorRgba::new(
        obj.get("r").and_then(number).unwrap_or(default.r),
        obj.get("g").and_then(number).unwrap_or(default.g),
        obj.get("b").and_then(number).unwrap_or(default.b),
        obj.get("a").and_then(number).unwrap_or(default.a),
    )
}

pub(crate) fn decode_seed_u64(v: u64) -> (u32, bool) {
    match u32::try_from(v) {
        Ok(s) => (s, false),
        Err(_) => (u32::MAX, true),
    }
}

pub(crate) fn decode_seed_i64(v: i64) -> (u32, bool) {
    if v < 0 {
        (0, true)
    } else if v > i64::from(u32::MAX) {
        (u32::MAX, true)
    } else {
        (v as u32, false)
    }
}

pub(crate) fn decode_seed_f64(v: f64) -> (u32, bool) {
    if !v.is_finite() || v < 0.0 {
        return (0, true);
    }
    let max_u32 = f64::from(u32::MAX);
    if v > max_u32 {
        return (u32::MAX, true);
    }
    let adjusted = v.fract() != 0.0;
    (v.trunc() as u32, adjusted)
}

fn read_prop_seed(fields: &BTreeMap<String, PropertyValue>) -> (Option<u32>, bool) {
    let Some(raw) = fields.get("seed") else {
        return (None, false);
    };
    let (seed, adjusted) = match raw {
        PropertyValue::Uint(v) => decode_seed_u64(*v),
        PropertyValue::Int(v) => decode_seed_i64(*v),
        PropertyValue::Float(v) => decode_seed_f64(*v),
        _ => (0, true),
    };
    (Some(seed), adjusted)
}

impl NoiseEffect {
    /// Decodes a `NOISE` effect whose fields live directly in `raw.metadata`.
    pub(crate) fn from_metadata(raw: &UnknownEffectRaw) -> Option<Self> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let PropertyValue::Object(fields) = raw.metadata.as_ref()? else {
            return None;
        };
        let kind = match fields.get("noiseType") {
            Some(PropertyValue::String(s)) => match s.as_str() {
                "MONOTONE" => NoiseEffectKind::Monotone,
                "DUOTONE" => NoiseEffectKind::Duotone,
                "MULTITONE" => NoiseEffectKind::Multitone,
                _ => return None,
            },
            _ => return None,
        };
        let density = fields.get("density").and_then(number).unwrap_or(0.5);
        let opacity = fields.get("opacity").and_then(number).unwrap_or(1.0);
        let (seed, seed_adjusted) = read_prop_seed(fields);
        Some(Self {
            kind,
            size: read_prop_point(fields, "noiseSize", [1.0, 1.0]),
            density,
            color: read_prop_color(fields, "color", BLACK),
            secondary_color: read_prop_color(fields, "secondaryColor", RED),
            opacity,
            seed,
            seed_adjusted,
        })
    }

    pub fn of(kind: &EffectKind) -> Option<Self> {
        let EffectKind::Exotic { kind, raw } = kind else {
            return None;
        };
        (kind == "NOISE")
            .then(|| Self::from_metadata(raw))
            .flatten()
    }

    pub(crate) fn into_effect(self) -> EffectKind {
        let mut fields = BTreeMap::new();
        let variant = match self.kind {
            NoiseEffectKind::Monotone => "MONOTONE",
            NoiseEffectKind::Duotone => "DUOTONE",
            NoiseEffectKind::Multitone => "MULTITONE",
        };
        fields.insert(
            "noiseType".to_owned(),
            PropertyValue::String(variant.to_owned()),
        );
        fields.insert(
            "noiseSize".to_owned(),
            EffectValue::Point(self.size).into_property(),
        );
        fields.insert("density".to_owned(), float(self.density));
        fields.insert(
            "color".to_owned(),
            EffectValue::Color(self.color).into_property(),
        );
        if self.kind == NoiseEffectKind::Duotone {
            fields.insert(
                "secondaryColor".to_owned(),
                EffectValue::Color(self.secondary_color).into_property(),
            );
        }
        if self.kind == NoiseEffectKind::Multitone {
            fields.insert("opacity".to_owned(), float(self.opacity));
        }
        if let Some(seed) = self.seed {
            fields.insert("seed".to_owned(), PropertyValue::Uint(u64::from(seed)));
        }
        EffectKind::Exotic {
            kind: "NOISE".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        }
    }
}

impl TextureEffect {
    /// Decodes a `GRAIN` (`TEXTURE`) effect whose fields live directly in `raw.metadata`.
    pub(crate) fn from_metadata(raw: &UnknownEffectRaw) -> Option<Self> {
        if !raw.kiwi_bytes.is_empty() {
            return None;
        }
        let PropertyValue::Object(fields) = raw.metadata.as_ref()? else {
            return None;
        };
        let radius = fields.get("radius").and_then(number).unwrap_or(4.0);
        let clip_to_shape = match fields.get("clipToShape") {
            Some(PropertyValue::Bool(v)) => *v,
            _ => true,
        };
        let (seed, seed_adjusted) = read_prop_seed(fields);
        Some(Self {
            size: read_prop_point(fields, "noiseSize", [1.0, 1.0]),
            radius,
            clip_to_shape,
            seed,
            seed_adjusted,
        })
    }

    pub fn of(kind: &EffectKind) -> Option<Self> {
        let EffectKind::Exotic { kind, raw } = kind else {
            return None;
        };
        if kind != "GRAIN" {
            return None;
        }
        if let Some(tex) = Self::from_metadata(raw) {
            return Some(tex);
        }
        if !raw.kiwi_bytes.is_empty()
            && let Ok(schema) = crate::kiwi::schema_table::try_default_fig_schema()
        {
            return Self::from_raw(schema, raw).ok().flatten();
        }
        None
    }

    /// Worst-case `[dx, dy]` source read reach under `ts`; `[0, 0]` for invalid size or radius.
    pub fn read_reach_xy(self, ts: crate::ir::Transform2D) -> [f64; 2] {
        if !self.radius.is_finite()
            || self.radius <= 0.0
            || !self.size[0].is_finite()
            || !self.size[1].is_finite()
            || self.size[0] <= 0.0
            || self.size[1] <= 0.0
        {
            return [0.0, 0.0];
        }
        crate::raster::exact::noise_field::texture_reach_xy(ts, self.radius)
    }

    /// Worst-case `[dx, dy]` output spill outside the node under `ts` (`[0, 0]` when `clip_to_shape`).
    pub fn output_reach_xy(self, ts: crate::ir::Transform2D) -> [f64; 2] {
        if self.clip_to_shape {
            [0.0, 0.0]
        } else {
            self.read_reach_xy(ts)
        }
    }

    pub(crate) fn into_effect(self) -> EffectKind {
        let mut fields = BTreeMap::new();
        fields.insert(
            "noiseSize".to_owned(),
            EffectValue::Point(self.size).into_property(),
        );
        fields.insert("radius".to_owned(), float(self.radius));
        fields.insert(
            "clipToShape".to_owned(),
            PropertyValue::Bool(self.clip_to_shape),
        );
        if let Some(seed) = self.seed {
            fields.insert("seed".to_owned(), PropertyValue::Uint(u64::from(seed)));
        }
        EffectKind::Exotic {
            kind: "GRAIN".to_owned(),
            raw: UnknownEffectRaw::from_metadata(PropertyValue::Object(fields)),
        }
    }
}

/// Whether an effect kind is Figma's `NOISE` effect.
pub fn is_noise_effect(kind: &EffectKind) -> bool {
    matches!(kind, EffectKind::Exotic { kind, .. } if kind == "NOISE")
}

/// Whether an effect kind is Figma's `GRAIN` (`TEXTURE`) effect.
pub fn is_texture_effect(kind: &EffectKind) -> bool {
    matches!(kind, EffectKind::Exotic { kind, .. } if kind == "GRAIN")
}

/// Active unclipped `TEXTURE` (`GRAIN`) `[dx, dy]` reach under `ts`, or `[0, 0]` when disabled or clipped.
pub fn active_texture_output_reach_xy(kind: &EffectKind, ts: crate::ir::Transform2D) -> [f64; 2] {
    if !crate::raster::exact::noise_field::noise_and_texture_enabled() {
        return [0.0, 0.0];
    }
    TextureEffect::of(kind).map_or([0.0, 0.0], |t| t.output_reach_xy(ts))
}

/// Active `TEXTURE` (`GRAIN`) `[dx, dy]` source read reach under `ts`, or `[0, 0]` when disabled.
pub fn active_texture_read_reach_xy(kind: &EffectKind, ts: crate::ir::Transform2D) -> [f64; 2] {
    if !crate::raster::exact::noise_field::noise_and_texture_enabled() {
        return [0.0, 0.0];
    }
    TextureEffect::of(kind).map_or([0.0, 0.0], |t| t.read_reach_xy(ts))
}

/// Active unclipped `TEXTURE` (`GRAIN`) reach in design units (`1.24 * radius`), or `0` when disabled or clipped.
pub fn active_texture_output_reach(kind: &EffectKind) -> f64 {
    let [rx, ry] = active_texture_output_reach_xy(kind, crate::ir::Transform2D::identity());
    rx.max(ry)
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
            fields.insert("unknownExtra".to_owned(), PropertyValue::Uint(3));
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

    #[test]
    fn noise_and_texture_metadata_roundtrip() {
        let noise = NoiseEffect {
            kind: NoiseEffectKind::Duotone,
            size: [3.0, 2.0],
            density: 0.4,
            color: BLACK,
            secondary_color: RED,
            opacity: 1.0,
            seed: Some(7),
            seed_adjusted: false,
        };
        let eff = noise.into_effect();
        assert!(is_noise_effect(&eff));
        assert_eq!(NoiseEffect::of(&eff), Some(noise));
        if let EffectKind::Exotic { kind, raw } = &eff {
            let (word, vals) = EffectWord::of(kind, raw).expect("noise with seed has words");
            assert_eq!((word.word, word.variant), ("noise", Some("duo")));
            assert!(vals.contains(&("seed", EffectValue::Uint(7))));
        }

        let tex = TextureEffect {
            size: [4.0, 2.0],
            radius: 8.0,
            clip_to_shape: false,
            seed: Some(3),
            seed_adjusted: false,
        };
        let teff = tex.into_effect();
        assert!(is_texture_effect(&teff));
        assert_eq!(TextureEffect::of(&teff), Some(tex));
        if let EffectKind::Exotic { kind, raw } = &teff {
            let (word, vals) = EffectWord::of(kind, raw).expect("texture with seed has words");
            assert_eq!((word.word, word.variant), ("texture", None));
            assert!(vals.contains(&("seed", EffectValue::Uint(3))));
        }

        // Whole numbers in 0..=u32::MAX stay unadjusted; fractional, negative, overflow or non-numeric flag seed_adjusted.
        for (val, want_seed, want_adj) in [
            (PropertyValue::Uint(42), 42_u32, false),
            (PropertyValue::Int(42), 42, false),
            (PropertyValue::Float(42.0), 42, false),
            (PropertyValue::Float(1.7), 1, true),
            (PropertyValue::Int(-5), 0, true),
            (PropertyValue::Uint(u64::MAX), u32::MAX, true),
            (PropertyValue::Float(f64::NAN), 0, true),
            (PropertyValue::String("bad".to_owned()), 0, true),
        ] {
            let mut m = BTreeMap::new();
            m.insert("seed".to_owned(), val);
            let got = read_prop_seed(&m);
            assert_eq!(got, (Some(want_seed), want_adj));
        }
    }
}
